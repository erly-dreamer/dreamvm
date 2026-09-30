// The BEAM execution component of `dreamvm-sched`. Its process kernel owns
// resident Process state, boxed interpreter Tasks, and run-lane membership in
// one ResidentStore. The surrounding Scheduler owns disjoint interpreter I/O,
// services, and observations for each exact leased slot.

pub mod affinity;
#[cfg(feature = "test-observability")]
pub mod authority_observation;
mod autoload;
mod break_info;
mod code_service;
pub mod controllers;
mod crashdump;
mod dist_outbox;
pub mod drive_ledger;
mod environment;
pub mod fiber;
#[cfg(feature = "test-observability")]
pub mod gc_root_observation;
mod io;
mod module_registry;
mod on_load;
mod root_inventory;
pub mod routing;
mod run_loop;
pub mod scheduler_set;
mod task;
#[cfg(feature = "test-observability")]
pub mod trap_result_observation;
#[cfg(feature = "test-observability")]
pub mod work_observation;

/// Test-only re-exports of internal helpers that integration tests pin against
/// OTP-probed shapes. Not part of the stable public API; `#[doc(hidden)]`.
///
/// `build_busy_port_monitor_msg_for_test` exposes the `busy_port` and
/// `busy_dist_port` message builder so tests can assert the OTP-compatible
/// shape without arranging a live back-pressure trigger.
#[doc(hidden)]
pub mod test_support {
    pub use crate::run_loop::helpers::build_busy_port_monitor_msg as build_busy_port_monitor_msg_for_test;
}

pub use controllers::application::{
    AppCallback, AppKeys, AppKeysLoadError, MaxLimit, kernel_app_keys_from_code_path,
    load_app_keys_from_bytes, pack_app_descriptor_etf, pack_app_descriptor_term,
};
pub use controllers::boot_executor::{
    BootExecError, BootExecutor, BootWaiter, DEFAULT_APPLY_SLOT_BUDGET, ensure_prim_loader_config,
};
pub use crashdump::CrashDumpHandle;
pub use dist_outbox::DistOutbox;
pub use dreamvm_node_substrate::{
    BreakInfoKind, ProcessKillEntry, SubstrateQuery, query_break_info, query_kill_process,
    query_process_killer_list,
};
pub use environment::{BifDispatch, Environment, HaltKind};
pub use io::SchedulerIo;
// The native callback handle is implemented in `dreamvm-node-substrate` so
// lower-layer consumers can use it without depending on the scheduler crate.
// Re-export it here as part of the scheduler's public surface.
pub use dreamvm_node_substrate::{
    NativeCallbackError, NativeCallbackHandle, NativeCallbackReceiveError, NativeCallbackReceiver,
    NativeCallbackTryRecvError,
};
pub use routing::{Channel, CrossSchedSignal, Receiver, Sender, StagedToken};
pub use scheduler_set::{SchedulerSet, home_index};
pub use task::Task;

/// Failure to publish OTP's dynamic-name key in this VM's persistent-term table.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, thiserror::Error)]
pub enum DynamicNodeNameKeyError {
    /// One of the two fixed key atoms could not be admitted.
    #[error("dynamic-name key atom admission failed")]
    AtomAdmission,
    /// The same-VM tuple key could not be detached.
    #[error("dynamic-name key construction failed")]
    KeyBuild,
    /// The immutable persistent-term replacement could not be published.
    #[error("dynamic-name key publication failed")]
    Put,
    /// The current value could not be read before OTP's conditional erase.
    #[error("dynamic-name key lookup failed")]
    Lookup,
    /// The immutable persistent-term erase could not be published.
    #[error("dynamic-name key erase failed")]
    Erase,
}

/// Recommended stack size for any OS thread that drives `Scheduler::run_one`
/// against a real-world Phoenix/Elixir workload.
///
/// External-fun dispatch can recursively enter the interpreter through
/// `apply_fun_inner`. Real Elixir workloads, including logging and protocol
/// dispatch, can therefore exceed the small default stacks used by some thread
/// builders and async runtimes.
///
/// # Sizing rationale
///
/// External-fun recursion is bounded by the interpreter's
/// `APPLY_FUN_MAX_DEPTH` of 256. Measurements put release frames around
/// 8.5 KiB per level, or roughly 2.2 MiB at the limit. Sixteen MiB leaves
/// room for the surrounding scheduler, BIF, and runtime call graph.
///
/// Debug frames are substantially larger and can exceed this recommendation
/// near the artificial recursion limit. Deep interpreter stress tests should
/// use a release build or choose a larger stack explicitly.
pub const BEAM_INTERP_STACK_SIZE: usize = 16 * 1024 * 1024;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

#[cfg(not(feature = "term-heap-kernel-migration"))]
type RoutedHostOpSender = std::sync::mpsc::Sender<dreamvm_node_substrate::HostOp>;
#[cfg(feature = "term-heap-kernel-migration")]
type RoutedHostOpSender = dreamvm_node_substrate::HostOpSender;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_erlang::VmRegistries;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_bif_erlang::dirty_rustler_vm::{
    RustlerDirtyProcessEffectError, RustlerDirtyProcessQueryError,
};
#[cfg(any(
    test,
    not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))
))]
use dreamvm_code_server::StageModuleError;
use dreamvm_code_server::{
    ActivatedExecutionModule, CodePath, CodeServer, GenerationCommitError, StagedModuleToken,
};
#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
use dreamvm_code_server::{
    ModuleActivationBatchPreparationFailure, ModuleActivationBatchReservationFailure,
    StageModuleInvariantError,
};
use dreamvm_config::BootMode;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_ets::{
    ResidentAcTabApplicationMastersStep, ResidentAcTabHostKey, ResidentAcTabHostQueryRejection,
    ResidentAcTabHostQueryStep,
};
use dreamvm_ir::DreamModule;
use dreamvm_persistent_term::PersistentTermTable as PtTable;
use dreamvm_port::PortTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::PendingDistSend;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::PendingOwnedDistSend;
use dreamvm_process::{
    DistMonitorTarget, ExitReason, NameRegError, ProcessStatus, RegName, ResidentOps,
};
use dreamvm_resources::DistInboxSender;
use dreamvm_resources::socket_delivery::SocketDeliveryRegistry;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
#[cfg(test)]
use dreamvm_term::VmWireIdentity;
use dreamvm_term::{AtomIndex, Pid as DreamPid, Ref as DreamRef, ReprView, Term};
use erly_symbols::Mfa;
#[cfg(test)]
use erly_symbols::Pid as ErlPid;

const NATIVE_RESOURCE_FINALIZER_BATCH: usize = 64;

/// The NIF resource callback environment, which names an owner not a table.
///
/// Finalizers run at a scheduler boundary without a calling resident. The
/// process kernel lends identity, atom, liveness, and selected delivery
/// capabilities through this callback-scoped environment.
struct SchedulerResourceCallbackEnv<'a, 'scope> {
    kernel: &'a mut ProcessKernel,
    _scope: std::marker::PhantomData<&'scope mut ()>,
}

impl dreamvm_bif_traits::NifResourceCallbackEnv for SchedulerResourceCallbackEnv<'_, '_> {
    fn make_ref(&mut self) -> dreamvm_term::Ref {
        let counter = dreamvm_term::next_ref_counter();
        let words = dreamvm_term::ref_counter_words(counter);
        let identity_domain = self.kernel.state().identity_domain();
        identity_domain
            .mint_ref(words)
            .expect("fresh resource callback ref has valid words")
    }

    fn decode_nif_external_term_selected(
        &mut self,
        data: &[u8],
        safe: bool,
    ) -> Option<(
        std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>,
        usize,
    )> {
        dreamvm_bif_erlang::decode_nif_external_term_selected(
            data,
            safe,
            self.kernel.state().atom_table(),
            self.kernel.state().export_lookup().map(Arc::as_ref),
            self.kernel.state().identity_domain(),
        )
    }
    fn local_node(&self) -> erly_symbols::Atom {
        let identity_domain = self.kernel.state().identity_domain();
        identity_domain.wire_identity().atom().clone()
    }

    fn local_pid_domain(&mut self) -> dreamvm_bif_traits::LocalPidDomain {
        let identity_domain = self.kernel.state().identity_domain();
        dreamvm_bif_traits::LocalPidDomain::from_vm_domain(identity_domain.clone())
    }

    fn resource_identity_domain(&mut self) -> dreamvm_term::VmIdentityDomain {
        let identity_domain = self.kernel.state().identity_domain();
        identity_domain.clone()
    }

    fn intern_atom_utf8(
        &mut self,
        name: &str,
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        self.kernel
            .state()
            .atom_table()
            .intern(name)
            .map(|atom| atom.atom().clone())
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
    }

    fn intern_atom_latin1(
        &mut self,
        bytes: &[u8],
    ) -> Result<erly_symbols::Atom, dreamvm_bif_traits::NifResourceAtomAdmissionFailure> {
        self.kernel
            .state()
            .atom_table()
            .intern_latin1(bytes)
            .map(|atom| atom.atom().clone())
            .map_err(|_| dreamvm_bif_traits::NifResourceAtomAdmissionFailure::SystemLimit)
    }

    fn existing_atom_latin1(&mut self, bytes: &[u8]) -> Option<erly_symbols::Atom> {
        let atom_table = self.kernel.state().atom_table();
        atom_table
            .existing_latin1(bytes)
            .map(|atom| atom.atom().clone())
    }

    fn canonical_local_pid(&mut self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
        let identity_domain = self.kernel.state().identity_domain();
        pid.local_parts(identity_domain)?;
        Some(pid.clone())
    }

    fn is_process_alive(&mut self, pid: &dreamvm_term::Pid) -> bool {
        let identity_domain = self.kernel.state().identity_domain();
        if pid.local_parts(identity_domain).is_none() {
            return false;
        }
        let alive = self.kernel.resident_is_alive_observed(pid);
        alive
    }

    fn whereis(&mut self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
        let atom_table = self.kernel.state().atom_table();
        let name = atom_table.existing(name.as_str())?;
        let registered = self.kernel.state().whereis_name(&name);
        match registered {
            Some(RegName::Pid(pid)) => Some(pid),
            Some(RegName::Port(_)) | None => None,
        }
    }

    fn nif_send_selected(
        &mut self,
        target: &dreamvm_term::Pid,
        msg: std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>,
    ) -> bool {
        use dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure;

        let route = match self.kernel.state().prepare_resident_delivery_route(target) {
            Ok(Some(route)) => route,
            Ok(None) | Err(()) => return false,
        };
        let recipe = match dreamvm_nif::SelectedEncodeSource::from_owned(msg).seal() {
            Ok(recipe) => recipe,
            Err(_) => return false,
        };
        let (owned, plan) = recipe.into_parts();
        let atom_table = self.kernel.state().arc_atom_table();
        let built = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
            self.kernel.state().term_domain_lease(),
            owned,
            plan,
            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
        );
        let message = match built {
            Ok((message, retirement_incident)) => {
                if retirement_incident {
                    tracing::error!(
                        target: "dreamvm_sched::resource_callback",
                        "selected callback message build contained a retirement panic"
                    );
                }
                message
            }
            Err(
                OffVmRecoverableOwnedTermBuildFailure::Retry { .. }
                | OffVmRecoverableOwnedTermBuildFailure::Fatal { .. },
            ) => return false,
        };
        let mut roles = Vec::new();
        if roles.try_reserve_exact(1).is_err() {
            return false;
        }
        let staged = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(message)
            .into_local_message_with_storage(
                false,
                dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("undefined")),
                roles,
            );
        let delivery = match route.prepare_user_message_recover(staged) {
            Ok(delivery) => delivery,
            Err((_route, _staged)) => return false,
        };
        match self.kernel.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
        }) {
            Ok(published) => published,
            Err(incident) => {
                // Message and arrival-notice publication precede the only
                // fallible callback. The message is accepted even when waking
                // the destination scheduler reports an incident.
                crate::host_attachment::retire_panic_contained(incident);
                true
            }
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct SchedulerRustlerDirtyProcessQueries {
    tx: std::sync::mpsc::Sender<SubstrateQuery>,
    wake: Arc<tokio::sync::Notify>,
    identity_domain: dreamvm_term::VmIdentityDomain,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl SchedulerRustlerDirtyProcessQueries {
    fn submit_and_wait<T>(
        &self,
        query: impl FnOnce(std::sync::mpsc::Sender<T>) -> SubstrateQuery,
    ) -> Result<T, RustlerDirtyProcessQueryError> {
        let (reply, reply_rx) = std::sync::mpsc::channel();
        self.tx
            .send(query(reply))
            .map_err(|_| RustlerDirtyProcessQueryError::route_closed())?;
        // `notify_one` retains a permit when the scheduler has not parked yet.
        // On shutdown, either this enqueue fails or the dropped query releases
        // its reply sender, so `recv` also returns instead of stranding a dirty
        // worker.
        self.wake.notify_one();
        reply_rx
            .recv()
            .map_err(|_| RustlerDirtyProcessQueryError::route_closed())
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyProcessQueries
    for SchedulerRustlerDirtyProcessQueries
{
    fn canonical_local_pid(
        &self,
        pid: &dreamvm_term::Pid,
    ) -> Result<Option<dreamvm_term::Pid>, RustlerDirtyProcessQueryError> {
        if pid.local_parts(&self.identity_domain).is_none() {
            return Ok(None);
        }
        self.submit_and_wait(|reply| SubstrateQuery::CanonicalLocalPid {
            pid: pid.clone(),
            reply,
        })
    }

    fn is_process_alive(
        &self,
        pid: &dreamvm_term::Pid,
    ) -> Result<bool, RustlerDirtyProcessQueryError> {
        if pid.local_parts(&self.identity_domain).is_none() {
            return Ok(false);
        }
        self.submit_and_wait(|reply| SubstrateQuery::IsProcessAlive {
            pid: pid.clone(),
            reply,
        })
    }

    fn whereis_pid(
        &self,
        name: &erly_symbols::Atom,
    ) -> Result<Option<dreamvm_term::Pid>, RustlerDirtyProcessQueryError> {
        self.submit_and_wait(|reply| SubstrateQuery::Whereis {
            name: name.clone(),
            reply,
        })
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
struct SchedulerRustlerDirtyProcessEffects {
    tx: std::sync::mpsc::Sender<SubstrateQuery>,
    wake: Arc<tokio::sync::Notify>,
    identity_domain: dreamvm_term::VmIdentityDomain,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyProcessEffects
    for SchedulerRustlerDirtyProcessEffects
{
    fn nif_send(
        &self,
        caller: &dreamvm_term::Pid,
        target: &dreamvm_term::Pid,
        msg: Term,
    ) -> Result<bool, RustlerDirtyProcessEffectError> {
        if caller.local_parts(&self.identity_domain).is_none()
            || target.local_parts(&self.identity_domain).is_none()
        {
            return Ok(false);
        }
        let (reply, reply_rx) = std::sync::mpsc::channel();
        self.tx
            .send(SubstrateQuery::RustlerNifSend {
                caller: caller.clone(),
                target: target.clone(),
                msg: dreamvm_term::OffHeapTerm::detach(&msg),
                reply,
            })
            .map_err(|_| RustlerDirtyProcessEffectError::route_closed())?;
        // The worker waits for the scheduler-owned prepare/trace/commit. Wake
        // after every successful enqueue, and let a dropped queued request
        // close its reply so shutdown cannot strand the worker.
        self.wake.notify_one();
        reply_rx
            .recv()
            .map_err(|_| RustlerDirtyProcessEffectError::route_closed())
    }

    fn nif_send_selected(
        &self,
        caller: &dreamvm_term::Pid,
        target: &dreamvm_term::Pid,
        msg: std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>,
    ) -> Result<bool, RustlerDirtyProcessEffectError> {
        let _ = (caller, target, msg);
        Err(RustlerDirtyProcessEffectError::route_closed())
    }
}

// ---------------------------------------------------------------------------
// Pillar-3 virtual time: the test-side clock verbs
// ---------------------------------------------------------------------------

/// The test-side control surface over a VM's virtual clock (testing-experience
/// pillar 3): the Rust analogue of `DreamVM.Test.Clock`.
///
/// Obtain one from [`Scheduler::enable_virtual_clock`] (which grants the
/// capability at VM construction) or [`Scheduler::test_clock`] (which returns
/// [`ClockCapabilityError`] on a VM that never enabled it). Cloning shares the
/// same VM clock; every clone drives the one time source.
///
/// The verbs move the VM's single virtual monotonic value, which every
/// monotonic reader in DREAM funnels through -- timer arming, timer firing, and
/// `erlang:monotonic_time` -- so freezing holds a `receive ... after`
/// deadline indefinitely and [`advance`](Self::advance) fires it deterministically.
/// Each verb also pokes the scheduler's inbox notify so a timer-parked scheduler
/// wakes and expires the now-due timers on its next slot instead of waiting out
/// its park cap.
#[derive(Clone, Debug)]
pub struct TestClock {
    clock: Arc<dreamvm_timer::VirtualClock>,
    /// The scheduler-owned wake channel (`sched_inbox_notify`). Every clock
    /// effect routes its wake through this rather than touching scheduler state
    /// directly, so the scheduler stays the single owner of when it re-drives.
    wake: Arc<tokio::sync::Notify>,
}

impl TestClock {
    /// Capture the current real monotonic time and hold it: subsequent time
    /// reads on this VM return a constant until [`advance`](Self::advance) moves
    /// it or [`unfreeze`](Self::unfreeze) restores real time.
    pub fn freeze(&self) {
        self.clock.freeze();
        self.wake.notify_one();
    }

    /// Advance virtual time by `delta`, freezing first if the clock was running.
    ///
    /// A parked scheduler holding a `receive ... after` timer whose virtual
    /// deadline this crosses wakes and fires it on its next slot.
    pub fn advance(&self, delta: Duration) {
        let delta_ns = u64::try_from(delta.as_nanos()).unwrap_or(u64::MAX);
        self.clock.advance(delta_ns);
        self.wake.notify_one();
    }

    /// Release the freeze: time reads resume from the real OS monotonic clock.
    /// Also leaves timeout-compression mode.
    pub fn unfreeze(&self) {
        self.clock.unfreeze();
        self.wake.notify_one();
    }

    /// Engage timeout-compression mode: freeze time (if it was running), then
    /// let an idle scheduler jump virtual now straight to the next timer
    /// deadline. A retry loop that sleeps 30 s per attempt collapses to
    /// milliseconds with no explicit [`advance`](Self::advance) call -- every
    /// `receive ... after` and `timer:sleep` fires the instant the VM would
    /// otherwise sit idle waiting for it.
    ///
    /// Compression only skips time while the VM is genuinely idle: an in-flight
    /// async-I/O trap, an armed socket, or an open port suspends it, so a test
    /// mixing real I/O with virtual time never skips the time that I/O waits on.
    /// [`unfreeze`](Self::unfreeze) leaves compression and restores real time.
    pub fn compress(&self) {
        self.clock.freeze();
        self.clock.set_compression(true);
        self.wake.notify_one();
    }

    /// Whether virtual time is currently frozen (or advanced) on this VM.
    #[must_use]
    pub fn is_frozen(&self) -> bool {
        self.clock.is_enabled()
    }

    /// Whether timeout-compression mode is engaged on this VM.
    #[must_use]
    pub fn is_compressing(&self) -> bool {
        self.clock.is_compression_enabled()
    }
}

/// A [`TestClock`] was requested from a VM that was not constructed with the
/// virtual-clock test capability. The capability is granted only at VM
/// construction, so a production or pure-BEAM VM can never be frozen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockCapabilityError;

impl std::fmt::Display for ClockCapabilityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "this VM was not constructed with the virtual-clock test capability; \
             enable it at VM construction to freeze or advance time",
        )
    }
}

impl std::error::Error for ClockCapabilityError {}

// ---------------------------------------------------------------------------
// GC root-scan extent helper (used by run_loop/mod.rs)
// ---------------------------------------------------------------------------

/// Compute the X-register root-scan extent for the slot-boundary GC.
///
/// Returns the number of X-registers the GC must trace, given the most recent
/// `live` hint observed from a BEAM op (`gc_bif1/2/3`, `allocate`, `test_heap`)
/// and the size of the register file.
///
/// `Some(live)`: the narrowed extent matching BEAM's live-register convention,
/// `min(live, x_reg_len)`. `None`: fall back to scanning the full register
/// file. Conservative but safe: over-traces dead slots without dropping live
/// roots. This is the path
/// taken on the first slot of a fresh process, after an exception unwind that
/// did not pass through a live-bearing op, or in any other situation where the
/// hint was never set.
///
/// OTP source: `erts/emulator/beam/erl_gc.c` -- `garbage_collect_main` passes
/// `objv = reg, nobj = LIVE_REGS` (the live operand from the call site); the
/// root scan walks `objv[0..nobj]` only.
pub(crate) fn gc_x_root_extent(live_hint: Option<u16>, x_reg_len: usize) -> usize {
    match live_hint {
        Some(live) => (live as usize).min(x_reg_len),
        None => x_reg_len,
    }
}

// ---------------------------------------------------------------------------
// Public re-exports from deps used by callers
// ---------------------------------------------------------------------------

/// Re-export `LatencyPolicy` so callers don't need to import `dreamvm-interp`
/// directly for the scheduler's concrete policy type.
pub use dreamvm_interp::LatencyPolicy;

/// Re-export `InterpError` so callers can match on `RunResult::Exception`'s
/// payload without a direct `dreamvm-interp` dependency. The variant is part
/// of the scheduler's public API surface (`RunResult::Exception(Pid,
/// InterpError)`), so the type must be nameable.
pub use dreamvm_interp::InterpError;

/// Re-export `InitArgs` so the CLI can populate the scheduler's
/// command-line flag table without a direct `dreamvm-interp` dependency.
pub use dreamvm_interp::InitArgs;

/// Re-export `SpawnOpts` so callers can configure spawn options without a
/// direct dependency on `dreamvm-process`.
pub use dreamvm_process::SpawnOpts;

// ---------------------------------------------------------------------------
// EntryPoint
// ---------------------------------------------------------------------------

/// The function to invoke when a process slot runs.
///
/// Carries the resolved `AtomIndex` of the function name and the argument
/// terms loaded into `X[0..args.len()]` before the slot begins.
pub struct EntryPoint {
    /// Atom index of the function name within the module.
    pub function: AtomIndex,
    /// Arguments to place in `X[0..args.len()]`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub args: Vec<Term>,
    /// Canonical argument owners imported into the unpublished child heap.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub args: Vec<OwnedTerm>,
}

/// A typed failure before a direct BEAM child becomes observable.
///
/// Direct scheduler admission resolves the exact module entry and retains all
/// fallible capacity before publishing a pid. BEAM `spawn` BIFs use the
/// separate [`dreamvm_process::SpawnIntent`] path and retain their ordinary
/// asynchronous `undef` semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectSpawnError {
    /// The activated execution owner belongs to another VM.
    ForeignModule {
        /// Canonical module identity carried by the foreign owner.
        module: erly_symbols::Atom,
    },
    /// The argument vector cannot be represented by BEAM's `u32` arity.
    ArityOverflow {
        /// Host-side argument count that overflowed the BEAM arity field.
        arity: usize,
    },
    /// The requested function and arity do not exist in this module.
    UndefinedFunction {
        /// Module whose function index was consulted.
        module: AtomIndex,
        /// Requested function atom.
        function: AtomIndex,
        /// Checked BEAM arity.
        arity: u32,
    },
    /// `+P` or an exact backing-store reservation could not be retained.
    SystemLimit,
}

/// Failure to publish one joined callable and dispatch generation.
#[derive(Debug, thiserror::Error)]
pub enum SchedulerModuleRegistrationError {
    /// The activated execution owner belongs to another VM.
    #[error("activated module {module} belongs to another VM")]
    ForeignVm {
        /// Canonical module identity carried by the foreign owner.
        module: erly_symbols::Atom,
    },
    /// Strict linked-import validation rejected the candidate before either
    /// module authority changed.
    #[error(transparent)]
    StrictImport(#[from] dreamvm_nif::imports::StrictImportViolation),
}

/// Failure to bind and publish one portable module batch for direct execution.
///
/// Portable [`DreamModule`] owners are preactivation input only. Success
/// returns the exact immutable snapshot reloaded from the scheduler's single
/// dispatch registry after one composite publication.
#[doc(hidden)]
#[derive(Debug, thiserror::Error)]
pub enum PortableModuleBatchActivationError {
    /// Host storage for the exact activated-owner cohort could not be retained.
    #[error("portable module activation cohort storage allocation failed")]
    Storage,
    /// One portable batch named the same canonical module more than once.
    #[error("portable module activation batch repeats module {module}")]
    DuplicateModule {
        /// Canonical repeated module name.
        module: erly_symbols::Atom,
    },
    /// Default-runtime staging rejected the complete portable cohort.
    #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
    #[error("portable module batch staging failed: {source}")]
    Staging {
        /// Exact code-server staging failure.
        #[source]
        source: StageModuleError,
    },
    /// Selected batch reservation rejected the complete portable cohort.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    #[error("portable module batch reservation failed: {source}")]
    BatchReservation {
        /// Complete reservation diagnosis.
        #[source]
        source: ModuleActivationBatchReservationFailure,
    },
    /// Selected destination activation rejected one batch member.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    #[error("portable module batch activation failed: {source}")]
    BatchPreparation {
        /// Exact destination activation failure.
        #[source]
        source: ModuleActivationBatchPreparationFailure,
    },
    /// Selected activation failed and exact batch retirement also failed.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    #[error("portable module batch activation failed ({preparation}) and abort failed: {abort}")]
    BatchPreparationAbort {
        /// First activation failure.
        preparation: ModuleActivationBatchPreparationFailure,
        /// Exact reservation-abort failure.
        abort: StageModuleInvariantError,
    },
    /// Allocation-complete selected staging rejected an internal invariant.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    #[error("portable module batch completion failed: {source}")]
    BatchCompletion {
        /// Exact candidate invariant rejection.
        #[source]
        source: StageModuleInvariantError,
    },
    /// CodeServer prepublication validation rejected the staged cohort.
    #[error("portable module batch callable publication failed: {source}")]
    CallablePublication {
        /// Exact generation commit rejection.
        #[source]
        source: GenerationCommitError,
    },
    /// The complete activated cohort failed registry validation before publish.
    #[error(transparent)]
    Registration(#[from] SchedulerModuleRegistrationError),
}

/// Failure to lower and publish the boot-time ERTS preloaded cohort.
///
/// The portable source cohort is lowered completely before any name is marked
/// preloaded. Once lowering succeeds, every name is registered as preloaded
/// and sticky before the existing joined callable-and-dispatch publication.
#[doc(hidden)]
#[derive(Debug, thiserror::Error)]
pub enum PreloadedModuleBatchActivationError {
    /// One source module could not be lowered with this VM's frozen BIF table.
    #[error("preloaded module {module} could not be lowered: {source}")]
    Lower {
        /// Canonical module identity.
        module: erly_symbols::Atom,
        /// Exact IR-lowering failure.
        #[source]
        source: dreamvm_ir::IrError,
    },
    /// A concurrent code mutation already owns one preloaded module name.
    #[error("preloaded module {module} collided with an activation in progress")]
    Registration {
        /// Canonical module identity.
        module: erly_symbols::Atom,
        /// Exact activation retry retained for diagnosis.
        retry: dreamvm_code_server::ModuleActivationRetry,
    },
    /// Joined callable-and-dispatch publication rejected the complete cohort.
    #[error(transparent)]
    Activation(#[from] PortableModuleBatchActivationError),
}

impl From<crate::module_registry::ForeignDispatchModule> for SchedulerModuleRegistrationError {
    fn from(error: crate::module_registry::ForeignDispatchModule) -> Self {
        Self::ForeignVm {
            module: error.module,
        }
    }
}

impl std::fmt::Display for DirectSpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ForeignModule { module } => {
                write!(f, "direct entry module {module} belongs to another VM")
            }
            Self::ArityOverflow { arity } => {
                write!(f, "direct entry arity {arity} exceeds BEAM's u32 arity")
            }
            Self::UndefinedFunction {
                module,
                function,
                arity,
            } => write!(
                f,
                "direct entry {module:?}:{function:?}/{arity} is undefined"
            ),
            Self::SystemLimit => write!(f, "direct process admission reached system_limit"),
        }
    }
}

impl std::error::Error for DirectSpawnError {}

// ---------------------------------------------------------------------------
// RunResult
// ---------------------------------------------------------------------------

/// Heap-independent value surfaced by a completed scheduler drive.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub type SchedulerRunValue = Term;
/// Heap-independent value surfaced by a completed scheduler drive.
#[doc(hidden)]
#[cfg(feature = "term-heap-kernel-migration")]
pub type SchedulerRunValue = dreamvm_term::OwnedTerm;

/// Heap-independent reason surfaced after one scheduler-owned process close.
///
/// Process-internal [`ExitReason`] uses a resident root for arbitrary selected
/// reasons because it also drives live signal delivery. A completed scheduler
/// result outlives that resident, so the selected boundary carries the exact
/// immutable owner instead. `normal` remains the semantic sentinel; every
/// other reason is reported as an abnormal owned value.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
pub enum SchedulerExitReason {
    /// The process completed with the canonical `normal` reason.
    Normal,
    /// The process completed with any non-`normal` reason.
    Abnormal(dreamvm_term::OwnedTerm),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SchedulerExitReason {
    pub(crate) fn from_owned(reason: dreamvm_term::OwnedTerm) -> Self {
        if reason
            .as_portable_atom()
            .is_some_and(|atom| atom.as_str() == "normal")
        {
            Self::Normal
        } else {
            Self::Abnormal(reason)
        }
    }
}

/// Default scheduler results retain the legacy process exit-reason shape.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub type SchedulerExitReason = ExitReason;

/// The outcome of a `Scheduler::run_one()` or `Scheduler::run()` call.
#[derive(Debug)]
pub enum RunResult {
    /// No process is runnable *right now*.
    ///
    /// This is emphatically NOT "all processes have exited". Live processes
    /// may still be parked on a `receive`, on a timer, or -- since whole-file
    /// I/O and module loading became trap-offloaded -- on an in-flight host
    /// operation running off the scheduler thread. In every one of those
    /// cases the run queue is legitimately empty while work is still
    /// outstanding, and a later `run_one()` will resume.
    ///
    /// So `Drained` alone is not evidence of a deadlock, and a drive loop
    /// that counts consecutive `Drained` results to detect one is counting
    /// spins, not time: with a trap in flight the loop can burn a budget of
    /// thousands in microseconds while the host read is still perfectly
    /// healthy. Use [`Scheduler::park_for_pending_trap`] to wait out an
    /// offload, [`Scheduler::park_for_io_public`] for port data, and
    /// [`Scheduler::has_runnable_work`] to ask the direct question. The
    /// production drive loops (`Scheduler::run`, `Scheduler::run_entry`) do
    /// exactly this before treating a drain as terminal.
    Drained,
    /// A retained scheduler operation needs one process-admission seat and
    /// cannot make progress until the shared capacity epoch advances.
    ///
    /// Unlike [`Self::Drained`], this is an explicit one-slot wait contract.
    /// Runtime owners must park through
    /// [`Scheduler::park_for_process_capacity`] before retrying so a release
    /// between observation and notification arming cannot be lost.
    ProcessCapacityWait(ProcessCapacityWait),
    /// A selected resident Action remains retained behind a bounded blocker.
    ///
    /// Production drive loops arm the scheduler notifier and park for at most
    /// 10 ms before retrying, so a notification can wake them early while the
    /// bounded fallback prevents a missed notification from stranding work.
    /// Direct one-slot callers can observe the exact resident that withheld
    /// quiescence without treating the empty run lane as fully drained.
    #[cfg(feature = "term-heap-kernel-migration")]
    ResidentActionWait(dreamvm_term::Pid),
    /// A retained OTP system-profile event could not be published yet.
    /// Drive loops park briefly, then retry it before another BEAM slot.
    #[cfg(feature = "term-heap-kernel-migration")]
    ProfileDeliveryWait,
    /// The given process used its full reduction budget and was re-enqueued.
    ///
    /// The scheduler returned control to the caller; the process will run
    /// again when `run_one()` or `run()` is called again.
    Yielded(dreamvm_term::Pid),
    /// The given process exited normally (its top-level function returned).
    ///
    /// The third field is the process's return value (`X[0]` at the moment
    /// of normal return). For the entry process this is the call result;
    /// for worker processes spawned by `spawn/3` it is typically `ok` or
    /// a sentinel, but callers should not rely on that.
    Exited(
        dreamvm_term::Pid,
        SchedulerExitReason,
        #[cfg(not(feature = "term-heap-kernel-migration"))] Term,
        #[cfg(feature = "term-heap-kernel-migration")] dreamvm_term::OwnedTerm,
    ),
    /// The given process raised an uncaught exception.
    Exception(dreamvm_term::Pid, InterpError),
    /// The given process blocked on a `receive` with no matching message.
    ///
    /// The process is parked; it will be re-enqueued when a message arrives.
    Waiting(dreamvm_term::Pid),
    /// An application controller or tracked application master exited in a way
    /// that takes the node down. The term carries the controller's exit reason
    /// or the OTP `{application_terminated, App, Reason}` shape from the
    /// scheduler-side model. The driving loop stops and surfaces it; a real
    /// node maps it to VM shutdown.
    ///
    /// OTP source: `application_controller:handle_info({'EXIT', Pid, Reason})`
    /// returns `{stop, {application_terminated, AppName, Reason}}` for a
    /// `permanent` app (or `transient` with a non-`normal` reason), which
    /// terminates the `application_controller` `gen_server` and thus the node
    /// (`application_controller.erl:1251`).
    NodeTerminated(
        #[cfg(not(feature = "term-heap-kernel-migration"))] Term,
        #[cfg(feature = "term-heap-kernel-migration")] dreamvm_term::OwnedTerm,
    ),
    /// A BEAM process called `init:stop(N)`, `init:stop()`, or `init:reboot()`.
    ///
    /// The integer payload is the requested OS exit code:
    /// - `>= 0`: exit with that code (`init:stop/0` = 0, `init:stop(N)` = N).
    /// - `-1`: reboot requested (`init:reboot/0`); the daemon should exit with
    ///   code 1 so heart / systemd restarts the node.
    ///
    /// The daemon loop breaks out immediately and propagates the code to the
    /// OS `exit()`. Application teardown is left to the teardown sweep
    /// already in place for `NodeTerminated`.
    HaltRequested(i32),
}

/// One scheduler slot's uncommitted profile events in source order.
///
/// This has no allocator path at an activity edge. A refused front stays in
/// place and stops the next BEAM dispatch until publication or target loss.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PendingSelectedSystemProfiles {
    entries: [Option<dreamvm_bif_erlang::system_profile::SelectedProfileEvent>; 8],
    len: usize,
    vm: std::sync::Weak<dreamvm_bif_erlang::vm_registries::VmRegistries>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PendingSelectedSystemProfiles {
    pub(crate) fn new(
        vm: &Arc<dreamvm_bif_erlang::vm_registries::VmRegistries>,
    ) -> Self {
        Self {
            entries: std::array::from_fn(|_| None),
            len: 0,
            vm: Arc::downgrade(vm),
        }
    }

    pub(crate) fn push(
        &mut self,
        event: dreamvm_bif_erlang::system_profile::SelectedProfileEvent,
    ) {
        assert!(self.len < self.entries.len(), "one slot exceeded its profile event seats");
        self.entries[self.len] = Some(event);
        self.len += 1;
    }

    pub(crate) fn front(
        &self,
    ) -> Option<&dreamvm_bif_erlang::system_profile::SelectedProfileEvent> {
        self.entries[0].as_ref()
    }

    pub(crate) fn pop(&mut self) {
        assert!(self.len != 0, "profile FIFO pop requires one event");
        for index in 1..self.len {
            self.entries[index - 1] = self.entries[index].take();
        }
        self.entries[self.len - 1] = None;
        self.len -= 1;
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for PendingSelectedSystemProfiles {
    fn drop(&mut self) {
        if let Some(vm) = self.vm.upgrade() {
            for event in self.entries.iter().flatten() {
                vm.cancel_selected_system_profile_delivery(event.sequence);
            }
        }
    }
}

/// Scalar view of one selected process-exit trace mailbox message.
///
/// This test-only observation keeps resident execution words and heap
/// authority inside the scheduler. Integration tests use it to prove that a
/// real BEAM terminal published the exact process-tracer event.
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[doc(hidden)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectedExitTraceObservation {
    /// PID named by the trace message.
    pub tracee: dreamvm_term::Pid,
    /// Atom exit reason when the observed reason is an atom.
    pub reason_atom: Option<String>,
    /// Wall-clock timestamp tuple for a `trace_ts` event.
    pub timestamp: Option<[i64; 3]>,
}

/// Scalar observation carried by [`RunResult::ProcessCapacityWait`].
///
/// It contains no process or coordinator authority. The owning scheduler uses
/// it only to arm its existing notifier and recheck the shared admission epoch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProcessCapacityWait {
    epoch: u64,
}

impl ProcessCapacityWait {
    /// The exact process-capacity generation observed by the rejected work.
    #[must_use]
    pub const fn epoch(self) -> u64 {
        self.epoch
    }
}

/// A pending `DOP_MONITOR_P_EXIT` reply with reason `noproc`.
///
/// Produced by [`Scheduler::apply_dist_events`] when a `DistEvent::MonitorP`
/// arrives targeting a local pid that is absent.  OTP replies immediately with
/// `DOP_MONITOR_P_EXIT reason=noproc` (`dist.c:2379-2412`).  The scheduler
/// cannot reach the wire directly (no socket handle at layer 7); instead it
/// parks the reply here and the distribution runtime drains it via
/// [`Scheduler::take_pending_dist_replies`] once per loop iteration.
///
/// # OTP citation
///
/// `dist.c:2379-2412` (`erts_process_alive_or_exiting` check):
/// if the target is dead/missing, `erts_dsig_send_m_exit(ctx, from_watcher,
/// to_watched, ref, am_noproc)` fires immediately.
/// The control tuple is `{DOP_MONITOR_P_EXIT, watched, watcher, ref, noproc}`:
/// `from = watched` (the non-existent local pid), `to = watcher` (the remote).
#[derive(Debug, Clone)]
pub struct NoprocReply {
    /// The node name to route the reply to.
    pub peer_node: erly_symbols::NodeName,
    /// The remote watcher pid (the `to` in `DOP_MONITOR_P_EXIT`).
    pub watcher: DreamPid,
    /// The absent pid or registered name placed in the watched slot.
    ///
    /// Keeping the wire alternatives typed avoids fabricating a pid for a
    /// name-targeted monitor.
    pub watched: DistMonitorTarget,
    /// The monitor reference.
    pub ref_: dreamvm_term::Ref,
}

// ---------------------------------------------------------------------------
// SchedulerId
// ---------------------------------------------------------------------------

/// One-based scheduler identity, matching
/// `erlang:system_info(scheduler_id)`.
///
/// OTP numbers schedulers `1..=erlang:system_info(schedulers)`
/// (`erts/emulator/beam/erl_process.h` -- `ErtsSchedulerData.no`). DREAM
/// mirrors that numbering across every scheduler in a [`SchedulerSet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SchedulerId(pub u32);

impl SchedulerId {
    /// The primary scheduler's id.
    pub const FIRST: SchedulerId = SchedulerId(1);

    /// The raw 1-based scheduler number (the value
    /// `erlang:system_info(scheduler_id)` returns).
    pub fn get(self) -> u32 {
        self.0
    }
}

// ---------------------------------------------------------------------------
// Scheduler
// ---------------------------------------------------------------------------

/// Immutable exact-owner dispatch snapshot acquired from one scheduler VM.
#[doc(hidden)]
pub type ModuleDispatchSnapshot = Arc<HashMap<AtomIndex, Arc<ActivatedExecutionModule>>>;
type PlacementHomeResolver = Box<dyn Fn(&DreamPid) -> Option<usize> + Send + Sync>;

struct SlotContextCache {
    init_args_generation: u64,
    init_args: Arc<dreamvm_interp::InitArgs>,
}

impl SlotContextCache {
    fn new(env: &Environment) -> Self {
        let init_args_generation = env
            .init_args_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let init_args = Arc::clone(
            &*env
                .init_args
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        Self {
            init_args_generation,
            init_args,
        }
    }

    fn init_args(&mut self, env: &Environment) -> Arc<dreamvm_interp::InitArgs> {
        let generation = env
            .init_args_generation
            .load(std::sync::atomic::Ordering::Acquire);
        if self.init_args_generation != generation {
            self.init_args = Arc::clone(
                &*env
                    .init_args
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            self.init_args_generation = generation;
        }
        Arc::clone(&self.init_args)
    }
}

/// Top-level coordinator that drives one fixed-home resident store.
///
/// `ProcessKernel` owns common process state and native host ingress.
/// `Environment` owns VM-wide services, while `SchedulerIo` and the remaining
/// fields drive BEAM execution and per-scheduler I/O.
pub struct Scheduler {
    /// Common process ownership, native host ingress, and VM-local capability
    /// identity shared with the native-only runtime.
    kernel: ProcessKernel,
    /// VM environment: atoms, BIF tables, ETS registry, module registry,
    /// code server, code path, persistent terms, and VM-wide registries.
    ///
    /// Sibling schedulers share this state. Mutable process state remains in
    /// each scheduler's process kernel.
    env: Arc<Environment>,
    /// Per-VM Rustler finalizer queue and this scheduler's lifecycle
    /// acknowledgement.
    native_resource_domain: Arc<dreamvm_resources::NativeResourceDomain>,
    _native_resource_scheduler: dreamvm_resources::NativeResourceSchedulerLease,
    /// Per-scheduler cache for slot-local context snapshots.
    ///
    /// The authoritative state remains in `Environment`; this only avoids
    /// taking read locks for immutable snapshots that did not change since this
    /// scheduler last built a `ProcessBifCtx`.
    slot_context_cache: SlotContextCache,
    /// Task-less process used when a runtime-owned operation needs a local pid.
    ///
    /// It is not registered and has no application-controller role. OTP's
    /// interpreted application controller owns application state.
    runtime_helper_pid: dreamvm_term::Pid,
    /// The boot driver pid used as the parent identity of OTP kernel processes.
    ///
    /// The process has normally exited by runtime shutdown, but
    /// `application_controller` still recognizes its identity in the special
    /// `{'EXIT', Parent, shutdown}` message that invokes the controller's
    /// sequential terminate callback.
    boot_parent_pid: Option<dreamvm_term::Pid>,
    /// Per-scheduler BEAM I/O state: ports, distribution ingress, wake signals,
    /// pending wire replies, and halt state.
    io: SchedulerIo,
    /// Cooperative, VM-wide crashdump capture lane.
    crashdump: crashdump::CrashDumpControl,
    /// Submission handle and scheduler-owned state for explicit `code:*`
    /// operations that may perform filesystem work.
    code_service: dreamvm_interp::CodeServiceHandle,
    code_operations: crate::code_service::CodeOperationState,
    /// Root-free coordinator terminals waiting for settlement or recovery
    /// process admission.
    on_load_terminal_effects: VecDeque<crate::task::OnLoadCoordinatorTerminalEffect>,
    /// Existing scheduler wake signals fanned out after a shared `+P` seat is
    /// released. The process-capacity epoch decides whether a poke is relevant.
    process_capacity_notifies: Arc<[Arc<tokio::sync::Notify>]>,
    /// Last shared capacity epoch whose release was fanned out to every
    /// scheduler notifier. All siblings share this scalar so one RAII release
    /// observer produces one wake fanout even when terminal cleanup unwinds.
    process_capacity_notified_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// Per-scheduler identity and the source of
    /// `erlang:system_info(scheduler_id)`.
    id: SchedulerId,

    /// Monotonic logical-slot clock used to bound ordinary ingress latency.
    ///
    /// Advanced once per scheduler slot. The run loop uses the low bits to
    /// force periodic module, distribution, host-operation, and substrate-query
    /// drains even when local reductions stay continuously runnable. This is a
    /// scheduler-local cadence counter, not resident movement authority.
    logical_slot_clock: u64,

    /// Per-scheduler scratch backing the slot-local `ProcessBifCtx.wakeups`
    /// Vec (the in-slot BIF-output queue of message wakeups). Seeded into each
    /// slot's `ProcessBifCtx` via `mem::take`, drained (not dropped) at slot
    /// end, and handed back here so the capacity is reused across slots
    /// instead of reallocating from zero each slot. It stays on `Scheduler`
    /// because `ProcessBifCtx` owns the Vec for the slot and has no field to
    /// hand back to.
    ///
    /// The Vec is empty between slots: the in-slot producers (`ctx.wakeups.push`)
    /// fill it, the post-dispatch wakeup loop drains it via `.drain(..)`
    /// (order-identical to the prior `for x in vec` consume). So no stale pids
    /// survive across slots. A plain `Vec` (single-owner: `ProcessBifCtx` borrows
    /// it for the slot under this scheduler's `&mut self`); no cross-scheduler
    /// sharing. See `docs/perf/experiments/process-bif-context-setup.md`.
    ///
    /// Each entry is a [`dreamvm_interp::Wake`] carrying an optional preflip
    /// hint (see the drain in `run_loop`): a resident-local fast send that flips
    /// a parked receiver to `Runnable` records the priority so the drain enqueues
    /// it without re-entering resident storage.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    wakeups_scratch: Vec<dreamvm_interp::Wake>,

    /// Per-scheduler scratch backing `ProcessBifCtx.signal_wakeups` (the
    /// in-slot BIF-output queue of signal wakeups: Exit / Down / Monitor /
    /// Link / Unlink). Same seed-take-drain-restore pattern as `wakeups_scratch`;
    /// kept as a separate field rather than one shared buffer so the two
    /// wakeup classes never cross-contaminate (a pid drained into the message
    /// buffer must not be mis-processed by the signal-wakeup loop, and vice
    /// versa). Empty in slots with no signal traffic (e.g. plain pingpong).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    signal_wakeups_scratch: Vec<DreamPid>,

    /// Per-scheduler scratch backing `ProcessBifCtx.deleted_modules`.
    /// Carries module atoms queued by `code:delete/1`.
    deleted_modules_scratch: Vec<AtomIndex>,

    /// Whether this scheduler thread currently counts as *active* for
    /// `system_profile(_, [scheduler])` -- i.e. it has emitted an unmatched
    /// `active` edge and not yet its paired `inactive`.
    ///
    /// OTP fires `profile_scheduler(no, active|inactive)` when a scheduler thread
    /// resumes from / goes to the idle wait (`sched_active` / `sched_waiting`,
    /// `erl_process.c:2946`/`2941`), rather than per process slot. DREAM tracks that same
    /// thread-level edge here: the flag flips false->true the first time
    /// [`Self::run_one`] dispatches a process after being idle (the busy edge,
    /// emitting `active`) and true->false when `run_one` finds the run queue
    /// drained and is about to park (the idle edge, emitting `inactive`). A
    /// scheduler that runs many back-to-back slots stays `active` and emits
    /// nothing between the wake and the next park -- matching OTP.
    ///
    /// Paired with the VM-global [`Environment::active_scheduler_count`]: the busy
    /// edge increments it (and reports the new value), the idle edge decrements
    /// it. Gating the decrement on this flag alone (not on the profiler being
    /// attached) keeps the counter consistent across an enable/disable cycle. A
    /// plain `bool` (mutated only on this scheduler's own thread).
    sched_profile_active: bool,
    /// Fixed, source-free profile FIFO. One process slot emits at most its
    /// runnable-in, scheduler-busy, and runnable-out edges; the next slot
    /// drains these before producing more, so eight inline seats suffice.
    #[cfg(feature = "term-heap-kernel-migration")]
    pending_profile_events: PendingSelectedSystemProfiles,

    /// Debug-only count of wedge-sentinel detections on this scheduler (a
    /// process found `Runnable` but absent from the run queue at the slot
    /// boundary). A correct slot leaves it unchanged; the wakeup-loss-wedge
    /// regression test asserts it stays 0 across an inbound-dist wake. Per
    /// scheduler (not a process-global) so parallel test binaries that
    /// deliberately inject a wedge do not cross-contaminate the count. The field
    /// + the sentinel are both debug-only.
    #[cfg(debug_assertions)]
    wedge_detections: u64,

    /// Scheduler-local ordinary running-process GC root composition.
    ///
    /// The field and every recording statement are compile-time absent unless
    /// the nondefault `test-observability` feature is enabled. Hibernate and
    /// taskless collection paths do not contribute.
    #[cfg(feature = "test-observability")]
    gc_root_observation: crate::gc_root_observation::RunningProcessGcRootCounters,

    /// Scheduler-local work and queue counters.
    ///
    /// The field and every recording statement are compile-time absent unless
    /// the nondefault `test-observability` feature is enabled.
    #[cfg(feature = "test-observability")]
    work_observation: crate::work_observation::SchedulerWorkCounters,

    /// Scheduler-local physical authority-boundary counters.
    #[cfg(feature = "test-observability")]
    authority_observation: crate::authority_observation::SchedulerAuthorityCounters,

    /// Scheduler-local trap-result ownership counters.
    #[cfg(feature = "test-observability")]
    trap_result_observation: crate::trap_result_observation::TrapResultOwnershipCounters,

    /// Per-scheduler microstate-accounting accumulator (observability: msacc).
    ///
    /// Buckets this scheduler's slot-state nanoseconds (`emulator` / `gc` /
    /// `aux` / `sleep`) across one run-loop cycle, then flushes into the shared
    /// per-VM registry at the next cycle boundary (charging the unaccounted
    /// remainder to `other`). Only touched when
    /// `dreamvm_bif_erlang::msacc::is_enabled()` -- the disabled default reads
    /// one `Relaxed` bool per slot and never records, matching OTP's
    /// zero-cost-when-disabled contract. See `dreamvm_bif_erlang::msacc`.
    msacc_acc: dreamvm_bif_erlang::msacc::SlotAccumulator,

    /// The `Instant` at which the current msacc cycle started, or `None` when
    /// no cycle is open (msacc disabled, or the prior cycle was just flushed).
    /// The cycle's total wall span (`now - cycle_start`) attributes the
    /// `other` remainder at flush. Reset whenever msacc is found disabled so a
    /// re-enable starts a fresh cycle.
    msacc_cycle_start: Option<std::time::Instant>,

    /// Per-scheduler async-BIF attribution slot.
    ///
    /// Holds this scheduler's slot-attribution state. The scheduler installs it
    /// with the current pid via `async_bif::set_current_slot` at the top of
    /// every dispatch step; socket/TLS BIFs read the pid via
    /// `async_bif::owning_pid_attribution()` to attribute a newly-created (or
    /// transferred) socket to its owner.
    ///
    /// This is per scheduler because the currently running process is a
    /// scheduler-local fact. Sharing one cell would let sibling slot threads
    /// overwrite each other's attribution. Contrast the node-global registries
    /// (`socket_delivery_registry`, `native_message_inbox`): those route by a
    /// node-global id/pid and are correctly shared via `Environment`.
    async_bif_vm_state: Arc<dreamvm_resources::async_bif::AsyncBifVmState>,

    /// Fibers deposited for a synthetic bootstrap that has not run yet.
    ///
    /// The future itself lives in `dreamvm_fiber`'s scheduler-thread-local
    /// registry. Keeping the token beside its pid gives every pre-bootstrap
    /// exit path an explicit owner that can remove and drop that future on the
    /// scheduler thread. Once `dreamvm_fiber:boot_trap/1` hands the future to
    /// `Process::pending_trap`, the run loop removes this entry.
    pending_fiber_bootstraps: HashMap<(u32, u32), i64>,

    /// Per-scheduler native-drive ledger: timing and attribution for the
    /// [`Self::drive_rust_hosts`] pass, keyed by native driver type.
    ///
    /// Untouched on schedulers without native hosts or the file-device service.
    /// It is scheduler-local because attribution records which driver type ran
    /// in this slot. Read via [`Self::drive_ledger`] and exposed through
    /// `dreamvm:native_info`.
    drive_ledger: crate::drive_ledger::DriveLedger,

    /// Shared active-runtime ownership for the VM identity domain.
    ///
    /// Declared last so the last scheduler drops its process, I/O,
    /// environment, and native-resource state before retained identity
    /// projections freeze at Terminal.
    _identity_runtime_owner: dreamvm_term::VmIdentityRuntimeOwner,
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        fn retain_first_panic(
            result: std::thread::Result<()>,
            first: &mut Option<Box<dyn std::any::Any + Send>>,
        ) {
            if let Err(payload) = result
                && first.is_none()
            {
                *first = Some(payload);
            }
        }

        let already_panicking = std::thread::panicking();
        let mut first_panic = None;
        let _capacity_release_wake_guard = self.process_capacity_release_wake_guard();
        // Queued effects are already root-free. Move them into the shutdown
        // journal before consuming the embedded kernel authority so no later
        // cleanup unwind can make their typed destinations unreachable.
        let mut effects = std::mem::take(&mut self.on_load_terminal_effects);

        #[cfg(feature = "term-heap-kernel-migration")]
        self.retire_arrival_notices_for_shutdown();

        {
            let mut shutdown = self.kernel.consume_embedded_shutdown_authority();
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    shutdown.retire_selected_ingress();
                }));
                retain_first_panic(retired, &mut first_panic);
                let pending_senders = std::mem::take(
                    &mut *self
                        .io
                        .native_apply_pending
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner),
                );
                for sender in pending_senders.into_values() {
                    let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(sender);
                    }));
                    retain_first_panic(retired, &mut first_panic);
                }
                if let Some(pending) = self.io.pending_selected_apply_mfa.take() {
                    let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(pending);
                    }));
                    retain_first_panic(retired, &mut first_panic);
                }
                if let Some(pending) = self.io.pending_selected_native_apply_fun.take() {
                    let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(pending);
                    }));
                    retain_first_panic(retired, &mut first_panic);
                }
                self.io.pending_selected_native_apply_result_head = None;
                self.io.pending_selected_native_apply_result_tail = None;
                for route in std::mem::take(&mut self.io.apply_result_routes).into_values() {
                    let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(route);
                    }));
                    retain_first_panic(retired, &mut first_panic);
                }
                let module_load_intents = std::mem::take(&mut self.io.module_load_intents);
                self.io.spawn_module_load_intents.clear();
                for (intent_id, intent) in module_load_intents {
                    let discarded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        self.env
                            .autoload
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .discard_intent(intent_id);
                    }));
                    retain_first_panic(discarded, &mut first_panic);
                    let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        drop(intent);
                    }));
                    retain_first_panic(retired, &mut first_panic);
                }
            }
            let recovery = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                shutdown
                    .settle_resident_recovery()
                    .expect("scheduler shutdown restores resident recovery")
            }));
            retain_first_panic(recovery, &mut first_panic);

            let pids = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                shutdown.resident_pids()
            })) {
                Ok(pids) => pids,
                Err(payload) => {
                    retain_first_panic(Err(payload), &mut first_panic);
                    Vec::new()
                }
            };
            // All destination journaling capacity exists before the first
            // resident is detached or terminal cleanup begins.
            let reserved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                effects.reserve(pids.len());
            }));
            retain_first_panic(reserved, &mut first_panic);

            for pid in pids {
                let terminal = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if let Some(effect) = shutdown.take_on_load_terminal_effect(&pid) {
                        effects.push_back(effect);
                    }
                    shutdown.halt_resident(&pid);
                }));
                retain_first_panic(terminal, &mut first_panic);
            }

            #[cfg(feature = "term-heap-kernel-migration")]
            {
                let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    shutdown.retire_selected_ingress();
                }));
                retain_first_panic(retired, &mut first_panic);
            }

            let empty = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                assert!(
                    shutdown.is_empty(),
                    "embedded scheduler shutdown leaves an empty resident graph"
                );
            }));
            retain_first_panic(empty, &mut first_panic);
        }

        // Scheduler-local teardown does not seal a surviving sibling's shared
        // code or term admission. The exact last owner closes only after its
        // own execution graph has reached terminal. A close panic cannot
        // prevent typed route settlement below.
        if self.env.release_scheduler_owner() {
            let close = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.env.begin_vm_shutdown();
            }));
            retain_first_panic(close, &mut first_panic);
        }

        for mut effect in effects {
            effect.phase = dreamvm_interp::OnLoadCoordinatorPhase::FailedTerminal;
            effect.retry_after_capacity_epoch = None;
            let settled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.settle_on_load_terminal_effect(effect);
            }));
            retain_first_panic(settled, &mut first_panic);
        }

        assert!(self.on_load_terminal_effects.is_empty());
        if !already_panicking && let Some(payload) = first_panic {
            std::panic::resume_unwind(payload);
        }
    }
}

// SAFETY: `Scheduler` is the narrow ownership boundary certified for thread
// relocation. Its ProcessKernel/ResidentStore owns each Process heap beside
// the boxed BEAM Task whose interpreter registers may contain raw Terms into
// that heap. The scheduler also owns the I/O and attachment registries joined
// to those residents. Starting a scheduler thread moves this complete graph
// once; the final thread claims the Store home before any resident is driven
// or destroyed. Stopping joins that thread before the complete Scheduler may
// move back. No API clones a scheduler or exposes concurrent access to its raw
// terms.
//
// This impl deliberately does not certify `Sync`: the graph always has one
// mutable owner. New Scheduler fields must be either part of this exclusive
// graph or independently `Send`; cross-thread shared fields must store detached
// terms. `scheduler_ownership_graph_survives_exclusive_thread_move` is the
// unsafe-arena maintenance tripwire for the move-out/use/move-back lifecycle.
#[allow(unsafe_code)]
unsafe impl Send for Scheduler {}

#[allow(dead_code)]
fn assert_scheduler_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Scheduler>();
}

/// Checked VM policies installed before a BEAM scheduler can publish work.
///
/// This value exists only while the scheduler is assembled. The selected
/// policies are owned by their process-layer stores after construction, so the
/// scheduler retains no duplicate configuration or runtime selector.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SchedulerRuntimeLimits {
    process_limit: dreamvm_process::ProcessLimit,
    pending_work_limits: dreamvm_process::PendingWorkLimits,
    distributed_spawn_cleanup_limit: dreamvm_process::DistributedSpawnCleanupLimit,
}

impl SchedulerRuntimeLimits {
    /// Join the checked construction-time policies for one VM.
    #[must_use]
    pub const fn new(
        process_limit: dreamvm_process::ProcessLimit,
        pending_work_limits: dreamvm_process::PendingWorkLimits,
        distributed_spawn_cleanup_limit: dreamvm_process::DistributedSpawnCleanupLimit,
    ) -> Self {
        Self {
            process_limit,
            pending_work_limits,
            distributed_spawn_cleanup_limit,
        }
    }
}

/// Which subsystem owns one resident's execution.
///
/// The wedge renderer needs this because "the resident has no BEAM task"
/// pid" means opposite things per owner: for a BEAM process it is a real
/// anomaly worth reporting, and for a Rust host or a native fiber it is the
/// normal shape.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ExecutionOwner {
    /// An interpreter task, present or (anomalously) absent.
    Beam,
    /// An opaque `DriveRustProcess` attachment.
    NativeHost,
    /// A `dreamvm_fiber` coroutine held in the kernel's fiber registry.
    Fiber,
}

/// Owned per-process facts for one wedge-report line.
///
/// Captured through a scoped resident operation and rendered after that scope
/// is released, so the diagnostic never exposes resident authority.
struct ProcessSnapshotRow {
    listed_pid: dreamvm_term::Pid,
    resident_pid: Option<dreamvm_term::Pid>,
    name: Option<String>,
    status: String,
    mailbox_len: usize,
    messages: Vec<String>,
    initial_call: Option<(String, String, u32)>,
    pending_signals: usize,
    staged_messages: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn wedge_status_name(status: &str) -> &'static str {
    match status {
        "created" => "Created",
        "runnable" => "Runnable",
        "running" => "Running",
        "waiting" => "Waiting",
        "trap_waiting" => "TrapWaiting",
        "hibernated" => "Hibernated",
        "suspended" => "Suspended",
        "exiting" => "Exiting",
        "exited" => "Exited",
        _ => "<unknown>",
    }
}

impl Scheduler {
    /// Record the blocking-pool ceiling selected by this VM's runtime
    /// composition root.
    ///
    /// A host-lent runtime supplies `None`; DREAM-owned runtimes supply the exact
    /// configured cap. The accounting handle itself remains stable so an
    /// already-installed native offload seam cannot retain stale state.
    #[doc(hidden)]
    pub fn configure_blocking_pool_size(&self, pool_size: Option<usize>) {
        self.env
            .vm_registries
            .blocking_pool
            .configure_pool_size(pool_size);
    }

    /// Create a new scheduler with an empty resident Store.
    ///
    /// `atom_table` is wrapped in `Arc` and shared with `ProcessState`
    /// so atom indices interned by either party are from the same table and
    /// compare correctly. This closes the atom-index disjoint-table bug that
    /// would arise if the two subsystems had separate tables.
    ///
    /// The scheduler owns one VM identity domain. Distribution activation
    /// installs the node's wire alias separately; it does not replace the
    /// scheduler's resident identity authority.
    pub fn new(atom_table: AtomTable, bif_table: BifTable) -> Self {
        Self::build(
            Arc::new(atom_table),
            bif_table,
            None,
            None,
            None,
            SchedulerRuntimeLimits::default(),
        )
    }

    /// Construct a scheduler using a backend already owned by its VM facade.
    #[doc(hidden)]
    pub fn with_logging_backend(
        atom_table: AtomTable,
        bif_table: BifTable,
        logging_backend: Arc<dreamvm_logging::Backend>,
    ) -> Self {
        Self::build(
            Arc::new(atom_table),
            bif_table,
            Some(logging_backend),
            None,
            None,
            SchedulerRuntimeLimits::default(),
        )
    }

    /// Construct a scheduler with VM-owned logging and environment state.
    #[doc(hidden)]
    pub fn with_logging_backend_and_environment(
        atom_table: AtomTable,
        bif_table: BifTable,
        logging_backend: Arc<dreamvm_logging::Backend>,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
    ) -> Self {
        Self::build(
            Arc::new(atom_table),
            bif_table,
            Some(logging_backend),
            Some(environment),
            None,
            SchedulerRuntimeLimits::default(),
        )
    }

    /// Construct a scheduler with an explicitly curated VM environment.
    ///
    /// Tests and embedding layers use this to provide an empty or curated
    /// environment. The ordinary constructors snapshot the host environment.
    #[doc(hidden)]
    pub fn with_environment(
        atom_table: AtomTable,
        bif_table: BifTable,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
    ) -> Self {
        Self::build(
            Arc::new(atom_table),
            bif_table,
            None,
            Some(environment),
            None,
            SchedulerRuntimeLimits::default(),
        )
    }

    /// Construct a scheduler with curated environment and the sole opaque
    /// native-code service owner.
    #[doc(hidden)]
    pub fn with_environment_and_native_code_service(
        atom_table: AtomTable,
        bif_table: BifTable,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
        native_code_service: dreamvm_native_code::NativeCodeServiceOwner,
    ) -> Self {
        Self::build(
            Arc::new(atom_table),
            bif_table,
            None,
            Some(environment),
            Some(native_code_service),
            SchedulerRuntimeLimits::default(),
        )
    }

    /// Construct a scheduler around an atom table already owned by a low-level
    /// VM facade.
    #[doc(hidden)]
    pub fn with_shared_atom_table_and_logging_backend(
        atom_table: Arc<AtomTable>,
        bif_table: BifTable,
        logging_backend: Arc<dreamvm_logging::Backend>,
    ) -> Self {
        Self::build(
            atom_table,
            bif_table,
            Some(logging_backend),
            None,
            None,
            SchedulerRuntimeLimits::default(),
        )
    }

    /// Construct a scheduler with shared atom and logging state plus an
    /// optional opaque native-code service owner.
    #[doc(hidden)]
    pub fn with_shared_atom_table_logging_and_native_code_service(
        atom_table: Arc<AtomTable>,
        bif_table: BifTable,
        logging_backend: Arc<dreamvm_logging::Backend>,
        native_code_service: Option<dreamvm_native_code::NativeCodeServiceOwner>,
        runtime_limits: SchedulerRuntimeLimits,
    ) -> Self {
        Self::build(
            atom_table,
            bif_table,
            Some(logging_backend),
            None,
            native_code_service,
            runtime_limits,
        )
    }

    /// Construct a scheduler with shared atom, logging, and environment state.
    #[doc(hidden)]
    pub fn with_shared_atom_table_logging_and_environment(
        atom_table: Arc<AtomTable>,
        bif_table: BifTable,
        logging_backend: Arc<dreamvm_logging::Backend>,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
    ) -> Self {
        Self::build(
            atom_table,
            bif_table,
            Some(logging_backend),
            Some(environment),
            None,
            SchedulerRuntimeLimits::default(),
        )
    }

    /// Construct a scheduler with shared atom, logging, environment, and an
    /// optional opaque native-code service owner.
    #[doc(hidden)]
    pub fn with_shared_atom_table_logging_environment_and_native_code_service(
        atom_table: Arc<AtomTable>,
        bif_table: BifTable,
        logging_backend: Arc<dreamvm_logging::Backend>,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
        native_code_service: Option<dreamvm_native_code::NativeCodeServiceOwner>,
        runtime_limits: SchedulerRuntimeLimits,
    ) -> Self {
        Self::build(
            atom_table,
            bif_table,
            Some(logging_backend),
            Some(environment),
            native_code_service,
            runtime_limits,
        )
    }

    fn build(
        atom_table: Arc<AtomTable>,
        mut bif_table: BifTable,
        logging_backend: Option<Arc<dreamvm_logging::Backend>>,
        environment: Option<Arc<dreamvm_resources::env_store::EnvStore>>,
        native_code_service: Option<dreamvm_native_code::NativeCodeServiceOwner>,
        runtime_limits: SchedulerRuntimeLimits,
    ) -> Self {
        // Host filesystem probes belong to VM setup, before any BEAM process
        // can occupy this scheduler. `system_info/1` reads the cached snapshot.
        dreamvm_interp::warm_host_system_info();

        let SchedulerRuntimeLimits {
            process_limit,
            pending_work_limits,
            distributed_spawn_cleanup_limit,
        } = runtime_limits;
        let spawn_defaults = Arc::new(dreamvm_process::SpawnDefaultsStore::new());
        let pending_work_defaults = Arc::new(
            dreamvm_process::PendingWorkDefaultsStore::with_limits(pending_work_limits),
        );
        // Register the bootstrap BIF before the table is frozen into the
        // dispatch structures below. The synthetic `dreamvm_fiber:boot/1`
        // module is installed after construction, once the atom table and
        // module registry exist.
        crate::fiber::register_fiber_bif(&mut bif_table);
        #[cfg(feature = "term-heap-kernel-migration")]
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        #[cfg(feature = "term-heap-kernel-migration")]
        let identity_runtime_owner =
            dreamvm_term::VmIdentityRuntimeOwner::new(identity_domain.clone());
        #[cfg(feature = "term-heap-kernel-migration")]
        let (term_domain_owner, term_domain_lease) = identity_runtime_owner
            .claim_term_domain_owner()
            .expect("a fresh VM runtime-owner group claims its term domain once");
        #[cfg(feature = "term-heap-kernel-migration")]
        let mut state = dreamvm_process::ProcessState::new_with_runtime_limits_in_term_domain(
            Arc::clone(&atom_table),
            Arc::clone(&spawn_defaults),
            pending_work_defaults,
            process_limit,
            identity_domain,
            term_domain_lease,
        );
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let mut state = dreamvm_process::ProcessState::new_with_runtime_limits(
            Arc::clone(&atom_table),
            Arc::clone(&spawn_defaults),
            pending_work_defaults,
            process_limit,
        );
        state.set_dist_spawn_cleanup_limit(distributed_spawn_cleanup_limit);
        let module_registry = crate::module_registry::ModuleRegistry::new(
            state.identity_domain().clone(),
            Arc::new(dreamvm_interp::CodeLoadEpoch::new()),
        );
        let export_lookup = module_registry.export_lookup();
        // Hook the registry up so `erlang:function_exported/3` answers
        // through this Scheduler's view rather than a process-wide static
        // (the prior shape leaked exports across Scheduler instances).
        state.set_export_lookup(Arc::clone(&export_lookup));
        state.set_trace_match_spec_validator(dreamvm_ets::validate_trace_match_spec);
        // OTP ordinary `receive` tracing fires when a message becomes visible
        // in the receiver's mailbox. The resident owner owns that visibility
        // point; trace term construction and routing remain in bif-erlang.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        state.set_receive_trace_hook(dreamvm_bif_erlang::trace::emit_receive_on_enqueue);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        bif_table.bind_rustler_dirty_vm(
            Arc::clone(&atom_table),
            export_lookup,
            state.identity_domain().clone(),
        );

        // Spawn a task-less local pid for runtime-owned ETS operations.
        let mut kernel = ProcessKernel::from_state(Arc::clone(&atom_table), state, 0);
        let runtime_helper_pid = kernel.admit_runtime_helper();

        // Lower the DREAM-shipped support modules before VM construction, but
        // do not activate or publish them until the primary Scheduler and its
        // exact term lease have been joined below:
        //
        // - `dreamvm_boot_driver.beam`: the boot-script driver
        //   (`BootExecutor::run` spawns this on a stable long-lived process
        //   with `trap_exit = true`, mirroring OTP `init.erl::do_boot/2`).
        // - `dreamvm_dist_ac.beam`: distributed-application controller skeleton
        //   (the DREAM-equivalent of OTP `dist_ac.erl`). Pre-loaded so a boot
        //   script can start it as a `kernelProcess(dist_ac, dreamvm_dist_ac,
        //   start_link, [])` directive without needing it on the code path.
        //
        // These modules ship embedded so the loads are offline and
        // path-independent:
        // every Scheduler has them available regardless of which code path the
        // operator configured. A failure here is an unrecoverable wiring fault
        // (the workspace shipped a broken .beam fixture); fail-fast at
        // construction so the daemon / tests crash loud rather than silently
        // degrading at the first application:start.
        let support_modules = controllers::fixtures::preload_dream_fixtures(&bif_table);

        // `ac_tab` is not pre-created by `Scheduler::new`. The real OTP
        // `application_controller.beam`
        // `init/2` calls `ets:new(ac_tab, [set, public, named_table, ...])`
        // (kernel/application_controller.erl:544) which would badarg on a
        // pre-existing table. Scheduler-side host/test helpers can still create
        // a compatible table on demand; daemon environment seeding runs after
        // the OTP controller starts.
        // Compose the VM-owned registries before bundling the scheduler
        // environment. Environment::new wraps the dispatch and export tables
        // in its ModuleRegistry.
        let environment = environment
            .unwrap_or_else(|| Arc::new(dreamvm_resources::env_store::EnvStore::from_host()));
        let vm_registries = Arc::new(VmRegistries::with_spawn_defaults_environment_and_identity(
            spawn_defaults,
            environment,
            kernel.state().identity_domain().clone(),
        ));
        kernel
            .state_mut()
            .set_os_signal_inbox(Arc::clone(&vm_registries.os_signal_inbox));
        let io = SchedulerIo::new(
            Arc::clone(&vm_registries.io_accounting),
            Arc::clone(&vm_registries.environment),
            dreamvm_port::PortIdGenerator::new(),
            kernel.state().identity_domain().clone(),
        );
        // Dirty workers submit read-only process queries through the scheduler
        // owner rather than touching resident storage off-slot. Notify after every
        // successful enqueue: the receiver may already be parked, and a worker
        // synchronously waiting for its reply must not depend on the idle
        // safety-net timeout. Dropping the scheduler receiver closes either
        // channel and turns shutdown into a loud NIF failure instead of a
        // stranded worker.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        bif_table.bind_rustler_dirty_process_queries(Arc::new(
            SchedulerRustlerDirtyProcessQueries {
                tx: kernel.substrate_query_sender(),
                wake: Arc::clone(&io.sched_inbox_notify),
                identity_domain: kernel.state().identity_domain().clone(),
            },
        ));
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        bif_table.bind_rustler_dirty_process_effects(Arc::new(
            SchedulerRustlerDirtyProcessEffects {
                tx: kernel.substrate_query_sender(),
                wake: Arc::clone(&io.sched_inbox_notify),
                identity_domain: kernel.state().identity_domain().clone(),
            },
        ));
        // The identity runtime-owner group can claim exactly one term domain.
        // Claim before publishing Environment so there is never a shared
        // environment without its owner, and retain the atomically returned
        // first lease for this primary scheduler.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let identity_runtime_owner =
            dreamvm_term::VmIdentityRuntimeOwner::new(kernel.state().identity_domain().clone());
        let env = Arc::new(Environment::new(
            native_code_service,
            Arc::clone(&atom_table),
            bif_table,
            module_registry,
            vm_registries,
            logging_backend.unwrap_or_else(|| Arc::new(dreamvm_logging::Backend::default())),
            kernel.state().identity_domain().clone(),
            #[cfg(feature = "term-heap-kernel-migration")]
            term_domain_owner,
        ));
        // OTP's trace_pattern takes effect through a code barrier, so already-
        // running code observes a new pattern at its next call. Install the
        // VM's code-generation bump as the post-publication barrier: the
        // trace-pattern BIFs invoke it so native regions compiled before the
        // mutation deopt at their next guarded external-call site instead of
        // skipping the interpreter's call-profile and call-trace hooks.
        kernel.state_mut().set_trace_code_barrier({
            let epoch = Arc::clone(&env.code_load_epoch);
            Arc::new(move || epoch.bump())
        });
        let slot_context_cache = SlotContextCache::new(&env);
        // Port IDs are shared by every scheduler-local PortTable. Bind the
        // table-maintained live index before the first BEAM open can commit.
        #[cfg(feature = "term-heap-kernel-migration")]
        env.vm_registries.bind_system_profile_port_liveness({
            let ports = io.port_table.id_generator();
            let domain = kernel.state().identity_domain().clone();
            Arc::new(move |port| {
                port.local_parts(&domain)
                    .is_some_and(|id| ports.selected_port_is_live(id))
            })
        });
        #[cfg(feature = "term-heap-kernel-migration")]
        io.port_table.bind_selected_port_profile_timestamp(
            {
                let vm_registries = Arc::downgrade(&env.vm_registries);
                Arc::new(move || {
                    vm_registries.upgrade().and_then(|vm| {
                        dreamvm_bif_erlang::system_profile::selected_runnable_port_timestamp(&vm)
                    })
                })
            },
            {
                let vm_registries = Arc::downgrade(&env.vm_registries);
                Arc::new(move |sequence| {
                    if let Some(vm) = vm_registries.upgrade() {
                        vm.cancel_selected_system_profile_delivery(sequence);
                    }
                })
            },
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        io.port_table.id_generator().bind_selected_port_close_observer({
            let vm_registries = Arc::downgrade(&env.vm_registries);
            let domain = kernel.state().identity_domain().clone();
            Arc::new(move |id| {
                if let Some(vm_registries) = vm_registries.upgrade() {
                    let port = domain
                        .mint_port(id)
                        .expect("a retired port ID was minted in this VM");
                    dreamvm_bif_erlang::trace::retire_selected_system_profile_target_on(
                        &vm_registries,
                        &dreamvm_bif_erlang::vm_registries::SelectedSystemProfileTarget::Port(port),
                    );
                }
            })
        });
        // Finish both sides of the controller transfer/exit handshake before
        // any BEAM process can open or transfer a socket in this VM.
        let live_set = kernel.state().live_set_handle();
        env.vm_registries.bind_system_monitor_receiver_liveness({
            let live_set = Arc::clone(&live_set);
            Arc::new(move |pid| live_set.contains(pid))
        });
        live_set.register_close_observer({
            let sockets = Arc::downgrade(&env.prim_socket_registry);
            let vm_registries = Arc::downgrade(&env.vm_registries);
            Arc::new(move |pid| {
                if let Some(sockets) = sockets.upgrade() {
                    sockets.close_owned_by(pid);
                }
                if let Some(vm_registries) = vm_registries.upgrade() {
                    dreamvm_bif_erlang::trace::retire_system_monitor_receiver_on(
                        &vm_registries,
                        pid,
                    );
                    #[cfg(feature = "term-heap-kernel-migration")]
                    dreamvm_bif_erlang::trace::retire_selected_system_profile_target_on(
                        &vm_registries,
                        &dreamvm_bif_erlang::vm_registries::SelectedSystemProfileTarget::Process(
                            pid.clone(),
                        ),
                    );
                }
            })
        });
        env.prim_socket_registry.bind_process_liveness({
            let live_set = Arc::clone(&live_set);
            Arc::new(move |pid| live_set.contains(pid))
        });
        let native_resource_domain = env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .native_resource_domain();
        native_resource_domain.bind_process_liveness(kernel.services.local_pid_domain(), live_set);
        let native_resource_scheduler =
            native_resource_domain.attach_scheduler(true, Arc::clone(&io.sched_inbox_notify));
        kernel.set_gc_accounting(Arc::clone(&env.vm_registries.gc_accounting));
        #[cfg(feature = "term-heap-kernel-migration")]
        kernel.set_vm_registries(Arc::clone(&env.vm_registries));
        #[cfg(feature = "term-heap-kernel-migration")]
        kernel.set_persistent_term_table(Arc::clone(&env.persistent_term_table));
        kernel.set_resource_owner_registry(Arc::clone(&env.resource_owner_registry));

        let code_service = Arc::new(crate::code_service::SchedulerCodeService::new(
            SchedulerId::FIRST,
            Arc::clone(&env.code_operations),
            Arc::clone(&env.code_operation_pending),
            Arc::clone(&io.sched_inbox_notify),
            #[cfg(feature = "test-observability")]
            Arc::clone(&env.code_service_observation),
        ));
        let crashdump = crashdump::CrashDumpControl::new_primary(
            Arc::clone(&env),
            SchedulerId::FIRST,
            Arc::clone(&io.sched_inbox_notify),
        );
        let process_capacity_notifies = Arc::from([Arc::clone(&io.sched_inbox_notify)]);
        let process_capacity_notified_epoch = Arc::new(std::sync::atomic::AtomicU64::new(
            kernel.state().process_capacity_epoch(),
        ));
        #[cfg(feature = "term-heap-kernel-migration")]
        let pending_profile_events = PendingSelectedSystemProfiles::new(&env.vm_registries);
        kernel.activate_embedded_shutdown_authority();
        let mut sched = Self {
            kernel,
            env,
            native_resource_domain,
            _native_resource_scheduler: native_resource_scheduler,
            slot_context_cache,
            runtime_helper_pid,
            boot_parent_pid: None,
            io,
            crashdump,
            code_service,
            code_operations: crate::code_service::CodeOperationState::new(),
            on_load_terminal_effects: VecDeque::new(),
            process_capacity_notifies,
            process_capacity_notified_epoch,
            // The primary scheduler is 1; SchedulerSet assigns the remaining
            // one-based ids when it builds siblings.
            id: SchedulerId::FIRST,
            logical_slot_clock: 0,
            // Empty until the first slot fills + drains them; thereafter each
            // retains its capacity across slots (clear-don't-realloc).
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            wakeups_scratch: Vec::new(),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            signal_wakeups_scratch: Vec::new(),
            deleted_modules_scratch: Vec::new(),
            sched_profile_active: false,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_profile_events,
            #[cfg(debug_assertions)]
            wedge_detections: 0,
            #[cfg(feature = "test-observability")]
            gc_root_observation: crate::gc_root_observation::RunningProcessGcRootCounters::default(
            ),
            #[cfg(feature = "test-observability")]
            work_observation: crate::work_observation::SchedulerWorkCounters::default(),
            #[cfg(feature = "test-observability")]
            authority_observation:
                crate::authority_observation::SchedulerAuthorityCounters::default(),
            #[cfg(feature = "test-observability")]
            trap_result_observation:
                crate::trap_result_observation::TrapResultOwnershipCounters::default(),
            msacc_acc: dreamvm_bif_erlang::msacc::SlotAccumulator::new(),
            msacc_cycle_start: None,
            // Current-process attribution is scheduler-local, so each
            // scheduler receives a fresh slot.
            async_bif_vm_state: Arc::new(dreamvm_resources::async_bif::AsyncBifVmState::new()),
            pending_fiber_bootstraps: HashMap::new(),
            drive_ledger: crate::drive_ledger::DriveLedger::default(),
            _identity_runtime_owner: identity_runtime_owner,
        };
        sched.register_socket_delivery_waker();
        #[cfg(feature = "term-heap-kernel-migration")]
        sched.register_selected_trace_session_retirement_waker();
        sched.install_native_entry_catalog();
        sched.install_initial_support_modules(support_modules);
        // Install the synthetic fiber module now that the atom table and module
        // registry exist and ordinary support generations are current.
        // Siblings share the environment and inherit it.
        crate::fiber::install_fiber_module(&mut sched);
        crate::on_load::install_on_load_coordinator_module(&mut sched);
        sched
    }

    /// Build a *sibling* scheduler that shares this scheduler's
    /// `Arc<Environment>`, `Arc<PidGenerator>`, and atomic port-ID sequence but
    /// owns a distinct `ProcessState` / `ResidentStore` / `SchedulerIo` and carries the
    /// supplied [`SchedulerId`].
    ///
    /// This is the cardinality constructor: the *primary* scheduler is built the
    /// usual way ([`Scheduler::new`]) and preloads the boot
    /// fixtures + the application controller into a fresh `Environment`; each
    /// additional scheduler thread is built here, sharing that one `Environment`
    /// (atoms, frozen BIF tables, ETS, code server, persistent terms, VM
    /// registries, the halt cell, the scheduler-count) by `Arc::clone`. The
    /// shared identity generators keep every minted pid and port unique across
    /// the N owners, so an identity allocated on any scheduler is distinct from
    /// every sibling allocation (the home-by-pid-id routing below relies on the
    /// pid half of that contract).
    ///
    /// Each sibling gets a task-less runtime helper pid. The sibling's state
    /// shares the export registry so `function_exported/3` answers consistently
    /// across schedulers.
    ///
    /// Used by [`SchedulerSet::build`]; not a hot path (called N-1 times at VM
    /// construction).
    ///
    /// # Panics
    ///
    /// Panics if the sibling's freshly admitted runtime helper is not resident
    /// immediately after publication. Admission and lookup happen back to back
    /// on an owner no other thread can yet observe, so a miss is an internal
    /// publication invariant failure.
    pub fn new_sibling(&self, id: SchedulerId) -> Self {
        let env = Arc::clone(&self.env);
        let slot_context_cache = SlotContextCache::new(&env);
        let io_accounting = Arc::clone(&env.vm_registries.io_accounting);
        let environment = Arc::clone(&env.vm_registries.environment);
        let port_id_generator = self.io.port_table.id_generator();
        let pid_directory = self.kernel.state().pid_directory_handle();
        let atom_table = Arc::clone(&env.atom_table);
        let identity_domain = self.kernel.state().identity_domain().clone();
        #[cfg(feature = "term-heap-kernel-migration")]
        let term_domain_lease = env
            .acquire_scheduler_term_lease()
            .expect("scheduler siblings are constructed only while the VM domain is open");
        let mut state = dreamvm_process::ProcessState::with_pid_directory_and_defaults_in_domain(
            pid_directory,
            Arc::clone(&atom_table),
            Arc::clone(&env.vm_registries.spawn_defaults),
            self.kernel.state().pending_work_defaults_store(),
            identity_domain.clone(),
            #[cfg(feature = "term-heap-kernel-migration")]
            term_domain_lease,
        );
        state.set_os_signal_inbox(Arc::clone(&env.vm_registries.os_signal_inbox));
        if let Some(lookup) = self.kernel.state().export_lookup() {
            state.set_export_lookup(Arc::clone(lookup));
        }
        if let Some(validator) = self.kernel.state().trace_match_spec_validator() {
            state.set_trace_match_spec_validator(validator);
        }
        if let Some(barrier) = self.kernel.state().trace_code_barrier() {
            state.set_trace_code_barrier(barrier);
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        state.set_receive_trace_hook(dreamvm_bif_erlang::trace::emit_receive_on_enqueue);
        // Join the primary's node-global registered-name registry. BEAM's
        // registered-name namespace is one node-global table; a name
        // registered by a process homed on any scheduler must be visible to a
        // `whereis` on any other. Without this, each sibling kept its own empty
        // registry -> a name registered on one scheduler read as `undefined` on
        // another, the kernel/mnesia startup-burst `{noproc}` race.
        state.set_name_registry(self.kernel.state().name_registry_handle());
        // A peer connection stays coordinator-owned, but an inbound named
        // monitor may select a process on any sibling. Share only the compact
        // ref-to-selection index so demonitor, exit, and node-down converge on
        // the same relationship without sharing process records.
        state.share_inbound_dist_name_monitors_with(self.kernel.state());
        // Join the primary's node-global alias table. An alias ref carries no
        // home-scheduler encoding, so a send to an alias must resolve against
        // one shared table. Otherwise an alias-targeted send (Elixir
        // `Task.async`/`Task.await` replies to the task's alias `ref`) running on
        // a different scheduler than the alias owner dropped the message,
        // crashing parallel protocol consolidation in `mix compile` at N>1.
        state.set_alias_registry(self.kernel.state().alias_registry_handle());
        // Join the primary's node-global live-pid set. A pid placed on a sibling
        // is absent from the caller's per-scheduler
        // process map, so a bare `is_process_alive` read reports a false `false`.
        // Sharing the set lets a cross-scheduler liveness query (OTP's logger
        // asserts `is_process_alive(OlpPid)` on every log event) see every live
        // node-local pid regardless of which scheduler owns it.
        // A task-less local pid for runtime-owned operations. Spawn from the
        // shared generator so it is unique across the scheduler set.
        let mut kernel = ProcessKernel::from_state(atom_table, state, (id.get() - 1) as usize);
        let runtime_helper_pid = kernel.admit_runtime_helper();
        kernel.set_gc_accounting(Arc::clone(&env.vm_registries.gc_accounting));
        #[cfg(feature = "term-heap-kernel-migration")]
        kernel.set_vm_registries(Arc::clone(&env.vm_registries));
        #[cfg(feature = "term-heap-kernel-migration")]
        kernel.set_persistent_term_table(Arc::clone(&env.persistent_term_table));
        kernel.set_resource_owner_registry(Arc::clone(&env.resource_owner_registry));
        let mut io = SchedulerIo::new(
            io_accounting,
            environment,
            port_id_generator,
            identity_domain,
        );
        io.port_table.set_max_ports(self.io.port_table.max_ports());
        #[cfg(feature = "term-heap-kernel-migration")]
        io.port_table.bind_selected_port_profile_timestamp(
            {
                let vm_registries = Arc::downgrade(&env.vm_registries);
                Arc::new(move || {
                    vm_registries.upgrade().and_then(|vm| {
                        dreamvm_bif_erlang::system_profile::selected_runnable_port_timestamp(&vm)
                    })
                })
            },
            {
                let vm_registries = Arc::downgrade(&env.vm_registries);
                Arc::new(move |sequence| {
                    if let Some(vm) = vm_registries.upgrade() {
                        vm.cancel_selected_system_profile_delivery(sequence);
                    }
                })
            },
        );
        let native_resource_domain = Arc::clone(&self.native_resource_domain);
        let native_resource_scheduler =
            native_resource_domain.attach_scheduler(false, Arc::clone(&io.sched_inbox_notify));
        // Clone identity ownership before acquiring the fresh non-cloneable
        // term lease. If a later construction step unwinds, reverse local-drop
        // order releases the lease before this runtime-owner clone. Successful
        // construction preserves the same order in Scheduler's final fields.
        let identity_runtime_owner = self._identity_runtime_owner.clone();
        let code_service = Arc::new(crate::code_service::SchedulerCodeService::new(
            id,
            Arc::clone(&env.code_operations),
            Arc::clone(&env.code_operation_pending),
            Arc::clone(&io.sched_inbox_notify),
            #[cfg(feature = "test-observability")]
            Arc::clone(&env.code_service_observation),
        ));
        let crashdump = crashdump::CrashDumpControl::new_sibling(
            &self.crashdump,
            id,
            Arc::clone(&io.sched_inbox_notify),
        );
        let process_capacity_notifies = Arc::from([Arc::clone(&io.sched_inbox_notify)]);
        let process_capacity_notified_epoch = Arc::clone(&self.process_capacity_notified_epoch);
        #[cfg(feature = "term-heap-kernel-migration")]
        let pending_profile_events = PendingSelectedSystemProfiles::new(&env.vm_registries);
        kernel.activate_embedded_shutdown_authority();
        let sched = Self {
            kernel,
            env,
            native_resource_domain,
            _native_resource_scheduler: native_resource_scheduler,
            slot_context_cache,
            runtime_helper_pid,
            boot_parent_pid: None,
            io,
            crashdump,
            code_service,
            code_operations: crate::code_service::CodeOperationState::new(),
            on_load_terminal_effects: VecDeque::new(),
            process_capacity_notifies,
            process_capacity_notified_epoch,
            id,
            logical_slot_clock: 0,
            // Each sibling owns its own scratch (never shared with the primary
            // or other siblings): a pid pushed into a slot's ProcessBifCtx is
            // homed on this scheduler, so draining it back here is correct and
            // never crosses a sibling's table.
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            wakeups_scratch: Vec::new(),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            signal_wakeups_scratch: Vec::new(),
            deleted_modules_scratch: Vec::new(),
            sched_profile_active: false,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_profile_events,
            #[cfg(debug_assertions)]
            wedge_detections: 0,
            #[cfg(feature = "test-observability")]
            gc_root_observation: crate::gc_root_observation::RunningProcessGcRootCounters::default(
            ),
            #[cfg(feature = "test-observability")]
            work_observation: crate::work_observation::SchedulerWorkCounters::default(),
            #[cfg(feature = "test-observability")]
            authority_observation:
                crate::authority_observation::SchedulerAuthorityCounters::default(),
            #[cfg(feature = "test-observability")]
            trap_result_observation:
                crate::trap_result_observation::TrapResultOwnershipCounters::default(),
            msacc_acc: dreamvm_bif_erlang::msacc::SlotAccumulator::new(),
            msacc_cycle_start: None,
            // Each sibling owns a distinct current-process attribution slot.
            async_bif_vm_state: Arc::new(dreamvm_resources::async_bif::AsyncBifVmState::new()),
            // A sibling is built and moved onto its own OS thread before its
            // first slot. Store home claim, fiber boot, poll, close, and drop
            // therefore all occur on that final owner thread.
            pending_fiber_bootstraps: HashMap::new(),
            drive_ledger: crate::drive_ledger::DriveLedger::default(),
            _identity_runtime_owner: identity_runtime_owner,
        };
        sched.env.retain_scheduler_owner();
        sched.register_socket_delivery_waker();
        #[cfg(feature = "term-heap-kernel-migration")]
        sched.register_selected_trace_session_retirement_waker();
        sched
    }

    /// Clone the shared environment used to construct and wire sibling schedulers.
    pub fn arc_environment(&self) -> Arc<Environment> {
        Arc::clone(&self.env)
    }

    /// Clone the shared static-placement override directory.
    ///
    /// Scheduler-set assembly records a process here only when its pre-wiring
    /// owner differs from the configured base-home resolver. Runtime execution
    /// never changes process ownership. The owning scheduler scrubs the static
    /// entry at process exit. The directory remains empty at `N == 1`.
    pub fn migration_override(&self) -> Arc<dreamvm_resources::cross_sched::MigrationOverride> {
        Arc::clone(&self.env.migration_override)
    }

    /// Per-VM lifecycle and trace registries.
    ///
    /// Exposed so the daemon's seed paths (`seed_default_cookie`,
    /// `seed_node_alive`, `seed_live_node`) can target the Scheduler's
    /// actual `Arc<VmRegistries>` before the first dispatch slot
    /// installs it into the per-thread slot.
    pub fn vm_registries(&self) -> Arc<VmRegistries> {
        Arc::clone(&self.env.vm_registries)
    }

    /// Remove selected send registry authority for one NIF-init fault test.
    #[doc(hidden)]
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "fault-inject"))]
    pub fn clear_nif_init_send_registry_authority_for_test(&mut self) {
        self.kernel.clear_vm_registries_for_nif_init_send_fault();
    }

    /// Poison the code-server lock immediately before a NIF-init abort.
    #[doc(hidden)]
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "fault-inject"))]
    pub fn poison_code_server_for_nif_init_test(&self) {
        let code_server = Arc::clone(&self.env.code_server);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            panic!("injected NIF-init code-server poison");
        }));
    }

    /// Per-VM outbound distribution connect state.
    ///
    /// Off-scheduler producers and the distribution driver clone this handle;
    /// scheduler-thread BIFs reach the same state through `VmRegistries`.
    pub fn connect_state(&self) -> Arc<dreamvm_resources::connect_queue::ConnectState> {
        Arc::clone(&self.env.vm_registries.connect_state)
    }

    /// Per-VM on-demand distribution start queue.
    pub fn net_kernel_start_queue(&self) -> Arc<dreamvm_bif_erlang::NetKernelStartQueue> {
        Arc::clone(&self.env.vm_registries.net_kernel_start_queue)
    }

    /// Per-VM on-demand distribution stop queue.
    pub fn net_kernel_stop_queue(&self) -> Arc<dreamvm_bif_erlang::NetKernelStopQueue> {
        Arc::clone(&self.env.vm_registries.net_kernel_stop_queue)
    }

    /// Per-VM live net-ticktime state and mutation queue.
    pub fn net_ticktime_state(&self) -> Arc<dreamvm_resources::net_ticktime::NetTicktimeState> {
        Arc::clone(&self.env.vm_registries.net_ticktime_state)
    }

    /// Arm this VM's interactive boot-completion transition.
    ///
    /// Only the interactive CLI calls this, before shell processes can observe
    /// `init:notify_when_started/1`. Other runtime shapes leave the gate
    /// disarmed and retain the immediate `started` response.
    #[doc(hidden)]
    pub fn arm_interactive_init_started_gate(&self) {
        self.env.init_started_gate.arm();
    }

    /// Complete interactive boot and wake every live local subscriber.
    ///
    /// The gate becomes started before resident delivery begins. A concurrent
    /// late subscriber therefore observes `started` immediately, while the
    /// drained subscriber list retains its insertion order. Dead or moved
    /// subscribers are inert. Each accepted delivery uses the subscriber as
    /// the sender and wakes the parked process.
    #[doc(hidden)]
    pub fn complete_interactive_init_started_gate(&mut self) {
        let subscribers = self.env.init_started_gate.mark_started();
        if subscribers.is_empty() {
            return;
        }

        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let sender = self.host_op_sender();
            for pid in subscribers {
                let source = dreamvm_node_substrate::SelectedHostSendSource::from_typed((
                    erly_symbols::Atom::known("init"),
                    erly_symbols::Atom::known("started"),
                ));
                if sender
                    .send_selected_host_source(
                        pid.clone(),
                        dreamvm_node_substrate::SendDest::LocalPid(pid),
                        source,
                    )
                    .is_err()
                {
                    tracing::warn!("failed to queue {{init, started}} for a parked shell");
                }
            }
        }

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let message = || {
                Term::tuple(vec![
                    Term::atom(erly_symbols::Atom::from_utf8(b"init").expect("init atom is ascii")),
                    Term::atom(
                        erly_symbols::Atom::from_utf8(b"started").expect("started atom is ascii"),
                    ),
                ])
            };
            self.kernel.with_resident_ops(|residents| {
                for pid in subscribers {
                    let Some(local_pid) = residents.resident_pid(&pid) else {
                        continue;
                    };
                    let target = Term::pid(local_pid);
                    if let Err(error) = residents.deliver_send(&pid, &target, &message(), true) {
                        tracing::warn!(
                            "failed to deliver {{init, started}} to a parked shell: {error:?}"
                        );
                    }
                }
            });
        }
    }

    /// BEAM-visible scalar settings owned by this VM.
    pub fn vm_settings(&self) -> Arc<dreamvm_resources::vm_settings::VmSettings> {
        Arc::clone(&self.env.vm_registries.settings)
    }

    /// Environment table sampled and owned by this VM.
    pub fn environment(&self) -> Arc<dreamvm_resources::env_store::EnvStore> {
        Arc::clone(&self.env.vm_registries.environment)
    }

    /// Clone this VM's live UDP resource registry.
    #[doc(hidden)]
    pub fn udp_registry(&self) -> Arc<dreamvm_bif_inet::UdpRegistry> {
        Arc::clone(&self.env.udp_registry)
    }

    /// Clone this VM's live TCP resource registry.
    #[doc(hidden)]
    pub fn tcp_registry(&self) -> Arc<dreamvm_bif_inet::TcpRegistry> {
        Arc::clone(&self.env.tcp_registry)
    }

    /// Clone this VM's modern `socket` resource registry.
    #[doc(hidden)]
    pub fn prim_socket_registry(&self) -> Arc<dreamvm_bif_inet::PrimSocketRegistry> {
        Arc::clone(&self.env.prim_socket_registry)
    }

    /// Clone this VM's port and native-transport I/O accounting handle.
    pub fn io_accounting(&self) -> Arc<dreamvm_resources::io_accounting::IoAccounting> {
        Arc::clone(&self.env.vm_registries.io_accounting)
    }

    /// Structured logging backend owned by this VM.
    pub fn logging_backend(&self) -> Arc<dreamvm_logging::Backend> {
        Arc::clone(&self.env.logging_backend)
    }

    /// Clone this VM's process spawn-default store.
    pub fn spawn_defaults_store(&self) -> Arc<dreamvm_process::SpawnDefaultsStore> {
        Arc::clone(&self.env.vm_registries.spawn_defaults)
    }

    /// Clone this VM's native-import diagnostics and strict-mode state.
    pub fn native_import_state(&self) -> Arc<dreamvm_nif::imports::NativeImportState> {
        Arc::clone(&self.env.native_imports)
    }

    /// Per-VM socket-delivery registry.
    ///
    /// Exposed for tests that want to assert cross-VM isolation by
    /// constructing two Schedulers and verifying their registries are
    /// distinct.  Production callers (BIFs, the daemon) go through the
    /// thread-local slot the Scheduler installs each dispatch step.
    pub fn socket_delivery_registry(&self) -> Arc<SocketDeliveryRegistry> {
        Arc::clone(&self.env.socket_delivery_registry)
    }

    /// This scheduler's async-BIF attribution slot.
    ///
    /// Sibling schedulers must hold distinct `AsyncBifVmState` values so
    /// `owning_pid_attribution()` reads the process running on the owning
    /// scheduler. Production callers use the slot installed for each dispatch
    /// step.
    pub fn async_bif_vm_state(&self) -> Arc<dreamvm_resources::async_bif::AsyncBifVmState> {
        Arc::clone(&self.async_bif_vm_state)
    }

    /// Install the live per-normal-scheduler run-queue observer into the shared
    /// `VmRegistries`, so `statistics(run_queue_lengths | active_tasks |
    /// total_* | run_queues)` can take a live snapshot.
    ///
    /// `entries` is one `(RunQueueObserver, AsyncBifVmState)` pair per normal
    /// scheduler in scheduler-id order (`1..=N`). `SchedulerSet` assembles it
    /// from every scheduler's resident run-queue observer and
    /// [`Scheduler::async_bif_vm_state`] once the set is wired. The installed
    /// closure reads, per scheduler:
    ///
    ///   - `run_queue_len` = the summed depth of the Store's priority lanes.
    ///     The opaque observer uses a lock-free atomic
    ///     read valid from any thread, so a snapshot taken on the scheduler
    ///     running `statistics/1` observes every sibling's live queue depth. The
    ///     currently-executing process has been popped off the queue, so this is
    ///     OTP's `rq->len` (waiting, not running).
    ///   - `executing` = whether that scheduler's `AsyncBifVmState` says a
    ///     process slot is active. The scheduler sets this at the top of every
    ///     dispatch step and clears it at slot end. This is the OTP
    ///     `ERTS_RUNQ_FLG_EXEC` analogue that `active_tasks` adds on top of
    ///     `run_queue_len`.
    ///
    /// Called once during scheduler-set wiring; a re-install replaces the prior observer.
    pub(crate) fn install_run_queue_observer(
        &self,
        entries: Vec<(
            crate::resident_store::ResidentRunQueueObserver,
            Arc<dreamvm_resources::async_bif::AsyncBifVmState>,
        )>,
    ) {
        let observer: dreamvm_bif_erlang::vm_registries::RunQueueObserver = Arc::new(move || {
            entries
                .iter()
                .map(|(queue, vm_state)| {
                    let len = queue.len() as u64;
                    let executing = vm_state.is_executing();
                    (len, executing)
                })
                .collect()
        });
        self.env.vm_registries.install_run_queue_observer(observer);
    }

    /// Per-VM native-to-BEAM message inbox.
    ///
    /// Exposed for tests that assert cross-VM isolation by constructing two
    /// Schedulers and verifying their inboxes are distinct allocations (so one
    /// VM's like-numbered-pid message can never be drained by the other).
    /// Production callers capture this `Arc` on-slot and push to it; the
    /// scheduler drains the same `Arc` each slot.
    pub fn native_message_inbox(&self) -> Arc<dreamvm_resources::NativeMessageInbox> {
        Arc::clone(&self.env.native_message_inbox)
    }

    /// Per-VM classic-inet monitor registry.
    ///
    /// Exposed for tests that construct multiple VMs and assert their socket
    /// monitor state cannot cross-deliver even when local pid and reference
    /// identities collide.
    pub fn inet_monitor_registry(&self) -> Arc<dreamvm_bif_inet::InetMonitorRegistry> {
        Arc::clone(&self.env.inet_monitor_registry)
    }

    /// Set the distribution buffer busy limit (from `+zdbbl`).
    ///
    /// The `configure_vm_flags` path calls this before any BEAM code runs.
    /// The value (in bytes) is threaded into `ProcessBifCtx::scheduler_info`
    /// each slot so `erlang:system_info(dist_buf_busy_limit)` returns it.
    ///
    /// This uses interior mutability because the setting belongs to the shared
    /// VM environment.
    pub fn set_dist_buf_busy_limit(&self, limit_bytes: u64) {
        self.env
            .dist_buf_busy_limit
            .store(limit_bytes, std::sync::atomic::Ordering::Relaxed);
    }

    /// Return the configured distribution buffer busy limit (bytes).
    ///
    /// Companion getter for [`Self::set_dist_buf_busy_limit`]. Exposed so
    /// `configure_vm_flags` unit tests can assert that `+zdbbl` is wired
    /// through to the scheduler without driving a full BIF invocation.
    pub fn dist_buf_busy_limit(&self) -> u64 {
        self.env
            .dist_buf_busy_limit
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Set the DREAM-only mailbox hard cap (`[resilience]
    /// max_message_queue_len`).
    ///
    /// `0` means off or unbounded (the default). A non-zero `N` arms the
    /// cap: a process whose mailbox length reaches `N` is terminated
    /// with `{message_queue_overflow, N}` at its next scheduler slot boundary.
    /// The boot path calls this from the resolved `SchedulerConfig`.
    ///
    /// Returns an error without changing policy when `cap` is too large to be
    /// represented in the overflow reason. Takes `&self`; the shared defaults
    /// store provides interior mutability.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_process::PendingWorkLimitError`] when `cap` is
    /// nonzero and exceeds [`dreamvm_process::PendingWorkLimit::MAX`]
    /// (`i64::MAX`), the largest value the `{message_queue_overflow, N}` exit
    /// reason can carry. A `cap` of `0` always succeeds (it disables the
    /// limit and never reaches the range check).
    pub fn set_max_message_queue_len(
        &self,
        cap: u64,
    ) -> Result<(), dreamvm_process::PendingWorkLimitError> {
        let limit = if cap == 0 {
            None
        } else {
            Some(dreamvm_process::PendingWorkLimit::new(cap)?)
        };
        self.kernel
            .state()
            .pending_work_defaults()
            .set_limit(dreamvm_process::PendingWorkKind::PendingMessages, limit);
        Ok(())
    }

    /// Return the configured mailbox hard cap (`0` means unbounded).
    /// [`Self::set_max_message_queue_len`].
    pub fn max_message_queue_len(&self) -> u64 {
        self.kernel
            .state()
            .pending_work_defaults()
            .get()
            .pending_messages()
            .map(dreamvm_process::PendingWorkLimit::get)
            .unwrap_or(0)
    }

    /// Set the DREAM-only pending-signal hard cap.
    ///
    /// `0` means off or unbounded (the default). A non-zero `N` arms the
    /// additive cap: a process whose typed signal queue reaches `N` is
    /// terminated with `{signal_queue_overflow, N}` at its next owner boundary.
    /// OTP places no length bound on the pending signal queue, so the default
    /// (`0`) preserves OTP's unbounded behavior. Signals are never dropped or
    /// reordered.
    ///
    /// Returns an error without changing policy when `cap` is too large to be
    /// represented in the overflow reason.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_process::PendingWorkLimitError`] when `cap` is
    /// nonzero and exceeds [`dreamvm_process::PendingWorkLimit::MAX`]
    /// (`i64::MAX`), the largest value the `{signal_queue_overflow, N}` exit
    /// reason can carry. A `cap` of `0` always succeeds (it disables the
    /// limit and never reaches the range check).
    pub fn set_max_signal_queue_len(
        &self,
        cap: u64,
    ) -> Result<(), dreamvm_process::PendingWorkLimitError> {
        let limit = if cap == 0 {
            None
        } else {
            Some(dreamvm_process::PendingWorkLimit::new(cap)?)
        };
        self.kernel
            .state()
            .pending_work_defaults()
            .set_limit(dreamvm_process::PendingWorkKind::PendingSignals, limit);
        Ok(())
    }

    /// Return the configured signal-queue hard cap (`0` means unbounded).
    pub fn max_signal_queue_len(&self) -> u64 {
        self.kernel
            .state()
            .pending_work_defaults()
            .get()
            .pending_signals()
            .map(dreamvm_process::PendingWorkLimit::get)
            .unwrap_or(0)
    }

    /// Return the configured late distributed-spawn cleanup budget.
    ///
    /// This owned scalar is test instrumentation for runtime-limit wiring. It
    /// exposes neither ProcessState nor the shared cleanup registry.
    #[doc(hidden)]
    pub fn test_dist_spawn_cleanup_limit(&self) -> dreamvm_process::DistributedSpawnCleanupLimit {
        self.kernel.state().dist_spawn_cleanup_registry().limit()
    }

    /// Replace the empty distributed-spawn cleanup registry for a test.
    ///
    /// ProcessState enforces the same assembly-time emptiness invariant as
    /// runtime configuration; no registry handle escapes this operation.
    #[doc(hidden)]
    pub fn test_set_dist_spawn_cleanup_limit(
        &mut self,
        limit: dreamvm_process::DistributedSpawnCleanupLimit,
    ) {
        self.kernel.state_mut().set_dist_spawn_cleanup_limit(limit);
    }

    /// Count retained distributed-spawn cleanup records for a test.
    #[doc(hidden)]
    pub fn test_dist_spawn_cleanup_len(&self) -> usize {
        self.kernel.state().dist_spawn_cleanup_len()
    }

    /// Queue one owned distributed-spawn request through ProcessState.
    ///
    /// This test instrument preserves the production DistOutbox drain
    /// boundary without exposing the underlying queue or ProcessState.
    #[doc(hidden)]
    pub fn test_queue_dist_spawn_request(
        &mut self,
        request: dreamvm_process::PendingDistSpawnRequest,
    ) {
        self.kernel.state_mut().queue_dist_spawn_request(request);
    }

    /// Queue one owned distributed-spawn reply through ProcessState.
    ///
    /// This test instrument preserves the production DistOutbox drain
    /// boundary without exposing the underlying queue or ProcessState.
    #[doc(hidden)]
    pub fn test_queue_dist_spawn_reply(&mut self, reply: dreamvm_process::PendingDistSpawnReply) {
        self.kernel.state_mut().queue_dist_spawn_reply(reply);
    }

    /// Queue one owned distributed-spawn link through ProcessState.
    ///
    /// This test instrument preserves the production DistOutbox drain
    /// boundary without exposing the underlying queue or ProcessState.
    #[doc(hidden)]
    pub fn test_queue_dist_spawn_link(&mut self, link: dreamvm_process::PendingDistSpawnLink) {
        self.kernel.state_mut().queue_dist_spawn_link(link);
    }

    /// Set the code-loading mode for this scheduler.
    ///
    /// The daemon calls this from `run_node` after activating the VM identity
    /// domain and before any BEAM code runs, reflecting
    /// `VmConfig::boot.boot_mode`.
    ///
    /// - `Interactive` (the default): on-demand loading through the shared
    ///   module-keyed autoload transaction.
    /// - `Embedded`: autoload is skipped; `ModuleNotLoaded` arms `failed_autoload`
    ///   directly so the re-run raises a catchable `undef`. OTP reference:
    ///   `code.erl:ensure_loaded/1` -- `embedded -> {error, embedded}`.
    ///
    /// The shared environment stores this through interior mutability.
    pub fn set_boot_mode(&self, mode: BootMode) {
        self.env.boot_mode.set(mode);
    }

    /// Enter the one-way VM-wide shutdown phase.
    ///
    /// Runtime owners call this when a host shutdown request becomes
    /// authoritative. The operation is idempotent and nonblocking. It seals
    /// new term publication under the migration kernel while each scheduler
    /// separately drains its local process and native-resource state.
    /// Scheduler-local [`Self::begin_shutdown_drain`] deliberately does not
    /// call this method because a sibling worker drain is not itself a VM-wide
    /// shutdown decision.
    pub fn begin_vm_shutdown(&self) {
        self.env.begin_vm_shutdown();
    }

    /// Trigger a VM-wide halt.
    ///
    /// Publishes `code` and `kind` into the shared `Environment` halt cell
    /// (first-writer-wins). Every scheduler polls the cell at slot entry, so at
    /// N>1 this halts the whole VM regardless of which thread calls it. Returns
    /// `true` if this call set the cell (it was previously unset), `false` if a
    /// halt was already pending. Takes `&self` (interior atomic) so it is
    /// callable on a shared `Arc<Environment>` and from any scheduler thread.
    ///
    /// `kind` decides whether schedulers may keep handing out process slots
    /// while the VM winds down: [`HaltKind::Drain`] for the `init:stop` shape,
    /// [`HaltKind::Immediate`] for the `erlang:halt` shape. It is explicit
    /// rather than defaulted because conflating the two is precisely what let
    /// `erlang:halt` run other processes on past the halt.
    pub fn request_global_halt(&self, code: i32, kind: crate::environment::HaltKind) -> bool {
        self.env.request_global_halt(code, kind)
    }

    /// Set the runtime BEAM-scheduler count (`+S`) that
    /// `erlang:system_info(schedulers / schedulers_online)` reports
    /// across the VM. The scheduler set calls this when it builds the workers,
    /// and every `system_info` reply reads the shared value. Takes `&self`
    /// through the environment's interior atomics.
    pub fn set_scheduler_count(&self, n: u32) {
        self.set_scheduler_counts(n, n);
    }

    /// Set the fixed total and initially-online scheduler counts at VM boot.
    ///
    /// This is the `+S N:M` counterpart of [`Self::set_scheduler_count`]. The
    /// runtime still creates and drives all `N` scheduler workers. Workers with ids
    /// above `M` retain complete local progress and admit local descendants under
    /// pinned residency even while reported offline.
    /// The dirty-CPU compatibility total and online readback are initialized
    /// to the same pair. They back `system_info` / `system_flag` only and do
    /// not create or gate a separate worker topology.
    ///
    /// # Panics
    ///
    /// Panics if `total` is `0`, if `online` is `0`, or if `online` exceeds
    /// `total`. These are caller-supplied scheduler-set parameters, not
    /// values derived from BEAM code: the scheduler-set builder computes them
    /// once from `+S`/`+S N:M` at boot, before any process runs, so a
    /// violation here is a VM-configuration bug rather than something
    /// reachable from `system_flag(schedulers_online, ...)` at runtime (that
    /// path clamps to the already-validated `total` instead of calling back
    /// in here).
    pub fn set_scheduler_counts(&self, total: u32, online: u32) {
        assert!(total >= 1, "scheduler count must be at least one");
        assert!(online >= 1, "online scheduler count must be at least one");
        assert!(online <= total, "online schedulers cannot exceed total");
        self.env
            .scheduler_count
            .store(total, std::sync::atomic::Ordering::Relaxed);
        // Mirror both counts into the per-VM registries. ONLINE starts at `M`
        // while TOTAL starts at `N`; `erlang:system_flag(schedulers_online, K)`
        // later adjusts the online cell against the fixed total (see
        // `system_flag/2`'s `schedulers_online` arm).
        // Statistics gathers enumerate `total_schedulers`, not this mutable
        // online count: OTP includes offline normal schedulers in its replies.
        self.env
            .vm_registries
            .online_schedulers
            .store(online as usize, std::sync::atomic::Ordering::Relaxed);
        self.env
            .vm_registries
            .total_schedulers
            .store(total as usize, std::sync::atomic::Ordering::Relaxed);
        // DREAM has no distinct dirty-CPU worker topology yet. Seed the
        // per-VM compatibility total/online pair from OTP's default mapping so
        // system_info/system_flag have coherent configured state without
        // affecting which workers execute.
        self.env
            .vm_registries
            .dirty_cpu_schedulers
            .store(total as usize, std::sync::atomic::Ordering::Relaxed);
        self.env
            .vm_registries
            .dirty_cpu_schedulers_online
            .store(online as usize, std::sync::atomic::Ordering::Relaxed);
    }

    /// Install the parsed command-line flags for `init:get_argument/1`.
    ///
    /// The CLI calls this once after it parses `--vm-args` + any inline
    /// `-flag value` tokens (the same source the code-path assembly
    /// reads). Subsequent slots see the new table via the next
    /// `ProcessBifCtx` snapshot.
    ///
    /// The shared environment stores this through interior mutability.
    pub fn set_init_args(&self, init_args: dreamvm_interp::InitArgs) {
        let mut guard = self
            .env
            .init_args
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = std::sync::Arc::new(init_args);
        self.env
            .init_args_generation
            .fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// Read back the current init args table.
    ///
    /// Exposed for CLI tests that verify `configure_init_args` seeds the
    /// expected flags (e.g. that `-progname` is always present after boot).
    ///
    /// Returns a read guard wrapping `Arc<InitArgs>`; callers dereference
    /// through it as `&InitArgs` via double deref coercion (guard -> Arc ->
    /// InitArgs). Callers that need a slot-long snapshot should `Arc::clone`
    /// from the guard and drop the guard immediately.
    pub fn init_args(
        &self,
    ) -> std::sync::RwLockReadGuard<'_, std::sync::Arc<dreamvm_interp::InitArgs>> {
        self.env
            .init_args
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Access the per-VM persistent-term store.
    ///
    /// Test code uses this to call `dreamvm_persistent_term::diag_get` and
    /// `dreamvm_persistent_term::reset_for_test` without going through the interpreter.
    pub fn persistent_term_table(&self) -> &PtTable {
        &self.env.persistent_term_table
    }

    /// Publish the host's dynamic node mode through OTP's persistent-term key.
    ///
    /// `erts_internal:dynamic_node_name/{0,1}` are preloaded BEAM functions.
    /// Host startup and shutdown use this same key instead of a second flag.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn set_dynamic_node_name_key(
        &self,
        enabled: bool,
    ) -> Result<(), DynamicNodeNameKeyError> {
        let module = self
            .atom_table()
            .intern("erts_internal")
            .map_err(|_| DynamicNodeNameKeyError::AtomAdmission)?;
        let name = self
            .atom_table()
            .intern("dynamic_node_name")
            .map_err(|_| DynamicNodeNameKeyError::AtomAdmission)?;
        let build_key = || {
            self.kernel
                .state()
                .term_domain_lease()
                .build_trap_return_tuple2_atoms(&module, &name)
                .map_err(|_| DynamicNodeNameKeyError::KeyBuild)?
                .into_owned()
                .map_err(|_| DynamicNodeNameKeyError::KeyBuild)
        };
        if enabled {
            self.persistent_term_table()
                .put(
                    build_key()?,
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("true")),
                )
                .map_err(|_| DynamicNodeNameKeyError::Put)
        } else {
            let current = self
                .persistent_term_table()
                .lookup(build_key()?)
                .map_err(|_| DynamicNodeNameKeyError::Lookup)?;
            // The pinned BEAM body retains an explicitly stored `false` and
            // erases the key only when its getter observes a non-false value.
            if current.as_ref().is_none_or(|value| {
                value
                    .as_portable_atom()
                    .is_some_and(|atom| atom.as_str() == "false")
            }) {
                return Ok(());
            }
            self.persistent_term_table()
                .erase(build_key()?)
                .map(|_| ())
                .map_err(|_| DynamicNodeNameKeyError::Erase)
        }
    }

    /// Access the runtime code search path.
    ///
    /// The daemon/`Vm` boot path sets this from the resolved code-path
    /// precedence (`-pa` / `-pz` / `ERL_LIBS` / `dream.toml [code]` / `.boot {path}`) so
    /// on-demand loads can resolve `<module>.beam` on disk. The `code:*` BIFs
    /// (`get_path`, `add_path*`) also operate on it.
    pub fn code_path_mut(&self) -> RwLockWriteGuard<'_, CodePath> {
        self.env
            .code_path
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Read-only access to the runtime code search path.
    pub fn code_path(&self) -> RwLockReadGuard<'_, CodePath> {
        self.env
            .code_path
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Locked access to the runtime code-server registry.
    ///
    /// Runtime observations may borrow through the guard. Initial VM assembly
    /// also uses it to publish the callable record before the new scheduler is
    /// exposed to execution.
    pub fn code_server(&self) -> MutexGuard<'_, CodeServer> {
        self.env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// VM-local Rustler resource-finalizer domain.
    #[doc(hidden)]
    pub fn native_resource_domain(&self) -> Arc<dreamvm_resources::NativeResourceDomain> {
        Arc::clone(&self.native_resource_domain)
    }

    fn drain_native_resource_finalizers(&mut self) -> usize {
        let domain = Arc::clone(&self.native_resource_domain);
        let mut callback_env = SchedulerResourceCallbackEnv {
            kernel: &mut self.kernel,
            _scope: std::marker::PhantomData,
        };
        domain.drain_finalizers(&mut callback_env, NATIVE_RESOURCE_FINALIZER_BATCH)
    }

    /// This scheduler's one-based identity.
    ///
    /// This is the source of truth for
    /// `erlang:system_info(scheduler_id)`.
    pub fn scheduler_id(&self) -> SchedulerId {
        self.id
    }

    /// The current online-scheduler count (`erlang:system_info(schedulers_online)`),
    /// the mutable cell `erlang:system_flag(schedulers_online, M)` writes.
    ///
    /// Boots equal to the fixed total (`schedulers_online == schedulers`); a
    /// `system_flag(schedulers_online, M)` reduces or raises it within
    /// `1..=schedulers`. The count is an observable topology and future-placement
    /// input; pinned owners still run complete local slots. Clamped to `>= 1`
    /// (the primary is always online).
    pub fn online_scheduler_count(&self) -> usize {
        self.env
            .vm_registries
            .online_schedulers
            .load(std::sync::atomic::Ordering::Relaxed)
            .max(1)
    }

    /// Whether this scheduler has any runnable process on its run queue.
    ///
    /// The public view of the Store's run-lane membership. In the selected
    /// profile it also remains true while bounded native continuation or
    /// HostOp-cutoff work owns the next scheduler turn.
    pub fn has_runnable_work(&self) -> bool {
        let runnable =
            self.kernel.has_runnable_resident() || self.has_runnable_on_load_terminal_effect();
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            runnable
                || self.io.pending_selected_native_apply_result_head.is_some()
                || self.io.pending_selected_apply_mfa.is_some()
                || self.io.pending_selected_native_apply_fun.is_some()
                || self.kernel.selected_host_op_cutoff_active()
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        runnable
    }

    /// Whether this scheduler is currently online per `schedulers_online`.
    ///
    /// Schedulers `1..=schedulers_online` are reported online. A scheduler whose
    /// id exceeds the count is reported offline but, under pinned residency,
    /// still owns and drives its complete local event loop. The primary
    /// (`id == 1`) is always online (`online >= 1`).
    pub fn is_online(&self) -> bool {
        (self.id.get() as usize) <= self.online_scheduler_count()
    }

    /// Activate the complete hidden native-entry inventory for this VM.
    ///
    /// Grouping by canonical module gives every native MFA one stable function
    /// entry while retaining no per-call raw module. Each portable image passes
    /// through the exact CodeServer reservation, term-lease preparation, and
    /// private direct completion sequence before the immutable Environment
    /// catalog becomes visible.
    fn install_native_entry_catalog(&mut self) {
        let inventory = self.env.bifs.native_mfa_inventory();
        let mut grouped = std::collections::BTreeMap::<erly_symbols::Atom, Vec<Mfa>>::new();
        for mfa in inventory {
            grouped.entry(mfa.module.clone()).or_default().push(mfa);
        }

        let entry_count = grouped.values().map(Vec::len).sum();
        let mut activated_entries = Vec::with_capacity(entry_count);
        for (module_name, mfas) in grouped {
            let portable = Arc::new(
                DreamModule::native_entry_module(&module_name, mfas.clone())
                    .expect("the canonical native inventory builds one portable module"),
            );
            #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
            let activated = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .activate_default_direct(portable)
                .expect("the fixed native-entry module activates in its VM");
            #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
            let activated = self.activate_hidden_module(portable);
            for mfa in mfas {
                let entry_ip = activated
                    .module()
                    .resolve_function(&mfa.function, mfa.arity)
                    .expect("the grouped native module contains every inventory entry");
                activated_entries.push((mfa, Arc::clone(&activated), entry_ip));
            }
        }

        self.env.install_native_entries(activated_entries);
    }

    /// Reserve, activate, and privately complete one hidden portable module.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    fn activate_hidden_module(
        &mut self,
        module: Arc<DreamModule>,
    ) -> Arc<ActivatedExecutionModule> {
        let info = module.loaded_info();
        let mut claim = {
            let mut code_server = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            code_server
                .reserve_module_activation(module, info, None)
                .unwrap_or_else(|error| {
                    panic!("hidden module activation reservation failed: {error}")
                })
        };

        if let Err(prepare_error) =
            claim.prepare_activation(self.kernel.state().term_domain_lease())
        {
            let abort = {
                let mut code_server = self
                    .env
                    .code_server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                code_server.abort_module_activation(&mut claim)
            };
            drop(claim);
            if let Err(abort_error) = abort {
                panic!(
                    "hidden module activation failed ({prepare_error}) and its exact abort was rejected: {abort_error}"
                );
            }
            panic!("hidden module activation failed: {prepare_error}");
        }

        let candidate = claim
            .into_prepared()
            .expect("a prepared hidden module claim is allocation-complete");
        let completed = {
            let mut code_server = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            code_server.complete_activated_direct(candidate)
        };
        completed.unwrap_or_else(|rejection| {
            panic!(
                "the exact hidden module activation must complete: {}",
                rejection.error()
            )
        })
    }

    /// Access the port table for opening ports.
    ///
    /// Callers that open ports (e.g. `erlang:open_port/2` BIF) receive a
    /// `&mut PortTable` here. The scheduler is the sole owner and closes
    /// ports automatically when their owner process exits.
    pub fn port_table_mut(&mut self) -> &mut PortTable {
        &mut self.io.port_table
    }

    /// Stage a complete portable batch without publishing callable current or
    /// scheduler dispatch state.
    #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
    fn stage_portable_module_batch(
        &mut self,
        modules: Vec<Arc<DreamModule>>,
    ) -> Result<Vec<StagedModuleToken>, PortableModuleBatchActivationError> {
        let mut candidates = Vec::new();
        candidates
            .try_reserve_exact(modules.len())
            .map_err(|_| PortableModuleBatchActivationError::Storage)?;
        for module in modules {
            let info = module.loaded_info();
            candidates.push((module, info, None));
        }
        self.env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stage_modules_atomically(candidates)
            .map_err(|source| PortableModuleBatchActivationError::Staging { source })
    }

    /// Stage a complete selected portable batch without publishing callable
    /// current or scheduler dispatch state.
    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    fn stage_portable_module_batch(
        &mut self,
        modules: Vec<Arc<DreamModule>>,
    ) -> Result<Vec<StagedModuleToken>, PortableModuleBatchActivationError> {
        let mut candidates = Vec::new();
        candidates
            .try_reserve_exact(modules.len())
            .map_err(|_| PortableModuleBatchActivationError::Storage)?;
        for module in modules {
            let info = module.loaded_info();
            candidates.push((module, info, None));
        }

        let claim = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reserve_module_activation_batch(candidates)
            .map_err(
                |rejection| PortableModuleBatchActivationError::BatchReservation {
                    source: rejection.failure().clone(),
                },
            )?;
        let activated = match claim.prepare_all(self.kernel.state().term_domain_lease()) {
            Ok(activated) => activated,
            Err(rejection) => {
                let (preparation, mut batch) = rejection.into_failure_and_batch();
                let abort = self
                    .env
                    .code_server
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .abort_module_activation_batch(&mut batch);
                drop(batch);
                return match abort {
                    Ok(()) => Err(PortableModuleBatchActivationError::BatchPreparation {
                        source: preparation,
                    }),
                    Err(abort) => Err(PortableModuleBatchActivationError::BatchPreparationAbort {
                        preparation,
                        abort,
                    }),
                };
            }
        };
        let staged = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stage_activated_batch(activated.into_prepared());
        staged.map_err(
            |rejection| PortableModuleBatchActivationError::BatchCompletion {
                source: rejection.error().clone(),
            },
        )
    }

    /// Activate and publish one complete portable scheduler-seed batch.
    ///
    /// Every portable owner is consumed as preactivation input. Strict import
    /// and exact-VM validation cover the full activated cohort. Callable
    /// current and the dispatch successor are both prepared before the
    /// allocation-free joined commit publishes them with the same exact
    /// owners. The returned snapshot is the snapshot installed by that commit,
    /// so callers cannot execute through a parallel table.
    #[doc(hidden)]
    pub fn activate_portable_module_batch(
        &mut self,
        modules: Vec<Arc<DreamModule>>,
    ) -> Result<ModuleDispatchSnapshot, PortableModuleBatchActivationError> {
        for (position, module) in modules.iter().enumerate() {
            if modules[..position]
                .iter()
                .any(|earlier| earlier.module_name() == module.module_name())
            {
                return Err(PortableModuleBatchActivationError::DuplicateModule {
                    module: module.module_name().clone(),
                });
            }
        }

        if modules.is_empty() {
            return Ok(self.acquire_current_dispatch_snapshot());
        }

        let mut pending = Vec::new();
        pending
            .try_reserve_exact(modules.len())
            .map_err(|_| PortableModuleBatchActivationError::Storage)?;
        let tokens = self.stage_portable_module_batch(modules)?;
        let mut server = self
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for token in &tokens {
            pending.push(
                server
                    .acquire_pending_for_on_load(token)
                    .expect("the exact staged portable token retains its pending owner"),
            );
        }

        if let Err(error) = pending.iter().try_for_each(|module| {
            self.validate_module_vm(module)?;
            self.validate_module_registration(module)?;
            Ok::<(), SchedulerModuleRegistrationError>(())
        }) {
            for token in tokens {
                server
                    .abort_staged_module(token)
                    .expect("prepublication validation retains every exact staged token");
            }
            drop(server);
            drop(pending);
            return Err(error.into());
        }

        let prepared_callable = server
            .prepare_staged_modules_for_publication(tokens)
            .map_err(|source| PortableModuleBatchActivationError::CallablePublication { source })?;
        let prepared_registration =
            match self.env.modules.prepare_registration_batch(&pending, true) {
                Ok(prepared) => prepared,
                Err(crate::module_registry::ModuleRegistrationBatchPreparationError::Foreign(
                    error,
                )) => {
                    drop(prepared_callable);
                    drop(server);
                    drop(pending);
                    return Err(SchedulerModuleRegistrationError::from(error).into());
                }
                Err(crate::module_registry::ModuleRegistrationBatchPreparationError::Storage) => {
                    drop(prepared_callable);
                    drop(server);
                    drop(pending);
                    return Err(PortableModuleBatchActivationError::Storage);
                }
            };

        let _ = prepared_callable.commit_and_seal();
        for pending_owner in &pending {
            let current = server
                .acquire_current_for_dispatch(pending_owner.module().module_name())
                .expect("the joined CodeServer commit installs every staged portable owner");
            assert!(
                Arc::ptr_eq(pending_owner, &current),
                "the callable and dispatch publications retain one exact owner",
            );
        }
        let snapshot = prepared_registration.commit();
        drop(server);
        Ok(snapshot.dispatch)
    }

    /// Lower and publish the complete boot-time ERTS preloaded cohort.
    ///
    /// This method is intentionally narrower than an eager `ensure_loaded`
    /// surface. The CLI supplies the validated, sorted ERTS source cohort
    /// before any BEAM process exists. The scheduler lowers every member with
    /// its exact frozen BIF table before mutating the code server, marks every
    /// name preloaded and sticky, then delegates to the ordinary joined batch
    /// transaction so callable current and dispatch retain identical owners.
    /// No loaded filename is supplied, so code queries retain the atom
    /// `preloaded` rather than exposing the host or archive source path.
    ///
    /// # Errors
    ///
    /// Returns the exact lowering, preloaded-registration, or joined batch
    /// activation failure. Runtime setup treats every failure as fatal before
    /// admitting BEAM execution.
    #[doc(hidden)]
    pub fn activate_preloaded_module_batch(
        &mut self,
        modules: Vec<dreamvm_loader::ModuleRepr>,
    ) -> Result<ModuleDispatchSnapshot, PreloadedModuleBatchActivationError> {
        let mut portable = Vec::new();
        portable
            .try_reserve_exact(modules.len())
            .map_err(|_| PortableModuleBatchActivationError::Storage)?;
        for module in modules {
            let module_name = module.name.clone();
            let module =
                dreamvm_ir::lower(&module, self.env.bifs.bif_table.as_ref()).map_err(|source| {
                    PreloadedModuleBatchActivationError::Lower {
                        module: module_name,
                        source,
                    }
                })?;
            portable.push(Arc::new(module));
        }

        {
            let mut server = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for module in &portable {
                let module_name = module.module_name().clone();
                server
                    .register_preloaded(module_name.clone())
                    .map_err(|retry| PreloadedModuleBatchActivationError::Registration {
                        module: module_name,
                        retry,
                    })?;
            }
        }

        self.activate_portable_module_batch(portable)
            .map_err(PreloadedModuleBatchActivationError::from)
    }

    /// Activate and publish one portable module, returning its registry owner.
    ///
    /// This single-module convenience entry delegates to the same atomic batch
    /// transaction used by facade assembly. The returned owner comes from the
    /// exact committed dispatch snapshot and is never raw preactivation input.
    #[doc(hidden)]
    pub fn activate_portable_module(
        &mut self,
        module: Arc<DreamModule>,
    ) -> Result<Arc<ActivatedExecutionModule>, PortableModuleBatchActivationError> {
        let portable_name = module.module_name().clone();
        let snapshot = self.activate_portable_module_batch(vec![module])?;
        let name = self
            .env
            .atom_table
            .existing(portable_name.as_str())
            .expect("portable activation admits the canonical module atom");
        Ok(snapshot
            .get(&name)
            .expect("the committed single-module batch appears in its registry snapshot")
            .clone())
    }

    /// Activate, commit, and publish the complete embedded support batch.
    fn install_initial_support_modules(&mut self, modules: Vec<Arc<DreamModule>>) {
        self.activate_portable_module_batch(modules)
            .unwrap_or_else(|error| panic!("embedded support publication rejected: {error}"));
    }

    /// Publish one already activated callable generation into dispatch.
    ///
    /// The CodeServer activation transaction must already own and commit this
    /// exact generation. Transactional runtime loading uses the private mirror
    /// path when the successful code-index flip already published ETF state.
    ///
    /// Strict native-import validation runs before the dispatch and ETF
    /// mirrors publish it.
    pub fn register_module(&mut self, module: Arc<ActivatedExecutionModule>) {
        if let Err(error) = self.try_register_module(module) {
            tracing::error!(error = %error, "module registration rejected");
        }
    }

    /// Register an activated module after revalidating this VM's linked imports.
    /// Strict mode returns structured context and leaves dispatch unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`SchedulerModuleRegistrationError::StrictImport`], wrapping
    /// [`dreamvm_nif::imports::StrictImportViolation`], when this VM runs with
    /// strict native-import validation on (the default) and `module`'s exports
    /// leave one or more Rust-native imports linked against it without a
    /// matching `module:function/arity`; the dispatch table is not swapped.
    /// With strict validation off, a native-import violation is logged rather
    /// than returned. [`Self::register_module`] logs a rejection for its
    /// infallible caller.
    pub fn try_register_module(
        &mut self,
        module: Arc<ActivatedExecutionModule>,
    ) -> Result<(), SchedulerModuleRegistrationError> {
        self.validate_module_vm(&module)?;
        self.validate_module_registration(&module)?;
        self.publish_module_registration(module, true)?;
        Ok(())
    }

    fn validate_module_vm(
        &self,
        activated: &ActivatedExecutionModule,
    ) -> Result<(), crate::module_registry::ForeignDispatchModule> {
        activated
            .belongs_to_vm(self.vm_identity_domain())
            .then_some(())
            .ok_or_else(|| crate::module_registry::ForeignDispatchModule {
                module: activated.module().module_name().clone(),
            })
    }

    fn validate_module_registration(
        &self,
        activated: &ActivatedExecutionModule,
    ) -> Result<(), dreamvm_nif::imports::StrictImportViolation> {
        let module = activated.module();
        let module_name = module.module_name().as_str();
        let missing =
            self.env
                .native_imports
                .validate_module_reload(module_name, |_, function, arity| {
                    if module
                        .metadata
                        .exports
                        .iter()
                        .any(|(export, export_arity)| {
                            module
                                .atom(*export)
                                .expect("an export belongs to its module atom image")
                                .as_str()
                                == function
                                && *export_arity == arity
                        })
                    {
                        dreamvm_nif::imports::ImportTargetStatus::Ok
                    } else {
                        dreamvm_nif::imports::ImportTargetStatus::MissingExport
                    }
                })?;
        if !missing.is_empty() {
            let targets = missing
                .iter()
                .map(|reg| format!("{}:{}/{}", reg.module, reg.function, reg.arity))
                .collect::<Vec<_>>()
                .join(", ");
            tracing::warn!(
                module = module_name,
                targets,
                "loaded module breaks native imports"
            );
        }
        Ok(())
    }

    fn publish_module_registration(
        &self,
        module: Arc<ActivatedExecutionModule>,
        publish_etf_entries: bool,
    ) -> Result<(), crate::module_registry::ForeignDispatchModule> {
        self.env.modules.register(module, publish_etf_entries)?;
        Ok(())
    }

    #[cfg(test)]
    fn publish_module_registration_batch(
        &self,
        modules: Vec<Arc<ActivatedExecutionModule>>,
    ) -> Result<(), SchedulerModuleRegistrationError> {
        for module in &modules {
            self.validate_module_vm(module)?;
            self.validate_module_registration(module)?;
        }
        self.env.modules.register_batch(modules, true)?;
        Ok(())
    }

    /// Drop `module` from the cross-module dispatch table (mirror of
    /// [`Self::register_module`]).
    ///
    /// Drained at slot end from `ProcessBifCtx::deleted_modules`, which a
    /// `code:delete/1` that removed a module's current code generation populated.
    /// Removing it here makes the next cross-module call to it miss and
    /// re-trigger the auto-load hook, so the fresh (e.g. consolidated) `.beam`
    /// loads into both the code server and this table -- matching OTP, where a
    /// deleted module's current code is gone and the next call re-loads it. See
    /// `ModuleRegistry::remove` for the in-flight-snapshot / live-frame safety
    /// argument.
    pub fn unregister_module(&mut self, module: &AtomIndex) {
        self.env.modules.remove(module);
    }

    /// Acquire the exact current execution owner for one dispatchable module.
    #[doc(hidden)]
    pub fn acquire_current_dispatch_module(
        &self,
        module: &AtomIndex,
    ) -> Option<Arc<ActivatedExecutionModule>> {
        self.env.modules.acquire_current_dispatch(module)
    }

    fn acquire_current_dispatch_snapshot(&self) -> ModuleDispatchSnapshot {
        self.env
            .modules
            .acquire_current_dispatch_snapshot()
            .dispatch
    }

    /// Whether the named module is currently dispatchable.
    pub fn is_module_dispatchable(&self, module: &AtomIndex) -> bool {
        self.env.modules.contains(module)
    }

    /// Observe one current module without acquiring execution authority.
    pub fn observe_current_module<R>(
        &self,
        module: &AtomIndex,
        observe: impl FnOnce(Option<&DreamModule>) -> R,
    ) -> R {
        self.env.modules.observe_current(module, observe)
    }

    /// Report whether `module:function/arity` is currently callable.
    ///
    /// `Some(true)` means the target is a native BIF or an exported function in
    /// a loaded module. `Some(false)` means the module is loaded but does not
    /// export the target. `None` means the module has not been loaded yet.
    ///
    /// This is the read-only composition seam used by boot-time native-import
    /// validation. It deliberately follows the scheduler's complete dispatch
    /// surface rather than consulting only the bytecode module table: an import
    /// of `erlang:self/0`, `ets:lookup/2`, or another native target is callable
    /// even though no ordinary `DreamModule` owns that implementation.
    pub fn export_status(&self, module: &str, function: &str, arity: u32) -> Option<bool> {
        let module_atom = erly_symbols::Atom::from_utf8(module.as_bytes()).ok()?;
        let function_atom = erly_symbols::Atom::from_utf8(function.as_bytes()).ok()?;
        if self
            .env
            .native_entry(&module_atom, &function_atom, arity)
            .is_some()
        {
            return Some(true);
        }

        let module_index = self.env.atom_table.existing(module);
        if let Some(exported) = module_index.and_then(|module_index| {
            self.observe_current_module(&module_index, |image| {
                image.map(|image| {
                    if image.metadata.exports.is_empty() {
                        image.functions.iter().any(|f| {
                            image
                                .atom(f.name)
                                .is_some_and(|name| name.as_str() == function && f.arity == arity)
                        })
                    } else {
                        image.metadata.exports.iter().any(|(f, a)| {
                            image
                                .atom(*f)
                                .is_some_and(|name| name.as_str() == function && *a == arity)
                        })
                    }
                })
            })
        }) {
            return Some(exported);
        }

        let module_atom = erly_symbols::Atom::from_utf8(module.as_bytes()).ok()?;
        self.code_server().is_loaded(&module_atom).then_some(false)
    }

    /// Render a one-line-per-process snapshot of every live process in the
    /// scheduler: `pid=N [name=...] status=... module=... ip=N mbox=N`.
    ///
    /// Iter 36 wedge diagnostic: when [`BootExecutor::run`] hits the
    /// "run queue drained while target still alive" path, the previous
    /// error gave no information about *why* every process parked. With
    /// this snapshot the wedge reason names each parked process by pid,
    /// status (Running / Waiting / ...), current module, IP, and mailbox
    /// depth -- enough to grep the disasm and find the parked instruction.
    ///
    /// The module shown is the **currently-executing** module
    /// (`process.dispatch_module`), not necessarily the process's original
    /// entry module. The
    /// lazy `process.module` snapshot is the entry module only and was
    /// misleading on wedge paths after a process entered another module.
    ///
    /// Registered names from `ProcessState` are shown when present so
    /// `logger_server`, `code_server`, `kernel_sup` etc. are named without
    /// having to grep the disasm.
    ///
    /// The scheduler's internal placeholder pid has no BEAM task by design and
    /// is flagged
    /// `[internal-placeholder]` rather than shown as `Runnable module=<no-task>`,
    /// which read as "stuck runnable process" but is the placeholder's
    /// permanent state.
    ///
    /// `kind` names the execution owner, not just "does this resident hold a
    /// task": `native` for a Rust host, `fiber` for a native coroutine,
    /// `placeholder` for the internal helper, `task` for a BEAM process. Only
    /// the last of those is supposed to own an interpreter task, so
    /// `kind=task module=<no-task>` now means a genuine anomaly instead of
    /// being how every non-BEAM process rendered. A process with no task falls
    /// back to its initial call, which for a native host is
    /// `dreamvm_native:<type>/0` and therefore says WHICH host is parked.
    ///
    /// `mbox` counts FOLDED messages only, so two classes of pending work are
    /// reported alongside it and would otherwise be invisible: `sigs` for
    /// queued signals (`InboxEntry::Signal`, which `Inbox::message_len`
    /// excludes and `Inbox::peek_all` skips) and `staged` for messages still in
    /// the cross-scheduler staging buffer. Both are omitted when zero, so a
    /// bare `mbox=0` is an honest "nothing pending" rather than an unmeasured
    /// one -- a wedge report that says a process has nothing to do while it
    /// holds an unprocessed exit signal sends the reader after the wrong
    /// waiter.
    ///
    /// The caller must hold the stopped scheduler exclusively. Resident facts
    /// become owned values before task rendering begins, so the live
    /// diagnostic never joins raw resident and execution authority.
    /// The default representation captures the broad owned
    /// [`dreamvm_process::ResidentInfoSnapshot`] needed for mailbox previews.
    /// The selected representation uses its existing scalar-only
    /// [`dreamvm_bif_traits::ProcessSummary`]. It reports exact queue depth and
    /// pending-work counts but does not detach arbitrary message graphs merely
    /// for a terminal diagnostic.
    ///
    /// Resident and Task snapshots are by-pid scans, cost O(n_processes), and
    /// are only emitted on the wedge path.
    pub fn render_process_snapshot(&mut self) -> String {
        use std::fmt::Write;
        let mut out = String::from("live processes:\n");
        // Execution-owner facts, captured before the resident bind takes the
        // table's mutable borrow. A process whose owner is a Rust host or a
        // native fiber has no BEAM task by construction; without these sets the
        // renderer's only question is "is there a task?" and every such process
        // is reported as a BEAM process whose module went missing.
        let native_host_pids = self.kernel.rust_host_pids();
        let fiber_pids = self.kernel.fiber_pids();
        let mut snapshots = self.kernel.with_resident_ops(|residents| {
            residents
                .resident_pids()
                .into_iter()
                .map(|listed_pid| {
                    let resident_pid = residents.resident_pid(&listed_pid);
                    let name = resident_pid
                        .as_ref()
                        .and_then(|pid| residents.name_of_pid(pid))
                        .map(|name| name.atom().as_str().to_owned());
                    // The resident observation reports the FOLDED mailbox only:
                    // `Inbox::message_len` excludes `InboxEntry::Signal` and
                    // `Inbox::peek_all` skips them, and neither sees the
                    // cross-scheduler staging buffer. The summary carries both,
                    // so a wedge on a process holding pending work never
                    // renders as an idle process with an empty mailbox.
                    let summary = residents.process_summary(&listed_pid);
                    let pending_signals = summary
                        .as_ref()
                        .map_or(0, |summary| summary.pending_signal_count);
                    let pending_messages = summary
                        .as_ref()
                        .map_or(0, |summary| summary.pending_message_count);
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let info = residents.resident_info(&listed_pid);
                    #[cfg(not(feature = "term-heap-kernel-migration"))]
                    let (status, mailbox_len, messages, initial_call) = info.map_or_else(
                        || ("<gone>".to_string(), 0, Vec::new(), None),
                        |snapshot| {
                            (
                                format!("{:?}", snapshot.status),
                                snapshot.message_queue_len,
                                snapshot
                                    .messages
                                    .into_iter()
                                    .map(|message| format!("{message}"))
                                    .collect(),
                                snapshot.initial_call.map(|(module, function, arity)| {
                                    (
                                        module.atom().as_str().to_owned(),
                                        function.atom().as_str().to_owned(),
                                        arity,
                                    )
                                }),
                            )
                        },
                    );
                    #[cfg(feature = "term-heap-kernel-migration")]
                    let (status, mailbox_len, messages, initial_call) =
                        summary.as_ref().map_or_else(
                            || ("<gone>".to_string(), 0, Vec::<String>::new(), None),
                            |snapshot| {
                                (
                                    wedge_status_name(snapshot.status).to_owned(),
                                    snapshot.message_queue_len,
                                    Vec::new(),
                                    snapshot.initial_call.as_ref().map(
                                        |(module, function, arity)| {
                                            (
                                                module.as_str().to_owned(),
                                                function.as_str().to_owned(),
                                                *arity,
                                            )
                                        },
                                    ),
                                )
                            },
                        );
                    ProcessSnapshotRow {
                        listed_pid,
                        resident_pid,
                        name,
                        status,
                        mailbox_len,
                        messages,
                        initial_call,
                        pending_signals,
                        staged_messages: pending_messages.saturating_sub(mailbox_len),
                    }
                })
                .collect::<Vec<_>>()
        });
        // Deterministic order so a wedge reproduction reads the same way
        // across runs.
        snapshots.sort_by_key(|row| row.listed_pid.id());
        let runtime_helper_pid = self.runtime_helper_pid.clone();
        for ProcessSnapshotRow {
            listed_pid: pid,
            resident_pid,
            name,
            status: status_str,
            mailbox_len,
            messages,
            initial_call,
            pending_signals,
            staged_messages,
        } in snapshots
        {
            let owner = resident_pid.as_ref().map_or(ExecutionOwner::Beam, |pid| {
                if native_host_pids.contains(pid) {
                    ExecutionOwner::NativeHost
                } else if fiber_pids.contains(pid) {
                    ExecutionOwner::Fiber
                } else {
                    ExecutionOwner::Beam
                }
            });
            let (module_name, ip, kind) = match resident_pid
                .as_ref()
                .filter(|_| owner == ExecutionOwner::Beam)
                .and_then(|pid| {
                    self.kernel
                        .with_beam_task(pid, |task| {
                            let owner = task.interp.current_dispatch_activated_module();
                            let module_name = match owner {
                                Some(owner) => {
                                    let module = owner.module();
                                    let name = owner.atom(module.name)?.atom().as_str();
                                    match module.function_at_ip(task.interp.ip) {
                                        Some(func) => format!(
                                            "{name}:{}/{}",
                                            owner.atom(func.name)?.atom().as_str(),
                                            func.arity
                                        ),
                                        None => name.to_owned(),
                                    }
                                }
                                None => "<no-module>".to_string(),
                            };
                            Some((module_name, task.interp.ip, "task"))
                        })
                        .flatten()
                }) {
                Some(location) => location,
                None => {
                    // No BEAM task. That is a DEFECT only for a process whose
                    // execution owner is supposed to be the interpreter; for a
                    // Rust host, a native fiber, and the scheduler's own
                    // placeholder it is the normal shape, and reporting it as
                    // `kind=task module=<no-task>` invented a missing module
                    // that was never there. Name the real owner, and fall back
                    // to the initial call -- for a native host that is
                    // `dreamvm_native:<type>/0`, which says WHICH host.
                    let label = initial_call.as_ref().map_or_else(
                        || "<no-task>".to_string(),
                        |(module, function, arity)| format!("{module}:{function}/{arity}"),
                    );
                    match owner {
                        ExecutionOwner::NativeHost => (label, 0, "native"),
                        ExecutionOwner::Fiber => (label, 0, "fiber"),
                        ExecutionOwner::Beam if pid == runtime_helper_pid => {
                            ("<internal-placeholder>".to_string(), 0, "placeholder")
                        }
                        ExecutionOwner::Beam => (label, 0, "task"),
                    }
                }
            };
            // `mbox` counts FOLDED messages. Two other classes of pending work
            // are invisible to it, and a wedge report that omits them tells the
            // reader this process has nothing to do when it does: queued
            // signals (`InboxEntry::Signal`, which `message_len` excludes and
            // `peek_all` skips) and messages still in the cross-scheduler
            // staging buffer. Both are elided when zero, so their absence is
            // the honest "nothing pending" rather than "not measured".
            let pending = match (pending_signals, staged_messages) {
                (0, 0) => String::new(),
                (sigs, 0) => format!(" sigs={sigs}"),
                (0, staged) => format!(" staged={staged}"),
                (sigs, staged) => format!(" sigs={sigs} staged={staged}"),
            };
            let _ = match name {
                Some(n) => writeln!(
                    out,
                    "  pid={pid_id} name={n} kind={kind} status={status_str} module={module_name} ip={ip} mbox={mailbox_len}{pending}",
                    pid_id = pid.id()
                ),
                None => writeln!(
                    out,
                    "  pid={pid_id} kind={kind} status={status_str} module={module_name} ip={ip} mbox={mailbox_len}{pending}",
                    pid_id = pid.id()
                ),
            };
            // The caller chain, nearest frame first. Which function parked is
            // rarely the whole answer -- `gen_server:loop/7` is the same park
            // for every server on the node, and only its callers say which
            // request it is serving. Capped so a deep recursion cannot bury the
            // rest of the snapshot.
            if let Some(callers) = resident_pid
                .as_ref()
                .filter(|_| owner == ExecutionOwner::Beam)
                .and_then(|pid| self.kernel.with_beam_task(pid, Self::render_caller_frames))
                && !callers.is_empty()
            {
                let _ = writeln!(out, "      callers={callers}");
            }
            // Preview mailbox contents: a parked process with an
            // unmatched message tells us *why* it's parked (selective
            // receive whose mailbox holds a `{'EXIT', ...}` from a
            // crashed link means the link partner died). Cap each
            // rendered term so a giant state record doesn't blow the
            // panic message length out.
            if mailbox_len > 0 {
                for (i, msg) in messages.into_iter().enumerate() {
                    let rendered = msg;
                    // Cap at 2KB per message: long enough for a 6-8 frame
                    // stacktrace with `[{ip, N}]` slots; short enough that
                    // a panic body with a few wedged processes stays
                    // readable.
                    let preview = if rendered.len() > 2048 {
                        format!(
                            "{}...<{} bytes truncated>",
                            &rendered[..2048],
                            rendered.len() - 2048
                        )
                    } else {
                        rendered
                    };
                    let _ = writeln!(out, "      msg[{i}]={preview}");
                }
            }
        }
        out
    }

    /// The caller chain of one parked task, nearest frame first, as
    /// `module:function/arity` entries separated by ` <- `.
    ///
    /// Frames carry a return IP and, for a cross-module call, the module that
    /// owns it; an intra-module frame inherits the module of the nearest frame
    /// below it, which is how the dispatch loop itself resolves a `Return`.
    fn render_caller_frames(task: &crate::task::Task<LatencyPolicy>) -> String {
        /// Enough frames to identify the request a generic server is serving
        /// without letting a deep recursion bury the rest of the snapshot.
        const MAX_FRAMES: usize = 8;
        let mut module = task.interp.current_dispatch_activated_module();
        let mut frames = Vec::new();
        for frame in task.interp.call_stack.iter().rev() {
            if frames.len() == MAX_FRAMES {
                frames.push("...".to_owned());
                break;
            }
            if frame.return_activated_module().is_some() {
                module = frame.return_activated_module();
            }
            let Some(owner) = module else {
                frames.push("<no-module>".to_owned());
                continue;
            };
            let portable = owner.module();
            let Some(name) = owner.atom(portable.name).map(|atom| atom.atom().as_str()) else {
                frames.push("<invalid-module-atom>".to_owned());
                continue;
            };
            frames.push(match portable.function_at_ip(frame.return_ip) {
                Some(func) => match owner.atom(func.name) {
                    Some(function) => {
                        format!("{name}:{}/{}", function.atom().as_str(), func.arity)
                    }
                    None => "<invalid-function-atom>".to_owned(),
                },
                None => name.to_owned(),
            });
        }
        frames.join(" <- ")
    }

    /// Whether any process is parked on an in-flight blocking-I/O BIF trap (K1).
    ///
    /// The node drive loop consults this to distinguish a genuinely idle node
    /// (all processes parked, nothing pending -> block on the next event) from
    /// one merely awaiting async I/O (a trap in flight -> keep interleaving
    /// reductions with the tokio reactor so the trap result is drained promptly).
    ///
    /// Identified by `TrapWaiting` status AND a non-`None` `pending_trap` field.
    /// O(n_processes) but called once per idle drive loop iteration, not per
    /// process slot.
    pub fn has_pending_traps(&self) -> bool {
        let mut parked = false;
        self.kernel.visit_residents(|process| {
            parked |=
                process.status == ProcessStatus::TrapWaiting && process.pending_trap.is_some();
        });
        parked
    }

    /// Whether a parked trap is currently eligible for a scheduler poll.
    ///
    /// Ordinary async traps remain published while their future is pending.
    /// Fibers are different: after one readiness check they leave the
    /// publication set until a mailbox or timer event can satisfy their park.
    /// Drive loops use this method for their busy/idle decision so an idle
    /// fiber does not prevent the scheduler from parking. Use
    /// [`Self::has_pending_traps`] when the question is whether any trap exists,
    /// irrespective of current readiness.
    pub fn has_pollable_traps(&self) -> bool {
        self.kernel.has_pending_trap_candidates()
    }

    /// How long until this scheduler's nearest live timer is due.
    ///
    /// `None` means no timer is armed. `Some(Duration::ZERO)` means a timer is
    /// already due. Runtime owners use this to bound an external wait, such as
    /// a distribution socket read, by the same deadline the scheduler's own
    /// idle park observes.
    ///
    /// The calculation reads this scheduler's VM-local virtual clock when the
    /// test capability has enabled it. It therefore remains correct when the
    /// caller is between scheduler slots and the clock is not installed in the
    /// current thread-local timer context.
    pub fn time_until_next_timer(&mut self) -> Option<Duration> {
        let deadline = self.kernel.next_scheduler_deadline()?;
        let virtual_clock = &self.env.vm_registries.virtual_clock;
        let now = if virtual_clock.is_enabled() {
            u64::try_from(virtual_clock.mono_ns().max(0) / 1_000_000).unwrap_or(u64::MAX)
        } else {
            dreamvm_timer::now_ms()
        };
        Some(Duration::from_millis(deadline.saturating_sub(now)))
    }

    /// Borrow this scheduler's per-type timing and reduction ledger for native
    /// driver work.
    ///
    /// A diagnostic read seam. Empty when no native driver is installed.
    /// `dreamvm:native_info` projects these measurements to BEAM code.
    pub fn drive_ledger(&self) -> &crate::drive_ledger::DriveLedger {
        &self.drive_ledger
    }

    /// Snapshot this scheduler's ordinary running-process GC root composition.
    ///
    /// Counters are scheduler-local plain integers. Runtime owners merge
    /// sibling snapshots only after joining or otherwise stopping every worker.
    /// Hibernate and taskless collections belong to separate collection paths
    /// and are intentionally excluded.
    #[cfg(feature = "test-observability")]
    pub fn running_process_gc_root_observation(
        &self,
    ) -> crate::gc_root_observation::RunningProcessGcRootSnapshot {
        self.gc_root_observation.snapshot()
    }

    /// Take and reset this stopped scheduler's running-process GC root counters.
    #[cfg(feature = "test-observability")]
    pub fn take_running_process_gc_root_observation(
        &mut self,
    ) -> crate::gc_root_observation::RunningProcessGcRootSnapshot {
        self.gc_root_observation.take()
    }

    /// Snapshot this stopped scheduler's work counters.
    ///
    /// Counters are scheduler-local plain integers. Runtime owners merge
    /// sibling snapshots only after joining or otherwise stopping every worker.
    #[cfg(feature = "test-observability")]
    pub fn scheduler_work_observation(&self) -> crate::work_observation::SchedulerWorkSnapshot {
        self.work_observation.snapshot()
    }

    /// Take and reset this stopped scheduler's work counters.
    #[cfg(feature = "test-observability")]
    pub fn take_scheduler_work_observation(
        &mut self,
    ) -> crate::work_observation::SchedulerWorkSnapshot {
        self.work_observation.take()
    }

    /// Snapshot this stopped scheduler's physical authority-boundary work.
    ///
    /// This combines scheduler-owned routing and register-boundary counters
    /// with the Store-owned run-lane membership authority.
    #[cfg(feature = "test-observability")]
    pub fn scheduler_authority_observation(
        &self,
    ) -> crate::authority_observation::SchedulerAuthoritySnapshot {
        let mut snapshot = self.authority_observation.snapshot();
        snapshot.merge_wake_membership(self.kernel.resident_wake_observation());
        snapshot
    }

    /// Take and reset this stopped scheduler's physical authority counters.
    #[cfg(feature = "test-observability")]
    pub fn take_scheduler_authority_observation(
        &mut self,
    ) -> crate::authority_observation::SchedulerAuthoritySnapshot {
        let mut snapshot = self.authority_observation.take();
        snapshot.merge_wake_membership(self.kernel.take_resident_wake_observation());
        snapshot
    }

    /// Snapshot the stopped resident owner's lookup, activity, and wake posts.
    #[cfg(feature = "test-observability")]
    pub fn process_authority_observation(
        &self,
    ) -> dreamvm_process::authority_observation::ProcessAuthoritySnapshot {
        self.kernel.resident_authority_observation()
    }

    /// Take and reset the stopped resident owner's physical authority counters.
    #[cfg(feature = "test-observability")]
    pub fn take_process_authority_observation(
        &mut self,
    ) -> dreamvm_process::authority_observation::ProcessAuthoritySnapshot {
        self.kernel.take_resident_authority_observation()
    }

    /// Snapshot this stopped scheduler's message-path counters.
    #[cfg(feature = "test-observability")]
    pub fn message_observation(&self) -> dreamvm_process::message_observation::MessageSnapshot {
        self.kernel.resident_message_observation()
    }

    /// Snapshot shared source activity advances after every sibling stops.
    ///
    /// The tracker includes resident and host-operation routes. Read it
    /// once at the VM boundary and do not merge one snapshot per scheduler.
    #[cfg(feature = "test-observability")]
    pub fn cross_scheduler_activity_observation(
        &self,
    ) -> Option<dreamvm_resources::cross_sched::CrossSchedulerActivitySnapshot> {
        self.kernel.state().cross_scheduler_activity_observation()
    }

    /// Take shared source activity advances after every sibling stops.
    #[cfg(feature = "test-observability")]
    pub fn take_cross_scheduler_activity_observation(
        &self,
    ) -> Option<dreamvm_resources::cross_sched::CrossSchedulerActivitySnapshot> {
        self.kernel
            .state()
            .take_cross_scheduler_activity_observation()
    }

    /// Snapshot the VM-shared static-placement override after every sibling stops.
    ///
    /// The directory is shared, so read this once at the VM boundary. Do not
    /// merge one snapshot per scheduler.
    #[cfg(feature = "test-observability")]
    pub fn migration_override_observation(
        &self,
    ) -> dreamvm_resources::cross_sched::MigrationOverrideSnapshot {
        self.env.migration_override.observation()
    }

    /// Take and reset the VM-shared override counters after every sibling stops.
    #[cfg(feature = "test-observability")]
    pub fn take_migration_override_observation(
        &self,
    ) -> dreamvm_resources::cross_sched::MigrationOverrideSnapshot {
        self.env.migration_override.take_observation()
    }

    /// Snapshot this stopped scheduler's trap-result ownership counters.
    #[cfg(feature = "test-observability")]
    pub fn trap_result_ownership_observation(
        &self,
    ) -> crate::trap_result_observation::TrapResultOwnershipSnapshot {
        self.trap_result_observation.snapshot()
    }

    /// Clone the VM-local explicit code-service observer.
    ///
    /// Runtime owners retain this handle until every scheduler and service
    /// worker has stopped, then consume one shared snapshot rather than one
    /// snapshot per scheduler.
    #[cfg(feature = "test-observability")]
    pub fn code_service_observation(
        &self,
    ) -> Arc<dreamvm_interp::code_service_observation::CodeServiceObservation> {
        Arc::clone(&self.env.code_service_observation)
    }

    /// Take and reset this stopped scheduler's trap-result ownership counters.
    #[cfg(feature = "test-observability")]
    pub fn take_trap_result_ownership_observation(
        &mut self,
    ) -> crate::trap_result_observation::TrapResultOwnershipSnapshot {
        self.trap_result_observation.take()
    }

    /// Borrow the VM services that do not require resident authority.
    #[doc(hidden)]
    pub fn process_services(&self) -> &dreamvm_process::ProcessServices {
        &self.kernel.services
    }

    /// Count the VM's live aliases without exposing resident state.
    ///
    /// The host runtime samples this scalar while proving quiescence and
    /// cancellation cleanup. It is the BEAM scheduler counterpart of the
    /// native-only kernel observation with the same name.
    #[doc(hidden)]
    #[must_use]
    pub fn channel_alias_count_for_runtime_observation(&self) -> usize {
        self.kernel.channel_alias_count_for_runtime_observation()
    }

    /// Run one storage-independent resident operation for an integration test.
    ///
    /// This is test instrumentation, not runtime resident authority. The
    /// callback is the same scoped [`dreamvm_process::ResidentOps`] binding
    /// used by production consumers, so no backend, resident body, task, or
    /// queue borrow can escape the call.
    #[doc(hidden)]
    pub fn test_with_resident_ops<R>(
        &mut self,
        run: impl for<'scope> FnOnce(&mut dreamvm_process::ResidentOps<'scope>) -> R,
    ) -> R {
        self.claim_test_resident_home();
        self.kernel.with_resident_ops(run)
    }

    /// Claim the current thread before compiled test instrumentation mutates
    /// the resident graph. Tests may assemble and move an unclaimed scheduler,
    /// but their first resident operation commits it to the operating thread
    /// just like a production run entry.
    fn claim_test_resident_home(&mut self) {
        self.kernel
            .claim_resident_home()
            .expect("test resident operations run on the scheduler home thread");
    }

    /// Inspect one resident's process state for an integration test.
    ///
    /// The higher-ranked callback cannot return a borrow. It sees only the
    /// [`dreamvm_process::Process`], never its execution payload or queue
    /// membership.
    #[doc(hidden)]
    pub fn test_with_resident<R>(
        &self,
        pid: &DreamPid,
        inspect: impl for<'scope> FnOnce(&'scope dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.kernel.with_resident(pid, inspect)
    }

    /// Observe whether one selected BEAM task retains a resident yielding BIF.
    ///
    /// This scalar test projection exposes neither the interpreter nor task
    /// authority.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_has_resident_yielding_bif(&self, pid: &DreamPid) -> bool {
        self.kernel.test_has_resident_yielding_bif(pid)
    }

    /// Project selected process-exit trace messages without exporting terms.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_selected_exit_trace_observations(
        &mut self,
        pid: &DreamPid,
    ) -> Vec<SelectedExitTraceObservation> {
        self.claim_test_resident_home();
        self.kernel.selected_exit_trace_observations(pid)
    }

    /// Mutate non-scheduling process state for an integration test.
    ///
    /// The store verifies that status and priority still imply the original
    /// membership. Tests that intentionally change either must use
    /// [`Self::test_with_resident_mut_rescheduled`].
    #[doc(hidden)]
    pub fn test_with_resident_mut_preserving_membership<R>(
        &mut self,
        pid: &DreamPid,
        update: impl for<'scope> FnOnce(&'scope mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.claim_test_resident_home();
        self.kernel.with_resident_mut(pid, update)
    }

    /// Set one resident's save-calls depth without exposing Task authority.
    ///
    /// This test instrument changes only process tracing state, so it preserves
    /// the resident's run-lane membership.
    #[doc(hidden)]
    pub fn test_set_save_calls_depth(&mut self, pid: &DreamPid, depth: Option<usize>) -> bool {
        self.claim_test_resident_home();
        self.kernel
            .with_resident_mut(pid, |process| process.flags.save_calls_depth = depth)
            .is_some()
    }

    /// Mutate process state and derive its resulting membership for a test.
    ///
    /// This remains a scoped Process-only projection. The resident store
    /// restores the exact body to the lane or parked state implied by the
    /// status left by `update`.
    #[doc(hidden)]
    pub fn test_with_resident_mut_rescheduled<R>(
        &mut self,
        pid: &DreamPid,
        update: impl for<'scope> FnOnce(&'scope mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.claim_test_resident_home();
        self.kernel.with_rescheduled_resident_mut(pid, update)
    }

    /// Admit one parked taskless resident for an integration-test fixture.
    #[doc(hidden)]
    pub fn test_admit_resident(&mut self, opts: SpawnOpts) -> DreamPid {
        self.kernel.spawn_resident(opts)
    }

    /// Try to admit one parked taskless resident for a limit test.
    #[doc(hidden)]
    pub fn try_test_admit_resident(
        &mut self,
        opts: SpawnOpts,
    ) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
        self.kernel.try_spawn_resident(opts)
    }

    /// Whether this scheduler owns the exact resident named by `pid`.
    #[doc(hidden)]
    pub fn test_contains_resident(&self, pid: &DreamPid) -> bool {
        self.kernel.contains_resident(pid)
    }

    /// Snapshot the resident pids owned by this scheduler for a test.
    #[doc(hidden)]
    pub fn test_resident_pids(&self) -> Vec<DreamPid> {
        self.kernel.resident_pids()
    }

    /// Count every resident owned by this scheduler for a test.
    #[doc(hidden)]
    pub fn test_resident_count(&self) -> usize {
        self.kernel.resident_count()
    }

    /// Snapshot wake nominations without consuming the production queue.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[doc(hidden)]
    pub fn test_pending_wakeup_nominations(&self) -> Vec<DreamPid> {
        self.kernel.pending_wakeup_nominations().to_vec()
    }

    /// Expire due process timers through the production state owner for a test.
    #[doc(hidden)]
    pub fn test_expire_timers(&mut self, now: u64) -> usize {
        self.claim_test_resident_home();
        self.kernel.expire_timers(now)
    }

    /// Arm one resident receive timer through the production owner operation.
    #[doc(hidden)]
    pub fn test_arm_receive_timer(&mut self, pid: &DreamPid, deadline: u64, resume_ip: usize) {
        self.claim_test_resident_home();
        self.kernel.arm_receive_timer(pid, deadline, resume_ip);
    }

    /// Admit one parentless BEAM resident in its published PendingSpawn phase.
    ///
    /// This test instrument uses the production boundary admission and returns
    /// no process-state or resident-store authority.
    #[doc(hidden)]
    pub fn test_admit_pending_beam(
        &mut self,
        opts: SpawnOpts,
        intent: dreamvm_process::SpawnIntent,
    ) -> Result<DreamPid, dreamvm_process::SpawnLimitError> {
        self.kernel.test_admit_pending_beam(opts, intent)
    }

    /// Resolve one immutable route observation for an integration test.
    ///
    /// The owned observation may become stale immediately and cannot mutate
    /// the shared PID directory.
    #[doc(hidden)]
    pub fn test_resolve_resident_route(
        &self,
        pid: &DreamPid,
    ) -> Result<dreamvm_process::ResolvedPidRoute, dreamvm_process::PidMigrationError> {
        self.kernel.test_resolve_resident_route(pid)
    }

    /// Copy the directory generation of one currently published resident.
    ///
    /// This scalar test observation remains available in a single-scheduler
    /// fixture where cross-scheduler route resolution is intentionally absent.
    #[doc(hidden)]
    pub fn test_resident_generation(
        &self,
        pid: &DreamPid,
    ) -> Option<dreamvm_process::DirectoryGeneration> {
        self.kernel.test_resident_generation(pid)
    }

    /// Fail the next selected owner-exit monitor-tag reservation before its
    /// resident close is published.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_force_next_selected_owner_exit_monitor_tag_reservation_failure(&self) {
        self.kernel
            .test_force_next_selected_owner_exit_monitor_tag_reservation_failure();
    }

    /// Whether the current scheduler thread still holds the injected failure.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    #[must_use]
    pub fn test_selected_owner_exit_monitor_tag_reservation_failure_pending(&self) -> bool {
        self.kernel
            .test_selected_owner_exit_monitor_tag_reservation_failure_pending()
    }

    /// Issue one native-child request from an exact resident for a test.
    ///
    /// The scheduler withdraws the caller and binds its generation-backed
    /// current-resident identity only for this operation. No resident, Store,
    /// or PID-directory authority escapes the call.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn test_request_native_spawn(
        &mut self,
        caller: &DreamPid,
        ty: &str,
        init_args: dreamvm_term::OffHeapTerm,
        name: Option<erly_symbols::Atom>,
    ) -> Result<dreamvm_bif_traits::NativeSpawnFuture, dreamvm_bif_traits::NativeSpawnError> {
        self.kernel
            .test_request_native_spawn(caller, ty, init_args, name)
    }

    /// Install one channel alias in this scheduler owner's alias registry.
    ///
    /// This test instrument consumes the owned sender and exposes neither the
    /// shared registry nor resident-state authority.
    #[doc(hidden)]
    pub fn test_insert_channel_alias(
        &mut self,
        alias: DreamRef,
        sender: dreamvm_process::CompletionSender,
    ) -> bool {
        self.kernel.state_mut().insert_channel_alias(alias, sender)
    }

    /// Remove one exact channel alias from this scheduler owner's registry.
    ///
    /// Returning the owned sender preserves the production cancellation and
    /// remote-demonitor cleanup performed by `ProcessState` without lending
    /// the registry itself.
    #[doc(hidden)]
    pub fn test_take_channel_alias(
        &mut self,
        alias: &DreamRef,
    ) -> Option<dreamvm_process::CompletionSender> {
        self.kernel.state_mut().take_channel_alias(alias)
    }

    /// Route one owned typed signal through the production sibling router.
    ///
    /// This test instrument exposes the routing result, not the outbox or PID
    /// directory that selected it.
    #[doc(hidden)]
    pub fn test_try_route_cross_sched(&self, signal: CrossSchedSignal) -> bool {
        self.kernel.try_route_cross_sched(signal)
    }

    /// Bind one owned child-spawn lane to an exact resident generation.
    ///
    /// The resulting capability revalidates its retained generation on every
    /// send. This test instrument exposes neither the directory nor the local
    /// key used to construct that capability.
    #[doc(hidden)]
    pub fn test_child_spawner_for(&self, parent: &DreamPid) -> Option<ResidentChildSpawner> {
        let parent = self.kernel.resident_pid(parent)?;
        let parent_key = dreamvm_process::LocalPidKey::validated(
            self.kernel.state().identity_domain(),
            &parent,
        )?;
        let directory = self.kernel.state().pid_directory_handle();
        let generation = directory.directory_generation(&parent)?;
        Some(ResidentChildSpawner::new(
            self.kernel.spawn_child_sender(),
            parent,
            parent_key,
            generation,
            directory,
        ))
    }

    /// Drain the exact published trap-candidate index once for a test.
    ///
    /// This delegates to the production owner operation and returns only its
    /// owned PID batch, preserving the one-shot publication semantics.
    #[doc(hidden)]
    pub fn test_take_pending_trap_pids(&mut self) -> Vec<DreamPid> {
        self.claim_test_resident_home();
        self.kernel.pids_with_pending_traps()
    }

    /// Whether a real selected BEAM trap retains its exact direct ProcessBIF
    /// continuation while parked.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    #[must_use]
    pub fn test_has_parked_direct_process_bif_trap(&self, pid: &DreamPid) -> bool {
        self.kernel.test_has_parked_direct_process_bif_trap(pid)
    }

    /// Observe the root count, remaining reductions, and parked materializer
    /// of one callback-complete counters terminal.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_selected_once_terminal_observation(
        &mut self,
        pid: &DreamPid,
    ) -> Option<(usize, i32, bool)> {
        self.claim_test_resident_home();
        self.kernel.test_selected_once_terminal_observation(pid)
    }

    /// Observe the rooted offender retained by a map-size badmap retry.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_selected_map_size_badmap_observation(
        &mut self,
        pid: &DreamPid,
    ) -> Option<(usize, bool)> {
        self.claim_test_resident_home();
        self.kernel.test_selected_map_size_badmap_observation(pid)
    }

    /// Observe only scalar heap state for one selected resident.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_selected_process_heap_observation(
        &mut self,
        pid: &DreamPid,
    ) -> Option<dreamvm_process::ProcessHeapObservation> {
        self.claim_test_resident_home();
        self.kernel.test_selected_process_heap_observation(pid)
    }

    /// Make the next committed RegionSet-replacing process term build report
    /// an old-owner retirement incident.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_arm_process_region_term_build_retirement_incident(&mut self) {
        self.claim_test_resident_home();
        dreamvm_gc::test_arm_process_region_term_build_retirement_incident();
    }

    /// Refuse the next valid direct-port call before it arms continuation
    /// credit.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_arm_direct_port_call_refusal(&mut self) {
        self.claim_test_resident_home();
        dreamvm_interp::test_arm_direct_port_call_refusal();
    }

    /// Take selected resident-build retirement reports on this test thread.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_take_selected_resident_build_retirement_reports() -> usize {
        crate::process_kernel::ProcessKernel::test_take_selected_resident_build_retirement_reports()
    }

    /// Force one callback-complete counters terminal to repark before
    /// destination settlement.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_force_selected_once_terminal_settlement_retry_after(&mut self, skips: u8) {
        self.claim_test_resident_home();
        ProcessKernel::test_force_selected_once_terminal_settlement_retry_after(skips);
    }

    /// Refuse one fully prepared map-size badmap terminal before publication.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_force_next_map_size_badmap_prepublication_refusal(&mut self) {
        self.claim_test_resident_home();
        ProcessKernel::test_force_next_map_size_badmap_prepublication_refusal();
    }

    /// Take map-size badmap settlement attempts on this test thread.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_take_map_size_badmap_attempts() -> usize {
        ProcessKernel::test_take_map_size_badmap_attempts()
    }

    /// Refuse one fully prepared crypto private-NIF error before publication.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_force_next_crypto_hash_nif_error_refusal(&mut self) {
        self.claim_test_resident_home();
        ProcessKernel::test_force_next_crypto_hash_nif_error_refusal();
    }

    /// Take crypto private-NIF error destination attempts on this test thread.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_take_crypto_hash_nif_error_attempts() -> usize {
        ProcessKernel::test_take_crypto_hash_nif_error_attempts()
    }

    /// Refuse one fully prepared selected `prim_file:list_dir/1` terminal
    /// before warning or return publication.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_force_next_prim_file_list_dir_prepublication_refusal(&mut self) {
        self.claim_test_resident_home();
        ProcessKernel::test_force_next_prim_file_list_dir_prepublication_refusal();
    }

    /// Take list-directory destination attempts and committed warnings from
    /// the current scheduler test thread.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_take_prim_file_list_dir_resume_observation(&mut self) -> (usize, usize) {
        self.claim_test_resident_home();
        ProcessKernel::test_take_prim_file_list_dir_resume_observation()
    }

    /// Refuse one fully prepared selected mailbox-await terminal before its
    /// receive trace, mailbox removal, cleanup, or return publication.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_force_next_selected_mailbox_await_prepublication_refusal(&mut self) {
        self.claim_test_resident_home();
        ProcessKernel::test_force_next_selected_mailbox_await_prepublication_refusal();
    }

    /// Take selected mailbox-await terminal attempts and committed returns
    /// from the current scheduler test thread.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_take_selected_mailbox_await_terminal_observation(&mut self) -> (usize, usize) {
        self.claim_test_resident_home();
        ProcessKernel::test_take_selected_mailbox_await_terminal_observation()
    }

    /// Observe the selected node-up retry cursor, retained FIFO depth, and
    /// whether the named Rust host incorrectly acquired an Action.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_selected_nodeup_rust_host_retry_observation(
        &self,
        target: &DreamPid,
    ) -> (
        Option<(erly_symbols::NodeName, Option<DreamPid>)>,
        usize,
        bool,
    ) {
        let pending = self
            .io
            .pending_selected_nodeup
            .as_ref()
            .map(|pending| (pending.node.clone(), pending.net_kernel.clone()));
        (
            pending,
            self.io.dist_inbox_rx.depth(),
            self.kernel.test_resident_has_pending_action(target),
        )
    }

    /// Exercise the lower recovering trap-seat transaction without arming an
    /// interpreter continuation. Real fixture tests cover the paired lane.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_install_pending_direct_process_bif_trap(
        &mut self,
        pid: &DreamPid,
        future: dreamvm_process::TrapFuture,
    ) -> Result<(), dreamvm_process::TrapFuture> {
        self.claim_test_resident_home();
        self.kernel
            .test_install_pending_direct_process_bif_trap(pid, future)
    }

    /// Borrow resident-independent process state during stopped scheduler-set
    /// assembly.
    pub(crate) fn process_state(&self) -> &dreamvm_process::ProcessState {
        self.kernel.state()
    }

    /// Mutably borrow resident-independent process state during stopped
    /// scheduler-set assembly.
    pub(crate) fn process_state_mut(&mut self) -> &mut dreamvm_process::ProcessState {
        self.kernel.state_mut()
    }

    /// Publish initial routes for every resident that predates sibling wiring.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn publish_initial_resident_routes(&mut self, home: usize) {
        let directory = self.kernel.state.pid_directory_handle();
        for (pid, generation, producer) in self.kernel.residents.stopped_resident_routes() {
            let directory_route = directory
                .prepare_initial_route(&pid, generation, home, producer)
                .expect("scheduler assembly preflights one exact directory route");
            let resident_route = self
                .kernel
                .residents
                .install_initial_route(&pid, generation, home)
                .expect("scheduler assembly updates the same exact resident route");
            directory_route.publish();
            resident_route.commit();
        }
    }

    /// Publish selected arrival-cell routes without eagerly installing ingress.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn publish_initial_resident_routes(&mut self, home: usize) {
        let directory = self.kernel.state.pid_directory_handle();
        for (pid, generation) in self.kernel.residents.stopped_resident_routes() {
            let directory_route = directory
                .prepare_initial_route(&pid, generation, home)
                .expect("scheduler assembly preflights one exact directory route");
            let resident_route = self
                .kernel
                .residents
                .install_initial_route(&pid, generation, home)
                .expect("scheduler assembly updates the same exact resident route");
            directory_route.publish();
            resident_route.commit();
        }
    }

    pub(crate) fn resident_pids(&self) -> Vec<DreamPid> {
        self.kernel.resident_pids()
    }

    pub(crate) fn has_trap_waiting_resident(&self) -> bool {
        self.kernel.resident_pids().into_iter().any(|pid| {
            self.kernel
                .with_resident(&pid, |process| process.status == ProcessStatus::TrapWaiting)
                .unwrap_or(false)
        })
    }

    pub(crate) fn sibling_may_compute_for(&self, pid: &DreamPid) -> bool {
        self.kernel.state().has_cross_sched_outbox() && self.kernel.contains_resident(pid)
    }

    pub(crate) fn next_process_timer_deadline(&mut self) -> Option<u64> {
        self.kernel.next_scheduler_deadline()
    }

    pub(crate) fn recoverable_stuck_waiters(&self) -> Vec<DreamPid> {
        self.kernel
            .resident_pids()
            .into_iter()
            .filter(|pid| {
                self.kernel
                    .with_resident(pid, |process| {
                        process.wake_eligible() && !process.inbox.message_is_empty()
                    })
                    .unwrap_or(false)
            })
            .collect()
    }

    pub(crate) fn queue_resident_wakeup(&mut self, pid: DreamPid) {
        self.kernel.with_rescheduled_resident_mut(&pid, |process| {
            if process.wake_eligible() {
                process.status = ProcessStatus::Runnable;
            }
        });
    }

    /// Capture one owned resident identity for boot-time native validation.
    ///
    /// Resident iteration deliberately ends Store authority before the host
    /// runtime borrows atom or ETS state.
    #[doc(hidden)]
    pub fn native_registration_validation_caller(&mut self) -> Option<DreamPid> {
        self.kernel
            .with_resident_ops(|residents| residents.resident_pids().into_iter().next())
    }

    /// Borrow the identity domain shared by every component of this VM.
    #[doc(hidden)]
    pub fn vm_identity_domain(&self) -> &dreamvm_term::VmIdentityDomain {
        self.kernel.services.identity_domain()
    }

    /// Capture a VM-scoped resource owner for a live process homed on this
    /// scheduler.
    #[doc(hidden)]
    pub fn capture_resource_owner(
        &self,
        pid: &DreamPid,
    ) -> Option<dreamvm_resources::ResourceOwner> {
        self.kernel.capture_resource_owner(pid)
    }

    /// Roll back a process home whose off-scheduler body could not be
    /// launched after its pid was installed.
    #[doc(hidden)]
    pub fn reap_failed_process_home_spawn(&mut self, pid: &DreamPid) {
        let _capacity_release_wake_guard = self.process_capacity_release_wake_guard();
        self.kernel.reap_failed_process_home_spawn(pid);
    }

    /// Terminate a process through the scheduler's complete lifecycle policy.
    ///
    /// Runtime adapters use this hidden seam instead of naming resident
    /// storage, which would skip ports, ETS, resources, application policy,
    /// exit tracing, and the composite close tail.
    #[doc(hidden)]
    pub fn terminate_process(&mut self, pid: &DreamPid, reason: ExitReason) {
        if pid
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return;
        }
        self.terminate_process_immediately(pid, reason);
    }

    /// Reap a hosted-service reservation whose drive task never started.
    #[doc(hidden)]
    pub fn reap_failed_hosted_service_start(&mut self, pid: &DreamPid) {
        if pid
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return;
        }
        let _capacity_release_wake_guard = self.process_capacity_release_wake_guard();
        // A native child can be seated on a non-default static home before
        // its drive task starts. Terminal prevalidation must succeed before
        // its routing row disappears; the kernel then removes that optional
        // row before the common halt walk and composite close.
        self.kernel.reap_failed_hosted_service_start_with_placement(
            pid,
            Some(&self.env.migration_override),
        );
    }

    /// Set this VM's process-admission limit.
    ///
    /// Runtime configuration uses this state operation rather than borrowing
    /// the current resident-storage backend.
    pub fn set_max_processes(&self, limit: u32) {
        if self.kernel.state().set_max_processes(limit) {
            self.notify_process_capacity_epoch();
        }
    }

    /// Return this VM's process-admission limit.
    pub fn max_processes(&self) -> u32 {
        self.kernel.state().max_processes()
    }

    /// Set the maximum number of tables admitted by this VM's ETS owner.
    pub fn set_max_ets_tables(&self, limit: u32) {
        self.env.resident_ets_registry.set_max_tables(limit);
    }

    /// Return the maximum number of tables admitted by this VM's ETS owner.
    pub fn max_ets_tables(&self) -> u32 {
        self.env.resident_ets_registry.max_tables()
    }

    /// Drain pending `DOP_MONITOR_P_EXIT(noproc)` replies.
    ///
    /// The scheduler's distribution service calls this after each BEAM batch,
    /// then routes each [`NoprocReply`] through
    /// `DreamNode::send_monitor_p_exit_noproc` to send the wire-level reply
    /// back to the peer.
    ///
    /// Returns an empty `Vec` between iterations. A worker publishes the batch
    /// to the primary connection owner through its ordered distribution FIFO.
    pub fn take_pending_dist_replies(&mut self) -> Vec<NoprocReply> {
        std::mem::take(&mut self.io.pending_dist_replies)
    }

    /// Borrow this scheduler's outbound distribution outbox.
    ///
    /// A node driver claims parked outbound signals through this seam once per
    /// drive turn. See [`DistOutbox`] for why the categories are claimed
    /// separately rather than as one batch.
    pub fn dist_outbox(&mut self) -> DistOutbox<'_> {
        DistOutbox {
            kernel: &mut self.kernel,
        }
    }

    /// Observe outbound sends still parked on this scheduler.
    ///
    /// A read, not a claim: the auto-connect step reads the targets a turn is
    /// about to route so a send to a cold node brings its connection up in the
    /// same cycle, and the routing step still claims the same records.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn pending_dist_sends(&self) -> &[PendingDistSend] {
        self.kernel.state().pending_dist_sends()
    }

    /// Observe selected canonical owned distribution sends before claim.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn pending_dist_sends(&self) -> &[PendingOwnedDistSend] {
        self.kernel.state().pending_owned_dist_sends()
    }

    /// Whether the exact VM-local channel alias is still live.
    ///
    /// Visible reference fields are not authority: a reference from another
    /// VM identity domain cannot address this VM's channel registry, however
    /// identical its fields look.
    pub fn has_channel_alias(&self, alias: &DreamRef) -> bool {
        self.kernel.state().has_channel_alias(alias)
    }

    /// Claim peers whose next abandoned distributed-spawn relationship could
    /// not fit in the VM cleanup registry and therefore need their connection
    /// torn down.
    ///
    /// The quarantine itself stays armed until node-down cleanup releases it;
    /// this claims only the edge-triggered notification.
    pub fn take_dist_spawn_cleanup_quarantines(&self) -> Vec<erly_symbols::NodeName> {
        self.kernel.state().take_dist_spawn_cleanup_quarantines()
    }

    /// Snapshot peers held disconnected until every scheduler has applied
    /// their node-down.
    pub fn dist_spawn_cleanup_quarantined_peers(&self) -> Vec<erly_symbols::NodeName> {
        self.kernel.state().dist_spawn_cleanup_quarantined_peers()
    }

    /// Whether `node` must stay disconnected until node-down cleanup lands.
    pub fn dist_spawn_cleanup_peer_quarantined(&self, node: &erly_symbols::NodeName) -> bool {
        self.kernel
            .state()
            .dist_spawn_cleanup_peer_quarantined(node)
    }

    /// Whether one process homed on this scheduler is alive.
    ///
    /// A resident read, so it answers `false` for a pid this scheduler does
    /// not hold as well as for one that is exiting or exited. A driver uses it
    /// to skip work whose owner died between parking the record and the drive
    /// turn that would route it.
    ///
    /// This reads the status flag directly, as `erlang:link/1` and
    /// `erlang:monitor/2` do. It is not the `erlang:is_process_alive/1`
    /// answer, which additionally honours an undrained fatal exit signal.
    pub fn is_alive(&self, pid: &DreamPid) -> bool {
        self.kernel.is_alive(pid)
    }

    /// Deliver `{nodedown, Node}` to every process that armed
    /// `erlang:monitor_node(Node, true)`, and disarm those watches.
    ///
    /// Returns the number of messages delivered: a process that armed the
    /// watch N times receives N messages, matching OTP's
    /// `erl_proc_sig_queue.c::convert_to_nodedown_messages`.
    ///
    /// Distinct from the `monitor_nodes` subscriber fan-out, which survives
    /// nodedown and carries an Info term.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn fire_node_monitors(&mut self, node: &erly_symbols::Atom) -> usize {
        self.kernel.fire_node_monitors(node)
    }

    /// Register `name` for a process homed on this scheduler.
    ///
    /// The registry is node-global, so this is the same admission
    /// `erlang:register/2` performs, including its observed-liveness check.
    ///
    /// # Errors
    ///
    /// Returns [`NameRegError`] when the name or the process already holds a
    /// registration, or when the process is not observably alive.
    pub fn register_name(&mut self, name: AtomIndex, pid: DreamPid) -> Result<(), NameRegError> {
        self.kernel
            .with_resident_ops(|residents| residents.register_name(name, pid))
    }

    /// Clone the distribution-inbox sender.
    ///
    /// The distribution coordinator holds a clone for each connection. Each
    /// `push` on the returned sender
    /// enqueues a `DistEvent` for the scheduler to drain at the next
    /// [`Self::run_one`] slot entry via `Self::drain_dist_inbox`.
    ///
    /// Multiple clones may push concurrently; the backing `Arc<Mutex<Vec>>`
    /// keeps the inbox consistent.
    pub fn dist_inbox_sender(&self) -> DistInboxSender {
        self.io.dist_inbox_tx.clone()
    }

    /// Install the complete distribution-inbox shard set.
    pub(crate) fn install_dist_inbox_routes(&mut self, routes: crate::io::DistInboxRoutes) {
        self.io.dist_inbox_routes = Some(routes);
    }

    /// Return the distribution-inbox wake signal.
    ///
    /// The daemon's idle select awaits `notify.notified()` so it wakes
    /// immediately when the dist coordinator pushes events rather than
    /// blocking for the full 5-second safety-net timeout.
    ///
    /// The caller signals it by calling `notify.notify_one()` after a
    /// `poll_all` that pushed at least one event. `tokio::sync::Notify`
    /// stores a permit on `notify_one`, so a push that races the await
    /// arm still wakes the waiter on its next `.notified()` call.
    ///
    /// This lives in the scheduler rather than `dreamvm-resources` so the
    /// distribution inbox remains independent of the async runtime.
    pub fn dist_inbox_notify(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.io.dist_inbox_notify)
    }

    /// Return the active-mode socket-delivery wake signal.
    ///
    /// Mirrors [`Self::dist_inbox_notify`]: a socket reader task that pushes a
    /// [`dreamvm_resources::socket_delivery::SocketMessage`] fires the registered
    /// waker (installed by `Self::register_socket_delivery_waker`), which pokes
    /// this `Notify`. The daemon's idle-select and `park_for_io` await it so a
    /// scheduler parked idle drains the delivery within one loop trip instead of
    /// waiting out its bounded re-poll -- the active-mode delivery wakeup seam.
    ///
    /// `notify_one` stores a permit, so a push that races the await arm still
    /// wakes the waiter on its next `.notified()` call. Lives in the scheduler
    /// so `socket_delivery.rs` remains independent of the async runtime.
    pub fn socket_delivery_notify(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.io.socket_delivery_notify)
    }

    /// Install this scheduler's idle-wake poke into the per-VM socket-delivery
    /// registry, closing the reader-push to scheduler-drain wakeup seam.
    ///
    /// Called once at construction. The registry (per-VM, shared across the N
    /// scheduler threads) keeps a fan-out list of these pokes; a socket reader
    /// task fires every one after each push, so any parked scheduler wakes and
    /// drains the deliveries it owns (`drain_where`). At N>1 each sibling
    /// registers its own `socket_delivery_notify`, so a push wakes every parked
    /// sibling -- a spurious wake of a non-owner costs one idle re-poll trip,
    /// never a hang (the same conservative wakeup the cross-scheduler poke uses).
    ///
    /// The registry holds the poke type-erased (`Fn()`), so `dreamvm-resources`
    /// (layer 5) never names tokio, matching the other typed ingress lanes.
    fn register_socket_delivery_waker(&self) {
        let notify = Arc::clone(&self.io.socket_delivery_notify);
        self.env
            .socket_delivery_registry
            .register_waker(Arc::new(move || notify.notify_one()));
    }

    /// Wake this scheduler when a final session handle queues retirement.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn register_selected_trace_session_retirement_waker(&self) {
        let notify = Arc::clone(&self.io.socket_delivery_notify);
        self.env
            .vm_registries
            .register_selected_trace_session_retirement_waker(Arc::new(move || {
                notify.notify_one();
            }))
            .expect("scheduler construction reserves its trace retirement waker");
    }

    /// Clone the trusted native-host effect sender.
    ///
    /// A native host drive task constructs a
    /// [`dreamvm_node_substrate::DreamSubstrateTx`] around the returned
    /// sender, then pushes a [`dreamvm_node_substrate::HostOp`] for every
    /// state-mutating `NodeSubstrate` op. The scheduler drains them at slot
    /// entry via `drain_host_ops`, applying each through the owning kernel.
    ///
    /// Multiple clones may push concurrently; the backing `std::sync::mpsc`
    /// channel serialises them onto the single scheduler consumer. A successful
    /// push also pokes the scheduler's idle wake, because a host callback may
    /// finish after the scheduler has parked.
    pub fn host_op_sender(&self) -> dreamvm_node_substrate::HostOpSender {
        self.kernel.host_op_sender()
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn raw_host_op_sender(
        &self,
    ) -> std::sync::mpsc::Sender<dreamvm_node_substrate::HostOp> {
        self.kernel.raw_host_op_sender()
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn raw_host_op_sender(&self) -> dreamvm_node_substrate::HostOpSender {
        self.kernel.raw_host_op_sender()
    }

    pub(crate) fn quiescence_wake_handle(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.kernel.quiescence_wake_handle()
    }

    pub(crate) fn install_host_op_router(
        &mut self,
        home: usize,
        senders: Vec<RoutedHostOpSender>,
        notifies: Vec<Arc<tokio::sync::Notify>>,
        home_of: Arc<dyn Fn(&dreamvm_term::Pid) -> usize + Send + Sync>,
        activity: Arc<dreamvm_resources::CrossSchedulerActivity>,
        quiescence_wakes: Vec<Arc<std::sync::atomic::AtomicBool>>,
    ) {
        self.kernel.install_host_op_router(
            home,
            senders,
            notifies,
            home_of,
            activity,
            quiescence_wakes,
        );
    }

    /// Clone the runtime child-spawn request sender.
    ///
    /// A tokio-hosted supervisor's start / restart closure builds a
    /// [`SpawnChildRequest`] containing a factory and reply channel, then waits
    /// off the scheduler thread. The scheduler runs the factory under
    /// `&mut Scheduler` at a slot boundary. Unclaimed successful replies retain
    /// cleanup ownership and queue a reap request when dropped.
    pub fn spawn_child_sender(&self) -> crate::ChildRequestSender {
        self.kernel.spawn_child_sender()
    }

    /// Clone the bounded external-ingress `HostOp` sender.
    ///
    /// The bounded sibling of [`Self::host_op_sender`]. Hand this to an off-VM
    /// producer that should not grow VM memory without limit. Its operations use
    /// a bounded `tokio::sync::mpsc` lane, so a producer waits when the buffer is
    /// full instead of growing VM memory. Trusted first-party hosts keep the
    /// unbounded [`Self::host_op_sender`] lane. Both lanes are drained by the same
    /// `drain_host_ops` pass under the owning kernel, round-robined so neither
    /// starves. The bound is owned by the process kernel.
    ///
    /// Calling this activates the external-ingress lane. Until the first
    /// external sender is handed out the bounded lane is provably empty and the
    /// drain skips it for a single relaxed atomic load, so a first-party-only
    /// node pays nothing for the second lane.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn host_op_bounded_sender(
        &self,
    ) -> tokio::sync::mpsc::Sender<dreamvm_node_substrate::HostOp> {
        self.kernel.host_op_bounded_sender()
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    /// Clone the selected bounded external-ingress `HostOp` sender.
    ///
    /// Calling this activates the same kernel-owned ingress lane as the
    /// default sender above, while preserving selected move-only sources.
    pub fn host_op_bounded_sender(&self) -> dreamvm_node_substrate::SelectedBoundedHostOpSender {
        self.kernel.host_op_bounded_sender()
    }

    /// Clone the VM scope used to validate dormant dynamic-distribution wiring.
    ///
    /// Unlike [`Self::host_op_sender`] and [`Self::host_op_bounded_sender`],
    /// this accessor does not activate either host-ingress lane. The optional
    /// distribution bridge uses it while the VM is still dormant, then acquires
    /// its bounded quiescence-fence sender only when activation actually starts.
    #[doc(hidden)]
    #[must_use]
    pub fn dynamic_distribution_vm_scope(&self) -> dreamvm_node_substrate::ReplyScope {
        self.kernel.reply_scope()
    }

    /// Whether any host-ingress capability has activated this scheduler's
    /// external lane.
    ///
    /// This is a narrow assembly invariant probe for the dormant
    /// dynamic-distribution bridge. Application code should obtain the
    /// appropriate host handle instead of branching on this state.
    #[doc(hidden)]
    #[must_use]
    pub fn dynamic_distribution_external_ingress_is_active(&self) -> bool {
        self.kernel.external_ingress_is_active()
    }

    /// A [`NativeCallbackHandle`] for the native-callback-into-BEAM primitive: a
    /// native Rust operation (for example, the distribution coordinator or a
    /// socket operation) applies an Erlang fun/MFA on the VM and awaits the
    /// result.
    ///
    /// The native-facing counterpart to [`Self::host_op_sender`]: it queues a
    /// `HostOp::ApplyMfaNative` on the same channel but carries a one-shot result
    /// sink so a native caller with no device mailbox can receive the outcome.
    /// A consumer clones this at wiring time (as it clones `host_op_sender`) and
    /// hands it to the native op site. See `dreamvm-sched`'s `native_callback`
    /// module.
    pub fn native_callback_handle(&self) -> NativeCallbackHandle {
        NativeCallbackHandle::new(
            self.host_op_sender(),
            Arc::clone(&self.io.native_apply_pending),
            self.arc_atom_table(),
            Arc::clone(&self.io.native_apply_token),
        )
    }

    /// A `dreamvm_node_substrate::EvalHandle` for the off-VM `eval` primitive:
    /// a `Node`
    /// handle running `M:F(Args)` on a crash-isolated, BEAM-visible transient
    /// process and receiving a tagged return or raised exception through a
    /// channel alias.
    ///
    /// Unlike [`Self::native_callback_handle`] (an ON-slot BIF site, one-shot
    /// reply) this rides the BOUNDED external-ingress lane -- an off-VM producer
    /// is untrusted, so calling this latches that lane ON exactly as
    /// [`Self::host_op_bounded_sender`] does. The handle deposits its reply sender
    /// in the process kernel and the drain routes the reply through the alias
    /// registry (the same reply substrate
    /// `Node::call` uses). Clone it at wiring time and hand it to the `Node`.
    pub fn eval_handle(&self) -> dreamvm_node_substrate::EvalHandle {
        self.kernel.eval_handle()
    }

    pub(crate) fn try_eval_handle(&self) -> Option<dreamvm_node_substrate::EvalHandle> {
        self.kernel.try_eval_handle()
    }

    /// Number of transient off-VM eval runners awaiting completion.
    ///
    /// Runtime-boundary cancellation tests and diagnostics use this alongside
    /// the channel-alias registry count. It does not expose runner identities or
    /// mutable scheduler state.
    #[doc(hidden)]
    pub fn off_vm_eval_runner_count(&self) -> usize {
        self.io.eval_runners.len()
    }

    /// Number of off-VM reply senders waiting for the scheduler to accept
    /// their eval or call operation.
    ///
    /// Runtime-boundary cancellation tests use this to distinguish an ingress
    /// handoff leak from an already-registered channel alias.
    #[doc(hidden)]
    pub fn off_vm_eval_pending_count(&self) -> usize {
        self.kernel.off_vm_eval_pending_count()
    }

    /// Install this scheduler's native child-spawn capability.
    ///
    /// Runtime assembly supplies the concrete host adapter through this
    /// scheduler-owned boundary instead of reaching into resident storage.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn install_native_spawner(&mut self, spawner: Arc<dyn dreamvm_bif_traits::NativeSpawner>) {
        self.kernel.install_native_spawner(spawner);
    }

    /// Whether runtime assembly installed the native child-spawn capability.
    #[doc(hidden)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn has_native_spawner(&self) -> bool {
        self.kernel.state().native_spawner().is_some()
    }

    /// Admit one scheduler-owned root Rust host without exposing resident
    /// storage or a separate attachment-install phase.
    #[doc(hidden)]
    pub fn admit_root_rust_host<T: dreamvm_rust_process::RustProcess>(
        &mut self,
        process: T,
        config: crate::RootRustHostConfig,
    ) -> Result<DreamPid, crate::RootRustHostAdmissionError> {
        let placement_directory = Arc::clone(&self.env.migration_override);
        self.kernel.admit_root_rust_host_with_static_placement(
            process,
            config,
            &placement_directory,
        )
    }

    /// Install the scheduler-owned, nonresident file-device mailbox driver.
    ///
    /// The driver publishes reserved device mailboxes and drains their
    /// messages through a narrow context. It has no process identity and is not
    /// registered as a Rust host or resident execution attachment.
    ///
    /// # Panics
    ///
    /// Panics if this scheduler already owns a file-device service.
    #[doc(hidden)]
    pub fn install_file_device_service(
        &mut self,
        service: Box<dyn crate::FileDeviceServiceDriver>,
    ) {
        self.kernel.install_file_device_service(service);
    }

    /// Clone this scheduler's authoritative-read query sender.
    ///
    /// The request/reply mirror of [`Self::host_op_sender`]: a host needing an
    /// authoritative `is_process_alive` / `whereis` for an arbitrary pid/name
    /// (the global host) builds its
    /// [`dreamvm_node_substrate::DreamSubstrateTx`] with `with_query` around a
    /// clone of this sender, pushes a
    /// [`dreamvm_node_substrate::SubstrateQuery`] carrying a one-shot reply, and
    /// blocks on the reply. The scheduler answers it through scoped resident
    /// operations
    /// in `drain_substrate_queries`. Hosts that answer reads from their own
    /// snapshot (file / code / io) never clone this.
    pub fn substrate_query_sender(
        &self,
    ) -> std::sync::mpsc::Sender<dreamvm_node_substrate::SubstrateQuery> {
        self.kernel.substrate_query_sender()
    }

    pub(crate) fn install_substrate_query_router(
        &mut self,
        home: usize,
        senders: Vec<std::sync::mpsc::Sender<dreamvm_node_substrate::SubstrateQuery>>,
        notifies: Vec<Arc<tokio::sync::Notify>>,
    ) {
        self.kernel
            .install_substrate_query_router(home, senders, notifies);
    }

    /// Clone this scheduler's cross-scheduler inbox sender.
    ///
    /// A sibling holds the clone and pushes raw scheduler controls or
    /// compatibility records onto it. Staged process delivery uses
    /// [`Self::routed_pid_inbox_sender`] instead. This scheduler drains both
    /// lanes at slot entry.
    ///
    /// `SchedulerSet` collects these senders and wires every ProcessState
    /// outbox to the full sibling vector. A one-scheduler runtime installs no
    /// outbox, so this inbox remains empty.
    pub fn cross_sched_inbox_sender(
        &self,
    ) -> dreamvm_resources::cross_sched::Sender<dreamvm_resources::cross_sched::CrossSchedSignal>
    {
        self.io.sched_inbox_tx.clone()
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn trace_delivered_participant_sender(
        &self,
    ) -> dreamvm_resources::cross_sched::Sender<crate::io::SelectedTraceDeliveredParticipant> {
        self.io.trace_delivered_participant_sender()
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn install_trace_delivered_routes(
        &mut self,
        routes: Arc<[crate::io::SelectedTraceDeliveredRoute]>,
    ) {
        self.io.install_trace_delivered_routes(routes);
    }

    /// Delay this scheduler's next selected trace-barrier acknowledgement.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_delay_trace_delivered_participant_once(&mut self) {
        self.io.delay_trace_delivered_participant_once = true;
    }

    /// Refuse the next selected trace-barrier allocation on this scheduler.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_refuse_trace_delivered_allocation_once(&mut self) {
        self.io.refuse_trace_delivered_allocation_once = true;
    }

    /// Snapshot this scheduler's selected trace-barrier causal counts.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[doc(hidden)]
    pub fn test_trace_delivered_observation(&self) -> crate::io::SelectedTraceDeliveredObservation {
        self.io.trace_delivered_observation
    }

    /// Clone this scheduler's exact-route PID-control sender.
    #[doc(hidden)]
    pub fn routed_pid_inbox_sender(
        &self,
    ) -> dreamvm_resources::cross_sched::Sender<dreamvm_process::RoutedPidSignal> {
        self.io.routed_pid_inbox_tx.clone()
    }

    /// Clone this scheduler's selected exact-ingress notice sender.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn arrival_inbox_sender(
        &self,
    ) -> dreamvm_resources::cross_sched::Sender<dreamvm_process::ArrivalWakeNotice> {
        self.io.arrival_inbox_tx.clone()
    }

    /// Return the scheduler-inbox wake signal.
    ///
    /// A sibling that enqueues cross-scheduler work and an off-thread module
    /// preparation both signal this `Notify`. An idle owner can therefore wake
    /// and drain either inbox without waiting for its park timeout. The signal
    /// lives in the scheduler (layer 7) so the lower resource layers stay
    /// independent of the async runtime.
    pub fn scheduler_inbox_notify(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.io.sched_inbox_notify)
    }

    /// Install the existing per-scheduler wake signals as the VM-wide process
    /// capacity release fanout.
    pub(crate) fn install_process_capacity_notifies(
        &mut self,
        notifies: Vec<Arc<tokio::sync::Notify>>,
    ) {
        debug_assert!(!notifies.is_empty());
        self.process_capacity_notifies = Arc::from(notifies);
    }

    /// Enable this VM's pillar-3 virtual-clock test capability and hand back the
    /// [`TestClock`] the freeze/advance/unfreeze verbs drive.
    ///
    /// Call this at VM construction, before the scheduler moves onto its thread.
    /// It flips the [`VmRegistries::virtual_clock_capable`] gate the run loop
    /// consults each slot: only then does the scheduler install the VM's
    /// [`VirtualClock`](dreamvm_timer::VirtualClock) into the `dreamvm-timer`
    /// thread-local, so a production VM that never calls this keeps its
    /// unchanged real-clock fast path and the surface stays absent.
    pub fn enable_virtual_clock(&self) -> TestClock {
        self.env
            .vm_registries
            .virtual_clock_capable
            .store(true, std::sync::atomic::Ordering::Relaxed);
        TestClock {
            clock: Arc::clone(&self.env.vm_registries.virtual_clock),
            wake: Arc::clone(&self.io.sched_inbox_notify),
        }
    }

    /// Record this VM's construction-time test capability tags on its
    /// registries, so introspection (`function_exported/3`, `is_builtin/3`)
    /// reports capability-gated BIFs as present only on a VM that enabled their
    /// tag. Call once at construction with the same set that built the BIF table.
    pub fn set_test_capabilities(&self, tags: &[&'static str]) {
        self.env.vm_registries.set_test_capabilities(tags);
    }

    /// Enable this VM's `dream_extensions` capability.
    ///
    /// Call this at VM construction. It sets the `dream_extensions` flag on the
    /// VM's [`VmSettings`](dreamvm_resources::vm_settings::VmSettings): the
    /// effect gate the extension BIF paths (e.g. the generic `aes_ofb` cipher
    /// alias) read to expose their BEAM-visible extras. A production/default VM
    /// never calls this, so its behaviour on pure-BEAM input matches the pinned
    /// OTP. This is the compatibility analogue of [`Self::enable_virtual_clock`]
    /// for the extension surface.
    pub fn enable_dream_extensions(&self) {
        self.env.vm_registries.settings.set_dream_extensions(true);
    }

    /// Return this VM's [`TestClock`] if it was constructed virtual-clock
    /// capable, else a typed [`ClockCapabilityError`].
    ///
    /// Unlike [`Self::enable_virtual_clock`] this does not grant the capability:
    /// a VM that never enabled it cannot be frozen after the fact, which keeps
    /// the surface unreachable from a production or pure-BEAM VM.
    ///
    /// # Errors
    ///
    /// [`ClockCapabilityError`] when the VM lacks the virtual-clock capability.
    pub fn test_clock(&self) -> Result<TestClock, ClockCapabilityError> {
        if self
            .env
            .vm_registries
            .virtual_clock_capable
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            Ok(TestClock {
                clock: Arc::clone(&self.env.vm_registries.virtual_clock),
                wake: Arc::clone(&self.io.sched_inbox_notify),
            })
        } else {
            Err(ClockCapabilityError)
        }
    }

    /// Pillar-3 timeout compression: when this VM's virtual clock is in
    /// compression mode and the scheduler is idle with a future timer as the
    /// only pending work, jump virtual now to that timer's deadline so it fires
    /// on the next slot. A retry loop's `receive ... after` / `timer:sleep`
    /// waits collapse to milliseconds with no explicit `advance`.
    ///
    /// Returns `true` when it moved the clock, so the caller re-drives instead
    /// of parking. A no-op (`false`) unless compression is engaged on this VM
    /// (so a production VM pays only one relaxed atomic load at its idle-park
    /// boundary), and never while a real async-I/O source is pending -- an
    /// in-flight trap, an armed socket, or an open port -- because compressing
    /// then would skip the wall-clock time that operation is waiting on.
    ///
    /// Called at the Drained park decision, where an empty run queue is already
    /// established, so the only reason to sit idle is a future timer.
    pub fn compress_idle_virtual_clock(&mut self) -> bool {
        if !self
            .env
            .vm_registries
            .virtual_clock
            .is_compression_enabled()
        {
            return false;
        }
        // A real async-I/O completion is tied to wall-clock time, so leave
        // virtual time where it is until that work drains.
        if self.has_pollable_traps()
            || self.env.socket_delivery_registry.registration_count() > 0
            || !self.io.port_table.is_empty()
        {
            return false;
        }
        let Some(deadline) = self.kernel.next_scheduler_deadline() else {
            return false;
        };
        self.env
            .vm_registries
            .virtual_clock
            .advance_to_mono_ms(deadline)
    }

    /// Clone this scheduler's opaque read-only run-queue observer.
    pub(crate) fn resident_run_queue_observer(
        &self,
    ) -> crate::resident_store::ResidentRunQueueObserver {
        self.kernel.resident_run_queue_observer()
    }

    /// Install the cross-scheduler outbox on this scheduler's `ProcessState`.
    /// `home` is this scheduler's zero-based index; `senders`
    /// holds one inbox `Sender` per scheduler; `home_of` resolves a target pid
    /// to its home index. After install, a send/signal to a sibling-owned pid
    /// routes onto that sibling's inbox instead of local delivery. Called once
    /// per scheduler by [`SchedulerSet`].
    pub fn install_cross_sched_outbox(
        &mut self,
        home: usize,
        senders: Vec<
            dreamvm_resources::cross_sched::Sender<
                dreamvm_resources::cross_sched::CrossSchedSignal,
            >,
        >,
        home_of: Box<dyn Fn(&DreamPid) -> usize + Send + Sync>,
    ) {
        self.kernel
            .state_mut()
            .install_cross_sched_outbox(home, senders, home_of);
    }

    /// Install the exact-route sibling lane after the raw coordination outbox.
    #[doc(hidden)]
    pub fn install_routed_cross_sched_outbox(
        &mut self,
        senders: Vec<dreamvm_resources::cross_sched::Sender<dreamvm_process::RoutedPidSignal>>,
        placement_home: PlacementHomeResolver,
    ) {
        self.kernel
            .state_mut()
            .install_routed_cross_sched_outbox(senders, placement_home);
    }

    /// Install the selected exact-ingress notice topology.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn install_arrival_cross_sched_outbox(
        &mut self,
        senders: Vec<dreamvm_resources::cross_sched::Sender<dreamvm_process::ArrivalWakeNotice>>,
    ) {
        self.kernel
            .state_mut()
            .install_arrival_cross_sched_outbox(senders);
    }

    /// Whether this scheduler's cross-scheduler inbox is currently empty.
    pub fn cross_sched_inbox_is_empty(&self) -> bool {
        self.io.sched_inbox_rx.is_empty() && self.io.routed_pid_inbox_rx.is_empty() && {
            #[cfg(feature = "term-heap-kernel-migration")]
            {
                self.io.arrival_inbox_rx.is_empty()
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                true
            }
        }
    }

    /// Park the scheduler for up to `max_wait_ms` milliseconds, waking early on
    /// port data or a cross-scheduler inbox signal.
    pub fn park_for_io_public(&mut self, max_wait_ms: u64) {
        self.park_for_io(max_wait_ms);
    }

    /// Wait out an in-flight trap after `run_one()` returned
    /// [`RunResult::Drained`].
    ///
    /// Returns `true` when a trap was in flight and this call parked for it,
    /// meaning the drain carried no information about liveness and the caller
    /// should retry without charging whatever deadlock budget it keeps.
    /// Returns `false` when nothing is outstanding, so the drain is the
    /// caller's to interpret.
    ///
    /// This exists because [`RunResult::Drained`] cannot distinguish "nothing
    /// left to do" from "everything is waiting on the host", and once
    /// whole-file I/O and module loading became trap-offloaded, a drive loop
    /// that counted consecutive drains was counting spins against host I/O
    /// latency. Callers still need their own bound: a trap that never
    /// completes keeps this returning `true`, which is a real hang and should
    /// be reported as one rather than parked on forever.
    pub fn park_for_pending_trap(&mut self, max_wait_ms: u64) -> bool {
        if !self.has_pending_traps() {
            return false;
        }
        self.park_for_io(max_wait_ms);
        true
    }

    /// Whether a host-effect sender can still wake this scheduler.
    ///
    /// Boot-time controllers use this to distinguish a drained local run queue
    /// from quiescence while a hosted service may still be preparing a reply.
    pub(crate) fn hosted_ingress_may_complete(&self) -> bool {
        self.kernel.external_ingress_is_active() && !self.kernel.native_drivers_are_empty()
    }

    /// Read the runtime scheduler count (`+S`), as reported by
    /// `erlang:system_info(schedulers)`.
    pub fn scheduler_count(&self) -> u32 {
        self.env
            .scheduler_count
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Borrow the `AtomTable`.
    ///
    /// Exposed for BIFs that need to intern atoms during execution
    /// (e.g., `spawn/3` interning the module and function names).
    ///
    /// Returns `&AtomTable` via `Deref` through the inner `Arc`. Callers that
    /// need to clone the `Arc` itself (e.g., to pass shared ownership to
    /// another subsystem) can call `Arc::clone` on the value returned by
    /// `arc_atom_table()` instead.
    pub fn atom_table(&self) -> &AtomTable {
        &self.env.atom_table
    }

    /// Return a clone of the `Arc<AtomTable>` for callers that need shared
    /// ownership, such as wiring the table into a BIF context.
    pub fn arc_atom_table(&self) -> Arc<AtomTable> {
        Arc::clone(&self.env.atom_table)
    }

    /// Return a clone of this node's `Arc<PidGenerator>`, the same generator
    /// the owning `ProcessState` spawns from.
    ///
    /// Feeds the in-process erly host seam: a `SubstrateWiring` built from this
    /// hands `DreamSubstrateTx` the state's generator, so a host's minted
    /// self-pid can never collide with a runtime-admitted pid.
    /// Mirrors [`Self::arc_atom_table`].
    pub fn arc_pid_gen(&self) -> Arc<dreamvm_process::PidGenerator> {
        self.kernel.state().arc_pid_gen()
    }

    /// Return whether OTP's application controller reports `app` as running.
    ///
    /// Observe the live named table through its immutable resident snapshot.
    /// A missing table or key returns `false`.
    ///
    /// # Panics
    ///
    /// Panics if `app` cannot be admitted to the VM atom table.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn is_application_running(&self, app: &str) -> bool {
        let application = self
            .env
            .atom_table
            .intern(app)
            .expect("atom table cap")
            .atom()
            .clone();
        let Ok(Some(mut query)) = self.env.resident_ets_registry.begin_ac_tab_host_query(
            &self.runtime_helper_pid,
            ResidentAcTabHostKey::ApplicationMaster(application),
        ) else {
            return false;
        };
        loop {
            match query.advance() {
                Ok(ResidentAcTabHostQueryStep::Pending) => {}
                Ok(ResidentAcTabHostQueryStep::Found { .. }) => return true,
                Ok(ResidentAcTabHostQueryStep::Missing) | Err(_) => return false,
            }
        }
    }

    /// Read one independently owned value from OTP's named `ac_tab`.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn application_env_value(&self, app: &str, key: &str) -> Option<OwnedTerm> {
        let application = self.env.atom_table.intern(app).ok()?.atom().clone();
        let key = self.env.atom_table.intern(key).ok()?.atom().clone();
        let mut query = self
            .env
            .resident_ets_registry
            .begin_ac_tab_host_query(
                &self.runtime_helper_pid,
                ResidentAcTabHostKey::Environment { application, key },
            )
            .ok()??;
        loop {
            match query.advance() {
                Ok(ResidentAcTabHostQueryStep::Pending) => {}
                Ok(ResidentAcTabHostQueryStep::Found { value }) => return value,
                Ok(ResidentAcTabHostQueryStep::Missing) | Err(_) => return None,
            }
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_shutdown_func_atoms(value: OwnedTerm) -> Option<(String, String)> {
        use dreamvm_term::{OwnedTermRolePath, OwnedTermRoleSelectionRejection};

        let root = OwnedTermRolePath::root();
        let third = root.tuple_field(2).ok()?;
        // The first two fields below prove a tuple with at least two fields.
        // Absence of the third field makes its arity exactly two.
        if !matches!(
            value
                .clone()
                .select_same_backing_roles(Box::new([third])),
            Err(failure) if failure.rejection == OwnedTermRoleSelectionRejection::InvalidPath
        ) {
            return None;
        }
        let first = root.tuple_field(0).ok()?;
        let second = root.tuple_field(1).ok()?;
        let roles = value
            .select_same_backing_roles(Box::new([first, second]))
            .ok()?
            .into_roles();
        let mut roles = roles.iter();
        Some((
            roles.next()?.as_portable_atom()?.as_str().to_owned(),
            roles.next()?.as_portable_atom()?.as_str().to_owned(),
        ))
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_positive_shutdown_ms(value: OwnedTerm) -> Option<u64> {
        use dreamvm_term::{
            FragmentBigIntSign, OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor,
            OwnedTermVisitCursor, OwnedTermVisitCursorProgress,
        };

        #[derive(Default)]
        struct Integer {
            stage: u8,
            value: Option<u64>,
            invalid: bool,
        }

        impl OwnedTermBoundedVisitor for Integer {
            type Error = core::convert::Infallible;

            fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
                match (self.stage, event) {
                    (0, OwnedTermBoundedVisitEvent::Small(number)) if number > 0 => {
                        self.value = Some(number as u64);
                        self.stage = 3;
                    }
                    (
                        0,
                        OwnedTermBoundedVisitEvent::BeginBigInt {
                            sign: FragmentBigIntSign::Positive,
                            limb_count: 1,
                        },
                    ) => self.stage = 1,
                    (1, OwnedTermBoundedVisitEvent::BigIntLimb(number))
                        if number > 0 && number <= i64::MAX as u64 =>
                    {
                        self.value = Some(number);
                        self.stage = 2;
                    }
                    (2, OwnedTermBoundedVisitEvent::EndBigInt) => self.stage = 3,
                    _ => self.invalid = true,
                }
                Ok(())
            }
        }

        let mut cursor = OwnedTermVisitCursor::new_for_diagnostic_observation(value);
        let mut integer = Integer::default();
        loop {
            let progress = cursor.resume(&mut integer, 1).ok()?;
            if integer.invalid {
                return None;
            }
            match progress {
                OwnedTermVisitCursorProgress::Pending { .. } => {}
                OwnedTermVisitCursorProgress::Ready { .. } => {
                    return (integer.stage == 3).then_some(integer.value).flatten();
                }
                OwnedTermVisitCursorProgress::NeedCapacity { required, .. } => {
                    cursor.reserve_work_capacity(required).ok()?;
                }
            }
        }
    }

    /// Remember the process identity OTP kernel processes recorded as their
    /// parent during boot.
    pub(crate) fn record_boot_parent(&mut self, pid: dreamvm_term::Pid) {
        self.boot_parent_pid = Some(pid);
    }

    /// Whether graceful shutdown can run through the real OTP application
    /// controller instead of DREAM's direct fallback.
    fn has_application_controller_shutdown_path(&self) -> bool {
        if self.boot_parent_pid.is_none() {
            return false;
        }
        let Ok(name) = self.env.atom_table.intern("application_controller") else {
            return false;
        };
        matches!(
            self.kernel.services.whereis_name(&name),
            Some(RegName::Pid(_))
        )
    }

    /// Whether graceful shutdown still owns a live application process.
    ///
    /// An empty run queue is only a momentary idle state when an application
    /// stop callback is waiting on a timer or I/O. Runtime owners use this to
    /// keep driving the bounded shutdown until the OTP application controller,
    /// or a directly managed fallback master, has actually exited.
    #[doc(hidden)]
    pub fn graceful_shutdown_pending(&mut self) -> bool {
        if self.has_application_controller_shutdown_path() {
            return true;
        }

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let application_masters = self.running_application_masters();
        #[cfg(feature = "term-heap-kernel-migration")]
        let application_masters = match self.running_application_masters() {
            Ok(masters) => masters,
            Err(_) => return true,
        };
        let exit_watch = self
            .kernel
            .with_resident_ops(|residents| residents.resident_exit_watch());
        !exit_watch.all_absent(&application_masters)
    }

    /// Snapshot every matching application-master PID from the resident
    /// `ac_tab` publication without building a process term or imposing a
    /// table-size cap. A failed observation keeps shutdown pending.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn running_application_masters(
        &self,
    ) -> Result<Vec<dreamvm_term::Pid>, ResidentAcTabHostQueryRejection> {
        let Some(mut query) = self
            .env
            .resident_ets_registry
            .begin_ac_tab_application_masters(&self.runtime_helper_pid)?
        else {
            return Ok(Vec::new());
        };
        let mut masters = Vec::new();
        loop {
            match query.advance()? {
                ResidentAcTabApplicationMastersStep::Pending => {}
                ResidentAcTabApplicationMastersStep::Master(pid) => {
                    masters
                        .try_reserve(1)
                        .map_err(|_| ResidentAcTabHostQueryRejection::Allocation)?;
                    masters.push(pid);
                }
                ResidentAcTabApplicationMastersStep::End => return Ok(masters),
            }
        }
    }

    /// Publish an isolated-boot `logger` table with OTP's primary config row.
    ///
    /// Full OTP boot removes this helper-owned table before `logger_server`
    /// creates its own. The entire row enters an unpublished resident table.
    pub fn init_otp_logger_ets(&mut self) {
        use dreamvm_ets::ResidentEtsTableLookup;
        use dreamvm_term::{CanonicalMapBuildBudget, OwnedTermRolePath, PreparedTermBuildPlan};

        let atoms = &self.env.atom_table;
        let logger = atoms
            .intern("logger")
            .expect("atom table cap")
            .atom()
            .clone();
        if matches!(
            self.env.resident_ets_registry.resolve_name(&logger),
            ResidentEtsTableLookup::Live(_)
        ) {
            return;
        }
        let named = |name: &'static str| atoms.intern(name).expect("atom table cap").atom().clone();
        let primary_key = named("$primary_config$");
        let level = named("level");
        let notice = named("notice");
        let filter_default = named("filter_default");
        let log = named("log");
        let filters = named("filters");
        let handlers = named("handlers");
        let metadata = named("metadata");
        let key_hash = dreamvm_term::exact_hash_atom(&primary_key);
        let budget = CanonicalMapBuildBudget::new(5, 64, 100_000, 65_536);
        let plan = match PreparedTermBuildPlan::build(0, move |builder, _roots| {
            let primary_key = builder.atom(primary_key)?;
            let level = builder.atom(level)?;
            let notice = builder.atom(notice)?;
            let filter_default = builder.atom(filter_default)?;
            let log = builder.atom(log)?;
            let filters = builder.atom(filters)?;
            let handlers = builder.atom(handlers)?;
            let metadata = builder.atom(metadata)?;
            let nil = builder.nil()?;
            let empty_map = builder.canonical_map(&[], budget)?;
            let config = builder.canonical_map(
                &[
                    (level, notice),
                    (filter_default, log),
                    (filters, nil),
                    (handlers, nil),
                    (metadata, empty_map),
                ],
                budget,
            )?;
            let row = builder.tuple(&[primary_key, config])?;
            builder.select_result(row)
        }) {
            Ok(plan) => plan,
            Err(reason) => {
                tracing::warn!(?reason, "the isolated logger row could not be planned");
                return;
            }
        };
        let (row, retirement_incident) = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            self.kernel.state().term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
        ) {
            Ok(built) => built,
            Err(reason) => {
                tracing::warn!(?reason, "the isolated logger row could not be built");
                return;
            }
        };
        if retirement_incident {
            tracing::warn!("the isolated logger row could not be retired safely");
            return;
        }
        let key_path = match OwnedTermRolePath::root().tuple_field(0) {
            Ok(path) => path,
            Err(reason) => {
                tracing::warn!(?reason, "the isolated logger key path is invalid");
                return;
            }
        };
        let key = match row.clone().select_same_backing_roles(Box::new([key_path])) {
            Ok(selected) => {
                let mut roles = selected.into_roles().into_iter();
                roles.next().filter(|_| roles.next().is_none())
            }
            Err(reason) => {
                tracing::warn!(?reason, "the isolated logger key could not be selected");
                return;
            }
        };
        let Some(key) = key else {
            tracing::warn!("the isolated logger key selection was incomplete");
            return;
        };
        if let Err(reason) = self.env.resident_ets_registry.publish_synthetic_logger(
            self.runtime_helper_pid.clone(),
            key,
            row,
            key_hash,
        ) {
            tracing::warn!(?reason, "the isolated logger table could not be published");
        }
    }

    /// Remove only the helper-owned logger table before full OTP boot.
    #[doc(hidden)]
    pub fn remove_synthetic_otp_logger_ets(&mut self) {
        if let Err(reason) = self
            .env
            .resident_ets_registry
            .remove_synthetic_logger(&self.runtime_helper_pid)
        {
            tracing::warn!(?reason, "the synthetic logger table could not be removed");
        }
    }

    /// Publish the isolated-boot `ac_tab` through one unpublished resident
    /// table draft. OTP's application controller creates its own table during
    /// full boot, so an existing name is left untouched.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn init_otp_ac_tab_ets(&mut self) {
        use dreamvm_ets::ResidentEtsTableLookup;
        use dreamvm_term::{OwnedTermRolePath, PreparedTermBuildPlan};

        let ac_tab = self
            .env
            .atom_table
            .intern("ac_tab")
            .expect("atom table cap");
        if matches!(
            self.env.resident_ets_registry.resolve_name(ac_tab.atom()),
            ResidentEtsTableLookup::Live(_)
        ) {
            return;
        }

        let build_row = |setting: &'static str| -> Option<(OwnedTerm, OwnedTerm)> {
            let atoms = &self.env.atom_table;
            let env = atoms.intern("env").expect("atom table cap").atom().clone();
            let kernel = atoms
                .intern("kernel")
                .expect("atom table cap")
                .atom()
                .clone();
            let setting = atoms
                .intern(setting)
                .expect("atom table cap")
                .atom()
                .clone();
            let truth = atoms.intern("true").expect("atom table cap").atom().clone();
            let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
                let env = builder.atom(env)?;
                let kernel = builder.atom(kernel)?;
                let setting = builder.atom(setting)?;
                let truth = builder.atom(truth)?;
                let key = builder.tuple(&[env, kernel, setting])?;
                let row = builder.tuple(&[key, truth])?;
                builder.select_result(row)
            })
            .ok()?;
            let (row, retirement_incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                self.kernel.state().term_domain_lease(),
                plan,
                |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            )
            .ok()?;
            if retirement_incident {
                return None;
            }
            let key_path = OwnedTermRolePath::root().tuple_field(0).ok()?;
            let mut selected = row
                .clone()
                .select_same_backing_roles(Box::new([key_path]))
                .ok()?
                .into_roles()
                .into_iter();
            let key = selected.next()?;
            if selected.next().is_some() {
                return None;
            }
            Some((key, row))
        };

        let (Some(connect_all), Some(prevent_overlapping_partitions)) = (
            build_row("connect_all"),
            build_row("prevent_overlapping_partitions"),
        ) else {
            tracing::warn!("the isolated ac_tab environment rows could not be built");
            return;
        };
        if let Err(reason) = self.env.resident_ets_registry.publish_synthetic_ac_tab(
            self.runtime_helper_pid.clone(),
            connect_all,
            prevent_overlapping_partitions,
        ) {
            tracing::warn!(?reason, "the isolated ac_tab table could not be published");
        }
    }

    /// Number of resident BEAM tasks owned by this scheduler's Store.
    ///
    /// This includes parked tasks, not only tasks currently present on a run
    /// queue. Task-less runtime helpers and native processes are not counted.
    pub fn process_count(&self) -> usize {
        self.kernel.beam_task_count()
    }

    /// Whether `pid` has a resident BEAM task in this scheduler's Store.
    ///
    /// The task may be runnable or parked. Task-less runtime helpers, native
    /// processes, and tasks resident on another scheduler return `false`.
    pub fn has_task(&self, pid: &DreamPid) -> bool {
        if pid
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return false;
        }
        matches!(
            self.kernel.resident_execution_kind(pid),
            Some(crate::resident_store::ResidentExecutionKind::Beam)
        )
    }

    // -----------------------------------------------------------------------
    // Crashdump / introspection snapshot
    // -----------------------------------------------------------------------

    /// Populate a crashdump from this scheduler and the VM state it shares.
    ///
    /// This synchronous convenience is intended for a scheduler that is
    /// quiescent on the calling thread, including single-scheduler tests. It
    /// includes only this scheduler's resident Store and port table.
    /// For a running VM, use [`Scheduler::crashdump_handle`]; that handle asks
    /// every scheduler owner for its local contribution without crossing the
    /// ownership boundary.
    ///
    /// The node/distribution section remains the composition root's concern.
    #[doc(hidden)]
    pub fn fill_quiescent_crashdump(&self, dump: &mut dreamvm_logging::CrashDump) {
        use dreamvm_logging::crashdump::{EtsTableInfo, ModuleInfo, ProcessInfo};

        // Atom table: the count for OTP's `Atoms:` header line and the names
        // for its `=atoms` section body (`erl_crash_dump.c`'s `dump_atoms`).
        dump.atom_count = Some(self.env.atom_table.len() as u64);
        dump.atoms = self
            .env
            .atom_table
            .names()
            .iter()
            .map(|name| name.to_string())
            .collect();

        // This method is called on the scheduler that initiated capture. OTP's
        // header reports that scheduler's real 1-based id; do not substitute
        // the primary scheduler when a sibling captures the dump.
        let scheduler_id = self.id.get();
        dump.triggering_thread = Some(format!("scheduler:{scheduler_id}"));

        // This synchronous path intentionally captures one scheduler. Running
        // multi-scheduler VMs use CrashDumpHandle's cooperative aggregation.
        dump.schedulers = vec![dreamvm_logging::crashdump::SchedulerInfo {
            id: scheduler_id,
            current_process: None,
            run_queue_len: Some(self.kernel.runnable_resident_count() as u64),
        }];

        // Per-process snapshot.
        //
        // `spawned_as`, `reductions`, and `stack_heap_words` come from the
        // layer-6 `ProcessSnapshot` (populated from Process and ProcessState
        // from `Process::initial_call`, `Process::reductions`, and the heap lens).
        //
        // `current_function` is derived from the resident's BEAM Task: each
        // process that has an active `Task<P>` carries a `ProcessImpl` with the
        // live program counter (`ip`) and the current module (`dispatch_module`).
        // `DreamModule::function_at_ip` maps the ip back to the `FunctionIr`
        // whose body contains it -- the same lookup used by the stacktrace path.
        //
        // OTP: "Current call" in `erl_crash.dump` is written by
        // `erl_crash_dump.c::print_process_info` via `erts_lookup_function_info`
        // which walks the code index to map a pc to `{Module, Function, Arity}`.
        // This convenience API is restricted to a scheduler that is quiescent
        // on the calling thread. Keep its stopped snapshot visibly distinct
        // from the cooperative live path in `crashdump.rs`, which must enter
        // resident storage through `ResidentOps` at a scheduler slot boundary.
        let resident_pids = self.kernel.resident_pids();
        let current_functions = self.crashdump_current_functions(&resident_pids);
        dump.processes = self
            .kernel
            .resident_snapshot()
            .into_iter()
            .map(|s| {
                let current_function = current_functions.get(&s.pid).cloned();
                ProcessInfo {
                    pid: s.pid,
                    registered_name: s.registered_name,
                    state: s.state,
                    spawned_as: s.spawned_as,
                    current_function,
                    reductions: Some(s.reductions),
                    stack_heap_words: Some(s.stack_heap_words),
                    message_queue_len: Some(s.message_queue_len),
                }
            })
            .collect();

        // Loaded-module snapshot.
        //
        // Two sources cover the complete set of modules the VM can dispatch to:
        //
        // 1. `code_server`: the two-version registry (current + old). Populated
        //    by the boot path via `ensure_loaded` / `primLoad`. Includes old
        //    generations awaiting purge. Code size estimated from instruction
        //    count (each IR instruction = 1 machine word = 8 bytes on 64-bit).
        //
        // 2. `module_table`: the interpreter dispatch table. Populated by
        //    `register_module` (the direct-load path used for the boot driver,
        //    tests, and direct in-memory loads that bypass `code_server`).
        //    A module in `module_table` but not `code_server` appears here with
        //    `old_size_bytes: None`.
        //
        // The two sets overlap in production (boot populates both). The union
        // ensures the dump is complete under all load paths.
        //
        // OTP: "Loaded Module Information" in `erl_crash.dump` is written by
        // `print_loaded_modules` in `erl_crash_dump.c`, which walks the code
        // index emitting `=mod:<name>` sections with "Current size" and "Old
        // size" byte counts.
        {
            use std::collections::HashSet;

            let mut modules: Vec<ModuleInfo> = self
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .module_snapshot()
                .into_iter()
                .map(|m| ModuleInfo {
                    name: m.name,
                    current_size_bytes: m.current_size_bytes,
                    old_size_bytes: m.old_size_bytes,
                })
                .collect();

            // Collect names already covered by code_server to avoid duplicates.
            let covered: HashSet<String> = modules.iter().map(|m| m.name.clone()).collect();

            // Supplement from the interpreter dispatch table: modules loaded
            // via `register_module` that did not go through `code_server`.
            // Crashdump assembly observes detached metadata from one immutable
            // publication snapshot and never acquires executable owners.
            let observations = self.env.modules.metadata_observations();
            for observation in observations {
                let name = observation.name.as_str().to_owned();
                if !covered.contains(&name) {
                    let size_bytes =
                        (observation.instruction_count * std::mem::size_of::<usize>()) as u64;
                    modules.push(ModuleInfo {
                        name,
                        current_size_bytes: Some(size_bytes),
                        old_size_bytes: None,
                    });
                }
            }
            dump.modules = modules;
        }

        match self.env.resident_ets_registry.snapshot_host_table_infos() {
            Ok(tables) => {
                dump.ets_tables = tables
                    .into_iter()
                    .map(|table| EtsTableInfo {
                        owner: table.owner.to_string(),
                        name: table.name.to_string(),
                        table_type: match table.table_type {
                            dreamvm_ets::TableType::Set => "set",
                            dreamvm_ets::TableType::OrderedSet => "ordered_set",
                            dreamvm_ets::TableType::Bag => "bag",
                            dreamvm_ets::TableType::DuplicateBag => "duplicate_bag",
                        }
                        .to_owned(),
                        object_count: Some(table.object_count as u64),
                        words: None,
                    })
                    .collect();
            }
            Err(reason) => tracing::warn!(?reason, "ETS crashdump snapshot unavailable"),
        }

        // Port snapshot (`=port:<Id>`). The scheduler is the sole owner of the
        // `PortTable`; `port_snapshot` is a read-only pass over its in-memory
        // maps. Covers the OS spawn / fd ports (full byte counters) and the
        // in-VM ram_file driver ports; ownerless IP-tracer sinks are omitted
        // (see `PortTable::port_snapshot`).
        //
        // OTP: `erl_crash_dump.c` walks the port table emitting `=port:<Id>`
        // blocks via `io.c::dump_port` (Slot / Connected / driver name /
        // Input / Output / Queue).
        dump.ports = self
            .io
            .port_table
            .port_snapshot()
            .into_iter()
            .map(|s| dreamvm_logging::crashdump::PortInfo {
                id: s.id,
                slot: Some(s.slot),
                connected_pid: Some(s.connected_pid),
                name: Some(s.name),
                binary_mode: s.binary_mode,
                input_bytes: s.input_bytes,
                output_bytes: s.output_bytes,
                queue_bytes: s.queue_bytes,
            })
            .collect();

        // Memory totals (`=memory`). DREAM has no `alloc_util` carrier
        // accounting, so it reports only the keys it can compose from VM state;
        // every other key stays `None` and the encoder omits its line.
        //
        // - `processes`: sum of per-process stack+heap words x 8 (the same
        //   heap lens the `=proc` sections report). A real aggregate of real
        //   per-process memory.
        // - `code`: sum of loaded-module current code sizes (the same figure
        //   the `=loaded_modules` total reports).
        //
        // `total` is left `None` rather than emit a partial sum that silently
        // omits the untracked carriers (system / binary / atom / ets).
        //
        // OTP: `erl_alloc.c` writes the `=memory` key/value lines
        // (`total`, `processes`, `system`, `atom`, `binary`, `code`, `ets`).
        {
            let processes_bytes: u64 = dump
                .processes
                .iter()
                .filter_map(|p| p.stack_heap_words)
                .map(|w| w.saturating_mul(8))
                .sum();
            let code_bytes: u64 = dump
                .modules
                .iter()
                .filter_map(|m| m.current_size_bytes)
                .sum();
            dump.memory = Some(dreamvm_logging::crashdump::MemoryStats {
                processes: Some(processes_bytes),
                code: Some(code_bytes),
                ..dreamvm_logging::crashdump::MemoryStats::default()
            });
        }
    }

    /// If `pid` was woken by a `receive ... after` timer firing, advance its
    /// interpreter IP to the post-receive `timeout` opcode so it runs the
    /// `after` clause on resume (A4).
    ///
    /// The process-state timeout projection returns `Some(ip)` only
    /// when `expire_timers` recorded a timeout for this process; a message
    /// arrival leaves it `None`, so the process resumes at the LoopRec IP that
    /// was stored when it parked. Idempotent: the IP is taken (cleared) here so
    /// a later wakeup-drain pass does not re-apply it.
    ///
    /// OTP: the proc-timer callback writes `c_p->def_arg_reg[0]` (the
    /// instruction after `wait_timeout`) into `c_p->i` on expiry
    /// (`emu/msg_instrs.tab` `wait.src`/`wait.int`).
    pub(crate) fn resume_after_timeout(&mut self, pid: &DreamPid) {
        if let Some(timeout_ip) = self.kernel.take_receive_timeout_resume_ip(pid)
            && let Some(resident_pid) = self
                .kernel
                .with_resident(pid, |process| process.pid.clone())
        {
            self.kernel.with_beam_task_mut(&resident_pid, |task| {
                task.interp.ip = timeout_ip;
            });
        }
    }

    /// Set a process's scheduling priority and reflect it in the run queue.
    ///
    /// Updates the authoritative `Process.flags.priority`. The Store reads it
    /// when it republishes the resident's next run-lane membership. This is
    /// the wiring point for `process_flag(priority, P)`.
    ///
    /// OTP: `erts_set_process_priority` (`erl_process.c:9456-9470`).
    pub fn set_process_priority(&mut self, pid: &DreamPid, prio: dreamvm_process::ProcessPriority) {
        if pid
            .local_parts(self.kernel.state().identity_domain())
            .is_none()
        {
            return;
        }
        self.kernel.with_rescheduled_resident_mut(pid, |proc| {
            proc.flags.priority = prio;
        });
    }

    /// Re-enqueue a parked process that received a typed signal.
    ///
    /// In production this transition is driven by the `signal_wakeups` drain
    /// inside `run_one` (populated by `ProcessBifCtx` when a BIF calls
    /// `push_signal` on a target during a slot). This method exposes the same
    /// transition for integration tests that stage signals through scoped
    /// resident operations without an active BIF slot, including the
    /// production drain's parked arms. A `Suspended` process receives owner
    /// signal service without publishing its saved task, while a
    /// `TrapWaiting` process with a fatal or direct exit is routed through
    /// `interrupt_trap_with_exit_signal`, exactly as the in-slot drain routes
    /// it. Without those arms mirrored here, this call would silently no-op
    /// for targets whose `wake_eligible()` correctly refuses an ordinary
    /// wake.
    ///
    /// No-op if the process is not parked, has no interrupting exit while
    /// trap-parked, or is not resident in this Store.
    ///
    /// OTP: mirrors `erts_proc_notify_new_sig` in `erl_proc_sig_queue.c`,
    /// which transitions the receiving process `Waiting -> Runnable` whenever
    /// a non-message signal is enqueued in the outer queue.
    pub fn wake_for_signal(&mut self, pid: dreamvm_term::Pid) {
        let Some(_) = pid.local_parts(self.kernel.state().identity_domain()) else {
            return;
        };
        let pid_key = pid.clone();
        if matches!(
            self.kernel.resident_execution_kind(&pid),
            Some(crate::resident_store::ResidentExecutionKind::PendingSpawn)
        ) {
            return;
        }
        if !matches!(
            self.kernel.resident_execution_kind(&pid),
            Some(crate::resident_store::ResidentExecutionKind::Beam)
        ) {
            self.drain_taskless_process_work(&pid);
            // A fiber may have converted a lifecycle signal into a mailbox
            // message and become pollable. Runtime helpers and Rust hosts have
            // no run-queue entry to publish here.
            let _ = self.route_fiber_trap_wake(&pid);
            return;
        }
        if self
            .kernel
            .with_resident(&pid_key, |p| p.wake_eligible())
            .unwrap_or(false)
        {
            self.kernel.with_rescheduled_resident_mut(&pid_key, |proc| {
                proc.status = ProcessStatus::Runnable;
            });
            return;
        }
        if self
            .kernel
            .with_resident(&pid_key, |p| p.status == ProcessStatus::Suspended)
            .unwrap_or(false)
        {
            self.service_suspended_process_signals(&pid);
            return;
        }
        // The production signal drain's TrapWaiting arm (`run_loop/drain.rs`):
        // fatal exits and direct exit/2 interrupt. A trapped linked exit waits
        // for the I/O result, preserving OTP's signal ordering.
        let interrupt = self
            .kernel
            .with_resident(&pid_key, |p| {
                matches!(p.status, ProcessStatus::TrapWaiting)
                    && p.has_pending_trap_interrupt_exit()
            })
            .unwrap_or(false);
        if interrupt {
            self.interrupt_trap_with_exit_signal(&pid);
        }
    }

    /// Apply the kernel env shutdown hooks before beginning the drain.
    ///
    /// Reads two keys from `application:get_env(kernel, ...)` and acts on each:
    ///
    /// * `shutdown_timeout` -- if set to a non-zero integer, overrides
    ///   `shutdown_time_ms` (the `-shutdown_time` CLI deadline) with the
    ///   env value.  Matches OTP `application_controller:terminate/2` lines
    ///   1271-1274 (`application_controller.erl`).
    ///
    /// * `shutdown_func = {Mod, Fun}` -- if set to a `{atom, atom}` tuple,
    ///   spawns a BEAM process calling `Mod:Fun(shutdown)` and drives it to
    ///   completion before the caller proceeds with `begin_shutdown_drain`.
    ///   The call is `catch Mod:Fun(Reason)` in OTP, so abnormal exits from
    ///   the function are tolerated.  Matches OTP
    ///   `application_controller:terminate/2` lines 1264-1270.
    ///
    /// # OTP reference
    ///
    /// `application_controller.erl:terminate/2` (lines 1264-1280):
    /// ```erlang
    /// terminate(Reason, S) ->
    ///     case application:get_env(kernel, shutdown_func) of
    ///         {ok, {M, F}} -> catch M:F(Reason);
    ///         _ -> ok
    ///     end,
    ///     ShutdownTimeout = case application:get_env(kernel, shutdown_timeout) of
    ///         undefined -> infinity;
    ///         {ok, T}   -> T
    ///     end,
    ///     foreach(fun({_AppName, Id}) when is_pid(Id) ->
    ///         ...
    ///         after ShutdownTimeout -> exit(Id, kill) ...
    ///     end, S#state.running), ...
    /// ```
    pub fn apply_kernel_shutdown_hooks(&mut self, shutdown_time_ms: &mut Option<u64>) {
        let _ = self.apply_kernel_shutdown_hooks_inner(shutdown_time_ms, None);
    }

    /// Apply kernel shutdown hooks under the same wall-clock deadline as the
    /// caller's subsequent drain.
    ///
    /// `started` is the beginning of the whole shutdown operation.
    /// `fallback_ms` applies when neither the caller nor kernel environment set
    /// `shutdown_time_ms`. Returns `false` if the deadline expires while the
    /// optional `shutdown_func` is running.
    pub fn apply_kernel_shutdown_hooks_bounded(
        &mut self,
        shutdown_time_ms: &mut Option<u64>,
        started: Instant,
        fallback_ms: u64,
    ) -> bool {
        self.apply_kernel_shutdown_hooks_inner(shutdown_time_ms, Some((started, fallback_ms)))
    }

    /// Apply the kernel environment's shutdown deadline when the caller did
    /// not provide one explicitly.
    ///
    /// Runtime owners use this before settling already-runnable work so the
    /// kernel deadline covers the whole graceful shutdown, not only the
    /// application-master teardown which follows it.
    pub fn apply_kernel_shutdown_timeout(&self, shutdown_time_ms: &mut Option<u64>) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let timeout_val = self
            .application_env_value("kernel", "shutdown_timeout")
            .and_then(|value| match value.view() {
                ReprView::Int(value) if value > 0 => Some(value as u64),
                _ => None,
            });
        #[cfg(feature = "term-heap-kernel-migration")]
        let timeout_val = self
            .application_env_value("kernel", "shutdown_timeout")
            .and_then(Self::selected_positive_shutdown_ms);
        if let Some(ms) = timeout_val
            && shutdown_time_ms.is_none()
        {
            tracing::info!(
                shutdown_timeout_ms = ms,
                "kernel env: shutdown_timeout overrides shutdown_time deadline"
            );
            *shutdown_time_ms = Some(ms);
        }
    }

    fn apply_kernel_shutdown_hooks_inner(
        &mut self,
        shutdown_time_ms: &mut Option<u64>,
        bounded: Option<(Instant, u64)>,
    ) -> bool {
        // 1. Read shutdown_timeout: if set as a positive integer, override the
        //    `-shutdown_time` CLI value.  OTP uses it as a per-app wait in the
        //    AC terminate foreach loop; here we apply it to the overall drain
        //    deadline when no CLI value was provided (matching the intent of
        //    giving operators control via the kernel env).
        self.apply_kernel_shutdown_timeout(shutdown_time_ms);

        // A live OTP application controller owns shutdown_func and the ordered
        // application-master walk in its terminate callback. Running the hook
        // here as well would invoke it twice. Isolated schedulers without a
        // controller continue through the direct fallback below.
        if self.has_application_controller_shutdown_path() {
            return true;
        }

        // 2. Read shutdown_func: {Mod, Fun}.  If present and valid, spawn a
        //    BEAM process that calls Mod:Fun(shutdown) and drive it to
        //    completion before the caller hands off to begin_shutdown_drain.
        //    OTP: `catch M:F(Reason)` -- errors are non-fatal.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let shutdown_func = self
            .application_env_value("kernel", "shutdown_func")
            .and_then(|value| match value.view() {
                ReprView::Tuple(elements) if elements.len() == 2 => {
                    let ReprView::Atom(module) = elements[0].view() else {
                        return None;
                    };
                    let ReprView::Atom(function) = elements[1].view() else {
                        return None;
                    };
                    Some((
                        module.atom().as_str().to_owned(),
                        function.atom().as_str().to_owned(),
                    ))
                }
                _ => None,
            });
        #[cfg(feature = "term-heap-kernel-migration")]
        let shutdown_func = self
            .application_env_value("kernel", "shutdown_func")
            .and_then(Self::selected_shutdown_func_atoms);

        let Some((mod_name, fun_name)) = shutdown_func else {
            return true;
        };

        let deadline = bounded.and_then(|(started, fallback_ms)| {
            started.checked_add(Duration::from_millis(
                shutdown_time_ms.unwrap_or(fallback_ms),
            ))
        });
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return false;
        }

        tracing::info!(
            module = %mod_name,
            function = %fun_name,
            "kernel env: calling shutdown_func before drain"
        );

        // Intern the module and function atoms.
        let mod_idx = match self.env.atom_table.intern(&mod_name) {
            Ok(idx) => idx,
            Err(_) => {
                tracing::warn!("shutdown_func: atom table full; skipping {mod_name}:{fun_name}");
                return true;
            }
        };
        let fun_idx = match self.env.atom_table.intern(&fun_name) {
            Ok(idx) => idx,
            Err(_) => {
                tracing::warn!("shutdown_func: atom table full; skipping {mod_name}:{fun_name}");
                return true;
            }
        };

        // Resolve the module from the dispatch table.  If it is not loaded we
        // skip the call (mirrors OTP `catch` semantics on an undefined module:
        // the error is swallowed, shutdown proceeds normally).
        let dm = match self.acquire_current_dispatch_module(&mod_idx) {
            Some(module) => module,
            None => {
                tracing::warn!("shutdown_func: module {mod_name} not loaded; skipping hook");
                return true;
            }
        };

        // Build the `shutdown` atom argument (OTP passes `Reason`).
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let shutdown_arg = Term::atom_indexed(match self.env.atom_table.intern("shutdown") {
            Ok(a) => a,
            Err(_) => return true,
        });
        #[cfg(feature = "term-heap-kernel-migration")]
        let shutdown_arg = OwnedTerm::portable_atom(erly_symbols::Atom::known("shutdown"));

        // Spawn Mod:Fun(shutdown) as an ordinary transient process.
        let hook_pid = match self.try_spawn_activated_module(
            dm,
            EntryPoint {
                function: fun_idx,
                args: vec![shutdown_arg],
            },
            SpawnOpts::default(),
        ) {
            Ok(pid) => pid,
            Err(error) => {
                tracing::warn!(
                    %error,
                    "shutdown_func {mod_name}:{fun_name}/1 could not be spawned; skipping hook"
                );
                return true;
            }
        };

        // Drive until the hook process exits or the slot budget is exhausted.
        // OTP uses `catch`, so any exit reason (normal or abnormal) is fine.
        // Budget: generous but bounded to prevent a wedged shutdown_func
        // from hanging the node indefinitely.
        const SHUTDOWN_FUNC_SLOT_BUDGET: usize = 500_000;
        for _ in 0..SHUTDOWN_FUNC_SLOT_BUDGET {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let result = self.run_one();
            #[cfg(feature = "term-heap-kernel-migration")]
            let result = loop {
                let result = self.run_one();
                if matches!(
                    result,
                    RunResult::ResidentActionWait(_) | RunResult::ProfileDeliveryWait
                ) {
                    self.park_for_io(10);
                    continue;
                }
                break result;
            };
            match result {
                RunResult::Exited(pid, _, _) if pid == hook_pid => {
                    tracing::debug!("shutdown_func {mod_name}:{fun_name}/1 completed");
                    return true;
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => return true,
                RunResult::ProcessCapacityWait(wait) => {
                    self.park_for_process_capacity(wait);
                }
                _ => {}
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return false;
            }
        }
        tracing::warn!(
            "shutdown_func {mod_name}:{fun_name}/1 did not complete within \
             {SHUTDOWN_FUNC_SLOT_BUDGET} slots; proceeding with drain"
        );
        true
    }

    /// Enqueue `exit(Master, shutdown)` to every running application master,
    /// preparing for a graceful teardown drain.
    ///
    /// Call once after receiving the shutdown signal, then drive `run_one()`
    /// until `Drained` or `NodeTerminated` or `HaltRequested` to complete
    /// the drain.
    ///
    /// OTP: mirrors `application_controller:terminate/2`
    /// (`application_controller.erl:1263`) which sends shutdown to every
    /// running master; and `init.erl:shutdown_pids/4` which drives the drain
    /// loop bounded by the `-shutdown_time` flag.
    ///
    /// # Panics
    ///
    /// Panics if an unwind-abandoned resident lease cannot be settled on the
    /// Store's claimed home before shutdown starts.
    pub fn begin_shutdown_drain(&mut self) {
        self.kernel
            .settle_resident_recovery()
            .expect("shutdown restores any unwind-abandoned resident lease");
        self.native_resource_domain.begin_stopping();
        self.deliver_node_teardown();
    }

    /// Returns `true` when the resident Store holds no live processes.
    ///
    /// Note: `Scheduler::new` always spawns a task-less runtime helper, so this
    /// returns `false` on any freshly-constructed
    /// scheduler. To ask whether the scheduler can run a process now, use
    /// [`Self::has_runnable_work`] or inspect [`RunResult::Drained`] from
    /// [`Self::run_one`].
    pub fn is_resident_store_empty(&self) -> bool {
        self.kernel.has_no_residents()
    }

    /// Activate a portable unit-test module without publishing it.
    #[cfg(test)]
    pub(crate) fn activate_test_module_unpublished(
        &mut self,
        module: DreamModule,
    ) -> Arc<ActivatedExecutionModule> {
        activate_test_module_for_state(self.kernel.state(), module)
    }
}

/// Activate one portable test module in an exact process-state VM domain.
///
/// Unit fixtures that construct a `Task` without a full `Scheduler` still
/// require the same activated execution owner as production. This helper
/// creates no dispatch or callable publication authority.
#[cfg(test)]
pub(crate) fn activate_test_module_for_state(
    state: &dreamvm_process::ProcessState,
    module: DreamModule,
) -> Arc<ActivatedExecutionModule> {
    let module = Arc::new(module);
    let mut code_server = CodeServer::new(state.identity_domain().clone(), state.arc_atom_table());

    #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
    {
        code_server
            .activate_default_direct(module)
            .expect("portable test module activates in its exact VM domain")
    }

    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    {
        let info = module.loaded_info();
        let mut claim = code_server
            .reserve_module_activation(module, info, None)
            .expect("portable test module reserves its exact activation");
        claim
            .prepare_activation(state.term_domain_lease())
            .expect("portable test module prepares its selected image");
        let candidate = claim
            .into_prepared()
            .expect("prepared test activation retains its exact candidate");
        code_server
            .complete_activated_direct(candidate)
            .unwrap_or_else(|rejection| {
                panic!(
                    "portable test module activation must complete: {}",
                    rejection.error()
                )
            })
    }
}

/// Activate one portable test module in an exact process-table VM domain.
#[cfg(test)]
pub(crate) fn activate_test_module_for_table(
    table: &dreamvm_process::ProcessTable,
    module: DreamModule,
) -> Arc<ActivatedExecutionModule> {
    let module = Arc::new(module);
    let mut code_server = CodeServer::new(table.identity_domain().clone(), table.arc_atom_table());

    #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
    {
        code_server
            .activate_default_direct(module)
            .expect("portable test module activates in its exact VM domain")
    }

    #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
    {
        let info = module.loaded_info();
        let mut claim = code_server
            .reserve_module_activation(module, info, None)
            .expect("portable test module reserves its exact activation");
        claim
            .prepare_activation(table.term_domain_lease())
            .expect("portable test module prepares its selected image");
        let candidate = claim
            .into_prepared()
            .expect("prepared test activation retains its exact candidate");
        code_server
            .complete_activated_direct(candidate)
            .unwrap_or_else(|rejection| {
                panic!(
                    "portable test module activation must complete: {}",
                    rejection.error()
                )
            })
    }
}

/// Build the minimal portable module used by scheduler ownership fixtures.
#[cfg(test)]
pub(crate) fn portable_return_test_module(name: &str) -> DreamModule {
    let module_name = name
        .parse::<erly_symbols::Atom>()
        .expect("test module name is a canonical atom");
    let atom_image = dreamvm_ir::PortableModuleAtomImage::new(vec![module_name.clone()])
        .expect("test module atom image contains one canonical identity");
    let module_locus = atom_image
        .locus_of(&module_name)
        .expect("test module name belongs to its atom image");
    DreamModule::with_defaults(
        atom_image,
        module_locus,
        vec![],
        vec![dreamvm_ir::Instruction::Return],
        dreamvm_ir::LabelOffsets::from_iter([(dreamvm_ir::Label(1), 0)]),
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Mutex, mpsc};

    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{
        DreamModule, ExtFunc, FunctionIr, Instruction, Label, ModuleAtomIndex, ModuleValue,
        Operand, PortableModuleAtomImage, Register,
    };
    use dreamvm_process::{OffVmRemoteAction, ProcessPriority, SpawnOpts};
    use dreamvm_resources::{DistEvent, NifResource, OnOwnerDown, Resource, ResourceOwnerError};
    use dreamvm_term::{AtomIndex, Pid as DreamPid, Ref as DreamRef, Term};

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn host_dynamic_name_uses_otp_persistent_term_key() {
        let scheduler = Scheduler::new(AtomTable::default(), BifTable::default());
        let key = || {
            let module = scheduler.atom_table().intern("erts_internal").unwrap();
            let name = scheduler.atom_table().intern("dynamic_node_name").unwrap();
            scheduler
                .kernel
                .state()
                .term_domain_lease()
                .build_trap_return_tuple2_atoms(&module, &name)
                .unwrap()
                .into_owned()
                .unwrap()
        };
        scheduler.set_dynamic_node_name_key(true).unwrap();
        let value = scheduler.persistent_term_table().lookup(key()).unwrap().unwrap();
        assert_eq!(value.as_portable_atom().map(|atom| atom.as_str()), Some("true"));

        scheduler
            .persistent_term_table()
            .put(key(), OwnedTerm::portable_atom(erly_symbols::Atom::known("false")))
            .unwrap();
        scheduler.set_dynamic_node_name_key(false).unwrap();
        let value = scheduler.persistent_term_table().lookup(key()).unwrap().unwrap();
        assert_eq!(value.as_portable_atom().map(|atom| atom.as_str()), Some("false"));

        scheduler
            .persistent_term_table()
            .put(key(), OwnedTerm::portable_atom(erly_symbols::Atom::known("marker")))
            .unwrap();
        scheduler.set_dynamic_node_name_key(false).unwrap();
        assert!(scheduler.persistent_term_table().lookup(key()).unwrap().is_none());
    }

    static LIVE_PORT_OWNER_PROBES: AtomicUsize = AtomicUsize::new(0);

    struct SchedulerFinalizerProbe {
        callbacks: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for SchedulerFinalizerProbe {
        fn drop(&mut self) {
            self.drops
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn scheduler_finalizer_probe(
        value: Box<dyn std::any::Any + Send>,
        _env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
        _lease: dreamvm_resources::NativeResourceTypeLease,
    ) {
        let value = *value.downcast::<SchedulerFinalizerProbe>().unwrap();
        value
            .callbacks
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        drop(value);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_callback_local_fun_document(
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Arc<dreamvm_bif_traits::NifCallTermDocument> {
        use dreamvm_bif_traits::{
            NifLoadFunHeader, NifLoadFunKind, NifLoadTermDocument, NifLoadTermDocumentParts,
            NifLoadTermNode, NifLoadTermNodeId, NifLoadTermNodeKind,
        };

        let document = Arc::new(NifLoadTermDocument::from_bounded_visit(
            NifLoadTermDocumentParts {
                nodes: vec![
                    NifLoadTermNode {
                        kind: NifLoadTermNodeKind::Fun(NifLoadFunHeader {
                            kind: NifLoadFunKind::Local,
                            module: erly_symbols::Atom::known("callback_fun"),
                            function: erly_symbols::Atom::known("callback_fun"),
                            arity: 1,
                            fun_label: u32::MAX,
                            index: 11,
                            old_index: 13,
                            old_uniq: 17,
                            new_uniq: Some([7; 16]),
                            creator: Some(
                                identity_domain
                                    .mint_pid(0, 0)
                                    .expect("the callback VM has an init pid"),
                            ),
                            env_len: 1,
                        }),
                        parent: None,
                        first_child: Some(NifLoadTermNodeId(1)),
                        last_child: Some(NifLoadTermNodeId(1)),
                        next_sibling: None,
                    },
                    NifLoadTermNode {
                        kind: NifLoadTermNodeKind::Small(7),
                        parent: Some(NifLoadTermNodeId(0)),
                        first_child: None,
                        last_child: None,
                        next_sibling: None,
                    },
                ],
                root: NifLoadTermNodeId(0),
                limbs: Vec::new(),
                bytes: Vec::new(),
                native_field_names: Vec::new(),
            },
        ));
        Arc::new(dreamvm_bif_traits::NifCallTermDocument::Bounded {
            node: document.root(),
            document,
        })
    }

    struct SchedulerDownProbe {
        callbacks: Arc<AtomicUsize>,
        targets: Arc<Mutex<Vec<DreamPid>>>,
    }

    fn scheduler_down_probe(
        value: &dyn std::any::Any,
        _env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
        _lease: dreamvm_resources::NativeResourceTypeLease,
        pid: DreamPid,
        _pid_domain: dreamvm_bif_traits::LocalPidDomain,
        _monitor: dreamvm_resources::NativeResourceMonitor,
    ) {
        let value = value.downcast_ref::<SchedulerDownProbe>().unwrap();
        value
            .callbacks
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        value.targets.lock().unwrap().push(pid);
    }

    /// Direct signal wakes can arrive after typed BEAM admission publishes the
    /// child but before the spawn-intent drain installs its Task. That state is
    /// PendingSpawn, not Taskless, so frame work must remain parked.
    #[test]
    fn wake_for_signal_preserves_pending_spawn_introspection() {
        use dreamvm_resources::cross_sched::{IntrospectItems, IntrospectReply};

        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
        let module = sched.atom_table().intern("erlang").unwrap();
        let function = sched.atom_table().intern("node").unwrap();
        let child = sched
            .test_admit_pending_beam(
                SpawnOpts::default(),
                dreamvm_process::SpawnIntent::Mfa {
                    module,
                    function,
                    args: Vec::new(),
                },
            )
            .expect("pending BEAM child admission");

        let reply = IntrospectReply::new();
        let req_ref = sched
            .vm_identity_domain()
            .mint_ref([9_003, 0, 0])
            .expect("valid pending-spawn introspection ref");
        assert!(sched.test_with_resident_ops(|residents| {
            residents.push_pending_introspect(
                &child,
                dreamvm_process::PendingIntrospect {
                    requester: child.clone(),
                    req_ref,
                    items: IntrospectItems::CurrentFunction,
                    reply: reply.clone(),
                },
            )
        }));

        sched.wake_for_signal(child.clone());

        assert!(
            reply.take().is_none(),
            "wake_for_signal must classify PendingSpawn before Taskless"
        );
        assert!(
            sched
                .test_with_resident(&child, |process| !process.pending_introspect_is_empty())
                .unwrap_or(false),
            "the child must retain its pending frame request"
        );

        // An idle drive consumes the indexed intent. The joined activation
        // installs the Task and makes this same scheduler turn dispatchable.
        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Exited(ref pid, ExitReason::Normal, _) if pid == &child),
            "the activated child must run normally: {result:?}"
        );
        let result = reply
            .take()
            .expect("the task-backed child serves pending introspection");
        assert!(
            !matches!(
                result.view(),
                ReprView::Tuple(items)
                    if matches!(items.get(1).map(Term::view), Some(ReprView::Atom(atom)) if atom.atom().as_str() == "undefined")
            ),
            "task-backed current_function must not use the frameless fallback: {result:?}"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn native_spawn_test_operation_rejects_missing_and_retired_callers() {
        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
        let caller = sched.test_admit_resident(SpawnOpts::default());

        assert!(matches!(
            sched.test_request_native_spawn(
                &caller,
                "missing-native-type",
                dreamvm_term::OffHeapTerm::detach(&Term::nil()),
                None,
            ),
            Err(dreamvm_bif_traits::NativeSpawnError::NotSupported)
        ));
        assert!(sched.test_contains_resident(&caller));

        sched.terminate_process(&caller, ExitReason::Kill);
        assert!(!sched.test_contains_resident(&caller));
        assert!(matches!(
            sched.test_request_native_spawn(
                &caller,
                "missing-native-type",
                dreamvm_term::OffHeapTerm::detach(&Term::nil()),
                None,
            ),
            Err(dreamvm_bif_traits::NativeSpawnError::SchedulerGone)
        ));

        let mut other = Scheduler::new(AtomTable::default(), BifTable::new());
        let foreign = other.test_admit_resident(SpawnOpts::default());
        assert!(matches!(
            sched.test_request_native_spawn(
                &foreign,
                "missing-native-type",
                dreamvm_term::OffHeapTerm::detach(&Term::nil()),
                None,
            ),
            Err(dreamvm_bif_traits::NativeSpawnError::SchedulerGone)
        ));
    }

    #[test]
    fn sibling_process_exit_queues_resource_down_on_shared_vm_domain() {
        let mut primary = make_scheduler_with_atom_table(AtomTable::default());
        let mut sibling = primary.new_sibling(SchedulerId(2));
        let target = sibling.test_admit_resident(dreamvm_process::SpawnOpts::default());
        let domain = primary.native_resource_domain();
        let mut transaction =
            dreamvm_resources::NativeResourceTransaction::new("down_module", "test");
        transaction
            .register(
                dreamvm_resources::NativeResourceRegistration::new::<SchedulerDownProbe>()
                    .with_name("scheduler-down-probe")
                    .with_down_callback(Some(scheduler_down_probe)),
            )
            .unwrap();
        let set = Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(&domain), "down_module"),
        );
        let callbacks = Arc::new(AtomicUsize::new(0));
        let targets = Arc::new(Mutex::new(Vec::new()));
        let resource = dreamvm_resources::NativeResourceArc::new(
            SchedulerDownProbe {
                callbacks: Arc::clone(&callbacks),
                targets: Arc::clone(&targets),
            },
            set.lease_for::<SchedulerDownProbe>().unwrap(),
            primary
                .vm_identity_domain()
                .mint_ref([2, 0, 0])
                .expect("active scheduler identity domain"),
        )
        .unwrap();
        let _monitor = resource
            .monitor_process(&target)
            .expect("the sibling process is live");

        sibling.terminate_process(&target, dreamvm_process::ExitReason::Normal);
        assert!(domain.has_pending_finalizers());
        let _ = primary.run_one();
        assert_eq!(callbacks.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(&*targets.lock().unwrap(), &[target]);
    }

    #[test]
    fn idle_scheduler_drains_resource_finalizers_before_reporting_drained() {
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let domain = scheduler.native_resource_domain();
        let mut transaction =
            dreamvm_resources::NativeResourceTransaction::new("finalizer_module", "test");
        transaction
            .register(
                dreamvm_resources::NativeResourceRegistration::new::<SchedulerFinalizerProbe>()
                    .with_name("scheduler-finalizer-probe")
                    .with_destructor(Some(scheduler_finalizer_probe)),
            )
            .unwrap();
        let set = Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(&domain), "finalizer_module"),
        );
        set.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
            .unwrap();

        let callbacks = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = dreamvm_resources::NativeResourceArc::new(
            SchedulerFinalizerProbe {
                callbacks: Arc::clone(&callbacks),
                drops: Arc::clone(&drops),
            },
            set.lease_for::<SchedulerFinalizerProbe>().unwrap(),
            scheduler
                .vm_identity_domain()
                .mint_ref([1, 0, 0])
                .expect("active scheduler identity domain"),
        )
        .unwrap();

        std::thread::spawn(move || drop(resource)).join().unwrap();
        assert!(domain.has_pending_finalizers());
        assert_eq!(callbacks.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert!(matches!(scheduler.run_one(), RunResult::Drained));
        assert_eq!(callbacks.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert!(!domain.has_pending_finalizers());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_callback_send_refusal_retires_the_exact_source_clone() {
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let missing = scheduler
            .vm_identity_domain()
            .mint_pid(91_337, 0)
            .expect("valid local pid outside the resident directory");
        let source = Arc::new(dreamvm_bif_traits::NifCallTermDocument::Tuple(vec![
            Arc::new(dreamvm_bif_traits::NifCallTermDocument::Atom(
                erly_symbols::Atom::known("callback_refusal"),
            )),
        ]));
        let weak = Arc::downgrade(&source);
        let baseline = Arc::strong_count(&source);

        let delivered = {
            let mut callback = SchedulerResourceCallbackEnv {
                kernel: &mut scheduler.kernel,
                _scope: std::marker::PhantomData,
            };
            dreamvm_bif_traits::NifResourceCallbackEnv::nif_send_selected(
                &mut callback,
                &missing,
                Arc::clone(&source),
            )
        };

        assert!(!delivered);
        assert_eq!(Arc::strong_count(&source), baseline);
        assert!(weak.upgrade().is_some());
        drop(source);
        assert!(weak.upgrade().is_none());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_callback_send_publishes_a_local_fun_before_containing_a_routed_wake_panic() {
        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut sender = schedulers.remove(0);
        let mut receiver = schedulers.remove(0);
        let target = spawn_waiting_pid(&mut receiver);
        sender
            .kernel
            .state_mut()
            .set_cross_sched_waker(Box::new(|_| panic!("injected routed wake panic")));
        let message = selected_callback_local_fun_document(sender.vm_identity_domain());

        let accepted = {
            let mut callback = SchedulerResourceCallbackEnv {
                kernel: &mut sender.kernel,
                _scope: std::marker::PhantomData,
            };
            dreamvm_bif_traits::NifResourceCallbackEnv::nif_send_selected(
                &mut callback,
                &target,
                message,
            )
        };

        assert!(accepted, "mailbox publication precedes the wake incident");
        receiver.test_with_resident_ops(|residents| residents.ingest(&target));
        assert_eq!(
            receiver
                .test_with_resident(&target, |process| process.inbox.message_len())
                .expect("callback target remains resident"),
            1,
            "the accepted callback value remains published"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[tokio::test]
    async fn dirty_process_queries_wake_for_every_synchronous_query() {
        use dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyProcessQueries;

        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let pid = identity_domain
            .mint_pid(17, 0)
            .expect("valid local test pid");
        let name = erly_symbols::Atom::known("dirty_query_name");

        let (tx, rx) = mpsc::channel();
        let wake = Arc::new(tokio::sync::Notify::new());
        let queries = Arc::new(SchedulerRustlerDirtyProcessQueries {
            tx,
            wake: Arc::clone(&wake),
            identity_domain,
        });
        let canonical_worker = {
            let queries = Arc::clone(&queries);
            let pid = pid.clone();
            std::thread::spawn(move || queries.canonical_local_pid(&pid))
        };
        tokio::time::timeout(Duration::from_secs(1), wake.notified())
            .await
            .expect("canonical-pid query wakes the scheduler");
        match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            SubstrateQuery::CanonicalLocalPid {
                pid: queried,
                reply,
            } => {
                assert_eq!(queried, pid);
                reply.send(Some(pid.clone())).unwrap();
            }
            _ => panic!("canonical-pid adapter sent the wrong query"),
        }
        assert_eq!(canonical_worker.join().unwrap().unwrap(), Some(pid.clone()));

        let alive_worker = {
            let queries = Arc::clone(&queries);
            let pid = pid.clone();
            std::thread::spawn(move || queries.is_process_alive(&pid))
        };
        tokio::time::timeout(Duration::from_secs(1), wake.notified())
            .await
            .expect("liveness query wakes the scheduler");
        match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            SubstrateQuery::IsProcessAlive {
                pid: queried,
                reply,
            } => {
                assert_eq!(queried, pid);
                reply.send(true).unwrap();
            }
            _ => panic!("liveness adapter sent the wrong query"),
        }
        assert!(alive_worker.join().unwrap().unwrap());

        let whereis_worker = {
            let queries = Arc::clone(&queries);
            let name = name.clone();
            std::thread::spawn(move || queries.whereis_pid(&name))
        };
        tokio::time::timeout(Duration::from_secs(1), wake.notified())
            .await
            .expect("whereis query wakes the scheduler");
        match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            SubstrateQuery::Whereis {
                name: queried,
                reply,
            } => {
                assert_eq!(queried, name);
                reply.send(Some(pid.clone())).unwrap();
            }
            _ => panic!("whereis adapter sent the wrong query"),
        }
        assert_eq!(whereis_worker.join().unwrap().unwrap(), Some(pid));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn dirty_process_query_shutdown_releases_waiting_worker() {
        use dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyProcessQueries;

        let (tx, rx) = mpsc::channel();
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let queries = Arc::new(SchedulerRustlerDirtyProcessQueries {
            tx,
            wake: Arc::new(tokio::sync::Notify::new()),
            identity_domain: identity_domain.clone(),
        });
        let worker = {
            let queries = Arc::clone(&queries);
            std::thread::spawn(move || {
                queries.whereis_pid(&erly_symbols::Atom::known("shutdown_query"))
            })
        };

        let pending = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(pending);
        assert!(
            worker.join().unwrap().is_err(),
            "dropping a queued query must close its reply and release the worker"
        );
        drop(rx);
        assert!(
            queries
                .is_process_alive(
                    &identity_domain
                        .mint_pid(1, 0)
                        .expect("valid local test pid"),
                )
                .is_err(),
            "a stopped scheduler must reject new synchronous queries"
        );
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[tokio::test]
    async fn dirty_process_effect_wakes_and_preserves_typed_send() {
        use dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyProcessEffects;

        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let caller = identity_domain
            .mint_pid(17, 0)
            .expect("valid local caller pid");
        let target = identity_domain
            .mint_pid(18, 0)
            .expect("valid local target pid");
        let (tx, rx) = mpsc::channel();
        let wake = Arc::new(tokio::sync::Notify::new());
        let effects = Arc::new(SchedulerRustlerDirtyProcessEffects {
            tx,
            wake: Arc::clone(&wake),
            identity_domain,
        });
        let worker = {
            let effects = Arc::clone(&effects);
            let caller = caller.clone();
            let target = target.clone();
            std::thread::spawn(move || effects.nif_send(&caller, &target, Term::int(91)))
        };

        tokio::time::timeout(Duration::from_secs(1), wake.notified())
            .await
            .expect("dirty NIF-send effect wakes the scheduler");
        match rx.recv_timeout(Duration::from_secs(1)).unwrap() {
            SubstrateQuery::RustlerNifSend {
                caller: submitted_caller,
                target: submitted_target,
                msg: submitted_msg,
                reply,
            } => {
                assert_eq!(submitted_caller, caller);
                assert_eq!(submitted_target, target);
                assert_eq!(submitted_msg.into_term(), Term::int(91));
                reply.send(true).unwrap();
            }
            _ => panic!("dirty effect adapter sent the wrong operation"),
        }
        assert!(worker.join().unwrap().unwrap());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn dirty_process_effect_shutdown_releases_waiting_worker() {
        use dreamvm_bif_erlang::dirty_rustler_vm::RustlerDirtyProcessEffects;

        let (tx, rx) = mpsc::channel();
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let effects = Arc::new(SchedulerRustlerDirtyProcessEffects {
            tx,
            wake: Arc::new(tokio::sync::Notify::new()),
            identity_domain: identity_domain.clone(),
        });
        let caller = identity_domain
            .mint_pid(17, 0)
            .expect("valid local caller pid");
        let target = identity_domain
            .mint_pid(18, 0)
            .expect("valid local target pid");
        let worker = {
            let effects = Arc::clone(&effects);
            let caller = caller.clone();
            let target = target.clone();
            std::thread::spawn(move || effects.nif_send(&caller, &target, Term::int(1)))
        };

        let pending = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(pending);
        assert!(
            worker.join().unwrap().is_err(),
            "dropping a queued effect must close its reply and release the worker"
        );
        drop(rx);
        assert!(
            effects.nif_send(&caller, &target, Term::int(2)).is_err(),
            "a stopped scheduler must reject new synchronous effects"
        );
    }

    struct PortOwnerProbe(mpsc::Sender<DreamPid>);

    impl NifResource for PortOwnerProbe {
        const RESOURCE_NAME: &'static str = "abnormal_port_owner_probe";

        fn live_count() -> &'static AtomicUsize {
            &LIVE_PORT_OWNER_PROBES
        }
    }

    impl OnOwnerDown for PortOwnerProbe {
        fn on_owner_down(&self, owner: &DreamPid) {
            self.0
                .send(owner.clone())
                .expect("owner-down observer remains live");
        }
    }

    macro_rules! lit {
        ($value:expr) => {
            Operand::Literal(Box::new(ModuleValue::Small($value)))
        };
    }

    fn off(term: Term) -> dreamvm_term::OffHeapTerm {
        dreamvm_term::OffHeapTerm::detach(&term)
    }

    fn spawn_portable_test_module(
        scheduler: &mut Scheduler,
        module: DreamModule,
        entry: EntryPoint,
        opts: SpawnOpts,
    ) -> DreamPid {
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate the test module through the joined authority");
        scheduler.spawn_activated_module(module, entry, opts)
    }

    // -----------------------------------------------------------------------
    // Test helpers
    // -----------------------------------------------------------------------

    /// Assemble a minimal `DreamModule` from a flat instruction list.
    ///
    /// Scans for `Label` instructions and records their offsets. Registers a
    /// function entry at `entry_label` with the given name and arity. The
    /// function atom is interned into `atom_table`.
    fn make_module(
        atom_table: &AtomTable,
        name: &str,
        func_name: &str,
        arity: u32,
        entry_label: u32,
        instructions: Vec<Instruction>,
    ) -> (DreamModule, AtomIndex) {
        make_module_with_atoms(atom_table, name, func_name, arity, entry_label, [], |_| {
            instructions
        })
    }

    /// Assemble a portable test module whose instructions name additional
    /// atoms in the same exact image as the module and entry function.
    fn make_module_with_atoms<const N: usize>(
        atom_table: &AtomTable,
        name: &str,
        func_name: &str,
        arity: u32,
        entry_label: u32,
        atom_names: [&str; N],
        build_instructions: impl FnOnce([ModuleAtomIndex; N]) -> Vec<Instruction>,
    ) -> (DreamModule, AtomIndex) {
        let module_atom = name
            .parse::<erly_symbols::Atom>()
            .expect("test module name is a canonical atom");
        let function_atom = func_name
            .parse::<erly_symbols::Atom>()
            .expect("test function name is a canonical atom");
        let additional_atoms = atom_names.map(|name| {
            name.parse::<erly_symbols::Atom>()
                .expect("test instruction atom is canonical")
        });
        let atom_image = PortableModuleAtomImage::deduplicated(
            std::iter::once(module_atom.clone())
                .chain(std::iter::once(function_atom.clone()))
                .chain(additional_atoms.iter().cloned()),
        )
        .expect("test module atom image");
        let module_locus = atom_image
            .locus_of(&module_atom)
            .expect("test module name belongs to its image");
        let function_locus = atom_image
            .locus_of(&function_atom)
            .expect("test function name belongs to its image");
        let additional_loci = additional_atoms.map(|atom| {
            atom_image
                .locus_of(&atom)
                .expect("test instruction atom belongs to its image")
        });
        let instructions = build_instructions(additional_loci);
        let func_idx = atom_table.intern(func_name).unwrap();

        let mut label_offsets = dreamvm_ir::LabelOffsets::new();
        for (i, instr) in instructions.iter().enumerate() {
            if let Instruction::Label { n } = instr {
                label_offsets.insert(Label(*n), i);
            }
        }

        let entry = Label(entry_label);
        let functions = vec![FunctionIr {
            name: function_locus,
            arity,
            entry,
        }];

        let module = DreamModule::with_defaults(
            atom_image,
            module_locus,
            functions,
            instructions,
            label_offsets,
        );

        (module, func_idx)
    }

    /// Build a trivial "return a constant" module.
    fn trivial_module(atom_table: &AtomTable, name: &str, value: i64) -> (DreamModule, AtomIndex) {
        make_module(
            atom_table,
            name,
            "run",
            0,
            1,
            vec![
                Instruction::Label { n: 1 },
                Instruction::Move {
                    src: lit!(value),
                    dst: Register::X(0),
                },
                Instruction::Return,
            ],
        )
    }

    /// Build a tight infinite-loop module: `Label(1); CallOnly Label(1)`.
    ///
    /// This is the shape `loop() -> loop().` actually compiles to: the only
    /// iteration construct Erlang has is recursion, so the compiler emits a
    /// `call_only` back to the function's own entry label. It matters that the
    /// fixture is that shape rather than a bare `Jump`: reductions are charged
    /// per *call*, so a call-free backward branch burns no reductions at all
    /// and only ever ends its slot on the `SLOT_STEP_CAP` safety valve. The
    /// self tail call charges one reduction per iteration, so the process burns
    /// a full `SLOT_BUDGET` per slot and yields at the reduction boundary --
    /// which is what the preemption tests are about (A.3).
    fn infinite_loop_module(atom_table: &AtomTable, name: &str) -> (DreamModule, AtomIndex) {
        make_module(
            atom_table,
            name,
            "run",
            0,
            1,
            vec![
                Instruction::Label { n: 1 },
                Instruction::CallOnly {
                    arity: 0,
                    label: Label(1),
                },
            ],
        )
    }

    /// Build a module that calls `erlang:yield/0` once, then returns `ok`.
    ///
    /// `Label(1); CallExt erlang:yield/0; Move ok X0; Return`. The `yield/0`
    /// default dispatch zeroes `fcalls`, so the following instruction trips the
    /// reduction boundary and the process yields the slot. This deliberately
    /// emulates OTP's loader-selected `i_yield` instruction.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn yield_once_module(atom_table: &AtomTable) -> (DreamModule, AtomIndex) {
        make_module_with_atoms(
            atom_table,
            "yielder",
            "run",
            0,
            1,
            ["erlang", "yield", "ok"],
            |[erlang, yield_fn, ok]| {
                vec![
                    Instruction::Label { n: 1 },
                    Instruction::CallExt {
                        arity: 0,
                        dest: ExtFunc {
                            module: erlang,
                            function: yield_fn,
                            arity: 0,
                            bif_slot: None,
                        },
                    },
                    Instruction::Move {
                        src: Operand::Literal(Box::new(ModuleValue::Atom(ok))),
                        dst: Register::X(0),
                    },
                    Instruction::Return,
                ]
            },
        )
    }

    /// Build a tail-recursive loop that calls a multi-cost BIF every iteration,
    /// aligned so the slot's reduction boundary falls *inside* the BIF charge.
    ///
    /// ```text
    /// Label(1)  CallOnly Label(2)          -- 1 reduction  \  two-reduction
    /// Label(2)  CallOnly Label(3)          -- 1 reduction  /  prologue
    /// Label(3)  CallExt  os:timestamp/0    -- 1 (call) + 2 (BIF body)  \ loop,
    ///           CallOnly Label(3)          -- 1 reduction              / 4 each
    /// ```
    ///
    /// Only calls and returns charge a reduction, and an *instruction* charge
    /// is always 1, so an instruction can never drive `fcalls` below zero: the
    /// dispatcher subtracts the cost and yields on `fcalls <= 0` before running
    /// the instruction, landing exactly on zero. Overshoot can therefore only
    /// come from a BIF body charging more than the budget left after the
    /// `CallExt` that reached it -- which is precisely the accounting under
    /// test, and precisely what the alignment below arranges.
    ///
    /// The loop costs 4 reductions per iteration and `SLOT_BUDGET` is 4000, a
    /// multiple of 4, so entering the loop with the full budget would put every
    /// boundary on a call instruction and never overshoot. The two-reduction
    /// prologue offsets the loop's starting budget to 3998 == 2 (mod 4), so
    /// after 999 iterations the loop head is reached with exactly 2 reductions
    /// left: the `CallExt` takes it to 1 (no yield), and `os:timestamp/0`'s
    /// declared cost of 2 takes it to -1. The loop never returns; the scheduler
    /// preempts it at the reduction boundary.
    fn timestamp_loop_module(atom_table: &AtomTable, name: &str) -> (DreamModule, AtomIndex) {
        make_module_with_atoms(
            atom_table,
            name,
            "run",
            0,
            1,
            ["os", "timestamp"],
            |[os, timestamp_fn]| {
                vec![
                    Instruction::Label { n: 1 },
                    Instruction::CallOnly {
                        arity: 0,
                        label: Label(2),
                    },
                    Instruction::Label { n: 2 },
                    Instruction::CallOnly {
                        arity: 0,
                        label: Label(3),
                    },
                    Instruction::Label { n: 3 },
                    Instruction::CallExt {
                        arity: 0,
                        dest: ExtFunc {
                            module: os,
                            function: timestamp_fn,
                            arity: 0,
                            bif_slot: None,
                        },
                    },
                    Instruction::CallOnly {
                        arity: 0,
                        label: Label(3),
                    },
                ]
            },
        )
    }

    /// Build a scheduler wired with a fresh atom table and BIF table.
    fn make_scheduler_with_atom_table(atom_table: AtomTable) -> Scheduler {
        let bif_table = BifTable::new();
        Scheduler::new(atom_table, bif_table)
    }

    fn drain_os_signal_queue(scheduler: &mut Scheduler) {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        scheduler.deliver_async_io_messages();
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            for _ in 0..64 {
                scheduler.deliver_async_io_messages();
                if !scheduler.vm_registries().os_signal_inbox.has_pending()
                    && scheduler.io.pending_selected_os_signal.is_none()
                {
                    return;
                }
            }
            panic!("selected OS-signal fan-out exceeded its bounded stage budget");
        }
    }

    #[test]
    fn scheduler_drop_closes_retained_on_load_effect_after_resident_sweep() {
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let environment = scheduler.arc_environment();
        scheduler.on_load_terminal_effects.push_back(
            crate::task::OnLoadCoordinatorTerminalEffect {
                destination: crate::task::OnLoadCoordinatorDestination::CodeService {
                    operation: 7,
                },
                module: erly_symbols::Atom::from_utf8(b"shutdown_on_load")
                    .expect("test module atom"),
                phase: dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
                outcome: crate::task::OnLoadCoordinatorTerminalOutcome::Terminated,
                retry_after_capacity_epoch: Some(0),
            },
        );

        drop(scheduler);

        assert!(
            environment
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_closed(),
            "retained shutdown work fails closed instead of losing its route"
        );
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn scheduler_drop_discards_only_its_shared_autoload_intents() {
        let mut first = make_scheduler_with_atom_table(AtomTable::default());
        let mut second = first.new_sibling(SchedulerId(2));
        let environment = first.arc_environment();
        let module = AtomIndex::pack(
            erly_symbols::Atom::from_utf8(b"native_apply_shutdown_autoload")
                .expect("test module atom"),
            0,
            0,
        );
        let first_intent = crate::autoload::ModuleLoadIntentId::new(first.id, 41);
        let second_intent = crate::autoload::ModuleLoadIntentId::new(second.id, 42);
        let first_wake = first.runtime_helper_pid.clone();
        let second_wake = second.runtime_helper_pid.clone();
        let flight = {
            let mut coordinator = environment
                .autoload
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let crate::autoload::BeginFlight::Leader(flight) =
                coordinator.begin_intent(&module, first_intent, &first_wake)
            else {
                panic!("the first scheduler owns the test flight")
            };
            assert!(matches!(
                coordinator.begin_intent(&module, second_intent, &second_wake),
                crate::autoload::BeginFlight::Waiting
            ));
            flight
        };

        for (scheduler, intent, pid) in [
            (&mut first, first_intent, first_wake),
            (&mut second, second_intent, second_wake.clone()),
        ] {
            let key = pid
                .local_parts(scheduler.vm_identity_domain())
                .expect("the helper belongs to the shared VM");
            assert!(
                scheduler
                    .io
                    .module_load_intents
                    .insert(
                        intent,
                        crate::io::PendingModuleLoadOperation::SpawnIntent {
                            pid,
                            module: module.clone(),
                            completion: None,
                        },
                    )
                    .is_none()
            );
            assert!(
                scheduler
                    .io
                    .spawn_module_load_intents
                    .insert(key, intent)
                    .is_none()
            );
        }

        drop(first);

        let mut coordinator = environment
            .autoload
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let wakes =
            coordinator.complete(&module, flight, crate::autoload::AutoloadCompletion::Loaded);
        assert_eq!(wakes.intent_owners, vec![second_wake]);
        assert!(coordinator.take_intent_completion(first_intent).is_none());
        assert!(matches!(
            coordinator.take_intent_completion(second_intent),
            Some(crate::autoload::AutoloadCompletion::Loaded)
        ));
        drop(coordinator);
        drop(second);
    }

    #[test]
    fn retained_on_load_recovery_reports_and_wakes_one_capacity_wait() {
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let full = scheduler.test_resident_count() as u32;
        scheduler.set_max_processes(full);
        scheduler.on_load_terminal_effects.push_back(
            crate::task::OnLoadCoordinatorTerminalEffect {
                destination: crate::task::OnLoadCoordinatorDestination::CodeService {
                    operation: 11,
                },
                module: erly_symbols::Atom::from_utf8(b"capacity_on_load")
                    .expect("test module atom"),
                phase: dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
                outcome: crate::task::OnLoadCoordinatorTerminalOutcome::Terminated,
                retry_after_capacity_epoch: None,
            },
        );

        let wait = match scheduler.run_one() {
            RunResult::ProcessCapacityWait(wait) => wait,
            other => panic!("retained recovery must report capacity wait, got {other:?}"),
        };
        assert_eq!(scheduler.on_load_terminal_effects.len(), 1);
        assert_eq!(
            scheduler.on_load_terminal_effects[0].retry_after_capacity_epoch,
            Some(wait.epoch())
        );

        let notified = scheduler.scheduler_inbox_notify().notified_owned();
        tokio::pin!(notified);
        notified.as_mut().enable();
        scheduler.set_max_processes(full + 1);
        assert_ne!(
            scheduler.kernel.state().process_capacity_epoch(),
            wait.epoch(),
            "a full admission gaining one seat advances the exact epoch"
        );
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("capacity wake test runtime")
            .block_on(notified);
        scheduler.park_for_process_capacity(wait);
    }

    #[test]
    fn failed_host_reaper_wakes_sibling_capacity_wait_for_one_recovery() {
        struct IdleHost;

        impl dreamvm_rust_process::RustProcess for IdleHost {
            fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
                Vec::new()
            }
        }

        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut waiter = schedulers.remove(0);
        let mut reaper = schedulers.remove(0);
        let failed_host = reaper
            .admit_root_rust_host(
                IdleHost,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "capacity_reap_host"),
            )
            .expect("the failed-host fixture reserves one process seat");
        let full = (waiter.test_resident_count() + reaper.test_resident_count()) as u32;
        waiter.set_max_processes(full);
        waiter
            .on_load_terminal_effects
            .push_back(crate::task::OnLoadCoordinatorTerminalEffect {
                destination: crate::task::OnLoadCoordinatorDestination::CodeService {
                    operation: 13,
                },
                module: erly_symbols::Atom::from_utf8(b"capacity_reap_on_load")
                    .expect("test module atom"),
                phase: dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
                outcome: crate::task::OnLoadCoordinatorTerminalOutcome::Terminated,
                retry_after_capacity_epoch: None,
            });

        let wait = match waiter.run_one() {
            RunResult::ProcessCapacityWait(wait) => wait,
            other => panic!("full sibling must report capacity wait, got {other:?}"),
        };
        let notified = waiter.scheduler_inbox_notify().notified_owned();
        tokio::pin!(notified);
        notified.as_mut().enable();

        reaper.reap_failed_hosted_service_start(&failed_host);
        assert_eq!(
            waiter.kernel.state().process_capacity_epoch(),
            wait.epoch() + 1,
            "the exact failed-host close releases one shared process seat"
        );
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("cross-scheduler capacity wake runtime")
            .block_on(notified);
        waiter.park_for_process_capacity(wait);

        let _ = waiter.run_one();
        assert!(
            waiter.on_load_terminal_effects.is_empty(),
            "one epoch movement consumes the sole retained recovery effect"
        );
        let settled_epoch = waiter.kernel.state().process_capacity_epoch();
        reaper.reap_failed_hosted_service_start(&failed_host);
        assert_eq!(
            waiter.kernel.state().process_capacity_epoch(),
            settled_epoch,
            "reaping the same failed host again cannot release or wake twice"
        );
    }

    #[test]
    fn portable_activation_rejects_a_third_unpurged_generation_without_mutation() {
        let atom_table = AtomTable::default();
        let (first, _) = trivial_module(&atom_table, "joined_register_limit", 1);
        let (second, _) = trivial_module(&atom_table, "joined_register_limit", 2);
        let (third, _) = trivial_module(&atom_table, "joined_register_limit", 3);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let name = scheduler
            .atom_table()
            .intern("joined_register_limit")
            .expect("test module atom");
        let first = scheduler
            .activate_portable_module(Arc::new(first))
            .expect("first generation joins both authorities");
        let second = scheduler
            .activate_portable_module(Arc::new(second))
            .expect("second generation joins both authorities");
        let third = scheduler
            .activate_portable_module(Arc::new(third))
            .expect_err("a third portable owner requires the old generation to be purged");
        #[cfg(not(all(feature = "term-heap-kernel-migration", target_pointer_width = "64")))]
        assert!(matches!(
            third,
            PortableModuleBatchActivationError::Staging {
                source: StageModuleError::NotPurged { .. }
            }
        ));
        #[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
        assert!(matches!(
            third,
            PortableModuleBatchActivationError::BatchReservation {
                source: ModuleActivationBatchReservationFailure::Rejected(ref failures)
            } if matches!(failures.as_slice(), [StageModuleError::NotPurged { .. }])
        ));

        let dispatch = scheduler
            .acquire_current_dispatch_module(&name)
            .expect("second generation remains the sole current dispatch owner");
        let callable = scheduler
            .code_server()
            .acquire_current_for_dispatch(name.atom())
            .expect("second generation remains callable current");
        assert!(Arc::ptr_eq(&dispatch, &second));
        assert!(Arc::ptr_eq(&callable, &second));
        assert!(!Arc::ptr_eq(&dispatch, &first));
    }

    #[test]
    fn sibling_registration_reads_the_same_exact_dispatch_owner() {
        let atom_table = AtomTable::default();
        let (first, _) = trivial_module(&atom_table, "joined_register_siblings", 1);
        let (second, _) = trivial_module(&atom_table, "joined_register_siblings", 2);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let name = scheduler
            .atom_table()
            .intern("joined_register_siblings")
            .expect("test module atom");
        let first = scheduler
            .activate_portable_module(Arc::new(first))
            .expect("first generation joins both authorities");
        let second = scheduler
            .activate_portable_module(Arc::new(second))
            .expect("second generation joins both authorities");
        let set = SchedulerSet::build(scheduler, 2);
        let mut schedulers = set.into_schedulers();
        let left = schedulers.remove(0);
        let right = schedulers.remove(0);

        let left_dispatch = left
            .acquire_current_dispatch_module(&name)
            .expect("one sibling generation remains dispatchable");
        let right_dispatch = right
            .acquire_current_dispatch_module(&name)
            .expect("the sibling registry exposes the same current owner");
        assert!(Arc::ptr_eq(&left_dispatch, &right_dispatch));
        assert!(Arc::ptr_eq(&right_dispatch, &second));
        assert!(!Arc::ptr_eq(&right_dispatch, &first));
    }

    #[test]
    fn unpublished_activation_is_not_executable_until_registry_commit() {
        let atom_table = AtomTable::default();
        let (first, _) = trivial_module(&atom_table, "portable_publish_barrier", 1);
        let (second, _) = trivial_module(&atom_table, "portable_publish_barrier", 2);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let name = scheduler
            .atom_table()
            .intern("portable_publish_barrier")
            .expect("test module atom");
        let first = scheduler
            .activate_portable_module(Arc::new(first))
            .expect("first generation enters the dispatch registry");
        let second = scheduler.activate_test_module_unpublished(second);

        let before = scheduler
            .acquire_current_dispatch_module(&name)
            .expect("the first generation remains current before publication");
        assert!(Arc::ptr_eq(&before, &first));
        assert!(!Arc::ptr_eq(&before, &second));

        scheduler
            .publish_module_registration_batch(vec![Arc::clone(&second)])
            .expect("the exact activated owner publishes atomically");
        let after = scheduler
            .acquire_current_dispatch_module(&name)
            .expect("the published generation becomes current");
        assert!(Arc::ptr_eq(&after, &second));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn wedge_snapshot_preserves_owned_taskless_facts_and_message_order() {
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let placeholder = scheduler.runtime_helper_pid.clone();
        let taskless = scheduler.test_admit_resident(SpawnOpts::default());
        assert!(placeholder.id() < taskless.id());

        let name = scheduler.atom_table().intern("wedge_named").unwrap();
        scheduler
            .test_with_resident_ops(|residents| residents.register_name(name, taskless.clone()))
            .unwrap();
        scheduler
            .test_with_resident_mut_rescheduled(&taskless, |process| {
                process.status = ProcessStatus::Suspended;
            })
            .unwrap();
        for value in [11_i64, 22] {
            assert!(scheduler.test_with_resident_ops(|residents| {
                residents.deliver_external(
                    &taskless,
                    Term::tuple(vec![
                        Term::atom(erly_symbols::Atom::known("wedge_message")),
                        Term::from(value),
                    ]),
                )
            }));
        }

        let expected = format!(
            concat!(
                "live processes:\n",
                "  pid={} kind=placeholder status=Runnable ",
                "module=<internal-placeholder> ip=0 mbox=0\n",
                "  pid={} name=wedge_named kind=task status=Suspended ",
                "module=<no-task> ip=0 mbox=2\n",
                "      msg[0]={{wedge_message,11}}\n",
                "      msg[1]={{wedge_message,22}}\n",
            ),
            placeholder.id(),
            taskless.id(),
        );
        assert_eq!(Scheduler::render_process_snapshot(&mut scheduler), expected);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_wedge_snapshot_uses_the_owned_process_summary() {
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let placeholder = scheduler.runtime_helper_pid.clone();
        let taskless = scheduler.test_admit_resident(SpawnOpts::default());
        assert!(placeholder.id() < taskless.id());

        let name = scheduler.atom_table().intern("wedge_named").unwrap();
        scheduler
            .test_with_resident_ops(|residents| residents.register_name(name, taskless.clone()))
            .unwrap();
        scheduler
            .test_with_resident_mut_rescheduled(&taskless, |process| {
                process.status = ProcessStatus::Suspended;
            })
            .unwrap();

        let expected = format!(
            concat!(
                "live processes:\n",
                "  pid={} kind=placeholder status=Runnable ",
                "module=<internal-placeholder> ip=0 mbox=0\n",
                "  pid={} name=wedge_named kind=task status=Suspended ",
                "module=<no-task> ip=0 mbox=0\n",
            ),
            placeholder.id(),
            taskless.id(),
        );
        assert_eq!(Scheduler::render_process_snapshot(&mut scheduler), expected);
    }

    /// A wedge report must not describe a native (Rust-hosted) process as a
    /// BEAM task with no code.
    ///
    /// The renderer's only execution-owner question used to be "does a BEAM
    /// task exist for this pid?". A native host never has one, so every
    /// Rust-hosted process rendered `kind=task module=<no-task>` -- which reads
    /// as a BEAM process whose module went missing, i.e. as a VM bug, rather
    /// than as a process whose execution owner is a Rust host that the report
    /// simply is not describing.
    #[test]
    fn wedge_snapshot_names_a_native_host_rather_than_calling_it_a_codeless_task() {
        use dreamvm_rust_process::RustProcess;

        struct Idle;
        impl RustProcess for Idle {
            fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
                Vec::new()
            }
        }

        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let host = scheduler
            .admit_root_rust_host(
                Idle,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "wedge_probe_host"),
            )
            .expect("test process capacity");

        let snapshot = Scheduler::render_process_snapshot(&mut scheduler);
        let line = snapshot
            .lines()
            .find(|line| line.contains(&format!("pid={}", host.id())))
            .unwrap_or_else(|| panic!("the native host must appear in the snapshot:\n{snapshot}"));

        assert!(
            line.contains("kind=native"),
            "a Rust-hosted process must be reported as native, got: {line}"
        );
        assert!(
            !line.contains("<no-task>"),
            "a native host has no BEAM task by construction; reporting the \
             absence as a missing module is a false defect report: {line}"
        );
        assert!(
            line.contains("wedge_probe_host"),
            "the report must name the native host type so the reader knows \
             which host to look at: {line}"
        );
    }

    /// A wedge report must not describe a process that holds a queued signal as
    /// having nothing to do.
    ///
    /// `mbox` counts folded MESSAGES only: `Inbox::message_len` excludes
    /// `InboxEntry::Signal`, and `Inbox::peek_all` skips them. A process parked
    /// with an unprocessed link/monitor/exit signal therefore rendered exactly
    /// like an idle process with an empty mailbox, which sends the reader
    /// looking for the wrong waiter.
    #[test]
    fn wedge_snapshot_reports_a_queued_signal_instead_of_an_empty_mailbox() {
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let parked = scheduler.test_admit_resident(SpawnOpts::default());
        let linker = scheduler.test_admit_resident(SpawnOpts::default());

        scheduler
            .test_with_resident_mut_preserving_membership(&parked, |process| {
                process.push_signal(dreamvm_process::Signal::link(linker.clone()));
            })
            .expect("freshly spawned resident");

        let snapshot = Scheduler::render_process_snapshot(&mut scheduler);
        let line = snapshot
            .lines()
            .find(|line| line.contains(&format!("pid={} ", parked.id())))
            .unwrap_or_else(|| panic!("the parked process must appear:\n{snapshot}"));

        assert!(
            line.contains("mbox=0"),
            "a signal is not a message, so the message count stays 0: {line}"
        );
        assert!(
            line.contains("sigs=1"),
            "a queued signal is pending work and must be reported, otherwise \
             the wedge report claims this process has nothing to do: {line}"
        );
    }

    /// `SpawnOpts` with `ProcessPriority::High`.
    fn high_priority_opts() -> SpawnOpts {
        SpawnOpts {
            priority: Some(ProcessPriority::High),
            ..Default::default()
        }
    }

    /// A contained panic that unwound while holding a shared environment lock
    /// must not make the VM unusable for every scheduler that follows.
    ///
    /// The code server and code path are held by every scheduler on module-miss
    /// and code-loading paths. Resolving a poisoned one with `unwrap` re-raised
    /// the original panic on whichever scheduler thread arrived next, outside
    /// any `catch_unwind`, turning one contained `rust_panic` into a permanent
    /// VM-wide failure. Their critical sections are plain container work, so
    /// recovery is correct; see the "Mutex poisoning" section of
    /// `docs/stewardship/resilience.md`. Dispatch publication is lock-free and
    /// remains independently observable after either panic.
    #[test]
    fn poisoned_environment_locks_still_serve_code_queries() {
        let sched = make_scheduler_with_atom_table(AtomTable::default());
        let env = Arc::clone(&sched.env);

        for poison in [0usize, 1] {
            let env = Arc::clone(&env);
            let panicked = std::thread::spawn(move || {
                match poison {
                    0 => {
                        let _g = env.code_server.lock().unwrap();
                        panic!("contained panic while holding the code server");
                    }
                    _ => {
                        let _g = env.code_path.write().unwrap();
                        panic!("contained panic while holding the code path");
                    }
                };
            })
            .join();
            assert!(panicked.is_err(), "the helper thread must have panicked");
        }

        // Every reader still answers rather than re-raising the panic.
        let missing = sched.atom_table().intern("nope").expect("atom capacity");
        assert!(sched.acquire_current_dispatch_module(&missing).is_none());
        let _path = sched.code_path();
        let _server = sched.code_server();
    }

    #[test]
    fn abnormal_port_exit_revokes_the_non_trapping_owner_exactly_once() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = sched.test_admit_resident(SpawnOpts::default());
        let owner = sched
            .capture_resource_owner(&pid)
            .expect("new process has an owner capability");
        let (down_tx, down_rx) = mpsc::channel();
        let resource =
            Resource::new_owned(PortOwnerProbe(down_tx), &owner).expect("track the port owner");
        let port = sched
            .vm_identity_domain()
            .mint_port(7)
            .expect("the test port fits this scheduler VM");
        let reason = ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("port_failure")));

        sched.deliver_port_exit_signal(&port, &pid, reason);

        assert!(!sched.is_alive(&pid));
        assert_eq!(
            down_rx
                .recv_timeout(std::time::Duration::from_secs(1))
                .expect("port-owner cleanup fires"),
            pid
        );
        assert!(
            down_rx
                .recv_timeout(std::time::Duration::from_millis(25))
                .is_err(),
            "port-owner hook fires exactly once"
        );
        assert_eq!(
            resource.track_owner(&owner),
            Err(ResourceOwnerError::OwnerExited)
        );
    }

    struct PanickingRustHost;

    impl dreamvm_rust_process::RustProcess for PanickingRustHost {
        fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
            panic!("scheduler-driven Rust host failed")
        }
    }

    #[test]
    fn rust_host_panic_reports_into_owner_aware_scheduler_teardown() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = sched
            .admit_root_rust_host(
                PanickingRustHost,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "panic_probe"),
            )
            .expect("test process capacity");
        let owner = sched
            .capture_resource_owner(&pid)
            .expect("native host has an owner capability");
        let (down_tx, down_rx) = mpsc::channel();
        let resource =
            Resource::new_owned(PortOwnerProbe(down_tx), &owner).expect("track native host owner");
        sched.test_with_resident_ops(|residents| residents.send(&pid, Term::from(1_i64)));

        let _ = sched.run_one();

        assert!(!sched.is_alive(&pid));
        assert_eq!(
            down_rx
                .recv_timeout(std::time::Duration::from_secs(1))
                .expect("native host owner-down fires"),
            pid
        );
        assert!(
            down_rx
                .recv_timeout(std::time::Duration::from_millis(25))
                .is_err(),
            "native host owner-down fires exactly once"
        );
        assert_eq!(
            resource.track_owner(&owner),
            Err(ResourceOwnerError::OwnerExited)
        );
    }

    // -----------------------------------------------------------------------
    // Test: Scheduler::new() creates empty state
    // -----------------------------------------------------------------------

    #[test]
    fn new_scheduler_has_no_runnable_tasks_but_reserves_an_internal_pid() {
        // Scheduler-side ETS helpers have an unregistered owner pid. It is not
        // the BEAM application controller and has no runnable task.
        let sched = make_scheduler_with_atom_table(AtomTable::default());
        assert_eq!(
            sched.process_count(),
            0,
            "fresh scheduler must have no runnable tasks"
        );
        assert_eq!(
            sched.test_resident_count(),
            1,
            "the scheduler retains its internal ETS-owner resident"
        );
    }

    #[test]
    fn external_wait_observes_the_nearest_vm_timer_deadline() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        assert_eq!(sched.time_until_next_timer(), None);

        let clock = sched.enable_virtual_clock();
        clock.freeze();
        let now = u64::try_from(sched.env.vm_registries.virtual_clock.mono_ns().max(0) / 1_000_000)
            .unwrap();
        let pid = sched.test_admit_resident(SpawnOpts::default());
        sched.test_arm_receive_timer(&pid, now + 125, 0);

        assert_eq!(
            sched.time_until_next_timer(),
            Some(Duration::from_millis(125))
        );

        clock.advance(Duration::from_millis(200));
        assert_eq!(
            sched.time_until_next_timer(),
            Some(Duration::ZERO),
            "an overdue timer must prevent an external runtime wait"
        );
    }

    // -----------------------------------------------------------------------
    // Test: Scheduler::spawn enqueues a runnable task; pid returned
    // -----------------------------------------------------------------------

    #[test]
    fn direct_spawn_joins_activation_before_enqueuing_a_runnable_task() {
        let atom_table = AtomTable::default();
        let (module, func_idx) = trivial_module(&atom_table, "trivial", 42);

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let module_name = sched
            .atom_table()
            .intern("trivial")
            .expect("test module atom");
        let pid = sched.spawn(
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        assert_eq!(sched.process_count(), 1, "one task must be enqueued");
        assert!(sched.test_contains_resident(&pid), "pid must be resident");
        let dispatch = sched
            .acquire_current_dispatch_module(&module_name)
            .expect("direct spawn publishes one dispatch owner");
        let callable = sched
            .code_server()
            .acquire_current_for_dispatch(module_name.atom())
            .expect("direct spawn publishes one callable owner");
        assert!(Arc::ptr_eq(&dispatch, &callable));
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_direct_entry_imports_owned_arguments_before_publication() {
        let atom_table = AtomTable::default();
        let (module, function) = make_module(
            &atom_table,
            "selected_direct_argument",
            "run",
            1,
            1,
            vec![Instruction::Label { n: 1 }, Instruction::Return],
        );
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let argument = erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("owned")),
            erly_etf::Term::Integer(41),
        ]);
        let entry = scheduler
            .prepare_selected_direct_entry(function, &[argument.clone()])
            .expect("portable argument preparation succeeds");
        let pid = scheduler
            .try_spawn(module, entry, SpawnOpts::default())
            .expect("the private child imports and publishes");

        let result = scheduler
            .run_entry(&pid)
            .expect("the entry returns its first argument");
        let result = dreamvm_etf::owned_to_etf(result)
            .expect("the selected return owner converts to portable ETF");
        assert_eq!(result, argument);
    }

    #[test]
    fn portable_batch_returns_the_exact_postpublication_registry_snapshot() {
        let atom_table = AtomTable::default();
        let (first, _) = trivial_module(&atom_table, "portable_batch_first", 1);
        let (second, _) = trivial_module(&atom_table, "portable_batch_second", 2);
        let first = Arc::new(first);
        let second = Arc::new(second);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let first_name = scheduler
            .atom_table()
            .intern("portable_batch_first")
            .expect("test atom capacity");
        let second_name = scheduler
            .atom_table()
            .intern("portable_batch_second")
            .expect("test atom capacity");

        let snapshot = scheduler
            .activate_portable_module_batch(vec![Arc::clone(&first), Arc::clone(&second)])
            .expect("the portable batch activates and publishes atomically");

        for (name, source) in [(first_name, first), (second_name, second)] {
            let from_batch = snapshot
                .get(&name)
                .expect("the committed snapshot contains every batch member");
            let from_registry = scheduler
                .acquire_current_dispatch_module(&name)
                .expect("the exact batch member is current");
            assert!(Arc::ptr_eq(from_batch, &from_registry));
            assert!(std::ptr::eq(from_batch.module(), source.as_ref()));
        }
    }

    #[test]
    fn preloaded_batch_installs_every_exact_callable_and_dispatch_owner() {
        let modules = ["compare", "factorial"]
            .into_iter()
            .map(|fixture| {
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
                    .unwrap_or_else(|error| panic!("parse {fixture} fixture: {error}"))
            })
            .collect::<Vec<_>>();
        let names = modules
            .iter()
            .map(|module| module.name.clone())
            .collect::<Vec<_>>();
        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());

        let snapshot = scheduler
            .activate_preloaded_module_batch(modules)
            .expect("the complete preloaded cohort lowers and publishes");

        for name in names {
            let index = scheduler
                .atom_table()
                .existing(name.as_str())
                .expect("preloaded activation admits the canonical module atom");
            let server = scheduler.code_server();
            assert!(server.is_preloaded(&name));
            assert!(server.is_sticky(&name));
            assert!(server.is_curr_loaded(&name));
            assert_eq!(
                server.source_path(&name),
                Some(&dreamvm_code_server::LoadedFilename::Atom(
                    "preloaded".to_owned()
                ))
            );
            let callable = server
                .acquire_current_for_dispatch(&name)
                .expect("every preloaded module is callable current");
            drop(server);

            let dispatch = scheduler
                .acquire_current_dispatch_module(&index)
                .expect("every preloaded module is dispatch current");
            let returned = snapshot
                .get(&index)
                .expect("the returned batch snapshot contains every preloaded module");
            assert!(Arc::ptr_eq(&callable, &dispatch));
            assert!(Arc::ptr_eq(&dispatch, returned));
        }
    }

    #[test]
    fn portable_batch_joins_callable_and_dispatch_owner_identity() {
        let atom_table = AtomTable::default();
        let (first, _) = trivial_module(&atom_table, "portable_joined_owner", 1);
        let (second, _) = trivial_module(&atom_table, "portable_joined_owner", 2);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let name = scheduler
            .atom_table()
            .intern("portable_joined_owner")
            .expect("test atom capacity");

        let first = scheduler
            .activate_portable_module(Arc::new(first))
            .expect("the first generation joins both publication owners");
        let first_lease = scheduler
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .admit_current_module(name.atom())
            .expect("the first generation is callable current");
        assert!(std::ptr::eq(first_lease.module(), first.as_ref()));

        let second = scheduler
            .activate_portable_module(Arc::new(second))
            .expect("the replacement joins both publication owners");
        let second_lease = scheduler
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .admit_current_module(name.atom())
            .expect("the replacement is callable current");
        let dispatch = scheduler
            .acquire_current_dispatch_module(&name)
            .expect("the replacement is dispatch current");
        assert!(std::ptr::eq(second_lease.module(), second.as_ref()));
        assert!(Arc::ptr_eq(&dispatch, &second));
        assert!(std::ptr::eq(first_lease.module(), first.as_ref()));
        assert!(!std::ptr::eq(first_lease.module(), second_lease.module()));

        let stale = dreamvm_term::FunClosure {
            module: name.clone(),
            function: name,
            arity: 0,
            fun_label: 1,
            env: Vec::new(),
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: Some(Box::new([0x5a; 16])),
            kind: dreamvm_term::FunKind::Local,
            creator: None,
        };
        assert!(matches!(
            scheduler
                .env
                .code_server
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .admit_local_fun(&stale),
            dreamvm_code_server::CallableGenerationAdmission::Unloaded
        ));
    }

    #[test]
    fn portable_batch_precommit_failure_preserves_both_current_owners() {
        let atom_table = AtomTable::default();
        let (first, _) = trivial_module(&atom_table, "portable_join_failure", 1);
        let (rejected, _) = trivial_module(&atom_table, "portable_join_failure", 2);
        let (retry, _) = trivial_module(&atom_table, "portable_join_failure", 3);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let name = scheduler
            .atom_table()
            .intern("portable_join_failure")
            .expect("test atom capacity");
        let first = scheduler
            .activate_portable_module(Arc::new(first))
            .expect("the first generation joins both publication owners");

        crate::module_registry::reject_next_module_registration_preparation();
        assert!(matches!(
            scheduler.activate_portable_module(Arc::new(rejected)),
            Err(PortableModuleBatchActivationError::Storage)
        ));
        let dispatch = scheduler
            .acquire_current_dispatch_module(&name)
            .expect("registry current survives precommit rejection");
        let callable = scheduler
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .acquire_current_for_dispatch(name.atom())
            .expect("callable current survives precommit rejection");
        assert!(Arc::ptr_eq(&dispatch, &first));
        assert!(Arc::ptr_eq(&callable, &first));

        let retry = scheduler
            .activate_portable_module(Arc::new(retry))
            .expect("the rejected staged candidate leaves no mutation lane occupied");
        let callable = scheduler
            .env
            .code_server
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .acquire_current_for_dispatch(name.atom())
            .expect("the retry is callable current");
        assert!(Arc::ptr_eq(&callable, &retry));
    }

    #[test]
    fn portable_batch_rejects_duplicate_input_before_registry_publication() {
        let atom_table = AtomTable::default();
        let (module, _) = trivial_module(&atom_table, "portable_batch_duplicate", 1);
        let module = Arc::new(module);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let name = scheduler
            .atom_table()
            .intern("portable_batch_duplicate")
            .expect("test atom capacity");

        let error = scheduler
            .activate_portable_module_batch(vec![Arc::clone(&module), module])
            .expect_err("duplicate portable input must be rejected");

        assert!(matches!(
            error,
            PortableModuleBatchActivationError::DuplicateModule { .. }
        ));
        assert!(scheduler.acquire_current_dispatch_module(&name).is_none());
    }

    #[test]
    fn process_exit_scrubs_static_placement_before_key_reuse() {
        let atom_table = AtomTable::default();
        let (module, function) = trivial_module(&atom_table, "placed_exit", 42);
        let set = SchedulerSet::build(make_scheduler_with_atom_table(atom_table), 2);
        let mut schedulers = set.into_schedulers();
        let mut scheduler = schedulers.remove(0);
        let home = scheduler.scheduler_id().get() as usize - 1;
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate placement fixture module");

        let placed = loop {
            let pid = scheduler.spawn_activated_module(
                Arc::clone(&module),
                EntryPoint {
                    function: function.clone(),
                    args: vec![],
                },
                SpawnOpts::default(),
            );
            if scheduler.migration_override().get(&pid) == Some(home) {
                break pid;
            }
            scheduler.terminate_process(&pid, ExitReason::Normal);
        };

        scheduler.terminate_process(&placed, ExitReason::Normal);
        assert_eq!(
            scheduler.migration_override().get(&placed),
            None,
            "the common exit boundary retires the non-default static home"
        );

        scheduler
            .migration_override()
            .prepare_fresh_set(&placed, home ^ 1)
            .expect("reusing the exact placement key must find no dead resident")
            .publish();
        assert_eq!(scheduler.migration_override().get(&placed), Some(home ^ 1));
        assert!(scheduler.migration_override().remove(&placed));
        assert_eq!(scheduler.migration_override().get(&placed), None);
    }

    /// Every direct-admission authority is still private at its injected stop.
    /// The process reservation may consume a monotonic pid number, but it must
    /// restore exactly the `+P` count and leave that pid undiscoverable.
    #[cfg(feature = "fault-inject")]
    #[test]
    fn direct_admission_failpoints_leave_no_publication_residue() {
        use crate::run_loop::{
            DirectAdmissionFailpoint, arm_direct_admission_failpoint, take_abandoned_direct_pid,
        };

        for stage in [
            DirectAdmissionFailpoint::BeforeProcessReservation,
            DirectAdmissionFailpoint::AfterProcessReservation,
            DirectAdmissionFailpoint::AfterPlacementReservation,
            DirectAdmissionFailpoint::BeforePublication,
        ] {
            let atom_table = AtomTable::default();
            let (module, function) = trivial_module(&atom_table, "reserved_direct", 42);
            let set = SchedulerSet::build(make_scheduler_with_atom_table(atom_table), 2);
            let mut schedulers = set.into_schedulers();
            let mut scheduler = schedulers.remove(0);
            let baseline_live = scheduler.test_resident_pids();
            let baseline_admission = scheduler.test_resident_count() as u32;
            let baseline_tasks = scheduler.process_count();
            let opts = SpawnOpts {
                pending_work_limits: dreamvm_process::PendingWorkLimits::new()
                    .try_with_pending_messages(1)
                    .expect("one is a finite pending-message limit"),
                ..SpawnOpts::default()
            };
            scheduler.set_max_processes(baseline_admission + 1);

            arm_direct_admission_failpoint(stage);
            let error = scheduler
                .try_spawn(
                    module,
                    EntryPoint {
                        function: function.clone(),
                        args: vec![],
                    },
                    opts.clone(),
                )
                .expect_err("the selected direct-admission stage must stop");
            assert_eq!(error, DirectSpawnError::SystemLimit);
            assert_eq!(
                scheduler.test_resident_count() as u32,
                baseline_admission,
                "{stage:?} must return exactly its +P reservation"
            );
            assert_eq!(
                scheduler.test_resident_pids(),
                baseline_live,
                "{stage:?} must publish no live pid"
            );
            assert_eq!(scheduler.process_count(), baseline_tasks);
            assert!(!scheduler.has_runnable_work());
            if let Some(abandoned) = take_abandoned_direct_pid() {
                assert!(!scheduler.test_contains_resident(&abandoned));
                assert!(!scheduler.is_alive(&abandoned));
                assert!(scheduler.test_resolve_resident_route(&abandoned).is_err());
                assert_eq!(scheduler.migration_override().get(&abandoned), None);
                if matches!(
                    stage,
                    DirectAdmissionFailpoint::AfterPlacementReservation
                        | DirectAdmissionFailpoint::BeforePublication
                ) {
                    let home = scheduler.scheduler_id().get() as usize - 1;
                    assert_ne!(
                        crate::scheduler_set::home_index(
                            &abandoned,
                            scheduler.vm_identity_domain(),
                            2,
                        ),
                        Some(home),
                        "the placement-stage probe must retain a real override shard"
                    );
                }
            } else {
                assert_eq!(stage, DirectAdmissionFailpoint::BeforeProcessReservation);
            }

            // A successful admission under the one remaining slot proves the
            // failed private candidate returned capacity. Its pid number may
            // advance past an abandoned number and is deliberately not reused.
            let admitted = scheduler
                .try_spawn(
                    module,
                    EntryPoint {
                        function,
                        args: vec![],
                    },
                    opts,
                )
                .expect("the returned +P slot must be immediately reusable");
            assert_eq!(
                scheduler.test_resident_count() as u32,
                baseline_admission + 1
            );
            let home = scheduler.scheduler_id().get() as usize - 1;
            assert!(scheduler.test_contains_resident(&admitted));
            assert!(scheduler.is_alive(&admitted));
            assert!(matches!(
                scheduler
                    .test_resolve_resident_route(&admitted)
                    .expect("admitted process has a route")
                    .state(),
                dreamvm_process::ResolvedPidRouteState::Active { home: route_home }
                    if route_home == home
            ));
            assert!(scheduler.has_runnable_work());
            assert!(
                scheduler
                    .test_with_resident(&admitted, |process| {
                        !process.pending_work_limits().is_empty()
                    })
                    .unwrap_or(false)
            );
            let base_home =
                crate::scheduler_set::home_index(&admitted, scheduler.vm_identity_domain(), 2);
            assert_eq!(
                scheduler.migration_override().get(&admitted),
                (base_home != Some(home)).then_some(home)
            );
        }
    }

    /// Boot-specific process fields are installed before the final fault
    /// boundary, so abandoning that private candidate must return every
    /// admission authority without publishing its prepared state.
    #[cfg(feature = "fault-inject")]
    #[test]
    fn boot_driver_preparation_rolls_back_before_publication() {
        use crate::run_loop::{
            DirectAdmissionFailpoint, arm_direct_admission_failpoint, take_abandoned_direct_pid,
        };

        let atom_table = AtomTable::default();
        let (module, function) = trivial_module(&atom_table, "reserved_boot_driver", 42);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        let module = scheduler
            .activate_direct_execution_owner(Arc::new(module))
            .expect("the boot fixture activates in the scheduler VM");
        let baseline_live = scheduler.test_resident_pids();
        let baseline_admission = scheduler.test_resident_count() as u32;
        let baseline_tasks = scheduler.process_count();
        scheduler.set_max_processes(baseline_admission + 1);

        arm_direct_admission_failpoint(DirectAdmissionFailpoint::BeforePublication);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scheduler.spawn_activated_boot_driver(
                module.clone(),
                EntryPoint {
                    function: function.clone(),
                    args: vec![],
                },
            );
        }));
        assert!(
            panicked.is_err(),
            "the infallible bridge must surface failure"
        );
        let abandoned = take_abandoned_direct_pid().expect("reserved pid was captured");

        assert_eq!(scheduler.test_resident_pids(), baseline_live);
        assert_eq!(scheduler.test_resident_count() as u32, baseline_admission);
        assert_eq!(scheduler.process_count(), baseline_tasks);
        assert!(!scheduler.has_runnable_work());
        assert!(!scheduler.test_contains_resident(&abandoned));
        assert!(!scheduler.is_alive(&abandoned));
        assert!(scheduler.test_resolve_resident_route(&abandoned).is_err());
        assert_eq!(scheduler.migration_override().get(&abandoned), None);

        let admitted = scheduler
            .try_spawn(
                module,
                EntryPoint {
                    function,
                    args: vec![],
                },
                SpawnOpts::default(),
            )
            .expect("prepared boot rollback returns its exact +P slot");
        assert!(scheduler.test_contains_resident(&admitted));
        assert_eq!(
            scheduler.test_resident_count() as u32,
            baseline_admission + 1
        );
    }

    /// Exercises the exact unsafe `Send` lifecycle: the interpreter record and
    /// its process-owned arena move to another OS thread together, are used
    /// there, and the drained scheduler moves back only after that thread ends.
    #[test]
    fn scheduler_ownership_graph_survives_exclusive_thread_move() {
        let atom_table = AtomTable::default();
        let (module, func_idx) = trivial_module(&atom_table, "thread_move", 42);
        let mut scheduler = make_scheduler_with_atom_table(atom_table);
        spawn_portable_test_module(
            &mut scheduler,
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        let scheduler = std::thread::spawn(move || {
            assert!(matches!(
                scheduler.run_one(),
                RunResult::Exited(_, ExitReason::Normal, ref value) if value.as_int() == Some(42)
            ));
            scheduler
                .kernel
                .test_shutdown_residents_contained()
                .expect("the claimed scheduler thread drains its resident graph");
            assert_eq!(scheduler.test_resident_count(), 0);
            scheduler
        })
        .join()
        .expect("scheduler thread must not panic");

        assert_eq!(scheduler.process_count(), 0);
    }

    // -----------------------------------------------------------------------
    // Test: Scheduler::run() drains all processes and returns Drained
    // -----------------------------------------------------------------------

    #[test]
    fn run_drains_cleanly_exiting_process() {
        let atom_table = AtomTable::default();
        let (module, func_idx) = trivial_module(&atom_table, "trivial", 1);

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let pid = spawn_portable_test_module(
            &mut sched,
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // run() drains every Store lane; always returns Drained.
        let result = sched.run();
        assert!(
            matches!(result, RunResult::Drained),
            "run() must return Drained after all processes exit; got: {:?}",
            result
        );
        assert_eq!(
            sched.process_count(),
            0,
            "Store run lanes must be empty after process exits"
        );
        assert!(
            !sched.test_contains_resident(&pid),
            "process must be removed on exit"
        );
    }

    // -----------------------------------------------------------------------
    // Test: Multiple processes interleave (FIFO within same priority)
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // Test: a real timer fires through the scheduler with concurrent activity
    // -----------------------------------------------------------------------

    /// Registers a `start_timer`-equivalent in the wheel targeting a parked
    /// process, then drives the scheduler with a concurrent worker. The
    /// scheduler's per-slot `expire_timers` must deliver `{timeout, Ref, Msg}`
    /// into the target's mailbox and wake it.
    ///
    /// Uses a delay of 0 ms so the timer is due immediately on the next slot;
    /// the worker process provides the "concurrent activity" that keeps the
    /// scheduler running (the idle-wakeup case is the documented follow-up).
    #[test]
    fn timer_fires_and_delivers_timeout_tuple_with_concurrent_activity() {
        use dreamvm_process::{ProcessStatus, SpawnOpts};
        use dreamvm_term::{ReprView, Term};

        let atom_table = AtomTable::default();
        let (worker_module, worker_fn) = trivial_module(&atom_table, "worker", 1);
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // The timer target: a process we park in Waiting so it stays in the
        // table and does not run/exit before the timer fires.
        let target_pid = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_rescheduled(&target_pid, |process| {
                process.status = ProcessStatus::Waiting;
            })
            .expect("target live");

        // Register a due-now timer targeting the parked process. Delay 0 means
        // `now_ms()` (any value) is already >= the deadline.
        let now = dreamvm_timer::now_ms();
        let timer_ref = sched.test_with_resident_ops(|residents| {
            residents.start_timer(
                now,
                0,
                dreamvm_term::OffHeapTerm::detach(&Term::pid(target_pid.clone())),
                dreamvm_term::OffHeapTerm::detach(&Term::from(99i64)),
                dreamvm_timer::DeliveryKind::Wrapped,
            )
        });

        // Concurrent activity: a worker that runs and exits. Driving it calls
        // run_one, which expires the due timer.
        spawn_portable_test_module(
            &mut sched,
            worker_module,
            EntryPoint {
                function: worker_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let _ = sched.run();

        // The target's mailbox must now hold {timeout, Ref, 99}.
        let msgs = sched
            .test_with_resident(&target_pid, |process| process.inbox.peek_all())
            .expect("target must still be live (it was parked, not run)");
        let msg = msgs.first().expect("timer must deliver a timeout message");
        match msg.view() {
            ReprView::Tuple(elems) if elems.len() == 3 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "timeout"),
                    "element 0 must be the atom `timeout`"
                );
                match elems[1].view() {
                    ReprView::Ref(r) => assert_eq!(
                        r, &timer_ref,
                        "element 1 must be the timer ref returned by start"
                    ),
                    other => panic!("element 1 must be the timer ref, got {other:?}"),
                }
                assert!(
                    matches!(elems[2].view(), ReprView::Int(99)),
                    "element 2 must be the user payload Msg"
                );
            }
            other => panic!("expected {{timeout, Ref, 99}}, got {other:?}"),
        }

        // And the target must have been flipped Waiting -> Runnable by the
        // timeout delivery (the wakeup path).
        assert!(
            sched
                .test_with_resident(&target_pid, |process| {
                    process.status != ProcessStatus::Waiting
                })
                .expect("target remains resident"),
            "a delivered timeout must wake the parked target"
        );
    }

    #[test]
    fn multiple_processes_run_in_fifo_order() {
        let atom_table = AtomTable::default();
        let (module_a, func_a) = trivial_module(&atom_table, "proc_a", 10);
        let (module_b, func_b) = trivial_module(&atom_table, "proc_b", 20);

        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid_a = spawn_portable_test_module(
            &mut sched,
            module_a,
            EntryPoint {
                function: func_a,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let pid_b = spawn_portable_test_module(
            &mut sched,
            module_b,
            EntryPoint {
                function: func_b,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Drive both to completion via run_one(), collecting exit order.
        let mut exited: Vec<DreamPid> = vec![];
        loop {
            match sched.run_one() {
                RunResult::Drained => break,
                RunResult::ProcessCapacityWait(wait) => {
                    panic!("unexpected process-capacity wait: {wait:?}")
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                RunResult::ResidentActionWait(_) | RunResult::ProfileDeliveryWait => {}
                RunResult::Exited(pid, _, _) => exited.push(pid),
                RunResult::Yielded(_) => {}
                RunResult::Exception(_, err) => panic!("unexpected exception: {:?}", err),
                RunResult::Waiting(_) => {}
                RunResult::NodeTerminated(r) => panic!("unexpected node termination: {:?}", r),
                RunResult::HaltRequested(c) => panic!("unexpected halt requested: {c}"),
            }
        }

        assert_eq!(exited.len(), 2, "both processes must exit");
        assert_eq!(
            exited[0], pid_a,
            "pid_a must exit first (FIFO within Normal)"
        );
        assert_eq!(exited[1], pid_b, "pid_b must exit second");
    }

    // -----------------------------------------------------------------------
    // High priority strictly precedes normal
    //
    // OTP selects Max, then High, then the shared Normal/Low queue by priority
    // bit (`pick_next_process` in `erl_process.c`). The eight-pass schedule
    // count in `check_requeue_process` applies within the Normal/Low queue, not
    // between High and Normal.
    // -----------------------------------------------------------------------

    #[test]
    fn high_priority_strictly_preempts_normal() {
        let atom_table = AtomTable::default();
        let (module_normal, func_normal) = trivial_module(&atom_table, "normal_proc", 1);
        let (module_high, func_high) = trivial_module(&atom_table, "high_proc", 2);

        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Spawn normal first, then high -- high must still run first.
        let pid_normal = spawn_portable_test_module(
            &mut sched,
            module_normal,
            EntryPoint {
                function: func_normal,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let pid_high = spawn_portable_test_module(
            &mut sched,
            module_high,
            EntryPoint {
                function: func_high,
                args: vec![],
            },
            high_priority_opts(),
        );

        let first = sched.run_one();
        let second = sched.run_one();

        let first_pid = match first {
            RunResult::Exited(p, _, _) => p,
            other => panic!("expected Exited, got {:?}", other),
        };
        let second_pid = match second {
            RunResult::Exited(p, _, _) => p,
            other => panic!("expected Exited, got {:?}", other),
        };

        assert_eq!(first_pid, pid_high, "high-priority process must run first");
        assert_eq!(
            second_pid, pid_normal,
            "normal-priority process must run second"
        );
    }

    // -----------------------------------------------------------------------
    // Test: Reduction budget is reset to SLOT_BUDGET at the start of each slot
    // -----------------------------------------------------------------------
    //
    // The dispatch_loop now suspends at the reduction boundary (A.3): when
    // `fcalls` reaches zero it returns `Yielded` and the scheduler re-enqueues
    // the process. The budget reset ensures each slot starts fresh, so a
    // process that yielded last slot does not start the next slot with a
    // non-positive counter and immediately re-yield.
    //
    // This test verifies:
    // 1. A trivial process (< SLOT_BUDGET instructions) exits cleanly in one
    //    slot (it never reaches the reduction boundary).
    // 2. The scheduler correctly marks the process as exited.

    #[test]
    fn slot_budget_reset_on_each_run() {
        let atom_table = AtomTable::default();
        // A trivial process: Label + Move + Return = 3 instructions.
        let (module, func_idx) = trivial_module(&atom_table, "budget_test", 0);

        let mut sched = make_scheduler_with_atom_table(atom_table);
        spawn_portable_test_module(
            &mut sched,
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // The process exits cleanly: it consumed well under SLOT_BUDGET (4000)
        // reductions, so fcalls will be positive after the slot.
        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Exited(_, ExitReason::Normal, _)),
            "trivial process must exit cleanly; got: {:?}",
            result
        );
        assert_eq!(
            sched.process_count(),
            0,
            "Store lanes must be empty after exit"
        );
    }

    // -----------------------------------------------------------------------
    // Test (multi-sched R4): boundary-op overshoot is carried into the
    // per-process reduction tally, not clamped at the budget.
    // -----------------------------------------------------------------------
    //
    // The final BIF of a slot can charge more reductions than remain in
    // `fcalls`, driving it negative (`saturating_sub`). OTP counts that
    // overshoot: at schedule-out `actual_reds = context_reds - reds` where
    // `reds` (the leftover budget) may be negative, so `actual_reds >
    // context_reds` (`erl_process.c:10437`). DREAM previously clamped with
    // `SLOT_BUDGET - max(0, fcalls)`, silently dropping the overshoot. R4
    // removes the clamp.
    //
    // `timestamp_loop_module` is aligned so the last `os:timestamp/0` of the
    // slot is entered with one reduction left and charges two, driving `fcalls`
    // to -1 (see that fixture's arithmetic). The reduction tally after the
    // yield slot must therefore be STRICTLY GREATER than SLOT_BUDGET. Before
    // the fix it was exactly SLOT_BUDGET. A passing assertion on
    // `> SLOT_BUDGET` would have failed under the old clamp.
    #[test]
    fn boundary_op_overshoot_is_counted_in_reductions_r4() {
        use dreamvm_interp::SchedulingPolicy;

        let atom_table = AtomTable::default();
        let (module, loop_fn) = timestamp_loop_module(&atom_table, "overshooter");

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let pid = spawn_portable_test_module(
            &mut sched,
            module,
            EntryPoint {
                function: loop_fn,
                args: vec![],
            },
            // Keep this reduction-boundary test independent of the allocation-
            // pressure boundary. `os:timestamp/0` allocates a tuple each
            // iteration; the normal 233-word heap now (correctly) yields for GC
            // before consuming a 4000-reduction slot.
            SpawnOpts {
                min_heap_size: Some(100_000),
                ..SpawnOpts::default()
            },
        );

        // One slot: the loop burns the budget and yields at the reduction
        // boundary, overshooting on the final BIF charge.
        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Yielded(ref p) if p == &pid),
            "the timestamp loop must yield after exhausting its budget; got: {:?}",
            result
        );

        let reds = sched
            .test_with_resident(&pid, |process| process.reductions)
            .expect("yielded process is still live");
        let budget = LatencyPolicy::SLOT_BUDGET as u64;
        assert!(
            reds > budget,
            "overshoot must be carried into the reduction tally: reductions \
             ({reds}) must exceed SLOT_BUDGET ({budget}); the old clamp \
             reported exactly the budget"
        );
    }

    #[test]
    fn vm_reductions_track_workload_and_are_isolated_across_recreation() {
        use dreamvm_interp::SchedulingPolicy;

        let atom_table_a = AtomTable::default();
        let (light_module, light_fn) = trivial_module(&atom_table_a, "light_vm", 1);
        let mut light = make_scheduler_with_atom_table(atom_table_a);
        let light_metrics = light.vm_registries().runtime_metrics.clone();
        let sibling = light.new_sibling(SchedulerId(2));
        assert!(Arc::ptr_eq(
            &light_metrics,
            &sibling.vm_registries().runtime_metrics
        ));
        drop(sibling);

        let atom_table_b = AtomTable::default();
        let (heavy_module, heavy_fn) = infinite_loop_module(&atom_table_b, "heavy_vm");
        let mut heavy = make_scheduler_with_atom_table(atom_table_b);
        let heavy_metrics = heavy.vm_registries().runtime_metrics.clone();

        spawn_portable_test_module(
            &mut light,
            light_module,
            EntryPoint {
                function: light_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        light.run_one();
        let light_total = light_metrics.reductions_total();
        assert!(
            light_total > 0,
            "a completed interpreter slot must be counted"
        );
        assert_eq!(heavy_metrics.reductions_total(), 0, "VM B starts isolated");

        spawn_portable_test_module(
            &mut heavy,
            heavy_module,
            EntryPoint {
                function: heavy_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        heavy.run_one();
        let heavy_total = heavy_metrics.reductions_total();
        assert!(
            heavy_total >= LatencyPolicy::SLOT_BUDGET as u64,
            "a budget-exhausting workload must report real charged work"
        );
        assert!(
            heavy_total > light_total,
            "reduction totals must be workload-sensitive"
        );
        assert_eq!(light_metrics.reductions_total(), light_total);

        drop(light);
        let recreated = make_scheduler_with_atom_table(AtomTable::default());
        assert_eq!(
            recreated.vm_registries().runtime_metrics.reductions_total(),
            0,
            "a recreated VM gets a fresh reduction epoch"
        );
    }

    // -----------------------------------------------------------------------
    // Test (A.3): a tight infinite loop yields the slot instead of running
    // to completion -- it does NOT starve another runnable process.
    // -----------------------------------------------------------------------
    //
    // Before A.3, the dispatch loop's yield check was a no-op: a process with
    // a tight loop ran forever in its slot and `run_one` never returned, so a
    // second runnable process could never make progress. With reduction-budget
    // preemption, the looping process yields after SLOT_BUDGET reductions and
    // the scheduler runs the other process, which exits cleanly.

    #[test]
    fn tight_loop_yields_and_does_not_starve_other_process() {
        let atom_table = AtomTable::default();
        let (loop_mod, loop_fn) = infinite_loop_module(&atom_table, "spinner");
        let (done_mod, done_fn) = trivial_module(&atom_table, "worker", 42);

        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Spawn the spinner FIRST so it is dequeued first. If it ran to
        // completion (no preemption) the worker would never run.
        let spinner = spawn_portable_test_module(
            &mut sched,
            loop_mod,
            EntryPoint {
                function: loop_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let worker = spawn_portable_test_module(
            &mut sched,
            done_mod,
            EntryPoint {
                function: done_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Drive a bounded number of slots. The spinner yields each slot; the
        // worker must exit within a couple of slots. We cap iterations so a
        // regression (no preemption) fails fast rather than hanging forever.
        let mut spinner_yielded = false;
        let mut worker_exited = false;
        for _ in 0..16 {
            match sched.run_one() {
                RunResult::Yielded(pid) => {
                    assert_eq!(pid, spinner, "only the spinner should yield");
                    spinner_yielded = true;
                }
                RunResult::Exited(pid, ExitReason::Normal, _) => {
                    assert_eq!(pid, worker, "only the worker should exit");
                    worker_exited = true;
                    break;
                }
                other => panic!("unexpected run result: {:?}", other),
            }
        }

        assert!(
            spinner_yielded,
            "the tight-loop process must yield the slot (A.3 preemption)"
        );
        assert!(
            worker_exited,
            "the worker must make progress -- the spinner must not starve it"
        );
    }

    // -----------------------------------------------------------------------
    // Test (A.3): a single tight-loop process yields rather than hanging.
    // -----------------------------------------------------------------------
    //
    // Pins the mechanism directly: one slot of a tight loop returns Yielded
    // (not Drained, not Exited), and the resume IP is set so the next slot
    // continues the loop.

    #[test]
    fn tight_loop_single_process_yields_each_slot() {
        let atom_table = AtomTable::default();
        let (loop_mod, loop_fn) = infinite_loop_module(&atom_table, "spinner");

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let spinner = spawn_portable_test_module(
            &mut sched,
            loop_mod,
            EntryPoint {
                function: loop_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        for _ in 0..4 {
            match sched.run_one() {
                RunResult::Yielded(pid) => assert_eq!(pid, spinner),
                other => panic!("tight loop must yield, got: {:?}", other),
            }
        }
    }

    // -----------------------------------------------------------------------
    // Test (A.3): `erlang:yield/0` forces a yield, then the process resumes
    // and exits.
    // -----------------------------------------------------------------------
    //
    // The default path zeroes `fcalls` at its dispatch site to emulate OTP's
    // `i_yield` instruction, so the next instruction trips the reduction
    // boundary and the process surrenders the slot. On the following slot the
    // budget is reset and the process runs `Move ok` / `Return` to completion.

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn yield_bif_forces_a_yield_then_process_completes() {
        let atom_table = AtomTable::default();
        let (module, func_idx) = yield_once_module(&atom_table);

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let pid = spawn_portable_test_module(
            &mut sched,
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Slot 1: the process calls yield/0 (well under SLOT_BUDGET), which
        // zeroes fcalls; the next instruction yields the slot.
        let slot1 = sched.run_one();
        assert!(
            matches!(slot1, RunResult::Yielded(ref p) if p == &pid),
            "erlang:yield/0 must force a yield even though the budget was not \
             naturally exhausted; got: {:?}",
            slot1
        );

        // Slot 2: fresh budget; the process finishes and exits normally.
        let slot2 = sched.run_one();
        assert!(
            matches!(slot2, RunResult::Exited(ref p, ExitReason::Normal, _) if p == &pid),
            "process must exit normally after resuming from yield/0; got: {:?}",
            slot2
        );
    }

    // -----------------------------------------------------------------------
    // Test: RunResult::Drained when no processes are present
    // -----------------------------------------------------------------------

    #[test]
    fn run_on_empty_scheduler_returns_drained() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Drained),
            "empty scheduler must return Drained"
        );
    }

    // -----------------------------------------------------------------------
    // Test: park/wake smoke test (Fix 11)
    //
    // Park a PID -> dequeue returns None (it's blocked).
    // Wake it -> dequeue returns the PID again.
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // Test (F-0005): spawn of an undefined function does not run at offset 0
    // -----------------------------------------------------------------------

    /// A direct entry whose function is absent is rejected before admission.
    /// BEAM-visible asynchronous `undef` remains owned by the SpawnIntent path;
    /// a host-side direct call must not manufacture and then kill a fake child.
    #[test]
    fn direct_spawn_undefined_function_publishes_no_pid_or_task() {
        let atom_table = AtomTable::default();
        let (module, _real_fn) = trivial_module(&atom_table, "has_run", 7);
        // Resolve an atom that is NOT a function in the module.
        let missing_fn = atom_table.intern("does_not_exist").unwrap();
        let module_name = atom_table.intern("has_run").expect("test module atom");

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let live_before = sched.test_resident_pids();
        let error = sched
            .try_spawn(
                module,
                EntryPoint {
                    function: missing_fn.clone(),
                    args: vec![],
                },
                SpawnOpts::default(),
            )
            .expect_err("an undefined direct MFA must be rejected");
        assert_eq!(
            error,
            DirectSpawnError::UndefinedFunction {
                module: module_name,
                function: missing_fn,
                arity: 0,
            }
        );

        assert_eq!(
            sched.process_count(),
            0,
            "undefined-function spawn must not enqueue a runnable task"
        );
        assert_eq!(sched.test_resident_pids(), live_before);
        assert!(matches!(sched.run_one(), RunResult::Drained));
    }

    // -----------------------------------------------------------------------
    // Test (F-0010): exit(normal) is a clean exit, not an exception
    // -----------------------------------------------------------------------

    /// A module: `Label(1); Move normal X(0); CallExt erlang:exit/1`.
    /// `erlang:exit(normal)` raises an exit-class exception with reason
    /// `normal`, which the scheduler must surface as a clean `Exited`.
    fn exit_normal_module(atom_table: &AtomTable) -> (DreamModule, AtomIndex) {
        make_module_with_atoms(
            atom_table,
            "exiter",
            "run",
            0,
            1,
            ["erlang", "exit", "normal"],
            |[erlang, exit_fn, normal]| {
                vec![
                    Instruction::Label { n: 1 },
                    Instruction::Move {
                        src: Operand::Literal(Box::new(ModuleValue::Atom(normal))),
                        dst: Register::X(0),
                    },
                    Instruction::CallExt {
                        arity: 1,
                        dest: ExtFunc {
                            module: erlang,
                            function: exit_fn,
                            arity: 1,
                            bif_slot: None,
                        },
                    },
                ]
            },
        )
    }

    /// `erlang:exit(normal)` from the entry process is a normal termination:
    /// `run_one` returns `Exited(_, Normal, _)` and `run_entry` returns `Ok`.
    /// C BEAM treats `exit(normal)` as a clean process exit, not an exception
    /// (`beam_emu.c:505-514`).
    #[test]
    fn exit_normal_is_clean_exit_not_exception() {
        let atom_table = AtomTable::default();
        let (module, func_idx) = exit_normal_module(&atom_table);

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let pid = spawn_portable_test_module(
            &mut sched,
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        let result = sched.run_one();
        match result {
            RunResult::Exited(p, ExitReason::Normal, _) => {
                assert_eq!(p, pid, "the exiting process must be reported as Exited")
            }
            other => panic!("exit(normal) must surface as Exited(Normal); got {other:?}"),
        }
    }

    /// `run_entry` must return `Ok` when the entry process calls
    /// `exit(normal)` -- not `Err`.
    #[test]
    fn run_entry_returns_ok_when_entry_exits_normal() {
        let atom_table = AtomTable::default();
        let (module, func_idx) = exit_normal_module(&atom_table);

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let pid = spawn_portable_test_module(
            &mut sched,
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        let result = sched.run_entry(&pid);
        assert!(
            result.is_ok(),
            "run_entry must return Ok for exit(normal); got {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Test (F-0011): process_flag(priority) change reflected in scheduling
    // -----------------------------------------------------------------------

    /// A priority change made while a process is runnable takes effect on its
    /// next re-enqueue, matching C BEAM (`erts_set_process_priority` updates
    /// the state word; `enqueue_process` reads it on the next requeue --
    /// `erl_process.c:9456-9470`, `:3953-3971`). DREAM's Store reads the
    /// process flag when it selects the yield or wake lane.
    ///
    /// Two Normal spinners round-robin in the Normal queue. Once spinner_a is
    /// raised to High, after its next yield it re-enqueues at High and is then
    /// always picked before spinner_b.
    #[test]
    fn priority_change_reflected_on_next_reenqueue() {
        use dreamvm_process::ProcessPriority;

        let atom_table = AtomTable::default();
        let (mod_a, fn_a) = infinite_loop_module(&atom_table, "spinner_a");
        let (mod_b, fn_b) = infinite_loop_module(&atom_table, "spinner_b");

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let spinner_a = spawn_portable_test_module(
            &mut sched,
            mod_a,
            EntryPoint {
                function: fn_a,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let spinner_b = spawn_portable_test_module(
            &mut sched,
            mod_b,
            EntryPoint {
                function: fn_b,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Round-robin baseline: a then b then a ... (FIFO in Normal queue).
        assert_eq!(yielder(&mut sched), spinner_a);
        assert_eq!(yielder(&mut sched), spinner_b);

        // Raise spinner_a to High. It is currently in the Normal queue (just
        // re-enqueued after its yield); the change takes effect when it next
        // re-enqueues.
        sched.set_process_priority(&spinner_a, ProcessPriority::High);

        // Next pick is spinner_a (it was at the front of Normal). When it
        // yields it re-enqueues at High. From then on, High strict-priority
        // means spinner_a is ALWAYS picked before spinner_b.
        assert_eq!(yielder(&mut sched), spinner_a);
        for _ in 0..4 {
            assert_eq!(
                yielder(&mut sched),
                spinner_a,
                "spinner_a raised to High must monopolise the scheduler over Normal spinner_b"
            );
        }
    }

    /// Drive one slot and return the PID that yielded (the spinners only
    /// ever yield). Panics on any other outcome.
    #[cfg(test)]
    fn yielder(sched: &mut Scheduler) -> DreamPid {
        match sched.run_one() {
            RunResult::Yielded(p) => p,
            other => panic!("expected a yield, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // apply_dist_events tests (task #5 chunk 2 audit T1)
    // -----------------------------------------------------------------------

    /// Construct a remote `ErlPid` from a node name string.
    ///
    /// Uses pid id=99999 to avoid colliding with any pids that the scheduler
    /// might allocate during initialization (which start from low ids).
    fn make_erl_pid_remote(node: &str) -> ErlPid {
        let node_atom = erly_symbols::Atom::from_utf8(node.as_bytes()).unwrap();
        ErlPid::new(node_atom, 99999, 0, 0)
    }

    /// Construct an `erly_symbols::Ref` suitable for use as a monitor ref.
    fn make_local_ref(sched: &Scheduler, n: u32) -> DreamRef {
        sched
            .vm_identity_domain()
            .mint_ref([n, 0, 0])
            .expect("valid reference in the scheduler VM")
    }

    /// Admit a process and set its status to
    /// `Waiting` so that `deliver_external` will flip it to `Runnable` and
    /// record a wakeup entry. Returns the spawned exact DREAM pid.
    fn spawn_waiting_pid(sched: &mut Scheduler) -> DreamPid {
        use dreamvm_process::{ProcessStatus, SpawnOpts};
        let pid = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_rescheduled(&pid, |process| {
                process.status = ProcessStatus::Waiting;
            })
            .expect("freshly admitted");
        pid
    }

    /// Clone the identity of a process known to be resident in this scheduler's
    /// Store.
    fn resident_pid(_sched: &Scheduler, pid: &DreamPid) -> DreamPid {
        pid.clone()
    }

    /// Mint an intentionally absent PID in this scheduler's identity domain.
    ///
    /// Tests use this for dead-local routing. The numeric fields are fixture
    /// data; VM authority comes from the scheduler domain, not from inspecting
    /// the canonical node/creation fields.
    fn absent_local_pid(sched: &Scheduler, pid: &ErlPid) -> DreamPid {
        sched
            .vm_identity_domain()
            .mint_pid(pid.id(), pid.serial())
            .expect("active scheduler identity domain")
    }

    /// Mint a local reference from fixture words whose VM provenance is known
    /// by construction (aliases and local monitor state).
    fn local_fixture_ref(_sched: &Scheduler, reference: &DreamRef) -> DreamRef {
        reference.clone()
    }

    /// `apply_dist_events` with `DistEvent::Send` to a live pid delivers the
    /// message to the process mailbox and records a wakeup entry.
    #[test]
    fn apply_send_live_target_delivers_message() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid = spawn_waiting_pid(&mut sched);
        let dream_pid = resident_pid(&sched, &pid);

        sched.apply_dist_events(vec![DistEvent::Send {
            to: dream_pid,
            msg: off(Term::int(42)),
            trace_token: None,
        }]);

        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            1,
            "Send must land in mailbox"
        );
        assert!(
            !sched.test_pending_wakeup_nominations().is_empty(),
            "Send to Waiting process must record a wakeup"
        );
    }

    /// `apply_dist_events` with `DistEvent::Send` to a dead pid is a silent
    /// no-op: the message is dropped and no wakeup is recorded.
    #[test]
    fn apply_send_dead_target_is_noop() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let dead = make_erl_pid_remote("nonode@nohost");
        // Drain any init-time wakeups before the test event.
        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_dist_events(vec![DistEvent::Send {
            to: absent_local_pid(&sched, &dead),
            msg: off(Term::int(1)),
            trace_token: None,
        }]);

        assert!(
            sched.test_pending_wakeup_nominations().is_empty(),
            "Send to dead pid must not record a wakeup"
        );
    }

    /// `apply_dist_events` with `DistEvent::RegSend` to a registered name
    /// delivers the message to the resolved pid's mailbox.
    #[test]
    fn apply_reg_send_live_name_delivers_message() {
        let atom_table = AtomTable::default();
        let name_idx = atom_table.intern("my_service").unwrap();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid = spawn_waiting_pid(&mut sched);
        let registered_pid = resident_pid(&sched, &pid);
        sched
            .test_with_resident_ops(|residents| residents.register_name(name_idx, registered_pid))
            .unwrap();

        sched.apply_dist_events(vec![DistEvent::RegSend {
            to_name: "my_service".to_string(),
            msg: off(Term::int(77)),
            trace_token: None,
        }]);

        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            1,
            "RegSend must land in mailbox"
        );
    }

    /// `apply_dist_events` with `DistEvent::RegSend` to an unregistered name
    /// is silently dropped -- no panic, no wakeup.
    #[test]
    fn apply_reg_send_unknown_name_is_noop() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Drain any init-time wakeups before the test event.
        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_dist_events(vec![DistEvent::RegSend {
            to_name: "nobody_registered_this".to_string(),
            msg: off(Term::int(0)),
            trace_token: None,
        }]);

        // No resident or wake nomination, just a silent drop.
        assert!(
            sched.test_pending_wakeup_nominations().is_empty(),
            "RegSend to unknown name must not record a wakeup"
        );
    }

    /// `apply_dist_events` with `DistEvent::Exit` (link-propagated) pushes a
    /// `Signal::Exit` with `link_exit=true` onto the target's signal queue.
    #[test]
    fn apply_exit_link_exit_pushes_signal_to_live_target() {
        use dreamvm_process::ExitReason;
        use dreamvm_process::signal_queue::Signal;
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid = spawn_waiting_pid(&mut sched);
        let from = make_erl_pid_remote("remote@host");
        let from_dream = DreamPid::external(from);

        // kill atom -> ExitReason::Kill to verify the conversion path fires.
        let reason_term = Term::atom_indexed(sched.env.atom_table().intern("kill").unwrap());

        sched.apply_dist_events(vec![DistEvent::Exit {
            to: resident_pid(&sched, &pid),
            from: from_dream,
            reason: off(reason_term),
            link_exit: true,
            trace_token: None,
        }]);

        let sig = sched
            .test_with_resident_mut_preserving_membership(&pid, |process| {
                process.next_signal().expect("Exit signal must be queued")
            })
            .unwrap();
        assert!(
            matches!(
                sig,
                Signal::Exit {
                    link_exit: true,
                    reason: ExitReason::Kill,
                    ..
                }
            ),
            "link-propagated Exit must carry link_exit=true and Kill reason; got {sig:?}"
        );
    }

    /// `apply_dist_events` with `DistEvent::Exit` to a dead pid is a silent
    /// no-op -- no process to deliver to.
    #[test]
    fn apply_exit_dead_target_is_noop() {
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let dead = make_erl_pid_remote("nonode@nohost");
        let from = make_erl_pid_remote("remote@host");

        let reason_term = Term::atom_indexed(sched.env.atom_table().intern("normal").unwrap());

        // Drain any init-time wakeups before the test event.
        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_dist_events(vec![DistEvent::Exit {
            to: absent_local_pid(&sched, &dead),
            from: DreamPid::external(from),
            reason: off(reason_term),
            link_exit: false,
            trace_token: None,
        }]);

        assert!(
            sched.test_pending_wakeup_nominations().is_empty(),
            "Exit to dead pid must not record a wakeup"
        );
    }

    /// `apply_dist_events` with `DistEvent::Link` pushes a `Signal::Link` onto
    /// the live target's signal queue and records a wakeup entry.
    #[test]
    fn apply_link_live_target_pushes_signal() {
        use dreamvm_process::signal_queue::Signal;
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid = spawn_waiting_pid(&mut sched);
        let from = make_erl_pid_remote("remote@host");

        sched.apply_dist_events(vec![DistEvent::Link {
            to: resident_pid(&sched, &pid),
            from: DreamPid::external(from),
        }]);

        let sig = sched
            .test_with_resident_mut_preserving_membership(&pid, |process| {
                process.next_signal().expect("Link signal must be queued")
            })
            .unwrap();
        assert!(
            matches!(sig, Signal::Link { .. }),
            "DistEvent::Link must push Signal::Link; got {sig:?}"
        );
        assert!(
            !sched.test_pending_wakeup_nominations().is_empty(),
            "Link to Waiting process must record a wakeup"
        );
    }

    /// `apply_dist_events` with `DistEvent::Link` to a dead pid parks an exact
    /// `noproc` response for the daemon.
    #[test]
    fn apply_link_dead_target_queues_noproc_response() {
        use dreamvm_process::PendingDistRelationshipNoproc;
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let dead = make_erl_pid_remote("nonode@nohost");
        let from = make_erl_pid_remote("remote@host");

        // Drain any init-time wakeups before the test event.
        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_dist_events(vec![DistEvent::Link {
            to: absent_local_pid(&sched, &dead),
            from: DreamPid::external(from.clone()),
        }]);

        assert!(
            sched.test_pending_wakeup_nominations().is_empty(),
            "Link to dead pid must not record a wakeup"
        );
        assert_eq!(
            sched.dist_outbox().take_relationship_noprocs(),
            vec![PendingDistRelationshipNoproc::Link {
                local: absent_local_pid(&sched, &dead),
                remote: DreamPid::external(from),
            }]
        );
    }

    /// `apply_dist_events` with `DistEvent::MonitorP` pushes a `Signal::Monitor`
    /// onto the live target's signal queue and records a wakeup.
    #[test]
    fn apply_monitor_p_live_target_pushes_signal() {
        use dreamvm_process::signal_queue::Signal;
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid = spawn_waiting_pid(&mut sched);
        let watcher = make_erl_pid_remote("watcher@host");
        let ref_ = make_local_ref(&sched, 55);

        sched.apply_dist_events(vec![DistEvent::MonitorP {
            to: resident_pid(&sched, &pid),
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            ref_,
            by: DreamPid::external(watcher),
        }]);

        let sig = sched
            .test_with_resident_mut_preserving_membership(&pid, |process| {
                process
                    .next_signal()
                    .expect("Monitor signal must be queued")
            })
            .unwrap();
        assert!(
            matches!(sig, Signal::Monitor { .. }),
            "DistEvent::MonitorP must push Signal::Monitor; got {sig:?}"
        );
        assert!(
            !sched.test_pending_wakeup_nominations().is_empty(),
            "MonitorP to Waiting process must record a wakeup"
        );
    }

    /// `apply_dist_events` with `DistEvent::MonitorP` to a dead pid pushes a
    /// `NoprocReply` onto `pending_dist_replies`.
    ///
    /// OTP replies immediately with `DOP_MONITOR_P_EXIT reason=noproc` when the
    /// target pid is absent (`dist.c:2379-2412`).  The scheduler cannot reach
    /// the wire directly; it parks the reply for the distribution runtime to
    /// flush.
    #[test]
    fn apply_monitor_p_dead_target_pushes_noproc_reply() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let dead = make_erl_pid_remote("nonode@nohost");
        let watcher = make_erl_pid_remote("watcher@host");
        let ref_ = make_local_ref(&sched, 91);

        // Drain any init-time wakeups before the test event.
        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_dist_events(vec![DistEvent::MonitorP {
            to: absent_local_pid(&sched, &dead),
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            ref_: ref_.clone(),
            by: DreamPid::external(watcher.clone()),
        }]);

        // No wakeup (the dead pid has no process entry).
        assert!(
            sched.test_pending_wakeup_nominations().is_empty(),
            "MonitorP to dead pid must not produce a wakeup"
        );

        // A NoprocReply must be parked for the distribution runtime to flush.
        let replies = sched.take_pending_dist_replies();
        assert_eq!(
            replies.len(),
            1,
            "MonitorP to dead pid must push exactly one NoprocReply"
        );
        let reply = &replies[0];
        assert_eq!(
            reply.peer_node,
            erly_symbols::NodeName::parse(watcher.node().as_str()).expect("valid watcher node"),
            "NoprocReply::peer_node must be extracted from the watcher pid's node"
        );
        assert_eq!(
            reply.watcher,
            DreamPid::external(watcher.clone()),
            "NoprocReply::watcher must be the remote monitoring pid"
        );
        assert_eq!(
            reply.watched,
            DistMonitorTarget::Pid(absent_local_pid(&sched, &dead)),
            "NoprocReply::watched must be the non-existent local target pid"
        );
        assert_eq!(
            reply.ref_, ref_,
            "NoprocReply::ref_ must match the monitor reference"
        );
    }

    #[test]
    fn distribution_incarnation_reset_discards_pending_wire_replies() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        sched.apply_dist_events(vec![DistEvent::MonitorP {
            to: absent_local_pid(&sched, &make_erl_pid_remote("nonode@nohost")),
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            ref_: make_local_ref(&sched, 92),
            by: DreamPid::external(make_erl_pid_remote("watcher@host")),
        }]);
        assert_eq!(sched.io.pending_dist_replies.len(), 1);

        sched.reset_distribution_incarnation();

        assert!(
            sched.take_pending_dist_replies().is_empty(),
            "a noproc reply from the old peer connection must not reach a new incarnation"
        );
    }

    /// `apply_dist_events` with a name-target `DistEvent::MonitorPName` to a
    /// dead/unregistered name pushes a `NoprocReply` carrying the *watched
    /// name* (not a pid), so the daemon's wire reply names the name in the
    /// `Watched` slot (OTP `{Name, Node}` DOWN).
    ///
    /// OTP citation: `dist.c:2407` -- `erts_dsig_send_m_exit(ctx, watcher,
    /// watched, ref, am_noproc)` where `watched` is the name atom for the
    /// `is_atom(watched)` branch (`dist.c:2367-2371`).
    #[test]
    fn apply_monitor_p_name_unregistered_noproc_reply_names_the_name() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let watcher = make_erl_pid_remote("watcher@host");
        let ref_ = make_local_ref(&sched, 71);
        let watched_node = sched.test_with_resident_ops(|residents| residents.local_node());

        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_dist_events(vec![DistEvent::MonitorPName {
            name: "no_such_name".to_string(),
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            ref_: ref_.clone(),
            by: DreamPid::external(watcher.clone()),
        }]);

        let replies = sched.take_pending_dist_replies();
        assert_eq!(
            replies.len(),
            1,
            "unregistered name must push one NoprocReply"
        );
        assert!(
            matches!(
                &replies[0].watched,
                DistMonitorTarget::Name { node, name }
                    if node == &watched_node
                        && name.as_str() == "no_such_name"
            ),
            "name-target noproc reply must carry the watched name, not a pid"
        );
        assert_eq!(
            replies[0].watcher,
            DreamPid::external(watcher),
            "reply watcher must be the remote monitoring pid"
        );
    }

    /// `apply_dist_events` with a name-target `DistEvent::MonitorPName` to a
    /// LIVE registered name delivers `Signal::Monitor` to the resolved pid and
    /// pushes NO noproc reply.
    #[test]
    fn apply_monitor_p_name_live_name_delivers_monitor_signal() {
        use dreamvm_process::signal_queue::Signal;
        let atom_table = AtomTable::default();
        let name_idx = atom_table.intern("live_server").unwrap();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let target = spawn_waiting_pid(&mut sched);
        let registered_target = resident_pid(&sched, &target);
        sched
            .test_with_resident_ops(|residents| {
                residents.register_name(name_idx, registered_target)
            })
            .unwrap();
        let watcher = make_erl_pid_remote("watcher@host");
        let ref_ = make_local_ref(&sched, 72);

        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_dist_events(vec![DistEvent::MonitorPName {
            name: "live_server".to_string(),
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            ref_,
            by: DreamPid::external(watcher),
        }]);

        assert!(
            sched.take_pending_dist_replies().is_empty(),
            "a live name-target monitor must NOT push a noproc reply"
        );
        let sig = sched
            .test_with_resident_mut_preserving_membership(&target, |process| {
                process
                    .next_signal()
                    .expect("Monitor signal must be queued")
            })
            .unwrap();
        assert!(
            matches!(sig, Signal::Monitor { .. }),
            "MonitorPName to a live name must push Signal::Monitor; got {sig:?}"
        );
    }

    /// `apply_dist_events` with `DistEvent::RegExit` to a LIVE registered name
    /// pushes a direct (NOT link-propagated) `Signal::Exit` to the resolved pid.
    ///
    /// OTP: dist.c:2654-2683 (NAME flag -> whereis; EXIT flag ->
    /// erts_proc_sig_send_dist_exit, a direct exit).
    #[test]
    fn apply_reg_exit_live_name_pushes_direct_exit() {
        use dreamvm_process::ExitReason;
        use dreamvm_process::signal_queue::Signal;
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let name_idx = atom_table.intern("exit_target").unwrap();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let target = spawn_waiting_pid(&mut sched);
        let registered_target = resident_pid(&sched, &target);
        sched
            .test_with_resident_ops(|residents| {
                residents.register_name(name_idx, registered_target)
            })
            .unwrap();
        let from = make_erl_pid_remote("remote@host");
        let reason_term = Term::atom_indexed(sched.env.atom_table().intern("shutdown").unwrap());

        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_dist_events(vec![DistEvent::RegExit {
            name: "exit_target".to_string(),
            from: DreamPid::external(from),
            reason: off(reason_term),
            trace_token: None,
        }]);

        let sig = sched
            .test_with_resident_mut_preserving_membership(&target, |process| {
                process.next_signal().expect("Exit signal must be queued")
            })
            .unwrap();
        match sig {
            Signal::Exit {
                link_exit, reason, ..
            } => {
                assert!(
                    !link_exit,
                    "ALTACT name-exit must be a direct exit/2 (not linked)"
                );
                assert!(
                    matches!(reason, ExitReason::Abnormal(_)),
                    "shutdown reason must be Abnormal; got {reason:?}"
                );
            }
            other => panic!("expected Signal::Exit; got {other:?}"),
        }
    }

    /// The op-37 TOKEN flag reaches the delivered `Signal::Exit` for a
    /// name-targeted and an alias-targeted exit, not only the pid-targeted one.
    ///
    /// OTP reads `token` once for the whole `DOP_ALTACT_SIG_SEND` opcode and
    /// passes it to `erts_proc_sig_send_dist_exit` regardless of which target
    /// form the flag bits select, so all three arms install it.
    #[test]
    fn apply_altact_exits_install_the_wire_trace_token() {
        use dreamvm_process::SeqTraceToken;
        use dreamvm_process::signal_queue::Signal;
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let name_idx = atom_table.intern("token_exit_target").unwrap();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let named = spawn_waiting_pid(&mut sched);
        let registered = resident_pid(&sched, &named);
        sched
            .test_with_resident_ops(|residents| residents.register_name(name_idx, registered))
            .unwrap();

        let owner = spawn_waiting_pid(&mut sched);
        let alias_ref = make_local_ref(&sched, 91);
        sched.test_with_resident_ops(|residents| {
            residents.insert_alias(alias_ref.clone(), owner.clone())
        });

        let from = DreamPid::external(make_erl_pid_remote("remote@host"));
        let reason = || Term::atom_indexed(sched.env.atom_table().intern("shutdown").unwrap());
        let wire_token = || {
            off(SeqTraceToken {
                label: Term::int(77),
                serial_curr: 4,
                ..Default::default()
            }
            .to_token_tuple(&from))
        };

        sched.apply_dist_events(vec![
            DistEvent::RegExit {
                name: "token_exit_target".to_string(),
                from: from.clone(),
                reason: off(reason()),
                trace_token: Some(wire_token()),
            },
            DistEvent::AliasExit {
                alias: local_fixture_ref(&sched, &alias_ref),
                from: from.clone(),
                reason: off(reason()),
                priority: false,
                trace_token: Some(wire_token()),
            },
        ]);

        for (pid, what) in [(&named, "RegExit"), (&owner, "AliasExit")] {
            let sig = sched
                .test_with_resident_mut_preserving_membership(pid, |process| {
                    process
                        .next_signal()
                        .unwrap_or_else(|| panic!("{what} must queue an Exit signal"))
                })
                .expect("target resident");
            match sig {
                Signal::Exit {
                    trace_token: Some(token),
                    ..
                } => assert_eq!(
                    token.label,
                    Term::int(77),
                    "{what} must install the decoded wire token"
                ),
                other => panic!("{what} must carry the wire token; got {other:?}"),
            }
        }
    }

    /// `apply_dist_events` with `DistEvent::RegExit` to an unregistered name is
    /// a silent no-op -- OTP drops an ALTACT name-exit when whereis does not
    /// resolve to an internal pid (NO noproc reply, unlike a monitor).
    ///
    /// OTP: dist.c:2658-2666 ("No such process registered; drop message").
    #[test]
    fn apply_reg_exit_unregistered_name_is_noop() {
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let from = make_erl_pid_remote("remote@host");
        let reason_term = Term::atom_indexed(sched.env.atom_table().intern("shutdown").unwrap());

        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_dist_events(vec![DistEvent::RegExit {
            name: "nobody".to_string(),
            from: DreamPid::external(from),
            reason: off(reason_term),
            trace_token: None,
        }]);

        assert!(
            sched.test_pending_wakeup_nominations().is_empty(),
            "RegExit to an unregistered name must not record a wakeup"
        );
        assert!(
            sched.take_pending_dist_replies().is_empty(),
            "RegExit must NOT push a noproc reply (OTP drops the message)"
        );
    }

    /// `apply_dist_events` with `DistEvent::AliasExit` to a live alias resolves
    /// the alias to its owning pid and pushes a direct (not link-propagated)
    /// `Signal::Exit`.
    ///
    /// OTP: dist.c:2649-2683 (ALIAS flag keeps `to` a ref; EXIT flag ->
    /// erts_proc_sig_send_dist_exit resolves the alias owner).
    #[test]
    fn apply_alias_exit_live_alias_pushes_direct_exit_to_owner() {
        use dreamvm_process::signal_queue::Signal;
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let owner = spawn_waiting_pid(&mut sched);
        let alias_ref = make_local_ref(&sched, 81);
        sched.test_with_resident_ops(|residents| {
            residents.insert_alias(alias_ref.clone(), owner.clone())
        });
        let from = make_erl_pid_remote("remote@host");
        let reason_term = Term::atom_indexed(sched.env.atom_table().intern("kill").unwrap());

        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_dist_events(vec![DistEvent::AliasExit {
            alias: local_fixture_ref(&sched, &alias_ref),
            from: DreamPid::external(from),
            reason: off(reason_term),
            priority: false,
            trace_token: None,
        }]);

        let sig = sched
            .test_with_resident_mut_preserving_membership(&owner, |process| {
                process.next_signal().expect("Exit signal must be queued")
            })
            .unwrap();
        assert!(
            matches!(
                sig,
                Signal::Exit {
                    link_exit: false,
                    ..
                }
            ),
            "ALTACT alias-exit must push a direct (not linked) exit; got {sig:?}"
        );
    }

    /// `apply_dist_events` with `DistEvent::AliasExit` for a deregistered alias
    /// is a silent no-op.
    #[test]
    fn apply_alias_exit_absent_alias_is_noop() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let from = make_erl_pid_remote("remote@host");
        let alias_ref = make_local_ref(&sched, 82); // never inserted into alias_table
        let reason_term = Term::atom_indexed(sched.env.atom_table().intern("kill").unwrap());

        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_dist_events(vec![DistEvent::AliasExit {
            alias: local_fixture_ref(&sched, &alias_ref),
            from: DreamPid::external(from),
            reason: off(reason_term),
            priority: false,
            trace_token: None,
        }]);

        assert!(
            sched.test_pending_wakeup_nominations().is_empty(),
            "AliasExit to an absent alias must not record a wakeup"
        );
    }

    #[test]
    fn inbound_alias_send_routes_to_sibling_owner() {
        use dreamvm_process::signal_queue::Signal;
        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut sibling = schedulers.remove(0);
        let owner = spawn_waiting_pid(&mut sibling);
        let alias_ref = make_local_ref(&sibling, 85);
        sibling.test_with_resident_ops(|residents| {
            residents.insert_alias(alias_ref.clone(), owner.clone())
        });

        primary.apply_dist_events(vec![DistEvent::AliasSend {
            alias: local_fixture_ref(&primary, &alias_ref),
            msg: off(Term::int(42)),
            priority: false,
            trace_token: None,
        }]);
        sibling.test_with_resident_ops(|residents| residents.ingest(&owner));
        let signal = sibling
            .test_with_resident_mut_preserving_membership(&owner, |process| {
                process
                    .next_signal()
                    .expect("alias reply routed through the owner producer")
            })
            .expect("sibling alias owner");
        assert!(matches!(signal, Signal::AliasMsg { .. }));
    }

    #[test]
    fn alias_send_completes_established_remote_call_once_and_queues_cleanup() {
        use std::sync::{Arc, Mutex};

        use dreamvm_process::{
            CompletionSender, OffVmRemoteChannelTarget, PendingOffVmRemoteChannelDemonitor,
            PendingOffVmRemoteChannelMonitor,
        };
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);
        let alias = make_local_ref(&sched, 83);
        let local = "nonode@nohost".parse::<erly_symbols::Atom>().expect("atom");
        let peer = "remote@host".parse::<erly_symbols::Atom>().expect("atom");
        let target = ErlPid::new(peer, 8, 0, 0);
        let call = PendingOffVmRemoteChannelMonitor {
            ref_: alias.clone(),
            wire_watcher: DreamPid::external(ErlPid::new(local, 0, 83, 0)),
            target: OffVmRemoteChannelTarget::Pid(DreamPid::external(target.clone())),
            action: OffVmRemoteAction::Call(off(Term::from(1i64))),
        };
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let outcomes_w = Arc::clone(&outcomes);
        sched.test_insert_channel_alias(
            alias.clone(),
            CompletionSender::new_monitored(move |outcome| {
                outcomes_w.lock().expect("outcome lock").push(outcome)
            }),
        );
        sched.dist_outbox().establish_off_vm_channel_monitor(&call);
        let reply = Term::from(42i64);
        let late = Term::from(99i64);

        // A reply and the target's monitor exit may arrive in one peer poll.
        // The reply wins by wire order; the later exit finds a spent alias.
        sched.apply_dist_events(vec![
            DistEvent::AliasSend {
                alias: local_fixture_ref(&sched, &alias),
                msg: off(reply.clone()),
                priority: true,
                trace_token: None,
            },
            DistEvent::MonitorPExit {
                recipient: dreamvm_resources::DistMonitorRecipient::ChannelAlias,
                ref_: local_fixture_ref(&sched, &alias),
                from: dreamvm_resources::DistMonitorObject::Pid(DreamPid::external(target)),
                reason: off(Term::atom(erly_symbols::Atom::known("normal"))),
            },
            DistEvent::AliasSend {
                alias: local_fixture_ref(&sched, &alias),
                msg: off(late),
                priority: true,
                trace_token: None,
            },
        ]);

        assert_eq!(
            *outcomes.lock().expect("outcome lock"),
            vec![Ok(off(reply))],
            "the first reply must complete the caller and later events must drop"
        );
        assert_eq!(
            sched.dist_outbox().take_off_vm_channel_demonitors(),
            vec![PendingOffVmRemoteChannelDemonitor {
                target_node: erly_symbols::NodeName::parse("remote@host").unwrap(),
                ref_: alias,
            }],
            "reply consumption queues exactly one connection cleanup"
        );
    }

    /// `DemonitorPName` targets the process selected at monitor time even when
    /// the registered name has since moved.
    ///
    /// OTP: dist.c:2440-2456 (`is_atom(watched)` -> delete the name-keyed
    /// monitor by ref).
    #[test]
    fn apply_demonitor_p_name_uses_original_ref_binding_after_rename() {
        let atom_table = AtomTable::default();
        let name_idx = atom_table.intern("mon_target").unwrap();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let target = spawn_waiting_pid(&mut sched);
        let replacement = spawn_waiting_pid(&mut sched);
        let registered_target = resident_pid(&sched, &target);
        sched
            .test_with_resident_ops(|residents| {
                residents.register_name(name_idx.clone(), registered_target)
            })
            .unwrap();
        let watcher = make_erl_pid_remote("watcher@host");
        let ref_ = make_local_ref(&sched, 83);

        sched.apply_dist_events(vec![DistEvent::MonitorPName {
            name: "mon_target".to_string(),
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            ref_: ref_.clone(),
            by: DreamPid::external(watcher),
        }]);
        let monitor = sched
            .test_with_resident_mut_preserving_membership(&target, |process| {
                process
                    .next_signal()
                    .expect("the original name target receives the monitor")
            })
            .unwrap();
        assert!(matches!(monitor, dreamvm_process::Signal::Monitor { .. }));
        assert!(sched.test_with_resident_ops(|residents| residents.unregister_name(&name_idx)));
        let registered_replacement = resident_pid(&sched, &replacement);
        sched
            .test_with_resident_ops(|residents| {
                residents.register_name(name_idx, registered_replacement)
            })
            .unwrap();

        sched.apply_dist_events(vec![DistEvent::DemonitorPName {
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            name: "mon_target".to_string(),
            ref_: ref_.clone(),
        }]);

        let signal = sched
            .test_with_resident_mut_preserving_membership(&target, |process| {
                process
                    .next_signal()
                    .expect("original target receives the demonitor signal")
            })
            .unwrap();
        assert!(matches!(
            signal,
            dreamvm_process::Signal::Demonitor { ref_id } if ref_id == ref_
        ));
        assert_eq!(
            sched
                .test_with_resident(&replacement, |process| process.inbox.signal_len())
                .unwrap(),
            0,
            "replacement owner must not receive the old monitor's demonitor"
        );
    }

    /// `apply_dist_events` with `DistEvent::DemonitorPName` for an unregistered
    /// name is a silent no-op (nothing to resolve, nothing to remove).
    #[test]
    fn apply_demonitor_p_name_unknown_name_is_noop() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let ref_ = make_local_ref(&sched, 84);
        // Must not panic, must not touch any table state.
        sched.apply_dist_events(vec![DistEvent::DemonitorPName {
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            name: "ghost_name".to_string(),
            ref_,
        }]);
    }

    /// `apply_dist_events` with `DistEvent::DemonitorP` removes the `monitors_in`
    /// entry from the live watched process through its ordered signal queue.
    #[test]
    fn apply_demonitor_p_live_target_removes_entry() {
        use dreamvm_process::SpawnOpts;
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);
        sched
            .kernel
            .claim_resident_home()
            .expect("the direct distribution drain runs on its Store home");

        let watched = sched.test_admit_resident(SpawnOpts::default());
        let watcher = make_erl_pid_remote("watcher@host");
        let ref_ = make_local_ref(&sched, 64);

        sched.apply_dist_events(vec![DistEvent::MonitorP {
            to: resident_pid(&sched, &watched),
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            ref_: ref_.clone(),
            by: DreamPid::external(watcher),
        }]);

        sched.apply_dist_events(vec![DistEvent::DemonitorP {
            to: resident_pid(&sched, &watched),
            ref_: ref_.clone(),
        }]);
        assert!(
            sched.kernel.drain_native_process_signals(&watched),
            "the demonitor must be queued for ordered target-side application"
        );

        assert!(
            sched
                .test_with_resident(&watched, |process| {
                    !process
                        .rare_opt()
                        .is_some_and(|r| r.monitors_in.contains_key(&ref_))
                })
                .unwrap_or(false),
            "DemonitorP must remove the monitors_in entry"
        );
    }

    /// `apply_dist_events` with `DistEvent::DemonitorP` to a dead pid is a
    /// silent no-op (nothing to remove, no panic).
    #[test]
    fn apply_demonitor_p_dead_target_is_noop() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let dead = make_erl_pid_remote("nonode@nohost");
        let ref_ = make_local_ref(&sched, 7);

        // Must not panic.
        sched.apply_dist_events(vec![DistEvent::DemonitorP {
            to: absent_local_pid(&sched, &dead),
            ref_,
        }]);
    }

    #[test]
    fn direct_dist_monitor_routes_to_sibling_owner_via_directory() {
        use dreamvm_process::signal_queue::Signal;

        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut sibling = schedulers.remove(0);
        let target = spawn_waiting_pid(&mut sibling);
        let resident_target = resident_pid(&sibling, &target);
        let watcher = DreamPid::external(make_erl_pid_remote("watcher@host"));
        let ref_ = make_local_ref(&primary, 86);

        // Exercise the direct event arm rather than the initial dist-inbox
        // owner selection. The process directory remains authoritative.
        primary.io.dist_inbox_routes = None;
        primary.apply_dist_events(vec![DistEvent::MonitorP {
            peer_node: erly_symbols::NodeName::parse("watcher@host").unwrap(),
            to: resident_target.clone(),
            ref_: ref_.clone(),
            by: watcher.clone(),
        }]);

        sibling.test_with_resident_ops(|residents| residents.ingest(&resident_target));
        let signal = sibling
            .test_with_resident_mut_preserving_membership(&resident_target, |process| {
                process
                    .next_signal()
                    .expect("monitor routed through the target producer")
            })
            .expect("sibling monitor target");
        assert!(matches!(
            signal,
            Signal::Monitor { ref_id, by, .. } if ref_id == ref_ && by == watcher
        ));
        assert!(
            primary.take_pending_dist_replies().is_empty(),
            "a live sibling target must not produce noproc"
        );
    }

    #[test]
    fn direct_dist_monitor_dead_sibling_target_queues_remote_noproc() {
        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let _sibling = schedulers.remove(0);
        let dead = absent_local_pid(&primary, &make_erl_pid_remote("nonode@nohost"));
        let watcher = DreamPid::external(make_erl_pid_remote("watcher@host"));
        let peer_node = erly_symbols::NodeName::parse("watcher@host").unwrap();
        let ref_ = make_local_ref(&primary, 93);

        primary.io.dist_inbox_routes = None;
        primary.apply_dist_events(vec![DistEvent::MonitorP {
            peer_node: peer_node.clone(),
            to: dead.clone(),
            ref_: ref_.clone(),
            by: watcher.clone(),
        }]);

        let replies = primary.take_pending_dist_replies();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].peer_node, peer_node);
        assert_eq!(replies[0].watcher, watcher);
        assert_eq!(replies[0].watched, DistMonitorTarget::Pid(dead));
        assert_eq!(replies[0].ref_, ref_);
    }

    #[test]
    fn direct_dist_monitor_closed_sibling_target_queues_remote_noproc() {
        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut sibling = schedulers.remove(0);
        let target = spawn_waiting_pid(&mut sibling);
        let watcher = DreamPid::external(make_erl_pid_remote("watcher@host"));
        let peer_node = erly_symbols::NodeName::parse("watcher@host").unwrap();
        let ref_ = make_local_ref(&primary, 94);

        sibling
            .test_with_resident_mut_rescheduled(&target, |process| {
                process
                    .transition_to_exiting(dreamvm_process::ExitStatusReason { is_normal: true });
            })
            .expect("sibling target remains resident");
        primary.io.dist_inbox_routes = None;
        primary.apply_dist_events(vec![DistEvent::MonitorP {
            peer_node: peer_node.clone(),
            to: target.clone(),
            ref_: ref_.clone(),
            by: watcher.clone(),
        }]);

        let replies = primary.take_pending_dist_replies();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].peer_node, peer_node);
        assert_eq!(replies[0].watcher, watcher);
        assert_eq!(replies[0].watched, DistMonitorTarget::Pid(target.clone()));
        assert_eq!(replies[0].ref_, ref_);
        assert_eq!(
            sibling
                .test_with_resident(&target, |process| process.inbox.signal_len())
                .expect("closed target remains resident for the race"),
            0,
            "failed producer admission must not install a monitor"
        );
    }

    #[test]
    fn direct_dist_monitor_unregistered_name_at_n2_queues_remote_noproc() {
        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let _sibling = schedulers.remove(0);
        let name = primary.atom_table().intern("absent_server").unwrap();
        let watcher = DreamPid::external(make_erl_pid_remote("watcher@host"));
        let peer_node = erly_symbols::NodeName::parse("watcher@host").unwrap();
        let ref_ = make_local_ref(&primary, 95);
        let local_node = primary.test_with_resident_ops(|residents| residents.local_node());

        assert_eq!(
            primary.test_with_resident_ops(|residents| residents.whereis_name(&name)),
            None
        );
        primary.io.dist_inbox_routes = None;
        primary.apply_dist_events(vec![DistEvent::MonitorPName {
            peer_node: peer_node.clone(),
            name: "absent_server".to_string(),
            ref_: ref_.clone(),
            by: watcher.clone(),
        }]);

        let replies = primary.take_pending_dist_replies();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].peer_node, peer_node.clone());
        assert_eq!(replies[0].watcher, watcher);
        assert!(matches!(
            &replies[0].watched,
            DistMonitorTarget::Name { node, name }
                if node == &local_node && name.as_str() == "absent_server"
        ));
        assert_eq!(replies[0].ref_, ref_.clone());
        assert!(
            primary.dist_outbox().take_name_monitor_binds().is_empty(),
            "an absent name cannot publish a monitor binding"
        );
    }

    #[test]
    fn direct_dist_monitor_closed_sibling_name_queues_remote_noproc_without_binding() {
        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut sibling = schedulers.remove(0);
        let name = primary.atom_table().intern("closing_server").unwrap();
        let target = spawn_waiting_pid(&mut sibling);
        sibling
            .test_with_resident_ops(|residents| residents.register_name(name, target.clone()))
            .expect("the sibling target owns the shared name");
        sibling
            .test_with_resident_mut_rescheduled(&target, |process| {
                process
                    .transition_to_exiting(dreamvm_process::ExitStatusReason { is_normal: true });
            })
            .expect("sibling target remains resident");
        let watcher = DreamPid::external(make_erl_pid_remote("watcher@host"));
        let peer_node = erly_symbols::NodeName::parse("watcher@host").unwrap();
        let ref_ = make_local_ref(&primary, 96);
        let local_node = primary.test_with_resident_ops(|residents| residents.local_node());

        primary.io.dist_inbox_routes = None;
        primary.apply_dist_events(vec![DistEvent::MonitorPName {
            peer_node: peer_node.clone(),
            name: "closing_server".to_string(),
            ref_: ref_.clone(),
            by: watcher.clone(),
        }]);

        let replies = primary.take_pending_dist_replies();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].peer_node, peer_node.clone());
        assert_eq!(replies[0].watcher, watcher);
        assert!(matches!(
            &replies[0].watched,
            DistMonitorTarget::Name { node, name }
                if node == &local_node && name.as_str() == "closing_server"
        ));
        assert_eq!(replies[0].ref_, ref_.clone());
        assert!(
            primary.dist_outbox().take_name_monitor_binds().is_empty(),
            "failed producer admission cannot queue a connection binding"
        );
        assert_eq!(
            sibling
                .test_with_resident(&target, |process| process.inbox.signal_len())
                .expect("closed target remains resident for the race"),
            0,
            "failed producer admission must not install a monitor"
        );
    }

    #[test]
    fn direct_dist_link_routes_to_sibling_owner_via_directory() {
        use dreamvm_process::signal_queue::Signal;

        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut sibling = schedulers.remove(0);
        let target = spawn_waiting_pid(&mut sibling);
        let resident_target = resident_pid(&sibling, &target);
        let linker = DreamPid::external(make_erl_pid_remote("linker@host"));

        primary.io.dist_inbox_routes = None;
        primary.apply_dist_events(vec![DistEvent::Link {
            to: resident_target.clone(),
            from: linker.clone(),
        }]);

        sibling.test_with_resident_ops(|residents| residents.ingest(&resident_target));
        let signal = sibling
            .test_with_resident_mut_preserving_membership(&resident_target, |process| {
                process
                    .next_signal()
                    .expect("link routed through the target producer")
            })
            .expect("sibling link target");
        assert!(matches!(signal, Signal::Link { from, .. } if from == linker));
        assert!(
            primary.dist_outbox().take_relationship_noprocs().is_empty(),
            "a live sibling target must not produce noproc"
        );
    }

    #[test]
    fn direct_dist_demonitor_routes_to_sibling_owner_via_directory() {
        use dreamvm_process::signal_queue::Signal;

        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut primary = schedulers.remove(0);
        let mut sibling = schedulers.remove(0);
        let target = spawn_waiting_pid(&mut sibling);
        let resident_target = resident_pid(&sibling, &target);
        let ref_ = make_local_ref(&primary, 87);

        primary.io.dist_inbox_routes = None;
        primary.apply_dist_events(vec![DistEvent::DemonitorP {
            to: resident_target.clone(),
            ref_: ref_.clone(),
        }]);

        sibling.test_with_resident_ops(|residents| residents.ingest(&resident_target));
        let signal = sibling
            .test_with_resident_mut_preserving_membership(&resident_target, |process| {
                process
                    .next_signal()
                    .expect("demonitor routed through the target producer")
            })
            .expect("sibling demonitor target");
        assert!(matches!(signal, Signal::Demonitor { ref_id } if ref_id == ref_));
    }

    /// `apply_dist_events` with `DistEvent::MonitorPExit` pushes a
    /// `Signal::Down` onto the live watcher's signal queue and records a wakeup.
    #[test]
    fn apply_monitor_p_exit_live_target_pushes_down_signal() {
        use dreamvm_process::signal_queue::Signal;
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let watcher_pid = spawn_waiting_pid(&mut sched);
        let watched = make_erl_pid_remote("remote@host");
        let ref_ = make_local_ref(&sched, 77);
        let reason = Term::atom_indexed(sched.env.atom_table().intern("normal").unwrap());

        sched.apply_dist_events(vec![DistEvent::MonitorPExit {
            recipient: dreamvm_resources::DistMonitorRecipient::Process(resident_pid(
                &sched,
                &watcher_pid,
            )),
            ref_: local_fixture_ref(&sched, &ref_),
            from: dreamvm_resources::DistMonitorObject::Pid(DreamPid::external(watched)),
            reason: off(reason),
        }]);

        let sig = sched
            .test_with_resident_mut_preserving_membership(&watcher_pid, |process| {
                process.next_signal().expect("Down signal must be queued")
            })
            .unwrap();
        assert!(
            matches!(sig, Signal::Down { .. }),
            "DistEvent::MonitorPExit must push Signal::Down; got {sig:?}"
        );
        assert!(
            !sched.test_pending_wakeup_nominations().is_empty(),
            "MonitorPExit to Waiting process must record a wakeup"
        );
    }

    /// `apply_dist_events` with `DistEvent::MonitorPExit` to a dead watcher
    /// is a silent no-op.
    #[test]
    fn apply_monitor_p_exit_dead_target_is_noop() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let dead = make_erl_pid_remote("nonode@nohost");
        let watched = make_erl_pid_remote("remote@host");
        let ref_ = make_local_ref(&sched, 88);
        let reason = Term::atom_indexed(sched.env.atom_table().intern("noproc").unwrap());

        // Drain any init-time wakeups before the test event.
        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_dist_events(vec![DistEvent::MonitorPExit {
            recipient: dreamvm_resources::DistMonitorRecipient::Process(absent_local_pid(
                &sched, &dead,
            )),
            ref_: local_fixture_ref(&sched, &ref_),
            from: dreamvm_resources::DistMonitorObject::Pid(DreamPid::external(watched)),
            reason: off(reason),
        }]);

        assert!(
            sched.test_pending_wakeup_nominations().is_empty(),
            "MonitorPExit to dead pid must not record a wakeup"
        );
    }

    #[test]
    fn apply_monitor_p_exit_channel_completes_exact_server_reason() {
        use std::sync::{Arc, Mutex};

        use dreamvm_process::CompletionSender;
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);
        let ref_ = make_local_ref(&sched, 89);
        let watched = make_erl_pid_remote("remote@host");
        let reason = Term::atom_indexed(sched.env.atom_table().intern("noproc").unwrap());
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let outcomes_w = Arc::clone(&outcomes);
        sched.test_insert_channel_alias(
            ref_.clone(),
            CompletionSender::new_monitored(move |outcome| {
                outcomes_w.lock().expect("outcome lock").push(outcome)
            }),
        );

        sched.apply_dist_events(vec![DistEvent::MonitorPExit {
            recipient: dreamvm_resources::DistMonitorRecipient::ChannelAlias,
            ref_: local_fixture_ref(&sched, &ref_),
            from: dreamvm_resources::DistMonitorObject::Pid(DreamPid::external(watched)),
            reason: off(reason.clone()),
        }]);

        assert_eq!(
            *outcomes.lock().expect("outcome lock"),
            vec![Err(off(reason))]
        );
        assert!(!sched.has_channel_alias(&ref_));
        assert!(
            sched
                .dist_outbox()
                .take_off_vm_channel_demonitors()
                .is_empty(),
            "a terminal monitor exit must not send a redundant demonitor"
        );
    }

    #[test]
    fn nodedown_finishes_unestablished_remote_call_before_reconnect() {
        use std::sync::{Arc, Mutex};

        use dreamvm_process::CompletionSender;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);
        let ref_ = make_local_ref(&sched, 90);
        let peer = "remote@host".parse::<erly_symbols::Atom>().expect("atom");
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let outcomes_w = Arc::clone(&outcomes);
        sched
            .eval_handle()
            .try_request_call(
                ref_.clone(),
                CompletionSender::new_monitored(move |outcome| {
                    outcomes_w.lock().expect("outcome lock").push(outcome)
                }),
                dreamvm_node_substrate::SendDest::RemotePid(DreamPid::external(ErlPid::new(
                    peer, 9, 0, 0,
                ))),
                off(Term::from(90i64)),
            )
            .expect("off-VM call enters the scheduler");
        let _ = sched.run_one();

        sched.apply_dist_events(vec![DistEvent::NodeDown {
            node: erly_symbols::NodeName::parse("remote@host").unwrap(),
            cause: dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
            is_hidden: false,
            notify_node_observers: true,
            link_pairs: vec![],
            local_monitors: vec![],
        }]);

        let noconnection =
            Term::atom_indexed(sched.env.atom_table().intern("noconnection").expect("atom"));
        assert_eq!(
            *outcomes.lock().expect("outcome lock"),
            vec![Err(off(noconnection))]
        );
        assert!(
            sched
                .dist_outbox()
                .take_off_vm_channel_monitors()
                .is_empty()
        );
    }

    /// A cross-scheduler `Monitor` whose target is already DEAD delivers an
    /// immediate `noproc` `Signal::Down` to the watcher.
    ///
    /// At N>1, `erlang:monitor(process, Pid)` for a dead pid homed on a sibling
    /// routes a `CrossSchedSignal::Monitor` to that sibling (the local fast path
    /// in `monitor_setup` only fires the immediate DOWN when the target is
    /// self-owned). The sibling finds the target absent (dead) and MUST fire the
    /// `{'DOWN', Ref, process, Pid, noproc}` OTP delivers for a dead target. A
    /// missing else-branch in the `Monitor` drain arm dropped this DOWN, which
    /// hung `Task.shutdown/2` (it `:erlang.monitor`s the just-exited async-diff
    /// task) and wedged Phoenix.Presence -- every `GenServer.call(Presence_shard,
    /// {:list, _})` timed out, breaking single-node LiveView Presence. This is
    /// the unit-level guard for that regression (the `liveview_wire` acceptance
    /// test is the end-to-end one).
    #[test]
    fn cross_sched_monitor_dead_target_delivers_noproc_down() {
        use dreamvm_process::signal_queue::{MonitorObject, Signal};
        use dreamvm_resources::cross_sched::CrossSchedSignal;
        let atom_table = AtomTable::new(1_024);
        let mut sched = make_scheduler_with_atom_table(atom_table);
        let noproc = sched
            .env
            .atom_table()
            .intern("noproc")
            .expect("the fixed noproc reason is admitted before saturation");
        while sched.env.atom_table().len() < sched.env.atom_table().capacity() {
            let suffix = sched.env.atom_table().len();
            sched
                .env
                .atom_table()
                .intern(&format!("dead_name_monitor_cap_sentinel_{suffix}"))
                .expect("each remaining atom-table slot must be fillable");
        }

        // The watcher is resident on this scheduler; the monitored target is a
        // local-node pid absent from the table (already dead).
        let watcher = spawn_waiting_pid(&mut sched);
        let dead = make_erl_pid_remote("nonode@nohost");
        let ref_ = make_local_ref(&sched, 91);
        let name = AtomIndex::pack(erly_symbols::Atom::known("dead_named_target"), 0, 0);
        let node = AtomIndex::pack(
            sched.test_with_resident_ops(|residents| residents.local_node()),
            0,
            0,
        );

        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_cross_sched_signal(CrossSchedSignal::Monitor {
            target: absent_local_pid(&sched, &dead),
            from: resident_pid(&sched, &watcher),
            mref: local_fixture_ref(&sched, &ref_),
            registered_name: Some(name.clone()),
        });

        let sig = sched
            .test_with_resident_mut_preserving_membership(&watcher, |process| {
                process
                    .next_signal()
                    .expect("a noproc Down must be queued for the watcher")
            })
            .unwrap();
        match sig {
            Signal::Down {
                ref_id,
                object:
                    MonitorObject::Name {
                        name: down_name,
                        node: down_node,
                    },
                reason,
            } => {
                assert_eq!(ref_id, ref_, "the DOWN carries the monitor ref");
                assert_eq!(down_name, name, "the DOWN retains the registered name");
                assert_eq!(down_node, node, "the DOWN carries the packed local node");
                assert_eq!(reason, Term::atom_indexed(noproc));
            }
            other => panic!("expected Signal::Down for the dead-target monitor; got {other:?}"),
        }
        assert!(
            !sched.test_pending_wakeup_nominations().is_empty(),
            "the watcher must be woken to drain its noproc DOWN"
        );
        assert_eq!(
            sched.env.atom_table().len(),
            sched.env.atom_table().capacity(),
            "dead-target name projection cannot admit the VM-owned node"
        );
    }

    /// A dead worker target monitored by a remote watcher must publish the
    /// relationship failure to the distribution coordinator. Routing a local
    /// `MonitorDown` cannot reach an off-node pid.
    #[test]
    fn cross_sched_monitor_dead_target_queues_remote_noproc_reply() {
        use dreamvm_process::PendingDistRelationshipNoproc;
        use dreamvm_resources::cross_sched::CrossSchedSignal;
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let dead = make_erl_pid_remote("nonode@nohost");
        let watcher = make_erl_pid_remote("watcher@host");
        let ref_ = make_local_ref(&sched, 92);
        let dead_local = absent_local_pid(&sched, &dead);
        sched.apply_cross_sched_signal(CrossSchedSignal::Monitor {
            target: dead_local.clone(),
            from: DreamPid::external(watcher.clone()),
            mref: ref_.clone(),
            registered_name: None,
        });

        assert_eq!(
            sched.dist_outbox().take_relationship_noprocs(),
            vec![PendingDistRelationshipNoproc::Monitor {
                local: dead_local,
                watcher: DreamPid::external(watcher),
                ref_: ref_.clone(),
            }]
        );
    }

    /// `apply_dist_events` with `DistEvent::Unlink` (id != 0) pushes a
    /// `Signal::Unlink` onto the live target's signal queue and records a wakeup.
    ///
    /// The `UNLINK_ID_ACK` reply is generated by the host-runtime
    /// `apply_events_to_table`; the scheduler path silently omits the reply.
    #[test]
    fn apply_unlink_live_target_pushes_signal() {
        use dreamvm_process::signal_queue::Signal;
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid = spawn_waiting_pid(&mut sched);
        let from = make_erl_pid_remote("remote@host");

        sched.apply_dist_events(vec![DistEvent::Unlink {
            to: resident_pid(&sched, &pid),
            from: DreamPid::external(from),
            id: 42,
        }]);

        let sig = sched
            .test_with_resident_mut_preserving_membership(&pid, |process| {
                process.next_signal().expect("Unlink signal must be queued")
            })
            .unwrap();
        assert!(
            matches!(sig, Signal::Unlink { .. }),
            "DistEvent::Unlink must push Signal::Unlink; got {sig:?}"
        );
        assert!(
            !sched.test_pending_wakeup_nominations().is_empty(),
            "Unlink to Waiting process must record a wakeup"
        );
    }

    /// `apply_dist_events` with `DistEvent::Unlink` to a dead pid is a silent
    /// no-op -- no signal pushed, no wakeup recorded.
    #[test]
    fn apply_unlink_dead_target_is_noop() {
        use dreamvm_term::Pid as DreamPid;

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let dead = make_erl_pid_remote("nonode@nohost");
        let from = make_erl_pid_remote("remote@host");

        // Drain any init-time wakeups before the test event.
        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_dist_events(vec![DistEvent::Unlink {
            to: absent_local_pid(&sched, &dead),
            from: DreamPid::external(from),
            id: 7,
        }]);

        assert!(
            sched.test_pending_wakeup_nominations().is_empty(),
            "Unlink to dead pid must not record a wakeup"
        );
    }

    /// `apply_dist_events` with `DistEvent::NodeUp` delivers `{nodeup, Node}`
    /// to every process whose `monitor_nodes_count` is non-zero.
    /// The node coordinator pushes `DistEvent::NodeUp` when a peer joins; the
    /// scheduler delivers subscriber messages at slot entry via
    /// `apply_nodeup_to_subscribers`.
    ///
    /// OTP: `net_kernel.erl::mark_nodeup_send`.
    #[test]
    fn apply_node_up_delivers_to_subscribers() {
        use dreamvm_process::{MonitorNodesOpts, SpawnOpts};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Spawn a process and subscribe it to monitor_nodes (bare form).
        let subscriber = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&subscriber, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts::BARE);
            })
            .unwrap();

        // Drain init-time wakeups.
        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        sched.apply_dist_events(vec![DistEvent::NodeUp {
            is_hidden: false,
            node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            connection_id: None,
        }]);

        // The subscriber must have received {nodeup, <<"peer@host">>} in its
        // mailbox (delivered via `deliver_external` -> mailbox, not via signal
        // queue). No wakeup is expected (deliver_external transitions Waiting ->
        // Runnable internally when the process is Waiting, but the process was
        // just spawned and is Runnable by default, so no separate wakeup entry).
        let messages = sched
            .test_with_resident(&subscriber, |process| process.inbox.peek_all())
            .unwrap();
        assert_eq!(
            messages.len(),
            1,
            "monitor_nodes subscriber must receive one {{nodeup, Node}} message"
        );
        match messages[0].view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                let nodeup_idx = sched.env.atom_table().intern("nodeup").unwrap();
                let peer_idx = sched.env.atom_table().intern("peer@host").unwrap();
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(idx) if *idx == nodeup_idx),
                    "first element must be `nodeup`"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Atom(idx) if *idx == peer_idx),
                    "second element must be the peer node atom"
                );
            }
            other => panic!("expected {{nodeup, Node}} 2-tuple; got {other:?}"),
        }
    }

    /// The OS-signal drain fans `{notify, SigAtom}` out to native
    /// `Env::trap_signal` subscribers and services the watcher-arm request.
    #[test]
    fn signal_drain_fans_out_to_native_trap_signal_subscribers() {
        use dreamvm_process::SpawnOpts;
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Arm a subscriber exactly as `Env::trap_signal(Sig::Winch)` does.
        let sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&sub, |process| {
                process
                    .flags
                    .arm_kernel(dreamvm_messaging::KernelMask::SIGNALS);
            })
            .unwrap();
        sched.test_with_resident_ops(|residents| {
            residents.subscribe_signal(sub.clone(), "sigwinch")
        });
        sched.test_with_resident_ops(|residents| residents.take_pending_wakeups());

        // The OS watcher would push the signal name; inject it and run the drain.
        sched.vm_registries().os_signal_inbox.push("sigwinch");
        drain_os_signal_queue(&mut sched);

        let messages = sched
            .test_with_resident(&sub, |process| process.inbox.peek_all())
            .unwrap();
        assert_eq!(
            messages.len(),
            1,
            "the trap_signal subscriber must receive one {{notify, sigwinch}} message"
        );
        match messages[0].view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                let notify_idx = sched.env.atom_table().intern("notify").unwrap();
                let sig_idx = sched.env.atom_table().intern("sigwinch").unwrap();
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(i) if *i == notify_idx),
                    "first element must be `notify`"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Atom(i) if *i == sig_idx),
                    "second element must be the signal atom"
                );
            }
            other => panic!("expected {{notify, Sig}} 2-tuple; got {other:?}"),
        }
    }

    #[test]
    fn signal_delivery_isolated_across_alternating_and_recreated_vms() {
        use dreamvm_process::SpawnOpts;

        fn subscribe(scheduler: &mut Scheduler) -> DreamPid {
            let pid = scheduler.test_admit_resident(SpawnOpts::default());
            scheduler.test_with_resident_ops(|residents| {
                residents.subscribe_signal(pid.clone(), "sigwinch")
            });
            pid
        }

        fn message_count(scheduler: &Scheduler, pid: &DreamPid) -> usize {
            scheduler
                .test_with_resident(pid, |process| process.inbox.message_len())
                .expect("subscriber remains live")
        }

        let mut vm_a = make_scheduler_with_atom_table(AtomTable::default());
        let mut vm_b = make_scheduler_with_atom_table(AtomTable::default());
        let a = subscribe(&mut vm_a);
        let b = subscribe(&mut vm_b);
        vm_a.vm_registries().os_signal_inbox.push("sigwinch");
        vm_b.vm_registries().os_signal_inbox.push("sigwinch");
        drain_os_signal_queue(&mut vm_a);
        drain_os_signal_queue(&mut vm_b);
        vm_a.vm_registries().os_signal_inbox.push("sigwinch");
        vm_b.vm_registries().os_signal_inbox.push("sigwinch");
        drain_os_signal_queue(&mut vm_b);
        drain_os_signal_queue(&mut vm_a);
        assert_eq!(message_count(&vm_a, &a), 2);
        assert_eq!(message_count(&vm_b, &b), 2);

        drop(vm_a);
        let mut vm_c = make_scheduler_with_atom_table(AtomTable::default());
        let c = subscribe(&mut vm_c);
        vm_b.vm_registries().os_signal_inbox.push("sigwinch");
        vm_c.vm_registries().os_signal_inbox.push("sigwinch");
        drain_os_signal_queue(&mut vm_c);
        drain_os_signal_queue(&mut vm_b);
        assert_eq!(message_count(&vm_c, &c), 1);
        assert_eq!(message_count(&vm_b, &b), 3);
    }

    #[test]
    fn signal_server_delivery_mode_is_owned_per_vm() {
        use dreamvm_process::SpawnOpts;

        fn install_server(scheduler: &mut Scheduler) -> DreamPid {
            let pid = scheduler.test_admit_resident(SpawnOpts::default());
            let name = scheduler
                .env
                .atom_table()
                .intern("erl_signal_server")
                .unwrap();
            scheduler
                .test_with_resident_ops(|residents| residents.register_name(name, pid.clone()))
                .unwrap();
            pid
        }

        let mut vm_a = make_scheduler_with_atom_table(AtomTable::default());
        let mut vm_b = make_scheduler_with_atom_table(AtomTable::default());
        let server_a = install_server(&mut vm_a);
        let server_b = install_server(&mut vm_b);
        vm_a.vm_registries()
            .os_signal_inbox
            .set_server_delivery("sigterm", true);
        vm_b.vm_registries()
            .os_signal_inbox
            .set_server_delivery("sigterm", false);

        vm_a.vm_registries().os_signal_inbox.push("sigterm");
        vm_b.vm_registries().os_signal_inbox.push("sigterm");
        drain_os_signal_queue(&mut vm_b);
        drain_os_signal_queue(&mut vm_a);
        assert_eq!(
            vm_a.test_with_resident(&server_a, |process| process.inbox.message_len())
                .unwrap(),
            1
        );
        assert_eq!(
            vm_b.test_with_resident(&server_b, |process| process.inbox.message_len())
                .unwrap(),
            0
        );
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_signal_fanout_routes_to_a_sibling_in_event_order_after_wake_incidents() {
        use dreamvm_process::SpawnOpts;

        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut sender = schedulers.remove(0);
        let mut receiver = schedulers.remove(0);
        let subscriber = receiver.test_admit_resident(SpawnOpts::default());
        receiver.test_with_resident_ops(|residents| {
            residents.subscribe_signal(subscriber.clone(), "sigterm");
            residents.subscribe_signal(subscriber.clone(), "sigcont");
        });
        sender
            .kernel
            .state_mut()
            .set_cross_sched_waker(Box::new(|_| panic!("injected OS-signal wake panic")));
        sender.vm_registries().os_signal_inbox.push("sigterm");
        sender.vm_registries().os_signal_inbox.push("sigcont");

        drain_os_signal_queue(&mut sender);
        // Both messages commit before their routed wake callbacks report the
        // injected incidents. A later drive must not replay either event.
        drain_os_signal_queue(&mut sender);
        receiver.test_with_resident_ops(|residents| residents.ingest(&subscriber));
        let messages = receiver
            .test_with_resident(&subscriber, |process| process.inbox.peek_all())
            .expect("the sibling subscriber remains resident");
        assert_eq!(messages.len(), 2);
        let signal_names: Vec<_> = messages
            .iter()
            .map(|message| match message.view() {
                ReprView::Tuple(fields) if fields.len() == 2 => match fields[1].view() {
                    ReprView::Atom(signal) => signal.atom().as_str(),
                    other => panic!("signal payload must be an atom: {other:?}"),
                },
                other => panic!("signal message must be a pair: {other:?}"),
            })
            .collect();
        assert_eq!(signal_names, ["sigterm", "sigcont"]);
        assert!(!sender.vm_registries().os_signal_inbox.has_pending());
        assert!(sender.io.pending_selected_os_signal.is_none());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_signal_fanout_prunes_dead_native_targets_after_advancing() {
        use dreamvm_process::SpawnOpts;

        let mut scheduler = make_scheduler_with_atom_table(AtomTable::default());
        let subscriber = scheduler.test_admit_resident(SpawnOpts::default());
        scheduler.test_with_resident_ops(|residents| {
            residents.subscribe_signal(subscriber.clone(), "sigterm")
        });
        scheduler.terminate_process(&subscriber, ExitReason::Kill);
        scheduler.vm_registries().os_signal_inbox.push("sigterm");

        drain_os_signal_queue(&mut scheduler);

        assert!(
            !scheduler
                .vm_registries()
                .os_signal_inbox
                .has_native_subscribers("sigterm")
        );
        assert!(!scheduler.vm_registries().os_signal_inbox.has_pending());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn dropping_a_signal_holder_releases_the_exact_suffix_to_a_sibling() {
        use dreamvm_process::SpawnOpts;

        let set = SchedulerSet::build(make_scheduler_with_atom_table(AtomTable::default()), 2);
        let mut schedulers = set.into_schedulers();
        let mut first = schedulers.remove(0);
        let mut survivor = schedulers.remove(0);
        let subscriber = survivor.test_admit_resident(SpawnOpts::default());
        survivor.test_with_resident_ops(|residents| {
            residents.subscribe_signal(subscriber.clone(), "sigterm")
        });
        first.vm_registries().os_signal_inbox.push("sigterm");

        // The first transition claims the VM-global front and retains Source.
        first.deliver_async_io_messages();
        assert!(first.io.pending_selected_os_signal.is_some());
        drop(first);

        drain_os_signal_queue(&mut survivor);
        survivor.test_with_resident_ops(|residents| residents.ingest(&subscriber));
        assert_eq!(
            survivor
                .test_with_resident(&subscriber, |process| process.inbox.message_len())
                .expect("the subscriber remains resident"),
            1
        );
        assert!(!survivor.vm_registries().os_signal_inbox.has_pending());
    }

    #[test]
    fn sibling_schedulers_share_prepared_code_registry() {
        let primary = make_scheduler_with_atom_table(AtomTable::default());
        let sibling = primary.new_sibling(SchedulerId(2));

        assert!(Arc::ptr_eq(
            &primary.vm_registries().prepared_code,
            &sibling.vm_registries().prepared_code,
        ));
    }

    #[test]
    fn scheduler_components_receive_one_vm_identity_at_construction() {
        let mut primary = make_scheduler_with_atom_table(AtomTable::default());
        primary.io.port_table.set_max_ports(32_768);
        let sibling = primary.new_sibling(SchedulerId(2));
        assert_eq!(sibling.io.port_table.max_ports(), primary.io.port_table.max_ports());
        let independent = make_scheduler_with_atom_table(AtomTable::default());

        let domain = primary.vm_identity_domain();
        assert!(domain.same_vm(primary.io.port_table.identity_domain()));
        assert!(primary.kernel.reply_scope().belongs_to(domain));
        assert!(domain.same_vm(primary.eval_handle().vm_identity_domain()));
        assert!(domain.same_vm(sibling.vm_identity_domain()));
        assert!(domain.same_vm(sibling.io.port_table.identity_domain()));
        assert!(sibling.kernel.reply_scope().belongs_to(domain));
        assert!(domain.same_vm(sibling.eval_handle().vm_identity_domain()));
        assert!(
            !domain.same_vm(independent.vm_identity_domain()),
            "independently constructed VMs must not alias at nonode@nohost/0"
        );
    }

    #[test]
    fn preexisting_sibling_handles_observe_one_complete_activation_snapshot() {
        let primary = make_scheduler_with_atom_table(AtomTable::default());
        let sibling = primary.new_sibling(SchedulerId(2));
        let primary_handle = primary.eval_handle();
        let sibling_handle = sibling.eval_handle();
        let primary_domain = primary.vm_identity_domain();
        let sibling_domain = sibling.vm_identity_domain();
        let primary_port_domain = primary.io.port_table.identity_domain();
        let sibling_port_domain = sibling.io.port_table.identity_domain();
        let primary_reply_scope = primary.kernel.reply_scope();
        let sibling_reply_scope = sibling.kernel.reply_scope();
        let existing_pid = primary.runtime_helper_pid.clone();
        let wire = VmWireIdentity::new(
            erly_symbols::NodeName::parse("activated@host").expect("valid node name"),
            41,
        );

        let incarnation = primary
            .vm_identity_domain()
            .begin_distribution_incarnation()
            .unwrap();
        let mut reservation =
            dreamvm_term::NodeIdentityReservation::exact(wire.node().clone(), wire.creation())
                .unwrap();
        primary
            .vm_identity_domain()
            .activate_distribution(&incarnation, &mut reservation)
            .unwrap();

        for (label, domain) in [
            (
                "primary retained handle",
                primary_handle.vm_identity_domain(),
            ),
            (
                "sibling retained handle",
                sibling_handle.vm_identity_domain(),
            ),
            ("primary process kernel", primary_domain),
            ("sibling process kernel", sibling_domain),
            ("primary port table", primary_port_domain),
            ("sibling port table", sibling_port_domain),
        ] {
            assert!(
                primary_domain.same_vm(domain),
                "{label} remains in the primary VM domain"
            );
            assert_eq!(
                domain.wire_identity(),
                wire,
                "{label} observes the exact complete activation snapshot"
            );
        }

        assert!(primary_reply_scope.belongs_to(primary_domain));
        assert!(sibling_reply_scope.belongs_to(primary_domain));
        assert_eq!(
            primary.vm_identity_domain().wire_identity().node().as_str(),
            wire.node().as_str()
        );
        assert_eq!(
            sibling.vm_identity_domain().wire_identity().node().as_str(),
            wire.node().as_str()
        );
        assert!(primary.is_alive(&existing_pid));
    }

    #[test]
    fn only_the_last_scheduler_drop_terminalizes_the_shared_domain() {
        let primary = make_scheduler_with_atom_table(AtomTable::default());
        let sibling = primary.new_sibling(SchedulerId(2));
        let retained = primary.vm_identity_domain().clone();
        let first = VmWireIdentity::new(
            erly_symbols::NodeName::parse("first@host").expect("valid node name"),
            41,
        );
        let second = VmWireIdentity::new(
            erly_symbols::NodeName::parse("second@host").expect("valid node name"),
            42,
        );

        let first_incarnation = retained.begin_distribution_incarnation().unwrap();
        let mut first_reservation =
            dreamvm_term::NodeIdentityReservation::exact(first.node().clone(), first.creation())
                .unwrap();
        retained
            .activate_distribution(&first_incarnation, &mut first_reservation)
            .unwrap();
        drop(primary);
        retained
            .finish_distribution_stop(first_incarnation)
            .unwrap();
        let second_incarnation = retained.begin_distribution_incarnation().unwrap();
        let mut second_reservation =
            dreamvm_term::NodeIdentityReservation::exact(second.node().clone(), second.creation())
                .unwrap();
        retained
            .activate_distribution(&second_incarnation, &mut second_reservation)
            .unwrap();

        drop(sibling);
        assert_eq!(retained.wire_identity(), second);
        assert!(matches!(
            retained.finish_distribution_stop(second_incarnation),
            Err(dreamvm_term::VmIdentityLifecycleError::Terminal)
        ));
    }

    #[test]
    fn sibling_schedulers_share_blocking_pool_accounting() {
        let primary = make_scheduler_with_atom_table(AtomTable::default());
        let sibling = primary.new_sibling(SchedulerId(2));

        assert!(Arc::ptr_eq(
            &primary.vm_registries().blocking_pool,
            &sibling.vm_registries().blocking_pool,
        ));
    }

    /// A `monitor_nodes` MAP-option subscriber
    /// (`net_kernel:monitor_nodes(true, #{connection_id => true})`, which is
    /// what OTP 29's `global_name_server` uses) must receive a MAP-shaped
    /// nodeup Info `{nodeup, Node, #{connection_id => CId, node_type =>
    /// visible}}`, while a legacy LIST-option subscriber must still receive
    /// the proplist `{nodeup, Node, [{node_type, visible}]}`.
    ///
    /// This is the global-convergence shape proof. Before the fix, BOTH
    /// info-style subscribers received the proplist; `global.erl:1433` matches
    /// `{nodeup, Node, #{connection_id := CId}}` and rejects the proplist, so
    /// the cross-node name registry never synced. The connection_id value is
    /// threaded from `DistEvent::NodeUp { connection_id }`.
    ///
    /// OTP: `lib/kernel/src/net_kernel.erl::monitor_nodes/2`;
    /// `erts/emulator/beam/dist.c::send_nodes_mon_msgs`;
    /// `lib/kernel/src/global.erl:1433`.
    #[test]
    fn apply_node_up_map_subscriber_gets_map_info() {
        use dreamvm_process::{MonitorNodesOpts, NodeTypeOpt, SpawnOpts};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // The global shape: `monitor_nodes(true, #{connection_id => true})`
        // -- with_info=1, with_map=1, with_conn_id=1, NO node_type. OTP
        // delivers `#{connection_id => CId}` with NO `node_type` key (the
        // emulator only adds `node_type` when the subscriber passed a
        // `node_type` option). OTP: `dist.c::send_nodes_mon_msgs`,
        // `net_kernel.erl::monitor_nodes/2`.
        let map_sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&map_sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: true,
                    node_type: NodeTypeOpt::None,
                    reason: false,
                });
            })
            .unwrap();

        // A `monitor_nodes(true, #{node_type => all})` subscriber. OTP delivers
        // `#{node_type => visible}` with NO `connection_id` key.
        let nt_sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&nt_sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::All,
                    reason: false,
                });
            })
            .unwrap();

        // A legacy LIST subscriber `monitor_nodes(true, [connection_id])`. OTP
        // delivers the proplist `[{connection_id, CId}]`.
        let list_sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&list_sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: false,
                    conn_id: true,
                    node_type: NodeTypeOpt::None,
                    reason: false,
                });
            })
            .unwrap();

        // An empty-options subscriber `monitor_nodes(true, #{})`: info_map set,
        // no other key. OTP delivers the EMPTY map `{nodeup, Node, #{}}`.
        let empty_sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&empty_sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::None,
                    reason: false,
                });
            })
            .unwrap();

        sched.test_with_resident_ops(|residents| {
            residents.take_pending_wakeups();
        });

        sched.apply_dist_events(vec![DistEvent::NodeUp {
            is_hidden: false,
            node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            connection_id: Some(42),
        }]);

        let nodeup_idx = sched.env.atom_table().intern("nodeup").unwrap();
        let peer_idx = sched.env.atom_table().intern("peer@host").unwrap();
        let conn_id_idx = sched.env.atom_table().intern("connection_id").unwrap();
        let node_type_idx = sched.env.atom_table().intern("node_type").unwrap();
        let visible_idx = sched.env.atom_table().intern("visible").unwrap();

        // Read a subscriber's single nodeup Info map as a Vec of (key,value).
        let read_map_info = |sched: &Scheduler, pid: &DreamPid| -> Vec<(Term, Term)> {
            let messages = sched
                .test_with_resident(pid, |process| {
                    assert_eq!(
                        process.inbox.message_len(),
                        1,
                        "subscriber gets exactly one nodeup"
                    );
                    process.inbox.peek_all()
                })
                .unwrap();
            match messages[0].view() {
                ReprView::Tuple(elems) if elems.len() == 3 => {
                    assert!(
                        matches!(elems[0].view(), ReprView::Atom(idx) if *idx == nodeup_idx),
                        "tag must be nodeup"
                    );
                    assert!(
                        matches!(elems[1].view(), ReprView::Atom(idx) if *idx == peer_idx),
                        "node must be peer@host"
                    );
                    match elems[2].view() {
                        ReprView::Map(sm) => sm.iter().cloned().collect(),
                        ReprView::HamtMap(hm) => {
                            hm.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                        }
                        other => panic!("Info must be a MAP; got {other:?}"),
                    }
                }
                other => panic!("subscriber must get a 3-tuple nodeup; got {other:?}"),
            }
        };

        // --- global shape: `#{connection_id => 42}` -- exactly ONE key.
        let map = read_map_info(&sched, &map_sub);
        assert_eq!(
            map.len(),
            1,
            "connection_id-only subscriber gets a single-key Info map (NO node_type)"
        );
        let conn = map
            .iter()
            .find(|(k, _)| matches!(k.view(), ReprView::Atom(idx) if *idx == conn_id_idx))
            .map(|(_, v)| v.clone())
            .expect("Info map must carry the connection_id key");
        assert!(
            matches!(conn.view(), ReprView::Int(42)),
            "connection_id value must be 42; got {conn:?}"
        );

        // --- node_type-only shape: `#{node_type => visible}` -- ONE key, no cid.
        let nt = read_map_info(&sched, &nt_sub);
        assert_eq!(
            nt.len(),
            1,
            "node_type-only subscriber gets a single-key Info map (NO connection_id)"
        );
        let node_type = nt
            .iter()
            .find(|(k, _)| matches!(k.view(), ReprView::Atom(idx) if *idx == node_type_idx))
            .map(|(_, v)| v.clone())
            .expect("Info map must carry the node_type key");
        assert!(
            matches!(node_type.view(), ReprView::Atom(idx) if *idx == visible_idx),
            "node_type must be visible"
        );

        // --- empty-options shape: `#{}` -- ZERO keys.
        let empty = read_map_info(&sched, &empty_sub);
        assert!(
            empty.is_empty(),
            "empty-options subscriber gets an EMPTY Info map; got {empty:?}"
        );

        // --- LIST subscriber `[connection_id]`: `[{connection_id, 42}]`.
        let list_messages = sched
            .test_with_resident(&list_sub, |process| {
                assert_eq!(
                    process.inbox.message_len(),
                    1,
                    "list subscriber gets one nodeup"
                );
                process.inbox.peek_all()
            })
            .unwrap();
        match list_messages[0].view() {
            ReprView::Tuple(elems) if elems.len() == 3 => match elems[2].view() {
                ReprView::Cons(head, tail) => {
                    assert!(
                        matches!(tail.view(), ReprView::Nil),
                        "Info list has exactly one element"
                    );
                    match head.view() {
                        ReprView::Tuple(pair) if pair.len() == 2 => {
                            assert!(
                                matches!(pair[0].view(), ReprView::Atom(idx) if *idx == conn_id_idx),
                                "list Info element key must be connection_id"
                            );
                            assert!(
                                matches!(pair[1].view(), ReprView::Int(42)),
                                "list Info connection_id value must be 42"
                            );
                        }
                        other => panic!("list Info element must be a 2-tuple; got {other:?}"),
                    }
                }
                other => panic!("list subscriber Info must be a proper LIST; got {other:?}"),
            },
            other => panic!("list subscriber must get a 3-tuple nodeup; got {other:?}"),
        }
    }

    /// `monitor_nodes` `node_type` filtering + reporting for a HIDDEN peer.
    ///
    /// OTP's `send_nodes_mon_msgs` (`dist.c:6961-6979`) filters each
    /// subscription by the peer's actual visibility:
    ///   * a `node_type => visible` (or default-no-option) subscriber is NOT
    ///     notified for a hidden node;
    ///   * a `node_type => hidden` subscriber IS, and its Info reports
    ///     `node_type => hidden`;
    ///   * a `node_type => all` subscriber IS, and its Info reports the node's
    ///     ACTUAL type (`hidden`), not a hardcoded `visible`.
    ///
    /// Before this fix DREAM ignored the peer's visibility: every subscriber was
    /// notified and the reported `node_type` was always `visible`. A real
    /// divergence -- a `visible`-only subscriber would wrongly receive
    /// `{nodeup, HiddenNode, #{node_type => visible}}`.
    ///
    /// Differential oracle (OTP 29.0.5): a controller subscribes with
    /// `#{node_type => all, nodedown_reason => true}` and a HIDDEN peer joins
    /// (`erl -hidden` / a `peer` with no `?DFLAG_PUBLISHED`):
    ///   `{nodeup, Peer, #{node_type => hidden}}`
    ///   `{nodedown, Peer, #{node_type => hidden, nodedown_reason => connection_closed}}`
    ///
    /// OTP source: `erts/emulator/beam/dist.c::send_nodes_mon_msgs`
    /// (6961-6979 filter, 7021-7026 reported `type`).
    #[test]
    fn apply_node_up_down_hidden_peer_node_type_filter_and_report() {
        use dreamvm_process::{MonitorNodesOpts, NodeTypeOpt, SpawnOpts};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // visible-only (the DEFAULT, no node_type option) -- must NOT see a
        // hidden node up/down.
        let visible_sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&visible_sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::Visible,
                    reason: false,
                });
            })
            .unwrap();

        // hidden-only -- must see the hidden node, Info reports `hidden`.
        let hidden_sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&hidden_sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::Hidden,
                    reason: false,
                });
            })
            .unwrap();

        // all -- must see the hidden node, Info reports the ACTUAL type `hidden`.
        let all_sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&all_sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::All,
                    reason: false,
                });
            })
            .unwrap();

        sched.test_with_resident_ops(|residents| {
            residents.take_pending_wakeups();
        });

        // A HIDDEN peer joins.
        sched.apply_dist_events(vec![DistEvent::NodeUp {
            is_hidden: true,
            node: erly_symbols::NodeName::parse("hidden@host").unwrap(),
            connection_id: Some(7),
        }]);

        let node_type_idx = sched.env.atom_table().intern("node_type").unwrap();
        let hidden_idx = sched.env.atom_table().intern("hidden").unwrap();

        // visible-only subscriber: NO message for a hidden node.
        assert_eq!(
            sched
                .test_with_resident(&visible_sub, |process| process.inbox.message_len())
                .unwrap(),
            0,
            "a visible-only monitor_nodes subscriber must NOT see a hidden node's nodeup"
        );

        // Helper: read the single message's node_type Info value (a 3-tuple with
        // a flat-map Info).
        let read_node_type = |sched: &Scheduler, pid: &DreamPid| -> Term {
            let messages = sched
                .test_with_resident(pid, |process| {
                    assert_eq!(
                        process.inbox.message_len(),
                        1,
                        "subscriber gets exactly one message"
                    );
                    process.inbox.peek_all()
                })
                .unwrap();
            match messages[0].view() {
                ReprView::Tuple(elems) if elems.len() == 3 => {
                    let pairs: Vec<(Term, Term)> = match elems[2].view() {
                        ReprView::Map(sm) => sm.iter().cloned().collect(),
                        ReprView::HamtMap(hm) => {
                            hm.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                        }
                        other => panic!("Info must be a MAP; got {other:?}"),
                    };
                    pairs
                        .iter()
                        .find(|(k, _)| {
                            matches!(k.view(), ReprView::Atom(idx) if *idx == node_type_idx)
                        })
                        .map(|(_, v)| v.clone())
                        .expect("Info map must carry the node_type key")
                }
                other => panic!("subscriber must get a 3-tuple; got {other:?}"),
            }
        };

        // hidden-only + all subscribers: get the nodeup, node_type => hidden.
        let hidden_nt = read_node_type(&sched, &hidden_sub);
        assert!(
            matches!(hidden_nt.view(), ReprView::Atom(idx) if *idx == hidden_idx),
            "hidden-only subscriber must report node_type => hidden; got {hidden_nt:?}"
        );
        let all_nt = read_node_type(&sched, &all_sub);
        assert!(
            matches!(all_nt.view(), ReprView::Atom(idx) if *idx == hidden_idx),
            "all subscriber must report the ACTUAL node_type => hidden (not visible); got {all_nt:?}"
        );

        // Now the hidden peer goes down. Same filtering applies.
        sched.apply_dist_events(vec![DistEvent::NodeDown {
            is_hidden: true,
            node: erly_symbols::NodeName::parse("hidden@host").unwrap(),
            cause: dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
            notify_node_observers: true,
            link_pairs: vec![],
            local_monitors: vec![],
        }]);

        // visible-only: STILL no message (neither nodeup nor nodedown).
        assert_eq!(
            sched
                .test_with_resident(&visible_sub, |process| process.inbox.message_len())
                .unwrap(),
            0,
            "a visible-only subscriber must NOT see a hidden node's nodedown either"
        );

        let nodedown_idx = sched.env.atom_table().intern("nodedown").unwrap();
        // hidden-only subscriber: now has 2 messages (nodeup + nodedown); the
        // second is the nodedown reporting node_type => hidden.
        let hidden_messages = sched
            .test_with_resident(&hidden_sub, |process| {
                assert_eq!(
                    process.inbox.message_len(),
                    2,
                    "hidden-only subscriber sees both the nodeup and the nodedown"
                );
                process.inbox.peek_all()
            })
            .unwrap();
        match hidden_messages[1].view() {
            ReprView::Tuple(elems) if elems.len() == 3 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(idx) if *idx == nodedown_idx),
                    "second message must be a nodedown"
                );
                let pairs: Vec<(Term, Term)> = match elems[2].view() {
                    ReprView::Map(sm) => sm.iter().cloned().collect(),
                    ReprView::HamtMap(hm) => {
                        hm.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                    }
                    other => panic!("nodedown Info must be a MAP; got {other:?}"),
                };
                let nt = pairs
                    .iter()
                    .find(|(k, _)| matches!(k.view(), ReprView::Atom(idx) if *idx == node_type_idx))
                    .map(|(_, v)| v.clone())
                    .expect("nodedown Info must carry node_type");
                assert!(
                    matches!(nt.view(), ReprView::Atom(idx) if *idx == hidden_idx),
                    "nodedown node_type must report hidden; got {nt:?}"
                );
            }
            other => panic!("hidden subscriber nodedown must be a 3-tuple; got {other:?}"),
        }
    }

    /// `monitor_nodes` `nodedown_reason` distinguishes a forced
    /// `erlang:disconnect_node/1` (`disconnect`) from a passive drop
    /// (`connection_closed`).
    ///
    /// OTP's `net_kernel.erl` (`m:net_kernel#nodedown_reasons`) reports
    /// `disconnect` -- "the connection was disconnected (forced from the current
    /// node)" -- when the local node calls `erlang:disconnect_node/1`, versus
    /// `connection_closed` when the peer closes / the socket drops. The
    /// `DreamNode::disconnect_and_fanout` path carries
    /// `DistInboxNodeDownCause::Disconnect`; every other nodedown carries
    /// `ConnectionClosed` / a tick cause. Both still deliver `noconnection` to
    /// links/monitors -- this `nodedown_reason` info-field is the ONLY observable
    /// that separates the two. This pins the mapping at the scheduler fan-out
    /// (the real resident Store plus real message synthesis, no VM mock).
    ///
    /// OTP source: `lib/kernel/src/net_kernel.erl` `disconnect_ctrlr`
    /// (`exit(Ctrlr, disconnect)`) + `m:net_kernel#nodedown_reasons`.
    #[test]
    fn nodedown_reason_disconnect_vs_connection_closed() {
        use dreamvm_process::{MonitorNodesOpts, NodeTypeOpt, SpawnOpts};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // One subscriber with `#{node_type => all, nodedown_reason => true}` --
        // the shape that opts into the `nodedown_reason` Info key.
        let sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&sub, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::All,
                    reason: true,
                });
            })
            .unwrap();
        sched.test_with_resident_ops(|residents| {
            residents.take_pending_wakeups();
        });

        // Fire a FORCED disconnect first, then a PASSIVE drop. A monitor_nodes
        // subscriber sees every nodedown regardless of node, so the one mailbox
        // ends with two messages we can contrast directly.
        sched.apply_dist_events(vec![
            DistEvent::NodeDown {
                is_hidden: false,
                node: erly_symbols::NodeName::parse("forced@host").unwrap(),
                cause: dreamvm_resources::DistInboxNodeDownCause::Disconnect,
                notify_node_observers: true,
                link_pairs: vec![],
                local_monitors: vec![],
            },
            DistEvent::NodeDown {
                is_hidden: false,
                node: erly_symbols::NodeName::parse("dropped@host").unwrap(),
                cause: dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
                notify_node_observers: true,
                link_pairs: vec![],
                local_monitors: vec![],
            },
        ]);

        let nodedown_reason_idx = sched.env.atom_table().intern("nodedown_reason").unwrap();

        // Pull the `nodedown_reason` value out of the nth `{nodedown, Node, Info}`
        // message's flat-map Info.
        let read_reason = |sched: &Scheduler, pid: &DreamPid, n: usize| -> Term {
            let messages = sched
                .test_with_resident(pid, |process| {
                    assert_eq!(
                        process.inbox.message_len(),
                        2,
                        "subscriber sees both nodedowns"
                    );
                    process.inbox.peek_all()
                })
                .unwrap();
            match messages[n].view() {
                ReprView::Tuple(elems) if elems.len() == 3 => {
                    let pairs: Vec<(Term, Term)> = match elems[2].view() {
                        ReprView::Map(sm) => sm.iter().cloned().collect(),
                        ReprView::HamtMap(hm) => {
                            hm.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                        }
                        other => panic!("nodedown Info must be a MAP; got {other:?}"),
                    };
                    pairs
                        .iter()
                        .find(|(k, _)| {
                            matches!(k.view(), ReprView::Atom(idx) if *idx == nodedown_reason_idx)
                        })
                        .map(|(_, v)| v.clone())
                        .expect("Info map must carry the nodedown_reason key")
                }
                other => panic!("nodedown must be a 3-tuple; got {other:?}"),
            }
        };

        let disconnect_idx = sched.env.atom_table().intern("disconnect").unwrap();
        let connection_closed_idx = sched.env.atom_table().intern("connection_closed").unwrap();

        let forced = read_reason(&sched, &sub, 0);
        assert!(
            matches!(forced.view(), ReprView::Atom(idx) if *idx == disconnect_idx),
            "a forced erlang:disconnect_node/1 must report nodedown_reason => disconnect; got {forced:?}"
        );
        let passive = read_reason(&sched, &sub, 1);
        assert!(
            matches!(passive.view(), ReprView::Atom(idx) if *idx == connection_closed_idx),
            "a passive connection drop must report nodedown_reason => connection_closed; got {passive:?}"
        );
    }

    /// A SINGLE process holding TWO DISTINCT `monitor_nodes` subscriptions must
    /// receive TWO distinct nodeup messages -- one per subscription -- on a
    /// single nodeup event. This is the case the prior aggregate-counter model
    /// could not represent: with `#{connection_id => true}` AND
    /// `#{node_type => all}` live on one process, the counters recorded
    /// `with_conn_id=1, with_node_type=1, with_map=2` and could not tell that
    /// from one subscription wanting BOTH keys. It would have mis-delivered
    /// (e.g. one `#{connection_id, node_type}` + one `#{}`), diverging from OTP.
    ///
    /// OTP delivers one message per live nodes-monitor, each carrying ONLY its
    /// own subscription's keys. Verified differentially against OTP 29.0.5
    /// (`escript` with two `net_kernel:monitor_nodes/2` subscriptions on `self()`
    /// plus one node event -> two messages: `#{connection_id => CId}` then
    /// `#{node_type => visible}`).
    ///
    /// OTP source: `erts/emulator/beam/dist.c::send_nodes_mon_msgs` (the
    /// per-monitor `erts_monitor_list_foreach` emit loop).
    #[test]
    fn apply_node_up_one_process_two_distinct_subscriptions_gets_two_messages() {
        use dreamvm_process::{MonitorNodesOpts, NodeTypeOpt, SpawnOpts};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // One process, two DISTINCT map subscriptions: connection_id-only and
        // node_type-only. Subscription order is conn_id first, then node_type.
        let sub = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&sub, |process| {
                let flags = &mut process.flags;
                flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: true,
                    node_type: NodeTypeOpt::None,
                    reason: false,
                });
                flags.monitor_nodes.push(MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::All,
                    reason: false,
                });
            })
            .unwrap();

        sched.test_with_resident_ops(|residents| {
            residents.take_pending_wakeups();
        });
        sched.apply_dist_events(vec![DistEvent::NodeUp {
            is_hidden: false,
            node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            connection_id: Some(42),
        }]);

        let nodeup_idx = sched.env.atom_table().intern("nodeup").unwrap();
        let conn_id_idx = sched.env.atom_table().intern("connection_id").unwrap();
        let node_type_idx = sched.env.atom_table().intern("node_type").unwrap();
        let visible_idx = sched.env.atom_table().intern("visible").unwrap();

        // Read each delivered nodeup as a single-key map info, in order.
        let map_of = |info: &Term| -> Vec<(Term, Term)> {
            match info.view() {
                ReprView::Map(sm) => sm.iter().cloned().collect(),
                ReprView::HamtMap(hm) => hm.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                other => panic!("Info must be a MAP; got {other:?}"),
            }
        };

        let msgs = sched
            .test_with_resident(&sub, |process| process.inbox.peek_all())
            .unwrap();
        assert_eq!(
            msgs.len(),
            2,
            "a process with TWO distinct monitor_nodes subscriptions must get TWO nodeup messages"
        );

        // Message 1: the connection_id subscription -> #{connection_id => 42}.
        let m0 = match msgs[0].view() {
            ReprView::Tuple(e) if e.len() == 3 => {
                assert!(matches!(e[0].view(), ReprView::Atom(i) if *i == nodeup_idx));
                map_of(&e[2])
            }
            other => panic!("msg 1 must be a 3-tuple nodeup; got {other:?}"),
        };
        assert_eq!(m0.len(), 1, "first subscription Info has exactly conn_id");
        assert!(
            m0.iter().any(
                |(k, v)| matches!(k.view(), ReprView::Atom(i) if *i == conn_id_idx)
                    && matches!(v.view(), ReprView::Int(42))
            ),
            "first message must carry #{{connection_id => 42}} only; got {m0:?}"
        );

        // Message 2: the node_type subscription -> #{node_type => visible}.
        let m1 = match msgs[1].view() {
            ReprView::Tuple(e) if e.len() == 3 => {
                assert!(matches!(e[0].view(), ReprView::Atom(i) if *i == nodeup_idx));
                map_of(&e[2])
            }
            other => panic!("msg 2 must be a 3-tuple nodeup; got {other:?}"),
        };
        assert_eq!(
            m1.len(),
            1,
            "second subscription Info has exactly node_type"
        );
        assert!(
            m1.iter().any(
                |(k, v)| matches!(k.view(), ReprView::Atom(i) if *i == node_type_idx)
                    && matches!(v.view(), ReprView::Atom(i) if *i == visible_idx)
            ),
            "second message must carry #{{node_type => visible}} only; got {m1:?}"
        );
    }

    /// `apply_dist_events` with `DistEvent::NodeDown` synthesizes EXIT signals
    /// for linked pids, DOWN signals for local-origin monitors, and
    /// `{nodedown, Node}` for monitor_nodes subscribers.
    ///
    /// Chunk-3b wiring: the node coordinator pushes `DistEvent::NodeDown` when
    /// a peer drops; the scheduler delivers all three categories at slot entry
    /// via `apply_nodedown_to_table`. This replaces the old no-op arm and the
    /// deleted `DreamNode::nodedown_fanout` + `deliver_nodedown_to_subscribers`.
    ///
    /// OTP: `erts/emulator/beam/dist.c::erts_do_net_exits`.
    #[test]
    fn apply_node_down_delivers_signals_and_subscriber_messages() {
        use dreamvm_process::signal_queue::Signal;
        use dreamvm_process::{MonitorNodesOpts, SpawnOpts};
        use dreamvm_resources::DistInboxNodeDownCause;
        use dreamvm_term::{Pid as DreamPid, ReprView};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Spawn three local processes: a link-holder, a monitor watcher, and a
        // monitor_nodes subscriber.
        let linker = sched.test_admit_resident(SpawnOpts::default());
        let watcher = sched.test_admit_resident(SpawnOpts::default());
        let subscriber = sched.test_admit_resident(SpawnOpts::default());

        // Subscribe `subscriber` to monitor_nodes (bare form).
        sched
            .test_with_resident_mut_preserving_membership(&subscriber, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts::BARE);
            })
            .unwrap();

        let remote = make_erl_pid_remote("gone@host");
        let monitor_ref = make_local_ref(&sched, 202);

        sched.test_with_resident_ops(|residents| {
            residents.take_pending_wakeups();
        });

        // Apply NodeDown: link (linker, remote), local-origin monitor (watcher
        // -> remote via monitor_ref).
        sched.apply_dist_events(vec![DistEvent::NodeDown {
            is_hidden: false,
            node: erly_symbols::NodeName::parse("gone@host").unwrap(),
            cause: DistInboxNodeDownCause::ConnectionClosed,
            notify_node_observers: true,
            link_pairs: vec![(
                resident_pid(&sched, &linker),
                DreamPid::external(remote.clone()),
            )],
            local_monitors: vec![(
                dreamvm_resources::DistMonitorRecipient::Process(resident_pid(&sched, &watcher)),
                local_fixture_ref(&sched, &monitor_ref),
                dreamvm_resources::DistMonitorObject::Pid(DreamPid::external(remote.clone())),
            )],
        }]);

        // 1. linker must have a Signal::Exit in its queue.
        let exit = sched
            .test_with_resident_mut_preserving_membership(&linker, |process| {
                let mut found = None;
                while let Some(sig) = process.next_signal() {
                    if matches!(sig, Signal::Exit { .. }) {
                        found = Some(sig);
                        break;
                    }
                }
                found
            })
            .unwrap();
        let Signal::Exit {
            reason, link_exit, ..
        } = exit.expect("linker must get Signal::Exit")
        else {
            panic!("expected Signal::Exit");
        };
        assert!(link_exit, "nodedown link exit must be link-propagated");
        let noconn_idx = sched.env.atom_table().intern("noconnection").unwrap();
        assert!(
            matches!(&reason, dreamvm_process::ExitReason::Abnormal(t) if matches!(t.view(), ReprView::Atom(idx) if *idx == noconn_idx)),
            "link exit reason must be `noconnection`"
        );

        // 2. watcher must have a Signal::Down in its queue.
        let down = sched
            .test_with_resident_mut_preserving_membership(&watcher, |process| {
                let mut found = None;
                while let Some(sig) = process.next_signal() {
                    if matches!(sig, Signal::Down { .. }) {
                        found = Some(sig);
                        break;
                    }
                }
                found
            })
            .unwrap();
        let Signal::Down { reason, .. } = down.expect("watcher must get Signal::Down") else {
            panic!("expected Signal::Down");
        };
        assert!(
            matches!(reason.view(), ReprView::Atom(idx) if *idx == noconn_idx),
            "DOWN reason must be `noconnection`"
        );

        // 3. subscriber must have {nodedown, <<"gone@host">>} in its mailbox.
        let subscriber_messages = sched
            .test_with_resident(&subscriber, |process| {
                assert_eq!(
                    process.inbox.message_len(),
                    1,
                    "monitor_nodes subscriber must receive one {{nodedown, Node}} message"
                );
                process.inbox.peek_all()
            })
            .unwrap();
        match subscriber_messages[0].view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                let nodedown_idx = sched.env.atom_table().intern("nodedown").unwrap();
                let gone_idx = sched.env.atom_table().intern("gone@host").unwrap();
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(idx) if *idx == nodedown_idx),
                    "first element must be `nodedown`"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Atom(idx) if *idx == gone_idx),
                    "second element must be the gone node atom"
                );
            }
            other => panic!("expected {{nodedown, Node}} 2-tuple; got {other:?}"),
        }
    }

    #[test]
    fn replacement_cleanup_retires_monitors_without_notifying_node_observers() {
        use std::sync::{Arc, Mutex};

        use dreamvm_process::{
            CompletionSender, MonitorNodesOpts, OffVmRemoteChannelTarget,
            PendingOffVmRemoteChannelMonitor, SpawnOpts, signal_queue::Signal,
        };
        use dreamvm_resources::{DistInboxNodeDownCause, DistMonitorRecipient};
        use dreamvm_term::{Pid as DreamPid, ReprView};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);
        let watcher = sched.test_admit_resident(SpawnOpts::default());
        let subscriber = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&subscriber, |process| {
                process.flags.monitor_nodes.push(MonitorNodesOpts::BARE);
            })
            .expect("subscriber");

        let remote = make_erl_pid_remote("peer@host");
        let process_ref = make_local_ref(&sched, 203);
        let channel_ref = make_local_ref(&sched, 204);
        let local = "nonode@nohost".parse::<erly_symbols::Atom>().expect("atom");
        let outcomes = Arc::new(Mutex::new(Vec::new()));
        let outcomes_w = Arc::clone(&outcomes);
        assert!(sched.test_insert_channel_alias(
            channel_ref.clone(),
            CompletionSender::new_monitored(move |outcome| {
                outcomes_w.lock().expect("outcome lock").push(outcome)
            }),
        ));
        sched
            .dist_outbox()
            .establish_off_vm_channel_monitor(&PendingOffVmRemoteChannelMonitor {
                ref_: channel_ref.clone(),
                wire_watcher: DreamPid::external(ErlPid::new(local, 0, 204, 0)),
                target: OffVmRemoteChannelTarget::Pid(DreamPid::external(remote.clone())),
                action: OffVmRemoteAction::Call(off(Term::from(1i64))),
            });

        sched.apply_dist_events(vec![DistEvent::NodeDown {
            node: erly_symbols::NodeName::parse("peer@host").unwrap(),
            cause: DistInboxNodeDownCause::ConnectionClosed,
            is_hidden: false,
            notify_node_observers: false,
            link_pairs: vec![],
            local_monitors: vec![
                (
                    DistMonitorRecipient::Process(resident_pid(&sched, &watcher)),
                    local_fixture_ref(&sched, &process_ref),
                    dreamvm_resources::DistMonitorObject::Pid(DreamPid::external(remote.clone())),
                ),
                (
                    DistMonitorRecipient::ChannelAlias,
                    local_fixture_ref(&sched, &channel_ref),
                    dreamvm_resources::DistMonitorObject::Pid(DreamPid::external(remote)),
                ),
            ],
        }]);

        assert!(matches!(
            sched
                .test_with_resident_mut_preserving_membership(&watcher, |process| {
                    process.next_signal()
                })
                .expect("watcher"),
            Some(Signal::Down { .. })
        ));
        let outcomes = outcomes.lock().expect("outcome lock");
        let [Err(reason)] = outcomes.as_slice() else {
            panic!("channel monitor must complete with one server-down outcome")
        };
        assert!(matches!(
            reason.as_term().view(),
            ReprView::Atom(index) if index.atom().as_str() == "noconnection"
        ));
        assert_eq!(
            sched
                .test_with_resident(&subscriber, |process| process.inbox.message_len())
                .expect("subscriber"),
            0,
            "connection replacement must not look like an observable nodedown"
        );
        assert!(
            sched
                .dist_outbox()
                .take_off_vm_channel_demonitors()
                .is_empty(),
            "terminal cleanup does not emit a demonitor"
        );
    }

    // -----------------------------------------------------------------------
    // drain_dist_inbox tests (task #5 chunk 3)
    // -----------------------------------------------------------------------

    /// A `DistEvent::Send` pushed onto the scheduler's inbox sender arrives in
    /// the target's mailbox after one `run_one` call.
    ///
    /// The scheduler exposes a `dist_inbox_sender()`, the caller pushes a
    /// `DistEvent::Send`, and `run_one` drains the inbox at slot entry and
    /// delivers the message without exposing resident mutation authority.
    ///
    /// The process has no runnable task (it was admitted as a parked resident,
    /// not via `Scheduler::spawn`), so `run_one` returns
    /// `Drained` after the drain step.  That is intentional: the test asserts
    /// only that the drain ran, not that the process was scheduled.
    #[test]
    fn dist_inbox_drain_delivers_send_via_run_one() {
        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Admit a parked resident and set it Waiting.
        let pid = spawn_waiting_pid(&mut sched);
        let dream_pid = resident_pid(&sched, &pid);

        // Obtain the inbox sender without borrowing resident authority.
        let tx = sched.dist_inbox_sender();

        // Push through the same inbox sender used by distribution ingress.
        tx.push(DistEvent::Send {
            to: dream_pid,
            msg: off(dreamvm_term::Term::int(99)),
            trace_token: None,
        });

        // One run_one call: drain_dist_inbox fires at slot entry, delivers the
        // message, then Store selection finds no runnable resident -> Drained.
        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Drained),
            "no runnable task -> Drained; got {result:?}"
        );

        // The message must be in the target's mailbox now.
        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            1,
            "DistEvent::Send drained at run_one slot entry must land in mailbox"
        );
    }

    // -----------------------------------------------------------------------
    // drain_host_ops tests (ADR 0015 C2)
    // -----------------------------------------------------------------------

    /// A `HostOp::Reply` pushed onto the scheduler's `host_op_sender` delivers
    /// the pre-built `{Tag, Reply}` term into the target's mailbox after one
    /// `run_one`: the local analogue of erly's peer-transport
    /// `gen_server:call` reply.
    ///
    /// Mirrors `dist_inbox_drain_delivers_send_via_run_one`: the process is
    /// admitted as a parked resident without a scheduler task, so
    /// `run_one` returns `Drained` after the drain. The ordinary scheduler-task
    /// wakeup contract is covered separately.
    #[test]
    fn host_op_reply_delivers_into_mailbox() {
        use dreamvm_node_substrate::HostOp;
        use dreamvm_term::Term as DreamTerm;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = spawn_waiting_pid(&mut sched);

        // The host (C3) builds the {Tag, Reply} term; here we stand in with a
        // simple tagged tuple so the assertion does not depend on ref minting.
        let reply_term = DreamTerm::tuple(vec![DreamTerm::int(7), DreamTerm::int(99)]);

        let tx = sched.host_op_sender();
        tx.send(HostOp::Reply {
            from: pid.clone(),
            to: pid.clone(),
            msg: off(reply_term),
        })
        .expect("scheduler holds the receiver");

        assert!(
            !sched.has_runnable_work(),
            "taskless fixture stays parked before drain"
        );

        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Drained),
            "no runnable task -> Drained; got {result:?}"
        );

        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            1,
            "HostOp::Reply must enqueue the reply term into the caller's mailbox"
        );
        // `spawn_waiting_pid` creates a taskless resident without a scheduler
        // task. The reply route is under test here; runnable scheduling is not.
        // A real task is woken by `drain_resident_signal_wakeups`, while a taskless
        // resident deliberately remains outside the run queue.
    }

    #[test]
    fn taskless_drain_checks_signal_limits_before_fold_and_message_limits_after() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let sender = sched.test_admit_resident(SpawnOpts::default());
        let sender_pid = resident_pid(&sched, &sender);
        let signal_limited = sched
            .try_test_admit_resident(SpawnOpts {
                pending_work_limits: dreamvm_process::PendingWorkLimits::new()
                    .with_pending_signals(
                        dreamvm_process::PendingWorkLimit::new(1)
                            .expect("valid pending-work limit"),
                    ),
                ..SpawnOpts::default()
            })
            .unwrap();
        sched
            .test_with_resident_mut_preserving_membership(&signal_limited, |process| {
                process.push_signal(dreamvm_process::Signal::Exit {
                    from: sender_pid.clone(),
                    reason: ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("boom"))),
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
            })
            .unwrap();

        sched.drain_taskless_process_work(&signal_limited);
        assert!(!sched.is_alive(&signal_limited));

        let message_limited = sched
            .try_test_admit_resident(SpawnOpts {
                pending_work_limits: dreamvm_process::PendingWorkLimits::new()
                    .with_pending_messages(
                        dreamvm_process::PendingWorkLimit::new(1)
                            .expect("valid pending-work limit"),
                    ),
                ..SpawnOpts::default()
            })
            .unwrap();
        sched
            .test_with_resident_mut_preserving_membership(&message_limited, |process| {
                process.flags.trap_exit = true;
                process.push_signal(dreamvm_process::Signal::Exit {
                    from: sender_pid,
                    reason: ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("boom"))),
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
            })
            .unwrap();

        sched.drain_taskless_process_work(&message_limited);
        assert!(!sched.is_alive(&message_limited));
    }

    /// A `HostOp::Send { LocalPid }` lands in the target mailbox after one
    /// `run_one`, the fire-and-forget local-send mapping.
    #[test]
    fn host_op_send_local_pid_delivers() {
        use dreamvm_node_substrate::{HostOp, SendDest};
        use dreamvm_term::Term as DreamTerm;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = spawn_waiting_pid(&mut sched);

        let tx = sched.host_op_sender();
        tx.send(HostOp::Send {
            from: pid.clone(),
            dest: SendDest::LocalPid(pid.clone()),
            msg: off(DreamTerm::int(42)),
        })
        .expect("scheduler holds the receiver");

        let _ = sched.run_one();

        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            1,
            "HostOp::Send LocalPid must land in the target mailbox"
        );
    }

    #[test]
    fn host_op_send_emits_the_native_senders_trace_event() {
        use dreamvm_node_substrate::{HostOp, SendDest};
        use dreamvm_term::ReprView;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let sender = sched.test_admit_resident(SpawnOpts::default());
        let target = sched.test_admit_resident(SpawnOpts::default());
        let tracer = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&sender, |process| {
                process.flags.trace_flags |= dreamvm_trace::flags::TRACE_SEND;
                process.flags.tracer = Some(tracer.clone());
            })
            .expect("native sender exists");

        sched
            .host_op_sender()
            .send(HostOp::Send {
                from: sender.clone(),
                dest: SendDest::LocalPid(target.clone()),
                msg: off(Term::int(42)),
            })
            .expect("scheduler holds the host-op receiver");
        let _ = sched.run_one();

        let events = sched
            .test_with_resident(&tracer, |process| process.inbox.peek_all())
            .expect("tracer exists");
        assert!(
            events.iter().any(|event| {
                matches!(event.view(), ReprView::Tuple(fields)
                    if fields.len() == 5
                        && matches!(fields[1].view(), ReprView::Pid(pid) if pid == &sender)
                        && matches!(fields[2].view(), ReprView::Atom(atom) if atom.atom().as_str() == "send")
                        && matches!(fields[3].view(), ReprView::Int(42))
                        && matches!(fields[4].view(), ReprView::Pid(pid) if pid == &target))
            }),
            "the traced native sender must emit the ordinary send event; got {events:?}"
        );
    }

    #[test]
    fn host_op_reply_emits_the_native_senders_trace_event() {
        use dreamvm_node_substrate::HostOp;
        use dreamvm_term::ReprView;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let sender = sched.test_admit_resident(SpawnOpts::default());
        let caller = sched.test_admit_resident(SpawnOpts::default());
        let tracer = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_preserving_membership(&sender, |process| {
                process.flags.trace_flags |= dreamvm_trace::flags::TRACE_SEND;
                process.flags.tracer = Some(tracer.clone());
            })
            .expect("native sender exists");

        let reply = Term::tuple2(Term::int(7), Term::int(42));
        sched
            .host_op_sender()
            .send(HostOp::Reply {
                from: sender.clone(),
                to: caller.clone(),
                msg: off(reply.clone()),
            })
            .expect("scheduler holds the host-op receiver");
        let _ = sched.run_one();

        let events = sched
            .test_with_resident(&tracer, |process| process.inbox.peek_all())
            .expect("tracer exists");
        assert!(
            events.iter().any(|event| {
                matches!(event.view(), ReprView::Tuple(fields)
                    if fields.len() == 5
                        && matches!(fields[1].view(), ReprView::Pid(pid) if pid == &sender)
                        && matches!(fields[2].view(), ReprView::Atom(atom) if atom.atom().as_str() == "send")
                        && fields[3] == reply
                        && matches!(fields[4].view(), ReprView::Pid(pid) if pid == &caller))
            }),
            "a traced native gen_server reply must emit a send event; got {events:?}"
        );
    }

    /// A `HostOp::Register` binds the name in the scheduler's own name table so
    /// `whereis_name` resolves it: a host registering `file_server_2` must be
    /// visible to a DREAM-local `gen_server:call(file_server_2, _)`.
    #[test]
    fn host_op_register_binds_name_in_scheduler_table() {
        use dreamvm_node_substrate::HostOp;
        use dreamvm_process::RegName;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = spawn_waiting_pid(&mut sched);
        let name = erly_symbols::Atom::from_utf8(b"file_server_2").expect("valid atom");

        let tx = sched.host_op_sender();
        tx.send(HostOp::Register {
            name: name.clone(),
            pid: pid.clone(),
        })
        .expect("scheduler holds the receiver");

        let _ = sched.run_one();

        // Resolve through the scheduler's atom table: AtomIndex equality is on
        // the atom, so packing the canonical atom is sufficient to look it up.
        let name_idx = dreamvm_term::AtomIndex::pack(name, 0, 0);
        let resolved = sched.test_with_resident_ops(|residents| residents.whereis_name(&name_idx));
        assert_eq!(
            resolved,
            Some(RegName::Pid(pid)),
            "HostOp::Register must bind the name in scheduler resident state"
        );
    }

    /// A `HostOp::TerminateLocal` carrying a `Some({rust_panic, Msg})` reason
    /// exits the host pid abnormally, so a linked trap_exit peer receives
    /// `{'EXIT', HostPid, {rust_panic, Msg}}` and a monitoring peer receives
    /// `{'DOWN', Ref, process, HostPid, {rust_panic, Msg}}`. This is the
    /// scheduler-side proof that the generic operation propagates its reason to
    /// both link and monitor peers via `exit_process`.
    #[test]
    fn host_op_terminate_with_reason_propagates_rust_panic_to_peers() {
        use dreamvm_node_substrate::HostOp;
        use dreamvm_term::ReprView;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());

        // The host pid, a linked peer, and a monitoring peer.
        let host = spawn_waiting_pid(&mut sched);
        let linked = spawn_waiting_pid(&mut sched);
        let monitor = spawn_waiting_pid(&mut sched);

        sched
            .test_with_resident_mut_preserving_membership(&linked, |process| {
                dreamvm_process::SignalDispatch::process_flag_trap_exit(process, true);
            })
            .unwrap();
        let mref = make_local_ref(&sched, 4242);
        sched.test_with_resident_ops(|residents| {
            assert!(residents.link(&host, &linked));
            residents
                .monitor(&monitor, &host, mref.clone())
                .expect("monitor established on a live host");
        });

        // A structured native panic reason carried by the generic operation.
        let reason = dreamvm_resources::rust_panic_reason("kaboom");

        let tx = sched.host_op_sender();
        tx.send(HostOp::TerminateLocal {
            pid: host.clone(),
            reason: Some(off(reason)),
        })
        .expect("scheduler holds the receiver");

        let _ = sched.run_one();

        // `run_one` applies the host operation, wakes the peers, and runs the
        // first woken process in the same slot. The linked process therefore
        // materializes its trapped EXIT as a mailbox message; the monitoring
        // process still has its ordered DOWN signal queued behind it.
        fn assert_rust_panic_reason(reason: ReprView<'_>, ctx: &str) {
            match reason {
                ReprView::Tuple(elems) => {
                    assert_eq!(elems.len(), 2, "{ctx}: reason is a 2-tuple, got {elems:?}");
                    assert!(
                        matches!(elems[0].view(), ReprView::Atom(a)
                            if a.atom().as_str() == "rust_panic"),
                        "{ctx}: tag must be rust_panic"
                    );
                    assert!(
                        matches!(elems[1].view(), ReprView::Binary(b) if b == b"kaboom"),
                        "{ctx}: Msg binary must be the payload"
                    );
                }
                other => panic!("{ctx}: reason must be a tuple, got {other:?}"),
            }
        }

        // The linked peer observes the abnormal exit as {'EXIT', Host, Reason}.
        let messages = sched
            .test_with_resident(&linked, |process| process.inbox.peek_all())
            .unwrap();
        let [message] = messages.as_slice() else {
            panic!("linked: expected one trapped EXIT message, got {messages:?}");
        };
        let ReprView::Tuple(parts) = message.view() else {
            panic!("linked: expected an EXIT tuple, got {message:?}");
        };
        assert_eq!(parts.len(), 3, "linked EXIT tuple arity");
        assert!(
            matches!(parts[0].view(), ReprView::Atom(a) if a.atom().as_str() == "EXIT"),
            "linked EXIT tag"
        );
        assert!(
            matches!(parts[1].view(), ReprView::Pid(pid) if pid == &host),
            "linked EXIT sender"
        );
        assert_rust_panic_reason(parts[2].view(), "linked EXIT reason");

        // The monitoring peer observes {'DOWN', Ref, process, Host, Reason}.
        let messages = sched
            .test_with_resident(&monitor, |process| process.inbox.peek_all())
            .unwrap();
        let [message] = messages.as_slice() else {
            panic!("monitor: expected one DOWN message, got {messages:?}");
        };
        let ReprView::Tuple(parts) = message.view() else {
            panic!("monitor: expected a DOWN tuple, got {message:?}");
        };
        assert_eq!(parts.len(), 5, "monitor DOWN tuple arity");
        assert!(
            matches!(parts[0].view(), ReprView::Atom(a) if a.atom().as_str() == "DOWN"),
            "monitor DOWN tag"
        );
        assert!(
            matches!(parts[1].view(), ReprView::Ref(ref_) if ref_ == &mref),
            "monitor DOWN reference"
        );
        assert!(
            matches!(parts[2].view(), ReprView::Atom(a) if a.atom().as_str() == "process"),
            "monitor DOWN type"
        );
        assert!(
            matches!(parts[3].view(), ReprView::Pid(pid) if pid == &host),
            "monitor DOWN object"
        );
        assert_rust_panic_reason(parts[4].view(), "monitor DOWN reason");
    }

    /// A `HostOp::TerminateLocal` with `reason: None` exits the pid normally: a
    /// non-trapping linked peer is undisturbed (a `normal` link exit is silently
    /// absorbed). This guards the orderly `terminate_local` teardown against an
    /// accidental abnormal-exit regression.
    #[test]
    fn host_op_terminate_without_reason_is_a_normal_exit() {
        use dreamvm_node_substrate::HostOp;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());

        let host = spawn_waiting_pid(&mut sched);
        let linked = spawn_waiting_pid(&mut sched);
        assert!(sched.test_with_resident_ops(|residents| residents.link(&host, &linked)));

        let tx = sched.host_op_sender();
        tx.send(HostOp::TerminateLocal {
            pid: host.clone(),
            reason: None,
        })
        .expect("scheduler holds the receiver");

        let _ = sched.run_one();

        // A non-trapping peer consumes a normal linked exit without a message
        // or process death. Assert the public outcome after the scheduler has
        // applied and processed the operation, not the transient signal queue.
        sched
            .test_with_resident(&linked, |process| {
                assert!(!process.has_pending_signals());
                assert!(process.inbox.peek_all().is_empty());
            })
            .expect("the peer survives a normal-exit link");
    }

    /// An empty `HostOp` channel does not change a fresh scheduler's result.
    #[test]
    fn host_op_drain_empty_channel_is_noop() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Drained),
            "empty HostOp channel must not perturb the Drained outcome; got {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Bounded external-ingress tests
    // -----------------------------------------------------------------------

    #[test]
    fn dynamic_distribution_scope_lookup_does_not_activate_external_ingress() {
        let sched = make_scheduler_with_atom_table(AtomTable::default());
        assert!(!sched.dynamic_distribution_external_ingress_is_active());

        let first = sched.dynamic_distribution_vm_scope();
        let second = sched.dynamic_distribution_vm_scope();

        assert!(first.same_vm(&second));
        assert!(
            !sched.dynamic_distribution_external_ingress_is_active(),
            "VM-scope validation is not a host capability"
        );
    }

    /// Bounded external ingress executes through the ordinary scheduler pass.
    #[test]
    fn external_ingress_lane_drains_and_executes() {
        use dreamvm_node_substrate::{HostOp, SendDest};
        use dreamvm_term::Term as DreamTerm;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = spawn_waiting_pid(&mut sched);

        // `host_op_bounded_sender` latches external ingress on and returns the
        // bounded producer half. `try_send` is under-capacity here, so it never
        // blocks the test thread.
        let tx = sched.host_op_bounded_sender();
        tx.try_send(HostOp::Send {
            from: pid.clone(),
            dest: SendDest::LocalPid(pid.clone()),
            msg: off(DreamTerm::int(42)),
        })
        .expect("under-capacity send must not block");

        let _ = sched.run_one();

        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            1,
            "an op on the bounded external-ingress lane must drain + deliver like a first-party op"
        );
    }

    /// Both `HostOp` lanes drain in a single `run_one` once external ingress is
    /// active: a first-party (unbounded) op and an external (bounded) op both
    /// land after one pass, so neither lane starves the other.
    #[test]
    fn both_host_op_lanes_drain_in_one_pass() {
        use dreamvm_node_substrate::{HostOp, SendDest};
        use dreamvm_term::Term as DreamTerm;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = spawn_waiting_pid(&mut sched);

        // Activate the bounded lane, then load BOTH lanes before draining.
        let bounded = sched.host_op_bounded_sender();
        let first_party = sched.host_op_sender();

        first_party
            .send(HostOp::Send {
                from: pid.clone(),
                dest: SendDest::LocalPid(pid.clone()),
                msg: off(DreamTerm::int(1)),
            })
            .expect("scheduler holds the first-party receiver");
        bounded
            .try_send(HostOp::Send {
                from: pid.clone(),
                dest: SendDest::LocalPid(pid.clone()),
                msg: off(DreamTerm::int(2)),
            })
            .expect("under-capacity send must not block");

        let _ = sched.run_one();

        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            2,
            "one drain pass must service both the first-party and the external lane"
        );
    }

    /// The bounded external-ingress lane is capped at `EXTERNAL_INGRESS_BOUND`
    /// ops per drain pass. An untrusted producer whose `send().await` completes
    /// the instant the drain frees a permit could otherwise refill capacity as
    /// fast as we empty it and extend a single slot without bound -- the
    /// slot-time half of backpressure (memory is already bounded by the buffer).
    /// The over-cap remainder stays buffered and drains on the next pass; the
    /// first-party lane keeps its trusted drain-to-empty semantics.
    ///
    /// Asserts on the channel's residual length (not the mailbox), so it is
    /// independent of what running the target process does with its messages.
    #[test]
    fn bounded_lane_is_capped_per_drain_pass() {
        use crate::process_kernel::EXTERNAL_INGRESS_BOUND;
        use dreamvm_node_substrate::{HostOp, SendDest};
        use dreamvm_term::Term as DreamTerm;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());

        // A test channel WIDER than the cap so the whole over-cap burst buffers
        // without any single send awaiting; the drain exercised is the real one.
        let tx = sched
            .kernel
            .replace_bounded_ingress_for_test(EXTERNAL_INGRESS_BOUND + 16);

        let pid = spawn_waiting_pid(&mut sched);

        // Stuff cap + overflow ops onto the bounded lane.
        let overflow = 2usize;
        for n in 0..(EXTERNAL_INGRESS_BOUND + overflow) {
            tx.try_send(HostOp::Send {
                from: pid.clone(),
                dest: SendDest::LocalPid(pid.clone()),
                msg: off(DreamTerm::int(n as i64)),
            })
            .expect("widened test buffer holds the whole burst");
        }

        // One drain pass takes AT MOST the cap; the remainder is left buffered.
        let _ = sched.run_one();
        assert_eq!(
            sched.kernel.bounded_ingress_len_for_test(),
            overflow,
            "a single drain pass must leave the over-cap remainder buffered"
        );

        // The next pass drains the leftover (a dead target is a benign no-op).
        let _ = sched.run_one();
        assert_eq!(
            sched.kernel.bounded_ingress_len_for_test(),
            0,
            "the over-cap remainder must drain on the following pass"
        );
    }

    /// A producer past the bound AWAITS until the drain frees capacity -- the
    /// backpressure contract of the bounded external-ingress lane. A full
    /// buffer makes `Sender::send().await` park (it never blocks a scheduler
    /// thread, never drops); `run_one`'s drain pulls the buffered op, freeing a
    /// permit, and the parked send then resolves.
    ///
    /// A capacity-1 test channel (overriding the production bound) makes "past
    /// the bound" a single extra op; the drain under test is the real one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn external_ingress_awaits_until_drained() {
        use dreamvm_node_substrate::{HostOp, SendDest};
        use dreamvm_term::Term as DreamTerm;
        use tokio::sync::mpsc::error::TrySendError;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());

        // Shrink the lane so one extra operation exercises backpressure.
        let tx = sched.kernel.replace_bounded_ingress_for_test(1);

        let pid = spawn_waiting_pid(&mut sched);

        let op = |n: i64| HostOp::Send {
            from: pid.clone(),
            dest: SendDest::LocalPid(pid.clone()),
            msg: off(DreamTerm::int(n)),
        };

        // Fill the single buffer slot.
        tx.send(op(1)).await.expect("first send fits the buffer");

        // The bound now blocks: a non-awaiting attempt reports Full, proving a
        // further producer would have to await rather than grow VM memory.
        assert!(
            matches!(tx.try_send(op(2)), Err(TrySendError::Full(_))),
            "a full bounded lane must reject an over-bound try_send (send() would await)"
        );

        // Spawn the over-bound producer on `send().await`; it must PARK, not
        // resolve, until the drain frees a permit.
        let tx2 = tx.clone();
        let op3 = op(3);
        let producer = tokio::spawn(async move { tx2.send(op3).await });
        tokio::task::yield_now().await;
        assert!(
            !producer.is_finished(),
            "the over-bound producer must await while the buffer is full"
        );

        // Drain: `run_one` pulls the buffered op (freeing a permit).
        let _ = sched.run_one();

        // The parked producer now acquires the freed permit and resolves.
        tokio::time::timeout(std::time::Duration::from_secs(1), producer)
            .await
            .expect("the awaiting producer must resolve within 1 s of the drain")
            .expect("producer task must not panic")
            .expect("send must succeed once a permit is freed");

        // Both external ops (op(1) drained above, op(3) buffered by the resumed
        // producer) reach the target across the two drains; op(2) was rejected.
        let _ = sched.run_one();
        assert_eq!(
            sched
                .test_with_resident(&pid, |process| process.inbox.message_len())
                .unwrap(),
            2,
            "both accepted external-ingress ops must be delivered once drained"
        );
    }

    /// An installed supervised host has its resident mailbox flushed
    /// through `handle_message` once per `run_one`.
    ///
    /// This is the generic seam the `file_server_2` boot relies on: without the
    /// per-slot `drive_rust_hosts`, a `'$gen_call'` envelope a caller enqueued
    /// into a host's mailbox would sit there forever. This asserts the
    /// scheduler-level wiring with a minimal recording host.
    #[test]
    fn installed_rust_host_mailbox_is_driven_each_slot() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use dreamvm_process::SpawnOpts;
        use dreamvm_rust_process::RustProcess;

        /// Records how many messages it has been handed.
        struct Recorder {
            seen: Arc<AtomicUsize>,
            observed_pid: Arc<Mutex<Option<dreamvm_term::Pid>>>,
        }
        impl RustProcess for Recorder {
            fn handle_message(&mut self, _msg: dreamvm_term::Term) -> Vec<dreamvm_term::Term> {
                self.seen.fetch_add(1, Ordering::SeqCst);
                *self.observed_pid.lock().expect("pid observation lock") =
                    dreamvm_resources::async_bif::current_pid();
                Vec::new()
            }
        }

        // Keep a `Mutex<()>` only to prove `Box<dyn DriveRustProcess>` is `Send`
        // (the trait bound the scheduler relies on for N>1).
        let _send_marker: Mutex<()> = Mutex::new(());

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let seen = Arc::new(AtomicUsize::new(0));
        let observed_pid = Arc::new(Mutex::new(None));
        let host_pid = sched
            .admit_root_rust_host(
                Recorder {
                    seen: Arc::clone(&seen),
                    observed_pid: Arc::clone(&observed_pid),
                },
                crate::RootRustHostConfig::new(SpawnOpts::default(), "test"),
            )
            .expect("test process capacity");

        // Enqueue two messages into the host's mailbox (what a caller's send
        // does after resolving the host's registered name).
        sched.test_with_resident_ops(|residents| {
            assert!(residents.send(&host_pid, dreamvm_term::Term::int(1)));
            assert!(residents.send(&host_pid, dreamvm_term::Term::int(2)));
        });

        let _ = sched.run_one();

        assert_eq!(
            seen.load(Ordering::SeqCst),
            2,
            "drive_rust_hosts must flush all queued mailbox messages through handle_message"
        );
        assert_eq!(
            observed_pid.lock().expect("pid observation lock").as_ref(),
            Some(&host_pid),
            "native work must carry its own pid through VM-scoped host services"
        );
        assert_eq!(
            dreamvm_resources::async_bif::current_pid(),
            None,
            "the native-host attribution boundary must clear after the drive"
        );
    }

    // -----------------------------------------------------------------------
    // R3 drive ledger: per-type timing + reduction attribution
    // -----------------------------------------------------------------------

    /// A driven native host accumulates nonzero reductions and wall time in the
    /// drive ledger, attributed to its concrete `RustProcess` type. One
    /// reduction is charged per mailbox message dispatched, so N sends means N
    /// reductions under that type's key.
    #[test]
    fn drive_ledger_attributes_reductions_and_time_to_host_type() {
        use dreamvm_process::SpawnOpts;
        use dreamvm_rust_process::RustProcess;

        /// Consumes each message; the reduction cost is one-per-message.
        struct Sink;
        impl RustProcess for Sink {
            fn handle_message(&mut self, _msg: dreamvm_term::Term) -> Vec<dreamvm_term::Term> {
                Vec::new()
            }
        }

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let host_pid = sched
            .admit_root_rust_host(
                Sink,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "test"),
            )
            .expect("test process capacity");

        sched.test_with_resident_ops(|residents| {
            for n in 0..3 {
                assert!(residents.send(&host_pid, dreamvm_term::Term::int(n)));
            }
        });

        let _ = sched.run_one();

        let type_name = std::any::type_name::<Sink>();
        let attr = sched
            .drive_ledger()
            .attribution(type_name)
            .expect("the driven Sink host must have a ledger entry keyed by its type");
        assert_eq!(
            attr.reductions, 3,
            "one reduction per dispatched message: 3 sends => 3 reductions"
        );
        assert!(
            attr.drives >= 1,
            "the host was driven at least once this pass"
        );
        assert!(
            attr.wall > std::time::Duration::ZERO,
            "driving three messages must record nonzero wall time"
        );
        assert!(
            sched.drive_ledger().passes() >= 1,
            "a non-empty drive pass must be counted"
        );
        assert!(
            sched.drive_ledger().total_wall() >= attr.wall,
            "per-pass total wall bounds the per-type wall it contains"
        );
    }

    /// Two hosts of DIFFERENT `RustProcess` types accumulate under separate
    /// ledger keys -- the attribution the watchdog needs to name one native
    /// type without conflating it with another driven the same slot.
    #[test]
    fn drive_ledger_separates_two_host_types() {
        use dreamvm_process::SpawnOpts;
        use dreamvm_rust_process::RustProcess;

        struct Alpha;
        impl RustProcess for Alpha {
            fn handle_message(&mut self, _msg: dreamvm_term::Term) -> Vec<dreamvm_term::Term> {
                Vec::new()
            }
        }
        struct Beta;
        impl RustProcess for Beta {
            fn handle_message(&mut self, _msg: dreamvm_term::Term) -> Vec<dreamvm_term::Term> {
                Vec::new()
            }
        }

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let alpha_pid = sched
            .admit_root_rust_host(
                Alpha,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "test"),
            )
            .expect("test process capacity");
        let beta_pid = sched
            .admit_root_rust_host(
                Beta,
                crate::RootRustHostConfig::new(SpawnOpts::default(), "test"),
            )
            .expect("test process capacity");

        // Alpha gets one message, Beta gets two.
        sched.test_with_resident_ops(|residents| {
            assert!(residents.send(&alpha_pid, dreamvm_term::Term::int(1)));
            assert!(residents.send(&beta_pid, dreamvm_term::Term::int(1)));
            assert!(residents.send(&beta_pid, dreamvm_term::Term::int(2)));
        });

        let _ = sched.run_one();

        let alpha_reds = sched
            .drive_ledger()
            .attribution(std::any::type_name::<Alpha>())
            .map(|a| a.reductions);
        let beta_reds = sched
            .drive_ledger()
            .attribution(std::any::type_name::<Beta>())
            .map(|a| a.reductions);
        assert_eq!(alpha_reds, Some(1), "Alpha handled exactly one message");
        assert_eq!(beta_reds, Some(2), "Beta handled exactly two messages");
        assert_eq!(
            sched.drive_ledger().by_type().len(),
            2,
            "two distinct native types => two ledger keys"
        );
    }

    /// A scheduler with no installed host never touches the ledger: the
    /// `drive_rust_hosts` early-return leaves it empty, proving the no-host
    /// slot is byte-identical (no pass counted, no keys, no wall).
    #[test]
    fn drive_ledger_empty_when_no_hosts_installed() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let _ = sched.run_one();
        assert_eq!(
            sched.drive_ledger().passes(),
            0,
            "no host installed => no drive pass counted"
        );
        assert!(
            sched.drive_ledger().by_type().is_empty(),
            "no host installed => no per-type attribution"
        );
        assert_eq!(
            sched.drive_ledger().total_wall(),
            std::time::Duration::ZERO,
            "no host installed => no drive-pass wall accrued"
        );
    }

    // -----------------------------------------------------------------------
    // dist_inbox_notify tests (task #5 chunk 5)
    // -----------------------------------------------------------------------

    /// Pushing a dist event and calling `notify_one` wakes a concurrent
    /// `notified()` awaiter within 100 ms. With the notify wired in, the
    /// idle-sleep latency for a dist push is effectively zero rather than the
    /// safety-net timeout.
    ///
    /// The test mirrors the daemon's idle-select arm: `dist_inbox_notify()`
    /// returns an `Arc<tokio::sync::Notify>`; the caller pushes events
    /// onto the inbox sender and signals the notify; the idle waiter
    /// unblocks immediately rather than waiting for the safety-net timeout.
    #[tokio::test]
    async fn dist_inbox_notify_wakes_idle_select_on_push() {
        use std::time::{Duration, Instant};

        let atom_table = AtomTable::default();
        let sched = make_scheduler_with_atom_table(atom_table);

        let notify = sched.dist_inbox_notify();
        let tx = sched.dist_inbox_sender();

        // Arm the notified() future BEFORE the push so we exercise the
        // Notify permit path (push -> notify_one -> notified resolves).
        let notify_clone = Arc::clone(&notify);
        let waiter = tokio::spawn(async move { notify_clone.notified().await });

        // Give the waiter a moment to arm, then push + notify.
        tokio::task::yield_now().await;

        let target = sched
            .vm_identity_domain()
            .mint_pid(1, 0)
            .expect("active scheduler identity domain");
        tx.push(DistEvent::Send {
            to: target,
            msg: off(dreamvm_term::Term::int(42)),
            trace_token: None,
        });
        notify.notify_one();

        let deadline = Instant::now() + Duration::from_millis(100);
        tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), waiter)
            .await
            .expect("notified() must resolve within 100 ms after notify_one")
            .expect("waiter task must not panic");
    }

    // -----------------------------------------------------------------------
    // Port idle-poll gap tests (task #73)
    // -----------------------------------------------------------------------

    /// The port table's `data_notify` fires within 50 ms when a port reader
    /// task delivers output.
    ///
    /// This is the core wakeup path for the idle-poll gap fix: the scheduler's
    /// `park_until_next_timer` awaits this notify (via `tokio::select!`) so it
    /// wakes immediately when port data arrives rather than sleeping the full
    /// timer interval.
    ///
    /// The test opens a `/bin/echo hello` port via a fresh `PortTable`, arms a
    /// `notified()` future on `data_notify`, then verifies it resolves within
    /// 50 ms -- well within the window of the reader task delivering its first
    /// `PortMessage::Data`.
    #[tokio::test]
    async fn port_data_notify_fires_when_output_arrives() {
        use dreamvm_port::{PortConfig, PortTable};
        use std::time::{Duration, Instant};

        let domain = dreamvm_term::VmIdentityDomain::new();
        let mut table = PortTable::new(domain.clone());
        let config = PortConfig {
            program: "/bin/echo".to_string(),
            args: vec!["hello".to_string()],
            binary_mode: true,
            ..Default::default()
        };
        let owner = domain.mint_pid(1, 0).expect("test owner PID");
        let handle = tokio::runtime::Handle::current();
        table
            .open_port(&config, owner, &handle)
            .expect("open /bin/echo port must succeed");

        // Arm the notify BEFORE the reader task delivers, to exercise the
        // permit path: reader fires notify_one -> notified resolves.
        let notify = Arc::clone(table.data_notify());
        let deadline = Instant::now() + Duration::from_millis(50);
        tokio::time::timeout(
            deadline.saturating_duration_since(Instant::now()),
            async move { notify.notified().await },
        )
        .await
        .expect("port data_notify must fire within 50 ms of port output");
    }

    /// Verify that port data promptly notifies an idle scheduler waiter.
    ///
    /// This focused timing test opens `/bin/echo`, waits directly on the port
    /// table's notification, and bounds that wait. The scheduler's timer-aware
    /// park composes this same notification with its deadline branch.
    #[tokio::test]
    async fn port_data_notifies_idle_waiter_promptly() {
        use dreamvm_port::PortConfig;
        use std::time::{Duration, Instant};

        let atom_table = AtomTable::default();
        let bif_table = BifTable::new();
        let mut sched = Scheduler::new(atom_table, bif_table);

        let config = PortConfig {
            program: "/bin/echo".to_string(),
            args: vec!["hi".to_string()],
            binary_mode: true,
            ..Default::default()
        };
        let owner = sched
            .vm_identity_domain()
            .mint_pid(1, 0)
            .expect("the synthetic owner fits this scheduler VM");
        let handle = tokio::runtime::Handle::current();
        sched
            .port_table_mut()
            .open_port(&config, owner, &handle)
            .expect("open /bin/echo port must succeed");

        let notify = Arc::clone(sched.port_table_mut().data_notify());
        let start = Instant::now();
        // The echo port will fire the notify within a few ms.
        tokio::time::timeout(Duration::from_millis(500), async move {
            notify.notified().await
        })
        .await
        .expect("port data_notify must fire within 500 ms, proving early wakeup is possible");
        let elapsed = start.elapsed();
        // Echo is local, so the generous bound leaves room for CI jitter.
        assert!(
            elapsed < Duration::from_millis(500),
            "port notify fired after {elapsed:?}; should be < 500ms (early wakeup path)"
        );
    }

    /// `park_for_io` wakes within `max_wait_ms` when port data arrives.
    ///
    /// This is a focused unit test for the no-timer idle-poll path introduced by
    /// the port idle-poll gap fix. `park_for_io(10)` should return in well under
    /// 100 ms when an `/bin/echo` port fires its `data_notify`.
    ///
    /// The invariant: a scheduler idle on port I/O with no pending timer must
    /// not busy-poll at 1 ms intervals. Instead it wakes via notify, which is
    /// what `park_for_io` does.
    ///
    /// OTP reference: `scheduler_wait` (`erl_process.c`) blocks until a pollset
    /// event wakes it when the run queue is empty and no timer is pending. DREAM's
    /// single-thread equivalent is `park_for_io` -- a notify-select bounded by
    /// `max_wait_ms` so the scheduler re-checks Store lanes for liveness.
    #[tokio::test]
    async fn park_for_io_wakes_on_port_data() {
        use dreamvm_port::PortConfig;
        use std::time::{Duration, Instant};

        let atom_table = AtomTable::default();
        let bif_table = BifTable::new();
        let mut sched = Scheduler::new(atom_table, bif_table);

        // Open an /bin/echo port so the port table is non-empty and `data_notify`
        // will fire as soon as the reader task delivers the first byte.
        let config = PortConfig {
            program: "/bin/echo".to_string(),
            args: vec!["idle-poll-test".to_string()],
            binary_mode: true,
            ..Default::default()
        };
        let owner = sched
            .vm_identity_domain()
            .mint_pid(1, 0)
            .expect("the synthetic owner fits this scheduler VM");
        let handle = tokio::runtime::Handle::current();
        sched
            .port_table_mut()
            .open_port(&config, owner, &handle)
            .expect("open /bin/echo port must succeed");

        // park_for_io(10) should return quickly: the echo port delivers its
        // output within a few ms, which fires notify_one and unblocks the select.
        // We give it a generous 200 ms window to account for CI jitter.
        let start = Instant::now();
        tokio::task::spawn_blocking(move || {
            sched.park_for_io(10);
        })
        .await
        .expect("park_for_io task must not panic");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(200),
            "park_for_io returned after {elapsed:?}; should be < 200 ms (notify-wakeup path)"
        );
    }

    // -----------------------------------------------------------------------
    // Active-mode socket-delivery idle wakeup seam (ssh-kex lane fix)
    // -----------------------------------------------------------------------

    /// The scheduler's construction-time waker registration deterministically
    /// pokes `socket_delivery_notify`, and `park_for_io` selects on it.
    ///
    /// This is the unit proof for the `{active, once}` idle-scheduler stall that
    /// blocked ssh DREAM-client <-> OTP-server handshakes: a buffered socket read
    /// landing on the reactor thread while the scheduler is parked idle
    /// (`park_for_io`) previously had NO deterministic notify, so the delivery
    /// sat until the next bounded re-poll. The fix mirrors the dist-inbox /
    /// port-data wakeup: a reader task fires a type-erased poke registered in the
    /// per-VM socket-delivery registry, which signals the scheduler's
    /// `socket_delivery_notify`; `park_for_io` now selects on it.
    ///
    /// This test exercises the seam itself (registry waker fan-out -> scheduler
    /// notify -> park wake) socket-free, so a failure pinpoints the mechanism
    /// rather than loopback timing; the end-to-end reader-task proof (a real
    /// loopback `{active, once}` delivery driving `spawn_socket_reader`) lives in
    /// `dreamvm-bif-inet`, where the socket internals are reachable.
    ///
    /// Failing-first contract: an armed registration is inserted so `park_for_io`
    /// takes the async notify-select path; the park is given a deliberately LARGE
    /// 2000 ms cap and the registry's `waker()` is then fired (standing in for
    /// the reader task). With the fix the poke wakes the park promptly; before
    /// it, `park_for_io` did not select on the socket notify, so it slept the
    /// full 2000 ms -- the assertion fails. The bound is generous-but-sub-cap, so
    /// any prompt wakeup passes and only a full-cap sleep (the bug) fails -- not a
    /// wall-clock-exact flaky assertion.
    #[tokio::test(flavor = "multi_thread")]
    async fn park_for_io_wakes_when_registry_waker_fires() {
        use dreamvm_resources::socket_delivery::{ActiveMode, SocketKind};
        use std::time::{Duration, Instant};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        let registry = sched.socket_delivery_registry();
        let owner = sched
            .vm_identity_domain()
            .mint_pid(7, 0)
            .expect("active scheduler identity domain");
        let socket_term =
            dreamvm_term::Term::atom(erly_symbols::Atom::from_utf8(b"sock").expect("atom"));
        let (_tx, rx) = std::sync::mpsc::channel();
        let id = registry
            .register(owner.clone(), socket_term, SocketKind::Tcp)
            .expect("the socket registration fits the VM-local id space");
        registry.arm(id, ActiveMode::Once, owner, Some(rx));

        let waker = registry.waker();
        let runtime = tokio::runtime::Handle::current();
        let start = Instant::now();
        let park = tokio::task::spawn_blocking(move || {
            let _runtime_guard = runtime.enter();
            sched.park_for_io(2000);
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Stand in for the reader task: fire the registry's fan-out waker.
        waker.wake();

        park.await.expect("park_for_io task must not panic");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(1000),
            "park_for_io returned after {elapsed:?}; the registry waker must poke \
             socket_delivery_notify and wake the park, NOT sleep the full cap"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn park_for_io_is_safe_inside_a_multithread_runtime() {
        use dreamvm_resources::socket_delivery::SocketKind;

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let owner = sched
            .vm_identity_domain()
            .mint_pid(8, 0)
            .expect("active scheduler identity domain");
        let socket_term =
            dreamvm_term::Term::atom(erly_symbols::Atom::from_utf8(b"sock").expect("atom"));
        sched
            .socket_delivery_registry()
            .register(owner, socket_term, SocketKind::Tcp);

        // `Handle::block_on` panics when called directly from an entered Tokio
        // runtime. The scheduler park must yield that worker before awaiting
        // its notify/timer select.
        sched.park_for_io(1);
    }

    /// The TIMER-park path (`park_until_next_timer`) also wakes promptly when a
    /// socket delivery fires, not only when a port fires.
    ///
    /// This is the ssh-handshake-stall fix for the parked-WITH-a-pending-timer
    /// case. OTP's `ssh_connection_handler` is a gen_statem that parks in
    /// `receive ... after StateTimeout` while it waits for the next kex packet:
    /// the run queue is empty AND a receive-timer is pending, so the scheduler
    /// enters `park_until_next_timer`, not `park_for_io`. gen_tcp sockets are
    /// resource-based (`socket_delivery`), not ports, so for a pure-socket
    /// client the port table is empty -- before the fix, `park_until_next_timer`
    /// selected only on the port-data notify under a `!port_table.is_empty()`
    /// gate, so a kex packet landing while parked sat until the (multi-second)
    /// StateTimeout fired -> the handshake stalled / timed out.
    ///
    /// Failing-first contract: a process is given a far-future timer-wheel
    /// deadline so `next_timer_deadline()` returns Some and the
    /// park actually sleeps toward it. An armed socket registration makes
    /// `park_until_next_timer` take the async notify-select path. The registry's
    /// `waker()` is then fired (standing in for the reader task delivering the
    /// kex packet). With the fix the socket notify wakes the park promptly; before
    /// it, the timer-park selected only on port data, so it slept toward the
    /// 5000 ms deadline -- the assertion fails. The 5000 ms timer is well clear of
    /// the 1000 ms bound, so any prompt socket wakeup passes and only a
    /// timer-deadline sleep (the bug) fails: not a wall-clock-exact flaky
    /// assertion, and the timer deadline is never delayed past its own deadline.
    #[tokio::test]
    async fn park_until_next_timer_wakes_when_socket_waker_fires() {
        use dreamvm_process::SpawnOpts;
        use dreamvm_resources::socket_delivery::{ActiveMode, SocketKind};
        use std::time::{Duration, Instant};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Admit a process and arm a far-future timer-wheel entry for it so
        // `next_timer_deadline()` returns Some and `park_until_next_timer` sleeps
        // toward that deadline rather than returning immediately.
        let pid = sched.test_admit_resident(SpawnOpts::default());
        let deadline = dreamvm_timer::now_ms() + 5000;
        // Arm a socket registration so `park_until_next_timer` takes the async
        // notify-select path (its gate requires an armed registration for a
        // pure-socket client with an empty port table).
        let registry = sched.socket_delivery_registry();
        let owner = resident_pid(&sched, &pid);
        let socket_term =
            dreamvm_term::Term::atom(erly_symbols::Atom::from_utf8(b"sock").expect("atom"));
        let (_tx, rx) = std::sync::mpsc::channel();
        let id = registry
            .register(owner.clone(), socket_term, SocketKind::Tcp)
            .expect("the socket registration fits the VM-local id space");
        registry.arm(id, ActiveMode::Once, owner, Some(rx));

        let waker = registry.waker();
        let start = Instant::now();
        let park = tokio::task::spawn_blocking(move || {
            sched.test_with_resident_ops(|residents| {
                residents.start_timer_abs(
                    deadline,
                    off(Term::pid(pid)),
                    off(Term::nil()),
                    dreamvm_timer::DeliveryKind::ReceiveTimeout,
                );
            });
            sched.park_until_next_timer();
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Stand in for the reader task delivering the kex packet: fire the
        // registry's fan-out waker, which pokes `socket_delivery_notify`.
        waker.wake();

        park.await
            .expect("park_until_next_timer task must not panic");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(1000),
            "park_until_next_timer returned after {elapsed:?}; a socket delivery must \
             wake the timer-parked scheduler promptly, NOT sleep toward the 5000 ms timer"
        );
    }

    /// The TIMER-park path (`park_until_next_timer`) wakes promptly on a
    /// CROSS-SCHEDULER inbox poke, not only on a port/socket delivery.
    ///
    /// This is the multi-scheduler wakeup-loss fix. At N>1 a sibling that routes
    /// a `CrossSchedSignal` (a send to a locally resident pid or a
    /// link/monitor/exit signal) onto this
    /// scheduler's inbox pokes its `sched_inbox_notify` so a parked target wakes
    /// "within one loop trip" (`multi-scheduler-runtime.md`). `do_park_for_io`
    /// already selected on that notify, but `do_park_until_next_timer` did not:
    /// the `run()`/`run_entry()` Drained arm prefers `park_until_next_timer`
    /// whenever ANY timer is pending, so a cross-scheduler send aimed at a
    /// scheduler that happened to hold a pending timer was stranded until that
    /// timer's (up to 60 s) deadline fired -- a fresh arrival routed cross-
    /// scheduler could wait out the whole timer interval before being admitted.
    ///
    /// Failing-first contract: a process is given a far-future timer-wheel
    /// deadline so `next_timer_deadline()` returns Some and the park sleeps
    /// toward it. A cross-scheduler outbox is installed (the N>1 marker) so the
    /// park takes the async notify-select path under the fix. The scheduler's
    /// `scheduler_inbox_notify()` is then fired (standing in for a sibling's
    /// route+poke). With the fix the inbox notify wakes the park promptly; before
    /// it, the timer-park ignored the inbox notify and slept toward the 5000 ms
    /// deadline -- the assertion fails. The 5000 ms timer is well clear of the
    /// 1000 ms bound, so any prompt wakeup passes and only a deadline sleep (the
    /// bug) fails: not a wall-clock-exact flaky assertion, and the timer deadline
    /// is never delayed past its own deadline.
    #[tokio::test]
    async fn park_until_next_timer_wakes_on_cross_scheduler_inbox_poke() {
        use dreamvm_process::SpawnOpts;
        use std::time::{Duration, Instant};

        let atom_table = AtomTable::default();
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Admit a process and arm a far-future timer-wheel entry for it so
        // `next_timer_deadline()` returns Some and `park_until_next_timer` sleeps
        // toward that deadline rather than returning immediately.
        let pid = sched.test_admit_resident(SpawnOpts::default());
        let deadline = dreamvm_timer::now_ms() + 5000;
        // Install a minimal cross-scheduler outbox (home 0, a single self-sender,
        // trivial resolver) so `has_cross_sched_outbox()` is true -- the N>1 marker
        // that makes the park take the async notify-select path and listen on the
        // cross-scheduler inbox notify.
        let sender = sched.cross_sched_inbox_sender();
        sched.install_cross_sched_outbox(0, vec![sender], Box::new(|_| 0));

        let inbox_notify = sched.scheduler_inbox_notify();
        let start = Instant::now();
        let park = tokio::task::spawn_blocking(move || {
            sched.test_with_resident_ops(|residents| {
                residents.start_timer_abs(
                    deadline,
                    off(Term::pid(pid)),
                    off(Term::nil()),
                    dreamvm_timer::DeliveryKind::ReceiveTimeout,
                );
            });
            sched.park_until_next_timer();
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Stand in for a sibling routing a CrossSchedSignal and poking our inbox.
        inbox_notify.notify_one();

        park.await
            .expect("park_until_next_timer task must not panic");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(1000),
            "park_until_next_timer returned after {elapsed:?}; a cross-scheduler inbox \
             poke must wake the timer-parked scheduler promptly, NOT sleep toward the \
             5000 ms timer"
        );
    }

    /// A final owner can disappear on any host thread after the scheduler has
    /// observed an empty finalizer queue. The resulting enqueue must wake a
    /// scheduler that is already parked toward a long timer deadline.
    ///
    /// This test deliberately retains a finalizable allocation while entering
    /// the park with an empty queue. Dropping it only after the park starts
    /// exercises the check-then-sleep race that a momentary
    /// `has_pending_finalizers()` gate cannot close.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn park_until_next_timer_wakes_for_late_resource_finalizer() {
        use dreamvm_process::SpawnOpts;
        use std::time::{Duration, Instant};

        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let pid = sched.test_admit_resident(SpawnOpts::default());
        let deadline = dreamvm_timer::now_ms() + 5000;
        let domain = sched.native_resource_domain();
        let mut transaction =
            dreamvm_resources::NativeResourceTransaction::new("finalizer_module", "park-test");
        transaction
            .register(
                dreamvm_resources::NativeResourceRegistration::new::<SchedulerFinalizerProbe>()
                    .with_name("scheduler-finalizer-park-probe")
                    .with_destructor(Some(scheduler_finalizer_probe)),
            )
            .unwrap();
        let set = Arc::new(
            transaction
                .finish()
                .bind_to_domain(Arc::clone(&domain), "finalizer_module"),
        );
        set.open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
            .unwrap();
        let callbacks = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = dreamvm_resources::NativeResourceArc::new(
            SchedulerFinalizerProbe {
                callbacks: Arc::clone(&callbacks),
                drops: Arc::clone(&drops),
            },
            set.lease_for::<SchedulerFinalizerProbe>().unwrap(),
            sched
                .vm_identity_domain()
                .mint_ref([2, 0, 0])
                .expect("active scheduler identity domain"),
        )
        .unwrap();

        let start = Instant::now();
        let parked_domain = Arc::clone(&domain);
        let parked_callbacks = Arc::clone(&callbacks);
        let park = tokio::task::spawn_blocking(move || {
            sched.test_with_resident_ops(|residents| {
                residents.start_timer_abs(
                    deadline,
                    off(Term::pid(pid)),
                    off(Term::nil()),
                    dreamvm_timer::DeliveryKind::ReceiveTimeout,
                );
            });
            sched.park_until_next_timer();
            let pending_before_drain = parked_domain.has_pending_finalizers();
            let callbacks_before_drain =
                parked_callbacks.load(std::sync::atomic::Ordering::Relaxed);
            let drained = matches!(sched.run_one(), RunResult::Drained);
            sched
                .kernel
                .test_shutdown_residents_contained()
                .expect("the claimed blocking thread drains its resident graph");
            (pending_before_drain, callbacks_before_drain, drained)
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(resource);

        let (pending_before_drain, callbacks_before_drain, drained) = park
            .await
            .expect("park_until_next_timer task must not panic");
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(1000),
            "park_until_next_timer returned after {elapsed:?}; a late resource finalizer \
             must wake the timer-parked scheduler promptly"
        );
        assert!(pending_before_drain);
        assert_eq!(callbacks_before_drain, 0);

        assert!(drained);
        assert_eq!(callbacks.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 1);
    }

    /// Port output drains through `drain_port_messages` after `park_for_io`
    /// yields (idle-poll gap fix, no-timer variant).
    ///
    /// The no-timer idle path uses `park_for_io` (a notify-select, 10 ms cap)
    /// instead of the old `thread::sleep(1 ms)` busy-poll. This test verifies
    /// that after one `park_for_io(10)` call, the port's reader task has had
    /// time to push its data into the channel and `drain_port_messages` returns
    /// non-empty output.
    ///
    /// Uses a synthetic owner pid that is not resident in the scheduler's
    /// Store, so the port is not closed on process exit. This isolates
    /// the mechanism under test (drain_port_messages + park_for_io) from the
    /// full scheduler lifecycle.
    ///
    /// OTP: `erts/emulator/beam/io.c` `deliver_read_message` -- the port driver
    /// delivers output to the owner's mailbox at every scheduler poll, regardless
    /// of whether the run queue is empty.
    #[tokio::test]
    async fn idle_scheduler_drains_port_output_after_park_for_io() {
        use dreamvm_port::PortConfig;

        let atom_table = AtomTable::default();
        let bif_table = BifTable::new();
        let mut sched = Scheduler::new(atom_table, bif_table);

        // Synthetic owner pid -- not a real scheduler process, so
        // `close_ports_for_owner` is never called and the port stays alive
        // for the duration of this test.
        let synthetic_owner = sched
            .vm_identity_domain()
            .mint_pid(999, 0)
            .expect("the synthetic owner fits this scheduler VM");

        // Open an /bin/echo port.  The reader task fires notify_one() and
        // sends a Data message into the channel within a few ms.
        let config = PortConfig {
            program: "/bin/echo".to_string(),
            args: vec!["idle-drain-test".to_string()],
            binary_mode: true,
            ..Default::default()
        };
        let handle = tokio::runtime::Handle::current();
        sched
            .port_table_mut()
            .open_port(&config, synthetic_owner, &handle)
            .expect("open /bin/echo port must succeed");

        // park_for_io yields to tokio so the reader task can deliver its byte.
        // After it returns, drain_port_messages must be non-empty.
        let got_data = tokio::task::spawn_blocking(move || {
            // One park is enough: the echo reader fires immediately.
            // Give it a 50 ms cap in case the system is slow.
            for _ in 0..10 {
                sched.park_for_io(10);
                let msgs = sched.port_table_mut().drain_port_messages();
                if !msgs.is_empty() {
                    return true;
                }
            }
            false
        })
        .await
        .expect("task must not panic");

        assert!(
            got_data,
            "drain_port_messages must return data within 10 x park_for_io(10) iterations"
        );
    }

    // -----------------------------------------------------------------------
    // Task #109: Embedded mode gates autoload
    // -----------------------------------------------------------------------

    /// In Embedded mode a `ModuleNotLoaded` miss must skip the disk search and
    /// arm `failed_autoload` directly.  The re-run then raises `undef` via the
    /// standard `autoload_already_failed` path.
    ///
    /// The module under test (`caller`) does a tail-call into `ghost:run/0`,
    /// which is not registered in the scheduler.  Two slots are driven:
    ///
    /// - Slot 1: `ModuleNotLoaded` -- scheduler arms `failed_autoload` and
    ///   re-enqueues -> `RunResult::Yielded`.
    /// - Slot 2: the re-run fires `autoload_already_failed`, the dispatch site
    ///   raises `undef`, the scheduler exits the process -> `RunResult::Exception`.
    ///
    /// OTP reference: `code.erl:ensure_loaded/1` embedded clause.
    #[test]
    fn embedded_mode_module_not_loaded_raises_undef_not_autoload() {
        let atom_table = AtomTable::default();

        // Module `caller`: tail-call into ghost:run/0.
        // Label 1: CallExtOnly ghost:run/0
        let (caller_mod, caller_fn) = make_module_with_atoms(
            &atom_table,
            "caller",
            "start",
            0,
            1,
            ["ghost", "run"],
            |[ghost_mod, run_fn]| {
                vec![
                    Instruction::Label { n: 1 },
                    Instruction::CallExtOnly {
                        arity: 0,
                        dest: ExtFunc {
                            module: ghost_mod,
                            function: run_fn,
                            arity: 0,
                            bif_slot: None,
                        },
                    },
                ]
            },
        );

        let mut sched = make_scheduler_with_atom_table(atom_table);
        // Switch to Embedded mode: autoload must be skipped.
        sched.set_boot_mode(BootMode::Embedded);

        let pid = spawn_portable_test_module(
            &mut sched,
            caller_mod,
            EntryPoint {
                function: caller_fn,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Slot 1: interpreter signals ModuleNotLoaded; embedded path arms
        // failed_autoload and re-enqueues the process.
        let slot1 = sched.run_one();
        assert!(
            matches!(slot1, RunResult::Yielded(ref p) if p == &pid),
            "slot 1 in Embedded mode must yield (re-enqueue for undef re-run); got {slot1:?}"
        );

        // Slot 2: failed_autoload is set; dispatch raises undef; process exits.
        let slot2 = sched.run_one();
        assert!(
            matches!(slot2, RunResult::Exception(ref p, _) if p == &pid),
            "slot 2 in Embedded mode must exit the process with undef; got {slot2:?}"
        );

        // Process must be gone from the table after the undef exit.
        assert!(
            !sched.test_contains_resident(&pid),
            "process must be removed from table after undef in Embedded mode"
        );
    }

    /// A spawn-intent drain that activates the only resident makes the current
    /// scheduler turn non-empty. The same `run_one` must dispatch that child
    /// instead of returning a stale `Drained` snapshot to its runtime owner.
    #[test]
    fn empty_slot_dispatches_child_activated_by_spawn_intent_drain() {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("parse factorial fixture");
        let module = dreamvm_ir::lower(&repr, &BifTable::new()).expect("lower factorial fixture");
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate exact factorial owner");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let argument = dreamvm_term::OffHeapTerm::detach(&Term::int(0));
        #[cfg(feature = "term-heap-kernel-migration")]
        let argument = dreamvm_term::OwnedTerm::portable_small(0)
            .expect("the factorial argument is one portable small integer");

        let child = sched
            .test_admit_pending_beam(
                SpawnOpts::default(),
                dreamvm_process::SpawnIntent::Mfa {
                    module: sched
                        .atom_table()
                        .intern("factorial")
                        .expect("intern factorial"),
                    function: sched.atom_table().intern("fact").expect("intern fact"),
                    args: vec![argument],
                },
            )
            .expect("pending BEAM child admission");

        let first = sched.run_one();
        assert!(
            matches!(first, RunResult::Exited(ref pid, SchedulerExitReason::Normal, _) if pid == &child),
            "spawn-intent activation must make the empty scheduler turn dispatchable; got {first:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Regression: spawn_intent child precedes already-runnable process
    //
    // OTP contract (gen_server:init_it/6 + proc_lib:init_ack): the child calls
    // `gen:register_name` BEFORE `proc_lib:init_ack`.  Therefore any process
    // that observes the init_ack reply (i.e. the parent's start_link return)
    // is guaranteed to see the child's name registration.  On C BEAM this is
    // enforced structurally: the child executes on a scheduler thread
    // concurrently and registers its name before the parent unblocks.
    //
    // On DREAM's single-threaded scheduler, a process already in the run queue
    // (an "observer") can dequeue and call `whereis(shard_name)` before the
    // child's first slot, because `drain_spawn_intents` (invoked at slot-end)
    // appended the child to the BACK of the run queue.  The observer would then
    // see nil -- a noproc on the subsequent gen_server:call.
    //
    // `drain_spawn_intents` queues the child at the front so its
    // first slot runs before any process that was already runnable when the
    // spawn intent was drained.
    //
    // OTP source: gen_server.erl `init_it/6`, proc_lib.erl `init_ack/2`.
    // Phoenix.Tracker.Shard noproc race.
    // -----------------------------------------------------------------------

    /// Verify that when `drain_spawn_intents` fires at the end of a slot, the
    /// newly created child task is placed at the FRONT of the run queue so it
    /// runs before any process that was already runnable.
    ///
    /// Setup:
    ///   - `observer_a` and `observer_b` are already in the run queue (they
    ///     model Bandit or any other process that was runnable before the spawn).
    ///   - `child` has a `spawn_intent` but is not yet in the run queue.
    ///
    /// Slot 1: `observer_a` runs its slot and exits. `drain_spawn_intents` fires
    ///   at slot-end and enqueues `child` at the FRONT of the run queue ahead of
    ///   `observer_b`.
    ///
    /// Slot 2: the fix guarantees `child` dequeues before `observer_b`.
    ///
    /// Without the fix (`enqueue` at back), slot 2 would run `observer_b` first,
    /// and `child` would only run in slot 3 -- which is after a hypothetical
    /// `whereis` call inside `observer_b`'s slot.
    #[test]
    fn spawn_intent_child_precedes_existing_runnable_process() {
        let atom_table = AtomTable::default();

        // Build a trivial module that `child` will enter.  Register it so
        // `drain_spawn_intents` can resolve it by name via `module_table`.
        // `trivial_module` hardcodes the function name as "run".
        let child_mod_name = "child_mod";
        let (child_module, child_fn_idx) = trivial_module(&atom_table, child_mod_name, 0);
        let child_mod_name_idx = atom_table.intern(child_mod_name).unwrap();

        // Build a trivial module for the two observers.
        let (observer_module, _obs_fn_idx) = trivial_module(&atom_table, "observer_mod", 1);
        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Publish the child module so drain_spawn_intents can resolve it.
        sched
            .activate_portable_module(Arc::new(child_module))
            .expect("activate pending child module");
        let observer_module = sched
            .activate_portable_module(Arc::new(observer_module))
            .expect("activate observer module");

        // Spawn observer_a and observer_b via the normal path so they are in
        // the run queue immediately.
        let observer_a = sched.spawn_activated_module(
            Arc::clone(&observer_module),
            EntryPoint {
                function: sched.env.atom_table.intern("run").unwrap(),
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let observer_b = sched.spawn_activated_module(
            Arc::clone(&observer_module),
            EntryPoint {
                function: sched.env.atom_table.intern("run").unwrap(),
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Create `child` as a raw process entry with a spawn_intent -- this
        // models the state after `bif_spawn_link` returns but before the
        // scheduler has drained the intent into a Task.
        let child_pid = sched
            .test_admit_pending_beam(
                SpawnOpts::default(),
                dreamvm_process::SpawnIntent::Mfa {
                    module: child_mod_name_idx.clone(),
                    function: child_fn_idx.clone(),
                    args: vec![],
                },
            )
            .expect("pending BEAM child admission");

        // Slot 1: observer_a runs and exits.  At slot-end, drain_spawn_intents
        // fires: it finds `child` with a pending intent and enqueues it.
        // With the fix, `child` is enqueued at the FRONT (before observer_b).
        let slot1 = sched.run_one();
        assert!(
            matches!(slot1, RunResult::Exited(ref p, ExitReason::Normal, _) if p == &observer_a),
            "slot 1 must be observer_a exiting normally; got {slot1:?}"
        );

        // Slot 2: child must dequeue BEFORE observer_b.  Before the fix,
        // observer_b would run here (back-enqueue) and a whereis call inside
        // observer_b's slot would not yet see any name registered by child.
        let slot2 = sched.run_one();
        assert!(
            matches!(slot2, RunResult::Exited(ref p, ExitReason::Normal, _) if p == &child_pid),
            "slot 2 must be child (front-enqueued by drain_spawn_intents); \
             got {slot2:?} -- without the fix observer_b would run here, \
             allowing it to call whereis before child registers its name"
        );

        // Slot 3: now observer_b runs.
        let slot3 = sched.run_one();
        assert!(
            matches!(slot3, RunResult::Exited(ref p, ExitReason::Normal, _) if p == &observer_b),
            "slot 3 must be observer_b; got {slot3:?}"
        );
    }

    #[test]
    fn spawn_intent_does_not_borrow_code_from_an_unrelated_task() {
        let atom_table = AtomTable::default();
        let (resident_module, resident_run) = trivial_module(&atom_table, "resident", 0);
        let missing_module = atom_table.intern("missing_target").unwrap();

        let mut sched = make_scheduler_with_atom_table(atom_table);
        sched.set_boot_mode(BootMode::Embedded);

        // Direct low-level spawns do not register their module in the shared
        // code table. Keep one such task resident so the fallback lookup is
        // exercised when the child names a different, unavailable module.
        let resident = spawn_portable_test_module(
            &mut sched,
            resident_module,
            EntryPoint {
                function: resident_run.clone(),
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let child = sched
            .test_admit_pending_beam(
                SpawnOpts::default(),
                dreamvm_process::SpawnIntent::Mfa {
                    module: missing_module,
                    function: resident_run,
                    args: vec![],
                },
            )
            .expect("pending BEAM child admission");

        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Exited(ref pid, ExitReason::Normal, _) if pid == &resident),
            "the resident task must run first; got {result:?}"
        );
        assert!(
            !sched.test_contains_resident(&child),
            "an unavailable spawn target must exit undef instead of running a matching function from another module"
        );
    }

    // -----------------------------------------------------------------------
    // Regression (fresh-eyes-v2 F3): enqueue_front batch priority-inversion
    //
    // When `drain_spawn_intents` fires and there are N pending intents, each
    // child is pushed to the FRONT of the run queue via `push_front`.  With
    // N=10 the final queue shape is:
    //
    //   [C_last_iterated, ..., C_first_iterated, B]
    //
    // where B was already runnable before the drain.  The invariant under
    // test: B is NOT permanently starved -- it runs after the entire batch
    // (bounded by N slots) and before any subsequent batch from a different
    // parent (which can only front-insert relative to whatever is in the
    // queue AFTER B, since B itself has already run).
    //
    // Note: `iter_pids` iterates a HashMap, so the order among C1..C10 is
    // non-deterministic.  The test therefore asserts set-membership (all 10
    // children run before B) rather than a specific ordering within the batch.
    //
    // Fresh-eyes-v2 F3 observation: "the test pins only one-child /
    // one-observer; a 10-child batch would push B back 10 slots, and a
    // second batch from a different parent could compound that."  This test
    // documents the per-batch bound: B waits at most N slots per batch, never
    // accumulates across rounds.
    // -----------------------------------------------------------------------

    /// Verify that a 10-child `enqueue_front` batch does not permanently starve
    /// a process B that was already in the run queue when the drain fired.
    ///
    /// Setup:
    ///   - `driver` is in the run queue; B is behind it.
    ///   - C1..C10 each have a `spawn_intent` (not yet active in Store lanes).
    ///
    /// Round 1:
    ///   - Slot 1: driver runs and exits; `drain_spawn_intents` fires and
    ///     front-inserts all 10 children ahead of B.
    ///   - Slots 2-11: all 10 children run (order within the batch is
    ///     non-deterministic because `iter_pids` walks a HashMap).
    ///   - Slot 12: B runs -- confirming it is not starved.
    ///
    /// Round 2 (cross-batch bound):
    ///   - D1..D10 are pre-loaded with spawn_intents before B's slot.
    ///   - `driver2` is enqueued after B.
    ///   - When B runs (slot 12) and exits, `drain_spawn_intents` fires again
    ///     and front-inserts D1..D10 ahead of `driver2`.
    ///   - Slots 13-22: all 10 D children run.
    ///   - Slot 23: `driver2` runs -- confirming cross-batch starvation also
    ///     does not occur; each batch is independently bounded.
    #[test]
    fn enqueue_front_batch_does_not_starve_pre_queued_process() {
        let atom_table = AtomTable::default();

        // A module for the "driver" slots -- exits immediately (trivial_module).
        let (driver_module, _) = trivial_module(&atom_table, "driver_mod", 0);
        // A module for B / driver2 -- same shape, distinct name for clarity.
        let (observer_module, _) = trivial_module(&atom_table, "observer_mod", 1);

        // A module for the children.
        let child_mod_name = "child_mod";
        let (child_module, child_fn_idx) = trivial_module(&atom_table, child_mod_name, 2);
        let child_mod_name_idx = atom_table.intern(child_mod_name).unwrap();

        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Publish each execution module through the joined activation owner.
        sched
            .activate_portable_module(Arc::new(child_module))
            .expect("activate pending child module");
        let driver_module = sched
            .activate_portable_module(Arc::new(driver_module))
            .expect("activate driver module");
        let observer_module = sched
            .activate_portable_module(Arc::new(observer_module))
            .expect("activate observer module");

        // Enqueue `driver` and B via the normal path.
        let driver = sched.spawn_activated_module(
            Arc::clone(&driver_module),
            EntryPoint {
                function: sched.env.atom_table.intern("run").unwrap(),
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let b = sched.spawn_activated_module(
            Arc::clone(&observer_module),
            EntryPoint {
                function: sched.env.atom_table.intern("run").unwrap(),
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Create C1..C10 with spawn_intents (not yet active in Store lanes).
        let mut child_pids: Vec<DreamPid> = Vec::with_capacity(10);
        for _ in 0..10 {
            let pid = sched
                .test_admit_pending_beam(
                    SpawnOpts::default(),
                    dreamvm_process::SpawnIntent::Mfa {
                        module: child_mod_name_idx.clone(),
                        function: child_fn_idx.clone(),
                        args: vec![],
                    },
                )
                .expect("pending BEAM child admission");
            child_pids.push(pid);
        }

        // ---- Round 1 -------------------------------------------------------

        // Slot 1: driver exits; drain fires; C1..C10 are front-inserted ahead
        // of B.  Queue after drain: [C_?, ..., C_?, B] (order within the
        // batch is non-deterministic).
        let slot1 = sched.run_one();
        assert!(
            matches!(slot1, RunResult::Exited(ref p, ExitReason::Normal, _) if p == &driver),
            "slot 1 must be driver; got {slot1:?}"
        );

        // Slots 2-11: all 10 children must run before B.
        let mut seen_children: std::collections::HashSet<(u32, u32)> =
            std::collections::HashSet::new();
        for slot_n in 2..=11 {
            let result = sched.run_one();
            let ran_pid = match &result {
                RunResult::Exited(p, ExitReason::Normal, _) => p.clone(),
                other => panic!("slot {slot_n} expected a normal exit; got {other:?}"),
            };
            assert!(
                child_pids.contains(&ran_pid),
                "slot {slot_n}: expected one of the 10 children to run, \
                 but got {ran_pid:?} -- if B ran here the batch is not fully \
                 draining before B, which would indicate a starvation risk"
            );
            seen_children.insert(
                ran_pid
                    .local_parts(sched.vm_identity_domain())
                    .expect("a completed child belongs to this VM"),
            );
        }
        assert_eq!(
            seen_children.len(),
            10,
            "all 10 children must have run exactly once before B"
        );

        // Pre-load D1..D10 spawn intents BEFORE B's slot.  When B exits,
        // drain fires and these are front-inserted ahead of driver2.
        let d_mod_name = "d_child_mod";
        let (d_child_module, d_fn_idx) =
            trivial_module(&sched.env.atom_table.clone(), d_mod_name, 3);
        let d_mod_name_idx = sched.env.atom_table.intern(d_mod_name).unwrap();
        sched
            .activate_portable_module(Arc::new(d_child_module))
            .expect("activate second pending child module");

        let mut d_child_pids: Vec<DreamPid> = Vec::with_capacity(10);
        for _ in 0..10 {
            let pid = sched
                .test_admit_pending_beam(
                    SpawnOpts::default(),
                    dreamvm_process::SpawnIntent::Mfa {
                        module: d_mod_name_idx.clone(),
                        function: d_fn_idx.clone(),
                        args: vec![],
                    },
                )
                .expect("pending BEAM child admission");
            d_child_pids.push(pid);
        }

        // driver2 is enqueued AFTER B; it will be pushed back by the D batch.
        let driver2 = sched.spawn_activated_module(
            driver_module,
            EntryPoint {
                function: sched.env.atom_table.intern("run").unwrap(),
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Slot 12: B runs and exits.  drain fires; D1..D10 are front-inserted
        // ahead of driver2.
        let slot12 = sched.run_one();
        assert!(
            matches!(slot12, RunResult::Exited(ref p, ExitReason::Normal, _) if p == &b),
            "slot 12 must be B (not starved by the 10-child batch); got {slot12:?}"
        );

        // ---- Round 2 -------------------------------------------------------

        // Slots 13-22: all 10 D children must run before driver2.
        let mut seen_d: std::collections::HashSet<(u32, u32)> = std::collections::HashSet::new();
        for slot_n in 13..=22 {
            let result = sched.run_one();
            let ran_pid = match &result {
                RunResult::Exited(p, ExitReason::Normal, _) => p.clone(),
                other => panic!("slot {slot_n} expected a normal exit; got {other:?}"),
            };
            assert!(
                d_child_pids.contains(&ran_pid),
                "slot {slot_n}: expected one of the 10 D children to run before driver2, \
                 but got {ran_pid:?}"
            );
            seen_d.insert(
                ran_pid
                    .local_parts(sched.vm_identity_domain())
                    .expect("a completed child belongs to this VM"),
            );
        }
        assert_eq!(
            seen_d.len(),
            10,
            "all 10 D children must have run before driver2"
        );

        // Slot 23: driver2 runs -- not permanently starved by the second batch.
        let slot23 = sched.run_one();
        assert!(
            matches!(slot23, RunResult::Exited(ref p, ExitReason::Normal, _) if p == &driver2),
            "slot 23 must be driver2 (cross-batch starvation must not occur); got {slot23:?}"
        );
    }

    // -----------------------------------------------------------------------
    // gc_x_root_extent: BEAM live-register narrowing for the GC root scan
    //
    // The interpreter records `live` from `gc_bif1/2/3`, `allocate`, and
    // `test_heap` into `ProcessImpl::gc_live_hint`. The slot-boundary GC
    // calls `gc_x_root_extent` to decide how many X-registers to trace.
    // Tracing the full 1024-slot file over-conserves resources (binaries,
    // closures) sitting in dead registers -- a silent BEAM divergence
    // observable via `process_info(Pid, binary)`.
    // -----------------------------------------------------------------------

    #[test]
    fn gc_x_root_extent_narrows_when_hint_is_set() {
        // Live=3: the GC must walk x[0]..x[2] only; x[3..1024] are dead.
        assert_eq!(gc_x_root_extent(Some(3), 1024), 3);
    }

    #[test]
    fn gc_x_root_extent_falls_back_to_full_register_file_when_hint_is_none() {
        // No hint: conservative full scan. Correctness-equivalent to OTP,
        // just less precise -- never drops a live root.
        assert_eq!(gc_x_root_extent(None, 1024), 1024);
    }

    #[test]
    fn gc_x_root_extent_zero_live_means_zero_roots() {
        // Some opcodes legitimately emit live=0 (e.g. an `allocate {N, 0}`
        // at function entry before any arg-register has been read). The
        // GC must not over-walk -- x_regs[..0] is the empty slice.
        assert_eq!(gc_x_root_extent(Some(0), 1024), 0);
    }

    #[test]
    fn gc_x_root_extent_clamps_to_register_file_size() {
        // Defence in depth: even if the interpreter ever recorded a `live`
        // value larger than the register file (which `record_gc_live`
        // already clamps), the scheduler must not slice past the end.
        assert_eq!(gc_x_root_extent(Some(5000), 1024), 1024);
    }
}
