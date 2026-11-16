//! Per-VM state shared by all scheduler threads through `Arc<Environment>`.
//!
//! ## Global lock ordering
//!
//! To prevent deadlock, locks must always be acquired in this fixed order:
//!
//!   `Environment::code_server` → `Environment::code_path`
//!
//! Any acquisition that inverts this order is a deadlock.

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::{
    Arc, Condvar, Mutex, OnceLock, RwLock, Weak,
    atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering},
};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::VmRegistries;
use dreamvm_bif_erlang::{BifTable, ProcessBifTable};
use dreamvm_code_server::{ActivatedExecutionModule, CodePath, CodeServer};
use dreamvm_process::RuntimeLiteralReleaseQueue;
use dreamvm_config::BootMode;
use dreamvm_ets::ResidentEtsRegistry;
use dreamvm_nif::imports::NativeImportState;
use dreamvm_persistent_term::PersistentTermTable as PtTable;
use dreamvm_resources::ResourceOwnerRegistry;
use dreamvm_resources::cross_sched::MigrationOverride;
use dreamvm_resources::native_message_inbox::NativeMessageInbox;
use dreamvm_resources::scheduler_doorbell::SchedulerDoorbell;
use dreamvm_resources::socket_delivery::SocketDeliveryRegistry;
use erly_symbols::{Atom, Mfa};

use crate::autoload::AutoloadCoordinator;
use crate::module_registry::ModuleRegistry;

/// Physical scheduler wake targets for VM-wide clock and lifecycle changes.
#[derive(Debug, Default)]
pub(crate) struct SchedulerDoorbells {
    homes: Mutex<Vec<(Weak<SchedulerDoorbell>, Weak<tokio::sync::Notify>)>>,
}

impl SchedulerDoorbells {
    pub(crate) fn register(
        &self,
        doorbell: &Arc<SchedulerDoorbell>,
        notify: &Arc<tokio::sync::Notify>,
    ) {
        self.homes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((Arc::downgrade(doorbell), Arc::downgrade(notify)));
    }

    pub(crate) fn ring_all(&self) {
        let mut homes = self
            .homes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        homes.retain(|(doorbell, notify)| {
            let (Some(doorbell), Some(notify)) = (doorbell.upgrade(), notify.upgrade()) else {
                return false;
            };
            doorbell.ring();
            notify.notify_one();
            true
        });
    }
}

// ---------------------------------------------------------------------------
// AtomicBootMode -- atomic wrapper for BootMode
// ---------------------------------------------------------------------------

/// Interior-mutable wrapper for [`BootMode`] backed by an `AtomicU8`.
///
/// `BootMode` is a small `Copy` enum with three variants; storing its
/// discriminant as a `u8` is correct across the variant set and stable for
/// the lifetime of this crate (pre-1.0, the type can change, but the
/// three-variant discriminant layout is not exposed externally).
///
/// Ordering note: `Relaxed` throughout. `boot_mode` is a VM-wide config
/// scalar written **once** at boot (before any BEAM code runs) and read on
/// the hot scheduler path with no ordering dependency on any other shared
/// state. `Relaxed` is correct and avoids unnecessary memory barriers on
/// every scheduler slot entry.
pub struct AtomicBootMode(AtomicU8);

impl AtomicBootMode {
    /// Seed the cell with the mode chosen at VM construction.
    pub fn new(mode: BootMode) -> Self {
        Self(AtomicU8::new(mode as u8))
    }

    /// Read the current mode. `Relaxed`: see the ordering note on the type.
    pub fn get(&self) -> BootMode {
        match self.0.load(Ordering::Relaxed) {
            0 => BootMode::Interactive,
            1 => BootMode::Embedded,
            _ => BootMode::Minimal,
        }
    }

    /// Overwrite the mode. Written once at boot, before any BEAM code runs;
    /// `Relaxed` for the same reason the read is.
    pub fn set(&self, mode: BootMode) {
        self.0.store(mode as u8, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// SharedHaltCell -- VM-global halt trigger
// ---------------------------------------------------------------------------

/// Whether a pending halt may keep scheduling processes.
///
/// The two shutdown entry points need opposite answers, and for a long time
/// they shared one channel that could not express the difference -- which is
/// why `erlang:halt` inherited `init:stop`'s drain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HaltKind {
    /// `erlang:halt/0,1,2` on the flush=true integer-status path.
    ///
    /// No further process slots run. OTP flags every run queue
    /// `ERTS_RUNQ_FLG_HALTING` and from that point "no processes will be
    /// scheduled, only ports" (`erts/emulator/beam/erl_process.c`, the
    /// `erts_halt` header comment). The flush contract in
    /// `erts/preloaded/src/erlang.erl` is a closed list -- output, port exit
    /// signals, async threads, NIF on-halt callbacks, atexit handlers -- and
    /// running more Erlang is not on it.
    Immediate,
    /// `init:stop/{0,1}` and `init:reboot/0`.
    ///
    /// Processes keep running until the run queue quiesces. OTP's `init:stop`
    /// is asynchronous: its caller returns `ok`. The selected init receiver
    /// retains the final action while runtime owners complete application
    /// shutdown and the exact kernel heart notification.
    Drain,
}

/// Progress of the selected stop's post-application heart shutdown.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitStopCompletion {
    /// Ingress pressure or the admitted heart still requires ordinary driving.
    Waiting,
    /// The original stop, or a superseding immediate halt, is now final.
    Complete(i32),
}

pub(crate) struct PendingInitStop {
    /// The originally admitted init owner, independent of later name changes.
    pub(crate) init: dreamvm_term::Pid,
    /// The exact validated final halt action, consumed only after cleanup.
    pub(crate) action: dreamvm_bif_erlang::lifecycle::HaltAction,
    /// Preadmitted fixed EXIT payload, consumed only after destination admission.
    pub(crate) heart_source: Option<dreamvm_node_substrate::SelectedHostSendSource>,
    /// Once-published destination, retained through the acknowledgement wait.
    pub(crate) heart: Option<dreamvm_term::Pid>,
    pub(crate) heart_sent: bool,
}

/// VM-global halt trigger shared across every scheduler thread.
///
/// At N>1 any scheduler can run `init:stop/{0,1}`, `init:reboot/0`, or
/// `erlang:halt/{0,1}`; the halt must take down the *whole* VM, not just the
/// requesting scheduler. This cell is the publication point: the scheduler that
/// observes a halt request publishes the code here (first-writer-wins, matching
/// OTP's "first `init:stop` wins" semantics -- later requests land in a dead
/// init mailbox), and every scheduler polls it at slot entry so a sibling's
/// halt winds it down too.
///
/// The cell carries the [`HaltKind`] alongside the code so a sibling learns
/// not just *that* the VM is halting but whether it may keep running
/// processes while it does. Both move in one CAS, so first-writer-wins covers
/// the pair and a reader can never see one without the other.
///
/// Encoded as an `AtomicI64`: the halt code is an `i32` (`>= 0` exit code, `-1`
/// reboot), so the full negative `i32` range is a valid code and cannot serve
/// as the "unset" sentinel. We reserve `i64::MIN` as `UNSET`, store the code
/// zero-extended in the low 32 bits, and carry the kind in bit 32 -- the high
/// half is otherwise unused, and no encoded value can reach `i64::MIN`.
/// Load/store/CAS are `Relaxed` for this latch itself. The environment's halt
/// publisher reserves an accepted actual halt before invoking the shutdown
/// authority without the cell mutex, then exposes the completed halt. A
/// selected init stop initially announces Drain without sealing and retains
/// its final action through cooperative cleanup. An Immediate halt can
/// supersede that announcement before the stop reaches its final halt. Under
/// the term-kernel migration, that call completes the term-domain close
/// transition under the domain mutex. A caller that needs the phase
/// synchronizes through that mutex; this atomic transports only the halt pair
/// and does not substitute for that synchronization. Atomic coherence is
/// sufficient for first-writer-wins, while the slot-boundary poll on every
/// scheduler bounds publication-to-observation latency to one slot (the same
/// bound the existing dist-inbox / signal-wakeup drains accept).
///
/// At **N=1** this cell is published *and* read by the same scheduler that runs
/// the halt, and that scheduler's local path has already acted on the request
/// before the poll runs again -- so the poll is a strict no-op and N=1
/// behaviour comes from the local path. Sibling schedulers have no local
/// `pending_halt` and learn of the halt through this poll.
pub struct SharedHaltCell {
    published: AtomicI64,
    // The same first-writer transaction retains a validated stop slogan until
    // the runtime owner completes graceful shutdown. Polling remains scalar.
    action: Mutex<Option<PendingInitStop>>,
}

impl SharedHaltCell {
    /// The "no halt requested" sentinel. `i64::MIN` is outside the range any
    /// `encode` output can reach, so it can never collide with a real halt.
    const UNSET: i64 = i64::MIN;

    /// Bit 32 marks [`HaltKind::Immediate`]. The code occupies bits 0..32.
    const IMMEDIATE_BIT: i64 = 1 << 32;

    // Cooperative shutdown temporarily suppresses the initial stop notice.
    // The first-winner transaction and its original action remain reserved.
    const STOP_PAUSED_BIT: i64 = 1 << 33;

    // First actual halt is reserved while guard-free close completes.
    const SEALING_BIT: i64 = 1 << 34;

    /// A cell with no halt requested.
    pub fn new() -> Self {
        Self {
            published: AtomicI64::new(Self::UNSET),
            action: Mutex::new(None),
        }
    }

    /// Pack a code and kind into the cell's `i64` representation.
    ///
    /// The code is zero-extended through `u32` rather than sign-extended, so a
    /// negative code (the `-1` reboot sentinel) cannot flood the high bits and
    /// collide with the kind bit or the sentinel.
    fn encode(code: i32, kind: HaltKind) -> i64 {
        let bits = i64::from(code as u32);
        match kind {
            HaltKind::Immediate => bits | Self::IMMEDIATE_BIT,
            HaltKind::Drain => bits,
        }
    }

    /// Publish a halt code and kind, first-writer-wins. Returns `true` if this
    /// call set the cell (it was previously unset), `false` if a halt was
    /// already pending (the earlier request stands in full, code and kind --
    /// OTP's first-`init:stop`-wins).
    #[cfg(test)]
    fn request(&self, code: i32, kind: HaltKind) -> bool {
        self.request_with_seal(code, kind, || {})
    }

    /// Admit an already prepared owner handoff before the original halt seals.
    /// The callback may only publish bounded preadmitted custody. It must not
    /// allocate, retire user sources, or call back into the halt authority.
    pub(crate) fn admit_owner_handoff<R>(&self, publish: impl FnOnce() -> R) -> Option<R> {
        let guard = self
            .action
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.published.load(Ordering::Relaxed) != Self::UNSET {
            return None;
        }
        let result = publish();
        drop(guard);
        Some(result)
    }

    fn request_with_seal(&self, code: i32, kind: HaltKind, seal: impl FnOnce()) -> bool {
        let mut retained = self
            .action
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = self.published.load(Ordering::Relaxed);
        let supersedes_stop = kind == HaltKind::Immediate && retained.is_some();
        if pending != Self::UNSET && !supersedes_stop {
            return false;
        }
        // Reserve the actual halt before releasing the mutex. Closing code
        // reservations may retire user sources, so no halt guard may span it.
        let displaced = retained.take();
        self.published.store(
            Self::encode(code, kind) | Self::SEALING_BIT,
            Ordering::Relaxed,
        );
        drop(retained);
        drop(displaced);
        let sealed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(seal));
        self.published
            .store(Self::encode(code, kind), Ordering::Relaxed);
        if let Err(incident) = sealed {
            std::panic::resume_unwind(incident);
        }
        true
    }

    fn request_action(
        &self,
        init: dreamvm_term::Pid,
        publication: dreamvm_interp::SelectedInitStopPublication,
        kind: HaltKind,
    ) -> bool {
        use dreamvm_bif_erlang::lifecycle::HaltAction;
        let dreamvm_interp::SelectedInitStopPublication { action, heart } = publication;
        let (heart_pid, heart_source) = match heart {
            Some((pid, recipe)) => (
                Some(pid),
                Some(dreamvm_node_substrate::SelectedHostSendSource::from_prepared_etf(recipe)),
            ),
            None => (None, None),
        };
        let code = match &action {
            HaltAction::ExitCode(code) => *code,
            HaltAction::Abort | HaltAction::SloganExit(_) => 1,
        };
        let mut retained = self
            .action
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.published.load(Ordering::Relaxed) != Self::UNSET {
            drop(retained);
            return false;
        }
        *retained = Some(PendingInitStop {
            init,
            action,
            heart_source,
            heart: heart_pid,
            heart_sent: false,
        });
        self.published
            .store(Self::encode(code, kind), Ordering::Relaxed);
        true
    }

    /// Whether the first accepted control retains an init stop action.
    pub(crate) fn has_stop_action(&self) -> bool {
        self.action
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// Suspend only a retained init stop notice during cooperative cleanup.
    ///
    /// The action mutex serializes this transition with first publication and
    /// final withdrawal. The scalar latch remains set, so another halt cannot
    /// replace the first accepted control while callbacks run.
    pub(crate) fn pause_stop_action(&self) -> bool {
        let retained = self
            .action
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if retained.is_none() {
            return false;
        }
        self.published
            .fetch_or(Self::STOP_PAUSED_BIT, Ordering::Relaxed);
        true
    }

    fn advance_stop_completion(
        &self,
        sender: Option<&dreamvm_node_substrate::HostOpSender>,
        heart_alive: impl Fn(&dreamvm_term::Pid) -> bool,
        seal: impl FnOnce(),
    ) -> InitStopCompletion {
        let mut retained = self
            .action
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(stop) = retained.as_mut() else {
            return self.get().map_or(InitStopCompletion::Waiting, |(code, _)| {
                InitStopCompletion::Complete(code)
            });
        };
        if !stop.heart_sent {
            if let Some(heart) = stop.heart.as_ref().filter(|pid| heart_alive(pid)) {
                let Some(sender) = sender else {
                    return InitStopCompletion::Waiting;
                };
                let source = stop
                    .heart_source
                    .take()
                    .expect("accepted stop retains its preadmitted heart source");
                match sender.send_selected_system_source(heart.clone(), source) {
                    Ok(()) => stop.heart_sent = true,
                    Err(source) => {
                        stop.heart_source = Some(source);
                        return InitStopCompletion::Waiting;
                    }
                }
            } else {
                stop.heart_sent = true;
            }
        }
        if stop.heart.as_ref().is_some_and(&heart_alive) {
            return InitStopCompletion::Waiting;
        }
        let stop = retained.take().expect("qualified pending stop");
        let code = match &stop.action {
            dreamvm_bif_erlang::HaltAction::ExitCode(code) => *code,
            dreamvm_bif_erlang::HaltAction::Abort
            | dreamvm_bif_erlang::HaltAction::SloganExit(_) => 1,
        };
        self.published.store(
            Self::encode(code, HaltKind::Immediate) | Self::SEALING_BIT,
            Ordering::Relaxed,
        );
        drop(retained);
        let sealed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(seal));
        self.published
            .store(Self::encode(code, HaltKind::Immediate), Ordering::Relaxed);
        if let dreamvm_bif_erlang::HaltAction::SloganExit(slogan) = &stop.action {
            tracing::warn!(slogan = %slogan, init = ?stop.init,
                "erlang:halt/2 requested a crash dump slogan; DREAM exits without a dump");
        }
        // Fixed recipe roles contain only atoms and the original canonical PID.
        // Retire even the unused no-heart source after the action guard ends.
        drop(stop);
        if let Err(incident) = sealed {
            std::panic::resume_unwind(incident);
        }
        InitStopCompletion::Complete(code)
    }

    /// Read an observable halt notice, or `None` while absent or paused.
    pub fn get(&self) -> Option<(i32, HaltKind)> {
        match self.published.load(Ordering::Relaxed) {
            Self::UNSET => None,
            bits if bits & (Self::STOP_PAUSED_BIT | Self::SEALING_BIT) != 0 => None,
            bits => {
                let kind = if bits & Self::IMMEDIATE_BIT != 0 {
                    HaltKind::Immediate
                } else {
                    HaltKind::Drain
                };
                Some((bits as u32 as i32, kind))
            }
        }
    }

    /// Whether any halt is pending, without decoding it.
    pub fn is_pending(&self) -> bool {
        self.published.load(Ordering::Relaxed) != Self::UNSET
    }

    /// Whether an observable halt is currently active.
    pub fn is_halted(&self) -> bool {
        self.get().is_some()
    }
}

impl Default for SharedHaltCell {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// BifDispatch -- frozen-after-build BIF dispatch tables
// ---------------------------------------------------------------------------

/// The two BIF dispatch tables, built once during scheduler construction and
/// never mutated during execution.
///
/// Grouping them here makes the "frozen, no lock needed" contract explicit in
/// the type and allows the tables to be shared across scheduler threads via
/// `Arc<BifDispatch>` without any lock.
///
/// Accessors: `env.bifs.bif_table`, `env.bifs.process_bif_table`.
pub struct BifDispatch {
    /// BIF dispatch table.
    ///
    /// Shared by every process via `Arc`: the table is immutable after build
    /// and identical for all processes (OTP's BIF surface is global code, not
    /// per-process state). Holding it behind an `Arc` lets each process's
    /// `ProcessImpl::bif_table` bump a refcount instead of deep-cloning the
    /// whole `(String, String, u32)`-keyed dispatch map -- a deep clone costs
    /// ~126 kB of heap PER PROCESS on its first slot. The dominant RSS
    /// attribution came from the retired predecessor to
    /// `scripts/perf-process-density.py`.
    pub bif_table: Arc<BifTable>,

    /// Process-aware BIF dispatch table.
    ///
    /// Holds BIFs that need process semantic operations at call time:
    /// `erlang:spawn/3`, `erlang:send/2`, `erlang:self/0`. Separate from
    /// `bif_table` because their function signature carries `ProcessBifCtx`,
    /// which the pure `BifFn` type cannot accommodate.
    /// Shared immutable table built once for this VM's dispatch and admission.
    pub process_bif_table: Arc<ProcessBifTable>,
}

impl BifDispatch {
    /// Return the complete canonical MFA inventory in dispatch precedence order.
    ///
    /// Insertion into the ordered set collapses an exact MFA implemented by
    /// more than one authority. Its trampoline still enters the ordinary
    /// native dispatcher, whose intercept and table precedence stays
    /// authoritative for the selected body.
    pub(crate) fn native_mfa_inventory(&self) -> BTreeSet<Mfa> {
        let mut inventory = BTreeSet::new();
        let mut insert = |module: &str, function: &str, arity: u32| {
            let module = Atom::from_utf8(module.as_bytes())
                .expect("a registered native module name is a valid BEAM atom");
            let function = Atom::from_utf8(function.as_bytes())
                .expect("a registered native function name is a valid BEAM atom");
            inventory.insert(Mfa::new(module, function, arity));
        };
        for (module, function, arity) in dreamvm_interp::iter_native_entry_intercept_mfas() {
            insert(module, function, arity);
        }
        for (module, function, arity) in self.process_bif_table.iter_native_mfas() {
            insert(module, function, arity);
        }
        for (module, function, arity) in self.bif_table.iter_native_mfas() {
            insert(module, function, arity);
        }
        inventory
    }
}

#[derive(Clone)]
struct NativeEntry {
    module: Arc<ActivatedExecutionModule>,
    entry_ip: usize,
}

/// Exact hidden native-entry modules activated for one VM.
///
/// The catalog never enters the loaded-module registry or a code query. Its
/// keys are the canonical identities admitted by the frozen native dispatch
/// authorities, and its values retain only VM-qualified activated execution
/// owners.
struct NativeEntryCatalog {
    entries: HashMap<Mfa, NativeEntry>,
}

impl NativeEntryCatalog {
    fn from_activated(entries: Vec<(Mfa, Arc<ActivatedExecutionModule>, usize)>) -> Self {
        let mut by_mfa = HashMap::with_capacity(entries.len());
        for (mfa, module, entry_ip) in entries {
            assert_eq!(
                module.module().module_name(),
                &mfa.module,
                "a native catalog entry retains its canonical module owner"
            );
            assert_eq!(
                module.module().resolve_function(&mfa.function, mfa.arity),
                Some(entry_ip),
                "a native catalog entry retains its exact function entry"
            );
            match by_mfa.entry(mfa) {
                Entry::Vacant(entry) => {
                    entry.insert(NativeEntry { module, entry_ip });
                }
                Entry::Occupied(entry) => {
                    panic!(
                        "the canonical native inventory contains conflicting entry {}",
                        entry.key()
                    );
                }
            }
        }
        Self { entries: by_mfa }
    }

    fn lookup(
        &self,
        module: &Atom,
        function: &Atom,
        arity: u32,
    ) -> Option<(Arc<ActivatedExecutionModule>, usize)> {
        self.entry(module, function, arity)
            .map(|entry| (Arc::clone(&entry.module), entry.entry_ip))
    }

    fn contains(&self, module: &Atom, function: &Atom, arity: u32) -> bool {
        self.entry(module, function, arity).is_some()
    }

    fn entry(&self, module: &Atom, function: &Atom, arity: u32) -> Option<&NativeEntry> {
        self.entries
            .get(&Mfa::new(module.clone(), function.clone(), arity))
    }
}

// ---------------------------------------------------------------------------
// Environment
// ---------------------------------------------------------------------------

enum NativeCodeServiceShutdownState {
    Open(Option<dreamvm_native_code::NativeCodeServiceOwner>),
    Closing,
    Closed,
}

/// Serializes the one-way native-code lifetime transition for one VM.
///
/// The concrete owner is moved out exactly once. Concurrent shutdown callers
/// wait on the condition variable rather than observing an empty slot as proof
/// that physical close has completed.
struct NativeCodeServiceShutdown {
    state: Mutex<NativeCodeServiceShutdownState>,
    completed: Condvar,
}

impl NativeCodeServiceShutdown {
    fn new(owner: Option<dreamvm_native_code::NativeCodeServiceOwner>) -> Self {
        Self {
            state: Mutex::new(NativeCodeServiceShutdownState::Open(owner)),
            completed: Condvar::new(),
        }
    }

    fn plan(&self) -> Option<Arc<dreamvm_native_code::VmNativeTextPlan>> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &*state {
            NativeCodeServiceShutdownState::Open(Some(owner)) => Some(Arc::clone(owner.plan())),
            NativeCodeServiceShutdownState::Open(None)
            | NativeCodeServiceShutdownState::Closing
            | NativeCodeServiceShutdownState::Closed => None,
        }
    }

    fn close(&self) -> std::thread::Result<()> {
        let owner = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            loop {
                match &*state {
                    NativeCodeServiceShutdownState::Open(_) => {
                        let previous =
                            std::mem::replace(&mut *state, NativeCodeServiceShutdownState::Closing);
                        break match previous {
                            NativeCodeServiceShutdownState::Open(owner) => owner,
                            NativeCodeServiceShutdownState::Closing
                            | NativeCodeServiceShutdownState::Closed => {
                                unreachable!("matched the open native-code state")
                            }
                        };
                    }
                    NativeCodeServiceShutdownState::Closing => {
                        state = self
                            .completed
                            .wait(state)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                    NativeCodeServiceShutdownState::Closed => return Ok(()),
                }
            }
        };

        let mut completion = NativeCodeServiceCloseCompletion {
            shutdown: self,
            completed: false,
        };
        let result = owner.map_or(Ok(()), |owner| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| owner.close()))
        });
        completion.complete();
        result
    }

    fn finish_close(&self) {
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Completion is deliberately total after the owner has moved out.
            // In particular, never strand condition-variable waiters while
            // propagating an unwind from the backend close.
            *state = NativeCodeServiceShutdownState::Closed;
        }
        self.completed.notify_all();
    }
}

struct NativeCodeServiceCloseCompletion<'a> {
    shutdown: &'a NativeCodeServiceShutdown,
    completed: bool,
}

impl NativeCodeServiceCloseCompletion<'_> {
    fn complete(&mut self) {
        if self.completed {
            return;
        }
        self.completed = true;
        self.shutdown.finish_close();
    }
}

impl Drop for NativeCodeServiceCloseCompletion<'_> {
    fn drop(&mut self) {
        self.complete();
    }
}

/// State owned by one VM and shared by all of its scheduler threads.
///
/// Mutable fields provide their own synchronization. Immutable dispatch tables
/// and registries use `Arc` so scheduler slots can cheaply capture owned
/// handles without borrowing the environment for the duration of a slot.
pub struct Environment {
    /// Compiled Rust child factories installed once by runtime assembly.
    pub(crate) compiled_native_child_factories:
        OnceLock<Arc<dyn crate::SelectedNativeChildFactories>>,

    /// Sole opaque native-code service owner for this VM.
    ///
    /// The shutdown coordinator moves the owner out exactly once and makes
    /// concurrent shutdown callers wait for that close to complete. It is
    /// never touched by scheduler dispatch. Native worker and product teardown
    /// therefore completes before any caller may begin closing the term domain.
    native_code_service: NativeCodeServiceShutdown,

    /// Execution consumer paired with the sole lifecycle owner at construction.
    pub(crate) native_executor: Option<Arc<dyn crate::SelectedNativeExecutor>>,

    // -----------------------------------------------------------------------
    // Atom table
    // -----------------------------------------------------------------------
    /// Atom table shared between the scheduler and its process kernel.
    ///
    /// Wrapped in `Arc` so both parties intern atoms into the same underlying
    /// table, keeping atom indices comparable across the two subsystems. The
    /// `AtomTable` uses interior mutability (`intern(&self)`), so the `Arc`
    /// is sufficient without an additional lock wrapper.
    pub atom_table: Arc<AtomTable>,

    // -----------------------------------------------------------------------
    // BIF dispatch tables (built once; read-only after construction)
    // -----------------------------------------------------------------------
    /// The two BIF dispatch tables, frozen after scheduler construction.
    ///
    /// Behind `Arc` so scheduler threads can share them by clone
    /// without locking. Access via `self.env.bifs.bif_table` or
    /// `self.env.bifs.process_bif_table`.
    pub bifs: Arc<BifDispatch>,

    // -----------------------------------------------------------------------
    // Mutable VM-wide state
    // -----------------------------------------------------------------------
    /// VM-qualified selected ETS owner.
    ///
    /// Selected execution resolves table identities and publishes immutable
    /// table versions here.
    pub resident_ets_registry: Arc<ResidentEtsRegistry>,

    /// Per-VM atomic module, export, and ETF publication owner.
    ///
    /// The narrow BIF projection and scheduler dispatch readers load the same
    /// immutable generation. Publication writers serialize inside the owner;
    /// this environment adds no second lock or mirror.
    pub(crate) modules: ModuleRegistry,

    /// VM-owned invalidation generation for interpreter and JIT code caches.
    /// Scheduler siblings and every process slot share this exact handle.
    pub code_load_epoch: Arc<dreamvm_interp::CodeLoadEpoch>,

    /// On-demand code loading: the runtime module registry + search path (D1b).
    ///
    /// When a cross-module dispatch misses (the interpreter returns
    /// `InterpError::ModuleNotLoaded`), `run_one` resolves the module on
    /// `code_path`, reads + parses + lowers the `.beam`, registers it in both
    /// `code_server` (the two-version registry, for purge/reload) AND
    /// `module_table` (the interpreter's dispatch table), then re-runs the slot.
    ///
    /// Load and purge operations are serialized VM-wide, matching OTP's code-change model where
    /// code loading is a global staging operation (`code_ix.h`). The mutex is
    /// held only for the duration of the operation (load, purge, finish_after_on_load),
    /// not for the full scheduler slot.
    ///
    /// Lock ordering (per the design doc):
    ///   ets_registry -> **code_server** -> code_path -> modules
    ///
    /// The inner `Arc` lets a slot own the handle without retaining an
    /// `Environment` borrow.
    pub code_server: Arc<Mutex<CodeServer>>,

    /// Shared module and persistent-term source retirement owner.
    pub(crate) literal_release_queue: Arc<RuntimeLiteralReleaseQueue>,

    /// Immutable VM-private native-entry catalog.
    ///
    /// Construction activates the complete frozen BIF inventory before any
    /// ordinary support module is published. Consumers can resolve only an
    /// exact canonical MFA; the backing modules are not code-server registry
    /// members and cannot be enumerated through public code queries.
    native_entries: OnceLock<NativeEntryCatalog>,

    /// Sole VM-private owner of the noncallable fiber entry trampoline.
    ///
    /// The module is activated through the CodeServer reservation protocol,
    /// but deliberately enters no loaded-code or public dispatch registry.
    /// Sibling schedulers share this exact owner through their Environment.
    fiber_module: OnceLock<Arc<ActivatedExecutionModule>>,

    /// Sole VM-private owner of the ordinary-process on-load coordinator.
    ///
    /// This module is activated through the direct CodeServer transaction but
    /// deliberately enters no loaded-code or public dispatch registry. Only
    /// the scheduler's typed coordinator spawn path can acquire it.
    on_load_coordinator_module: OnceLock<Arc<ActivatedExecutionModule>>,

    /// The ordered list of `ebin` directories searched for `<module>.beam`.
    ///
    /// Reads are
    /// frequent (every on-demand load resolution); writes are rare (only
    /// `code:add_path*/1` and boot-time `set_path`). A `RwLock` gives
    /// concurrent reads across scheduler threads.
    ///
    /// Lock ordering (per the design doc):
    ///   ets_registry -> code_server -> **code_path** -> modules
    ///
    /// The inner `Arc` lets a slot own the handle without retaining an
    /// `Environment` borrow.
    pub code_path: Arc<RwLock<CodePath>>,

    /// Scheduler-triggered load flights and their parked callers.
    ///
    /// This mutex is a rendezvous, not an execution lock: callers must release
    /// it before code-path I/O, parsing, lowering, hook execution, waits, or
    /// acquiring `code_server` / `modules`.
    pub(crate) autoload: Mutex<AutoloadCoordinator>,
    /// Lock-free active autoload flight count mirrored from [`Self::autoload`].
    pub(crate) active_autoload_flights: Arc<AtomicUsize>,

    /// Serialized explicit `code:*` requests. Blocking preparation happens on
    /// workers; scheduler owners apply publication and `on_load` transitions.
    pub(crate) code_operations: Arc<Mutex<crate::code_service::CodeOperationQueue>>,
    /// Cheap slot-boundary gate for [`Self::code_operations`].
    pub(crate) code_operation_pending: Arc<AtomicBool>,
    /// VM-local explicit code-service aggregate, absent from ordinary builds.
    #[cfg(feature = "test-observability")]
    pub(crate) code_service_observation:
        Arc<dreamvm_interp::code_service_observation::CodeServiceObservation>,

    /// Per-VM persistent-term store.
    pub persistent_term_table: Arc<PtTable>,

    /// Per-VM diagnostics and strict posture for linked native imports.
    ///
    /// The registration inventory is immutable process-wide data; validation
    /// results depend on this VM's loaded modules and therefore live here.
    pub native_imports: Arc<NativeImportState>,

    /// Per-VM BIF lifecycle, observability, environment, and policy state.
    ///
    /// The scheduler installs this handle in the current-VM context for each
    /// dispatch slot. Off-slot runtime work must capture the handle explicitly.
    pub vm_registries: Arc<VmRegistries>,

    /// Per-VM structured logging backend. The same handle is attached to
    /// `vm_registries.services`, allowing synchronous BIFs to resolve it from
    /// the existing current-VM context without another thread-local source.
    pub logging_backend: Arc<dreamvm_logging::Backend>,

    /// Per-VM active-mode socket delivery registry.
    ///
    /// The scheduler installs this handle in the slot context; async producers
    /// capture it before leaving the slot.
    pub socket_delivery_registry: Arc<SocketDeliveryRegistry>,

    /// Per-VM owner-down registry for NIF resources.
    ///
    /// Maps an owning pid to the `OnOwnerDown` resources it created (as `Weak`
    /// handles). The Scheduler installs this `Arc` into the per-thread
    /// `resource_registry::CURRENT_REGISTRY` slot around every dispatch step
    /// (so resource creation in a BIF body registers here) and fires a dying
    /// process's hooks from it during the exit sweep -- the generic analog of
    /// `close_owned_sockets_for_owner`. Same per-VM install discipline as
    /// `socket_delivery_registry`.
    pub resource_owner_registry: Arc<ResourceOwnerRegistry>,

    /// Per-VM native-to-BEAM message inbox.
    ///
    /// The scheduler installs this handle in the slot context. Async accept,
    /// TTY-select, and emulator-service producers capture it before leaving the
    /// slot or spawning worker tasks.
    pub native_message_inbox: Arc<NativeMessageInbox>,

    /// Live UDP resources owned by this VM.
    pub udp_registry: Arc<dreamvm_bif_inet::UdpRegistry>,

    /// Live TCP listener and socket resources owned by this VM.
    pub tcp_registry: Arc<dreamvm_bif_inet::TcpRegistry>,

    /// Active monitors of classic TCP and UDP resources owned by this VM.
    pub inet_monitor_registry: Arc<dreamvm_bif_inet::InetMonitorRegistry>,

    /// Live modern `socket` resources owned by this VM.
    pub prim_socket_registry: Arc<dreamvm_bif_inet::PrimSocketRegistry>,

    /// The parsed command-line flags `init:get_argument/1` reads back.
    ///
    /// Defaults to empty. The CLI calls `Scheduler::set_init_args` after
    /// it parses the `--vm-args` file and any inline `-flag value` tokens.
    ///
    /// Written at boot before BEAM code runs. At slot entry the scheduler
    /// takes a **brief** read lock, clones the `Arc<InitArgs>`, and drops the
    /// lock. The slot's `ProcessBifCtx` holds the `Arc` snapshot for the rest
    /// of the slot without holding an environment lock.
    ///
    /// `RwLock<Arc<T>>` (not `ArcSwap`) per design doc Open Question 1:
    /// dependency-free unless a slot-entry microbenchmark shows the read lock
    /// matters.
    pub init_args: RwLock<Arc<dreamvm_interp::InitArgs>>,

    /// Interactive boot-completion state shared by this VM's schedulers.
    ///
    /// Fresh VMs start disarmed. Interactive composition asks the scheduler to
    /// arm and complete the transition; each process slot carries the same
    /// handle into the `init:notify_when_started/1` intercept.
    pub init_started_gate: Arc<dreamvm_interp::InitStartedGate>,

    /// Generation for the init-argument snapshot.
    ///
    /// Written with `set_init_args` and read by scheduler slot caches. This
    /// keeps the common post-boot slot from taking the `init_args` read lock
    /// when no command-line flag table changed.
    pub init_args_generation: AtomicU64,

    /// Code-loading mode (`-mode interactive | embedded`), from `VmConfig::boot.boot_mode`.
    ///
    /// `Interactive` (the default) enables on-demand loading.
    /// `Embedded` disables on-demand loading.
    ///
    /// Load/store use `Ordering::Relaxed`; see `AtomicBootMode` documentation.
    pub boot_mode: AtomicBootMode,

    /// Distribution buffer busy limit in bytes, from `+zdbbl`.
    ///
    /// Threaded into `ProcessBifCtx::scheduler_info` each slot so
    /// `erlang:system_info(dist_buf_busy_limit)` returns the configured value.
    /// Default: 1 048 576 (OTP's `ERTS_DE_BUSY_LIMIT`, dist.h:213).
    ///
    /// Load/store use `Ordering::Relaxed`; the value has no ordering dependency
    /// on other state.
    pub dist_buf_busy_limit: AtomicU64,

    /// VM-global halt trigger.
    ///
    /// Set by whichever scheduler observes a halt request (`init:stop`,
    /// `init:reboot`, `erlang:halt`); polled by every scheduler at slot entry so
    /// a sibling's halt arms a drain on all of them. See `SharedHaltCell`.
    /// N=1 byte-identical: the publishing scheduler already armed its own drain
    /// via the existing `pending_halt` path before its poll runs, so the poll
    /// is a no-op until N>1.
    pub halt_cell: SharedHaltCell,

    /// Wake every physical home for VM-wide time and lifecycle changes.
    pub(crate) scheduler_doorbells: Arc<SchedulerDoorbells>,

    /// One reversible lifecycle exclusion owned by this VM's trace control.
    /// Publication callers borrow this same coordinator; it stores no process
    /// or port membership. Bulk mutation stays closed until its consumers join.
    pub(crate) trace_lifecycle: Arc<dreamvm_resources::trace_lifecycle::TraceLifecycleControl>,

    /// Sole owner of this VM's term-publication domain.
    ///
    /// The owner coordinates cold publication admission only. It never owns or
    /// discovers scheduler-local term storage. Each scheduler's non-cloneable
    /// lease retains that storage lifetime independently, so a retained
    /// `Arc<Environment>` cannot keep the domain nonterminal after the final
    /// scheduler lease retires.
    term_domain_owner: dreamvm_term::TermDomainOwner,

    /// Exact number of live scheduler owners joined to this environment.
    ///
    /// Scheduler-local teardown must not seal shared code or term admission
    /// while a sibling can still execute. The primary accounts for the first
    /// owner at construction; each fully constructed sibling retains one
    /// owner, and `Scheduler::drop` releases it after draining its local
    /// resident graph. The release that observes one is the sole implicit
    /// last-owner shutdown edge.
    live_scheduler_owners: AtomicU32,

    /// Runtime BEAM-scheduler count (`+S`), the single source of truth for
    /// `erlang:system_info(schedulers / schedulers_online)`. Each slot copies
    /// this into `ProcessBifCtx::scheduler_info`.
    ///
    /// `AtomicU32` for `Arc<Environment>` readiness; `Relaxed` load/store --
    /// the count is set once at boot before BEAM code runs and never races a
    /// reader after that.
    pub scheduler_count: AtomicU32,

    /// Static `pid -> admission-home` compatibility directory.
    ///
    /// The current raw cross-scheduler resolver still begins with
    /// `pid.id() % N`. Admission and topology wiring publish an override when a
    /// resident's fixed home differs. Residents never change home after
    /// publication, so this directory carries no migration-flight authority.
    /// It remains empty at one scheduler.
    pub migration_override: Arc<MigrationOverride>,

    /// Number of scheduler threads currently *active* (running work rather than
    /// parked idle) -- the VM-global mirror of OTP's `active_sched`
    /// (`erl_trace.c:1953`, maintained by `profile_scheduler`).
    ///
    /// Reported as the `NoOfActiveSchedulers` element of the
    /// `{profile, scheduler, Id, Activity, NoScheds, Ts}` message emitted by
    /// `system_profile(_, [scheduler])`. Each scheduler flips its own
    /// `Scheduler::sched_profile_active` edge flag exactly once per idle->busy
    /// (increment) and busy->idle (decrement) transition, so this counter equals
    /// the number of schedulers with that flag set -- OTP's active-scheduler
    /// count. Shared via the `Arc<Environment>` (like the scheduler count and the
    /// halt cell) because N sibling threads maintain it; `Relaxed` suffices (a
    /// monotone-per-edge counter with no happens-before obligation on other
    /// state, and the reported value is a profiling observable, not a
    /// synchronisation point).
    ///
    /// Only touched when a profiler is attached (`system_profile_is_active_on`
    /// gates the increment); the busy->idle decrement is gated on the per-
    /// scheduler flag alone so an enable/disable cycle mid-active cannot strand a
    /// phantom count. Stays `0` whenever no profiler is attached -- the common
    /// case pays nothing.
    pub active_scheduler_count: AtomicU32,
}

impl Environment {
    /// Clone this VM's immutable finalized native-text plan facts, when exact
    /// composition constructed the sole service owner.
    #[doc(hidden)]
    pub fn native_text_plan(&self) -> Option<Arc<dreamvm_native_code::VmNativeTextPlan>> {
        self.native_code_service.plan()
    }

    /// Borrow the atom table shared between the scheduler and process kernel.
    ///
    /// Same accessor shape as `Scheduler::atom_table`; tests and helpers
    /// that hold an `&Environment` (e.g. via `sched.env`) use this without
    /// having to reach into the `Arc<AtomTable>` field directly.
    pub fn atom_table(&self) -> &AtomTable {
        &self.atom_table
    }

    /// Install the VM's exact hidden fiber entry owner during construction.
    pub(crate) fn install_fiber_module(
        &self,
        module: Arc<ActivatedExecutionModule>,
    ) -> Result<(), Arc<ActivatedExecutionModule>> {
        self.fiber_module.set(module)
    }

    /// Acquire the shared hidden fiber entry owner.
    pub(crate) fn fiber_module(&self) -> Option<Arc<ActivatedExecutionModule>> {
        self.fiber_module.get().map(Arc::clone)
    }

    /// Install the VM's exact hidden on-load coordinator owner.
    pub(crate) fn install_on_load_coordinator_module(
        &self,
        module: Arc<ActivatedExecutionModule>,
    ) -> Result<(), Arc<ActivatedExecutionModule>> {
        self.on_load_coordinator_module.set(module)
    }

    /// Acquire the shared hidden on-load coordinator owner.
    pub(crate) fn on_load_coordinator_module(&self) -> Option<Arc<ActivatedExecutionModule>> {
        self.on_load_coordinator_module.get().map(Arc::clone)
    }

    /// Install the complete activated native-entry catalog once.
    pub(crate) fn install_native_entries(
        &self,
        entries: Vec<(Mfa, Arc<ActivatedExecutionModule>, usize)>,
    ) {
        self.native_entries
            .set(NativeEntryCatalog::from_activated(entries))
            .unwrap_or_else(|_| panic!("the native-entry catalog is installed exactly once"));
    }

    /// Resolve one canonical native MFA to its hidden activated owner and IP.
    pub(crate) fn native_entry(
        &self,
        module: &Atom,
        function: &Atom,
        arity: u32,
    ) -> Option<(Arc<ActivatedExecutionModule>, usize)> {
        self.native_entries
            .get()
            .expect("the native-entry catalog is installed before VM use")
            .lookup(module, function, arity)
    }

    /// Test native MFA availability without acquiring its activated module.
    pub(crate) fn contains_native_entry(&self, module: &Atom, function: &Atom, arity: u32) -> bool {
        self.native_entries
            .get()
            .expect("the native-entry catalog is installed before VM use")
            .contains(module, function, arity)
    }

    /// Enter the one-way VM-wide shutdown phase.
    ///
    /// This is the shared authority used by external runtime owners, node
    /// termination, and VM-global halt publication. It deliberately does not
    /// perform scheduler-local application or native-resource draining: every
    /// worker owns that work separately. Under the term-kernel migration it
    /// idempotently seals new term publication and scheduler-lease admission;
    /// existing scheduler leases drain without blocking this call.
    pub(crate) fn begin_vm_shutdown(&self) {
        // Revoke reversible control before the existing domain seals. This
        // scalar transition wakes no callback under the caller's authority.
        self.trace_lifecycle.take_over_for_halt();
        let code_close = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .close();
        }));
        let mut first_panic = code_close.err();
        let native_close = self.native_code_service.close();
        if first_panic.is_none() {
            first_panic = native_close.err();
        }

        let publisher_close = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.persistent_term_table.close_runtime_publishers()
        }));
        match publisher_close {
            Ok(Ok(())) => {}
            Ok(Err(incident)) | Err(incident) => {
                if first_panic.is_none() {
                    first_panic = Some(incident);
                } else {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        }

        {
            let term_close = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.term_domain_owner.begin_close();
            }));
            if first_panic.is_none() {
                first_panic = term_close.err();
            }
        }
        if let Some(payload) = first_panic {
            std::panic::resume_unwind(payload);
        }
    }

    /// Retain one fully constructed scheduler owner.
    pub(crate) fn retain_scheduler_owner(&self) {
        self.live_scheduler_owners
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                (current > 0).then(|| current.checked_add(1)).flatten()
            })
            .expect("a scheduler joins one live, bounded VM owner cohort");
    }

    /// Release one scheduler owner and report whether it was the last.
    pub(crate) fn release_scheduler_owner(&self) -> bool {
        let previous = self
            .live_scheduler_owners
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current.checked_sub(1)
            })
            .expect("scheduler owner accounting cannot underflow");
        previous == 1
    }

    /// Publish one VM-global halt through the shutdown authority.
    ///
    /// `SharedHaltCell::request` is private to this module so every halt writer
    /// must pass this seal before making the halt visible to sibling workers.
    pub(crate) fn request_global_halt(&self, code: i32, kind: HaltKind) -> bool {
        let published = self
            .halt_cell
            .request_with_seal(code, kind, || self.begin_vm_shutdown());
        if published {
            self.scheduler_doorbells.ring_all();
        }
        published
    }

    /// Retain the selected init owner's validated action in the existing halt transaction.
    pub(crate) fn request_global_stop_action(
        &self,
        init: dreamvm_term::Pid,
        publication: dreamvm_interp::SelectedInitStopPublication,
    ) -> bool {
        let published = self
            .halt_cell
            .request_action(init, publication, HaltKind::Drain);
        if published {
            self.scheduler_doorbells.ring_all();
        }
        published
    }

    pub(crate) fn pending_init_stop_heart(&self) -> Option<dreamvm_term::Pid> {
        self.halt_cell
            .action
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(|stop| stop.heart.clone())
    }

    pub(crate) fn advance_init_stop_completion(
        &self,
        sender: Option<&dreamvm_node_substrate::HostOpSender>,
        heart_alive: impl Fn(&dreamvm_term::Pid) -> bool,
    ) -> InitStopCompletion {
        self.halt_cell
            .advance_stop_completion(sender, heart_alive, || self.begin_vm_shutdown())
    }

    /// Admit one freshly constructed scheduler into this VM's term domain.
    pub(crate) fn acquire_scheduler_term_lease(
        &self,
    ) -> Result<dreamvm_term::SchedulerTermLease, dreamvm_term::SchedulerTermLeaseRejection> {
        self.term_domain_owner.acquire_scheduler_lease()
    }

    /// Snapshot cold term-domain lifecycle accounting for migration proofs.
    #[doc(hidden)]
    pub fn term_domain_lifecycle_snapshot(&self) -> dreamvm_term::TermDomainLifecycleSnapshot {
        self.term_domain_owner.lifecycle_snapshot()
    }

    /// Construct the VM environment from its constituent parts.
    ///
    /// Called once from `Scheduler::build`. The atom table, BIF tables, and
    /// registries are all pre-built by the caller. The primary scheduler starts
    /// with an empty activated dispatch table, then admits its embedded support
    /// batch after this environment and its exact scheduler term lease have
    /// been joined.
    ///
    /// # Panics
    ///
    /// Panics if `vm_registries.services` already has a logging backend
    /// installed, i.e. if this `vm_registries` was already consumed by an
    /// earlier `Environment::new` call.
    /// [`dreamvm_resources::vm_services::VmServices::install_logging`] is a
    /// single-assignment `OnceLock`; the normal caller (`Scheduler::build`)
    /// always hands in a freshly constructed `VmRegistries`, so this only
    /// fires if a caller reuses the same `Arc<VmRegistries>` across two
    /// `Environment::new` calls. It also panics when a configured native-code
    /// owner has already surrendered its one-shot code-server construction
    /// grant, because such an owner cannot be paired safely with this VM.
    // These are distinct pre-built VM services. A construction options bag
    // would only obscure their ownership and add another assembly type.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        native_code_service: Option<crate::SelectedNativeServiceConstruction>,
        atom_table: Arc<AtomTable>,
        bif_table: BifTable,
        modules: ModuleRegistry,
        vm_registries: Arc<VmRegistries>,
        logging_backend: Arc<dreamvm_logging::Backend>,
        identity_domain: dreamvm_term::VmIdentityDomain,

        term_domain_owner: dreamvm_term::TermDomainOwner,
    ) -> Self {
        // Process-aware BIFs: `ProcessBifTable` collects the entire
        // `ProcessBifRegistration` inventory linked into this binary.
        // OTP's `ssl.beam` owns its TLS processes and calls the selected inet
        // substrate; it contributes no native process BIF. `-inet` and `-pg`
        // have no process-aware BIFs. Inet's default direct
        // `controlling_process/2` is a stateless `BifFn`, while selected inet
        // uses its lexical scheduler transaction; pg uses its own async path.
        // The stateless table retains the executable-embedded cost overlay
        // used for its inventory and extensions. Hand that SAME immutable
        // overlay to both process-context poles before freezing the tables;
        // dispatch never performs an overlay lookup.
        let process_bif_table = ProcessBifTable::with_cost_overlay(bif_table.cost_overlay());

        let bifs = Arc::new(BifDispatch {
            bif_table: Arc::new(bif_table),
            process_bif_table: Arc::new(process_bif_table),
        });
        vm_registries
            .services
            .install_logging(Arc::clone(&logging_backend))
            .unwrap_or_else(|_| panic!("logging backend installed twice during VM construction"));

        let (mut native_code_service, native_executor) = match native_code_service {
            Some(construction) => {
                let (owner, executor) = construction.into_parts();
                (Some(owner), executor)
            }
            None => (None, None),
        };
        let literal_release_queue = RuntimeLiteralReleaseQueue::new();

        let code_server = match native_code_service.as_mut() {
            Some(owner) => {
                let grant = owner.take_code_server_grant().expect(
                    "native-code owner retains its one-shot code-server construction grant",
                );
                CodeServer::new_with_native_code(
                    identity_domain.clone(),
                    Arc::clone(&atom_table),
                    grant,
                )
            }
            None => CodeServer::new(identity_domain.clone(), Arc::clone(&atom_table)),
        };

        let code_server =
            code_server
                .with_callable_epoch(modules.code_load_epoch().shared_atomic())
                .with_literal_release_queue(Arc::clone(&literal_release_queue));

        #[cfg(feature = "test-observability")]
        let code_service_observation =
            Arc::new(dreamvm_interp::code_service_observation::CodeServiceObservation::default());

        let code_load_epoch = modules.code_load_epoch();
        let resident_ets_registry =
            dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Ets, || {
                Arc::new(ResidentEtsRegistry::new(identity_domain.clone()))
            });
        resident_ets_registry.bind_reference_recovery();
        let autoload_coordinator = AutoloadCoordinator::new(identity_domain.clone());
        let active_autoload_flights = autoload_coordinator.active_flight_count();
        Self {
            native_code_service: NativeCodeServiceShutdown::new(native_code_service),
            native_executor,
            compiled_native_child_factories: OnceLock::new(),
            atom_table,
            bifs,
            resident_ets_registry,
            modules,
            code_load_epoch,
            code_server: Arc::new(Mutex::new(code_server)),
            literal_release_queue: Arc::clone(&literal_release_queue),
            native_entries: OnceLock::new(),
            fiber_module: OnceLock::new(),
            on_load_coordinator_module: OnceLock::new(),
            code_path: Arc::new(RwLock::new(CodePath::new())),
            autoload: Mutex::new(autoload_coordinator),
            active_autoload_flights,
            code_operations: Arc::new(Mutex::new(crate::code_service::CodeOperationQueue::new(
                #[cfg(feature = "test-observability")]
                Arc::clone(&code_service_observation),
            ))),
            code_operation_pending: Arc::new(AtomicBool::new(false)),
            #[cfg(feature = "test-observability")]
            code_service_observation,
            persistent_term_table: Arc::new(PtTable::new_runtime_in_domain(
                term_domain_owner.fragment_publication_domain(),
                Arc::clone(&literal_release_queue),
            )),
            native_imports: Arc::new(NativeImportState::new(false)),
            vm_registries,
            logging_backend,
            socket_delivery_registry: Arc::new(SocketDeliveryRegistry::new(
                identity_domain.clone(),
            )),
            resource_owner_registry: Arc::new(ResourceOwnerRegistry::new(identity_domain.clone())),
            native_message_inbox: Arc::new(NativeMessageInbox::new()),
            udp_registry: Arc::new(dreamvm_bif_inet::UdpRegistry::new()),
            tcp_registry: Arc::new(dreamvm_bif_inet::TcpRegistry::new()),
            inet_monitor_registry: Arc::new(dreamvm_bif_inet::InetMonitorRegistry::new_in_domain(
                identity_domain.clone(),
            )),
            prim_socket_registry: Arc::new(dreamvm_bif_inet::PrimSocketRegistry::new(
                identity_domain.clone(),
            )),
            init_args: RwLock::new(Arc::new(dreamvm_interp::InitArgs::new())),
            init_started_gate: Arc::new(dreamvm_interp::InitStartedGate::new()),
            init_args_generation: AtomicU64::new(0),
            boot_mode: AtomicBootMode::new(BootMode::Interactive),
            dist_buf_busy_limit: AtomicU64::new(1_048_576),
            halt_cell: SharedHaltCell::new(),
            scheduler_doorbells: Arc::new(SchedulerDoorbells::default()),
            trace_lifecycle: Arc::new(
                dreamvm_resources::trace_lifecycle::TraceLifecycleControl::new(1),
            ),

            term_domain_owner,
            live_scheduler_owners: AtomicU32::new(1),
            // Scheduler-set construction replaces this with the configured `+S`.
            scheduler_count: AtomicU32::new(1),
            migration_override: Arc::new(MigrationOverride::new(identity_domain)),
            // No scheduler is active until one picks up work under an attached
            // profiler; stays 0 whenever no profiler is attached.
            active_scheduler_count: AtomicU32::new(0),
        }
    }
}

impl dreamvm_interp::NativeEntryLookup for Environment {
    fn lookup_native_entry(
        &self,
        module: &Atom,
        function: &Atom,
        arity: u32,
    ) -> Option<(Arc<ActivatedExecutionModule>, usize)> {
        self.native_entry(module, function, arity)
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        let _accounting = self
            .vm_registries
            .memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Other)
            .enter();
        // Fail-safe teardown preserves the same order as explicit shutdown.
        // Consume the opaque service so its worker joins and text retires
        // before the term-domain owner begins its terminal transition.
        let code_close = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .close();
        }));
        let mut first_panic = code_close.err();
        let native_close = self.native_code_service.close();
        if first_panic.is_none() {
            first_panic = native_close.err();
        }

        // Environment Drop is a fail-safe after scheduler owners have gone.
        // A separately retained Rust table must not retain their release queue.
        let releases = self.persistent_term_table.finish_runtime_releases();
        crate::process_kernel::retain_first_panic(releases, &mut first_panic);

        {
            let term_close = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.term_domain_owner.begin_close();
            }));
            if first_panic.is_none() {
                first_panic = term_close.err();
            }
        }
        if let Some(payload) = first_panic
            && !std::thread::panicking()
        {
            std::panic::resume_unwind(payload);
        }
    }
}

// ---------------------------------------------------------------------------
// Send + Sync gate
// ---------------------------------------------------------------------------

/// Compile-time proof that `Environment` can be shared across scheduler threads.
///
/// Every field reduces to a `Send + Sync` building block: `Arc<T: Send + Sync>`,
/// `RwLock<T: Send>`, `Mutex<T: Send>`, or an atomic. If a future field
/// introduces a non-`Sync` interior (e.g. a stray `Rc` or `Cell`), this fails to
/// compile loudly here rather than silently blocking the `Arc<Environment>`
/// share. Dependency-free equivalent of `static_assertions::assert_impl_all!`.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Environment>();
};

#[cfg(test)]
mod tests {
    use super::{HaltKind, SharedHaltCell};

    #[cfg(feature = "beam")]
    fn retained_stop_publication(
        init: &dreamvm_term::Pid,
        code: i32,
    ) -> dreamvm_interp::SelectedInitStopPublication {
        dreamvm_interp::SelectedInitStopPublication {
            action: dreamvm_bif_erlang::HaltAction::ExitCode(code),
            heart: Some((
                init.clone(),
                dreamvm_etf::SelectedEtfTermBuildRecipe::for_shutdown_exit(init)
                    .expect("fixed original-init EXIT recipe"),
            )),
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn retained_stop_completion_withdraws_original_source_and_action_before_seal() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let init = domain.mint_pid(1, 0).unwrap();
        let cell = SharedHaltCell::new();
        assert!(cell.request_action(
            init.clone(),
            retained_stop_publication(&init, 3),
            HaltKind::Drain,
        ));
        {
            let retained = cell.action.lock().unwrap();
            let stop = retained.as_ref().unwrap();
            assert_eq!(stop.init, init);
            assert!(stop.heart_source.is_some());
            assert!(matches!(
                stop.action,
                dreamvm_bif_erlang::HaltAction::ExitCode(3)
            ));
        }
        assert!(cell.pause_stop_action());
        assert_eq!(cell.get(), None);
        assert_eq!(
            cell.advance_stop_completion(
                None,
                |_| false,
                || {
                    let retained = cell.action.try_lock().expect("seal holds no action guard");
                    assert!(
                        retained.is_none(),
                        "original source and action are withdrawn"
                    );
                    drop(retained);
                    assert!(!cell.request(9, HaltKind::Immediate));
                }
            ),
            super::InitStopCompletion::Complete(3),
        );
        assert!(!cell.has_stop_action());
        assert_eq!(cell.get(), Some((3, HaltKind::Immediate)));
        assert!(!cell.request_action(
            init.clone(),
            retained_stop_publication(&init, 7),
            HaltKind::Drain,
        ));
    }

    #[cfg(feature = "beam")]
    #[test]
    fn immediate_halt_withdraws_retained_stop_before_guard_free_seal() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let init = domain.mint_pid(1, 0).unwrap();
        let cell = SharedHaltCell::new();
        assert!(cell.request_action(
            init.clone(),
            retained_stop_publication(&init, 3),
            HaltKind::Drain,
        ));
        assert!(cell.pause_stop_action());
        assert!(cell.request_with_seal(23, HaltKind::Immediate, || {
            let retained = cell.action.try_lock().expect("seal holds no action guard");
            assert!(
                retained.is_none(),
                "superseded source and action are withdrawn"
            );
            drop(retained);
            assert!(!cell.request(9, HaltKind::Immediate));
        }));
        assert!(!cell.has_stop_action());
        assert_eq!(cell.get(), Some((23, HaltKind::Immediate)));
        assert!(!cell.request_action(
            init.clone(),
            retained_stop_publication(&init, 7),
            HaltKind::Drain,
        ));
        assert_eq!(cell.get(), Some((23, HaltKind::Immediate)));
    }

    #[test]
    fn halt_cell_starts_unset() {
        let cell = SharedHaltCell::new();
        assert_eq!(cell.get(), None, "a fresh halt cell must report no halt");
        assert!(!cell.is_pending(), "a fresh cell does not read as pending");
    }

    #[test]
    fn halt_cell_request_publishes_code() {
        let cell = SharedHaltCell::new();
        assert!(
            cell.request(0, HaltKind::Immediate),
            "the first request must win"
        );
        assert_eq!(
            cell.get(),
            Some((0, HaltKind::Immediate)),
            "exit code 0 must be readable, and carry the kind it was published \
             with -- code 0 with the kind bit set must not decode as unset"
        );
        assert!(cell.is_pending(), "a requested halt reads as pending");
    }

    #[test]
    fn halt_cell_first_writer_wins() {
        // OTP's init consumes one `{stop, _}`; a later request lands in a dead
        // mailbox and the earlier code stands. The cell mirrors that: the first
        // `request` wins, a second returns `false` and leaves the code intact.
        let cell = SharedHaltCell::new();
        assert!(cell.request(7, HaltKind::Drain), "first request wins");
        assert!(
            !cell.request(42, HaltKind::Immediate),
            "second request must NOT overwrite"
        );
        assert_eq!(
            cell.get(),
            Some((7, HaltKind::Drain)),
            "the first code AND kind stand together; a later request must not \
             upgrade the kind under the earlier code"
        );
    }

    #[test]
    fn halt_seal_releases_the_action_guard_and_reserves_the_winner() {
        let cell = SharedHaltCell::new();
        assert!(cell.request_with_seal(23, HaltKind::Immediate, || {
            assert!(
                cell.action.try_lock().is_ok(),
                "close holds no action guard"
            );
            assert!(cell.is_pending());
            assert_eq!(cell.get(), None, "close has not published its final notice");
            assert!(!cell.request(7, HaltKind::Immediate));
        }));
        assert_eq!(cell.get(), Some((23, HaltKind::Immediate)));
    }

    #[test]
    fn halt_seal_panic_preserves_the_winner_and_original_incident() {
        let cell = SharedHaltCell::new();
        let incident = std::panic::catch_unwind(|| {
            cell.request_with_seal(23, HaltKind::Immediate, || {
                std::panic::panic_any("original close incident");
            });
        })
        .expect_err("close incident remains observable");
        assert_eq!(
            incident.downcast_ref::<&str>(),
            Some(&"original close incident")
        );
        assert_eq!(cell.get(), Some((23, HaltKind::Immediate)));
        assert!(!cell.request(7, HaltKind::Immediate));
    }

    #[test]
    fn halt_cell_roundtrips_reboot_sentinel() {
        // `-1` is the reboot code -- a valid negative `i32`, NOT the unset
        // sentinel (`i64::MIN`). It must round-trip as `Some(-1)`, proving the
        // sentinel choice does not collide with a real code.
        let cell = SharedHaltCell::new();
        assert!(cell.request(-1, HaltKind::Drain), "reboot request wins");
        assert_eq!(
            cell.get(),
            Some((-1, HaltKind::Drain)),
            "reboot (-1) must not be mistaken for the unset sentinel"
        );
    }

    #[test]
    fn halt_cell_roundtrips_extreme_codes() {
        // The full i32 range is a valid code; none may collide with the
        // i64::MIN unset sentinel, and none may bleed into the kind bit --
        // a negative code zero-extends through u32 rather than filling the
        // high half, which is what keeps `Immediate` distinguishable.
        for code in [i32::MIN, i32::MIN + 1, -2, 0, 255, i32::MAX] {
            for kind in [HaltKind::Drain, HaltKind::Immediate] {
                let cell = SharedHaltCell::new();
                assert!(
                    cell.request(code, kind),
                    "request({code}, {kind:?}) must win on a fresh cell"
                );
                assert_eq!(
                    cell.get(),
                    Some((code, kind)),
                    "code {code} with {kind:?} must round-trip"
                );
                assert!(cell.is_pending(), "a requested halt reads as pending");
            }
        }
    }
}
