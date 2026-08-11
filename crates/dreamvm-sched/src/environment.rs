//! Per-VM state shared by all scheduler threads through `Arc<Environment>`.
//!
//! ## Global lock ordering
//!
//! To prevent deadlock, locks must always be acquired in this fixed order:
//!
//!   `Environment::ets_registry` → `Environment::code_server` →
//!   `Environment::code_path` → `Environment::modules` (innermost)
//!
//! Any acquisition that inverts this order is a deadlock.

use std::sync::{
    Arc, Condvar, Mutex, RwLock,
    atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering},
};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::VmRegistries;
use dreamvm_bif_erlang::{BifTable, ExportRegistry, ProcessBifTable};
use dreamvm_bif_lists::HoBifTable as ListsHoBifTable;
use dreamvm_bif_maps::HoBifTable as MapsHoBifTable;
use dreamvm_bif_ssl::SslHoBifTable;
use dreamvm_code_server::{CodePath, CodeServer};
use dreamvm_config::BootMode;
use dreamvm_ets::{EtsBifTable, EtsHoBifTable, EtsRegistry};
use dreamvm_nif::imports::NativeImportState;
use dreamvm_persistent_term::PersistentTermTable as PtTable;
use dreamvm_resources::ResourceOwnerRegistry;
use dreamvm_resources::cross_sched::MigrationOverride;
use dreamvm_resources::native_message_inbox::NativeMessageInbox;
use dreamvm_resources::socket_delivery::SocketDeliveryRegistry;

use crate::autoload::AutoloadCoordinator;
use crate::module_registry::ModuleRegistry;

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
    /// is asynchronous: its caller returns `ok`, and the halt sits behind
    /// init's orderly shutdown walk, which is ordinary Erlang. The drain is
    /// DREAM's approximation of that walk.
    Drain,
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
/// publisher invokes the VM shutdown authority before publishing here. Under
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
pub struct SharedHaltCell(AtomicI64);

impl SharedHaltCell {
    /// The "no halt requested" sentinel. `i64::MIN` is outside the range any
    /// `encode` output can reach, so it can never collide with a real halt.
    const UNSET: i64 = i64::MIN;

    /// Bit 32 marks [`HaltKind::Immediate`]. The code occupies bits 0..32.
    const IMMEDIATE_BIT: i64 = 1 << 32;

    /// A cell with no halt requested.
    pub fn new() -> Self {
        Self(AtomicI64::new(Self::UNSET))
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
    fn request(&self, code: i32, kind: HaltKind) -> bool {
        self.0
            .compare_exchange(
                Self::UNSET,
                Self::encode(code, kind),
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
    }

    /// Read the pending halt code and kind, or `None` if no halt is pending.
    pub fn get(&self) -> Option<(i32, HaltKind)> {
        match self.0.load(Ordering::Relaxed) {
            Self::UNSET => None,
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
        self.0.load(Ordering::Relaxed) != Self::UNSET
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

/// The 7 BIF dispatch tables that are built once in `Scheduler::build` and
/// never mutated during execution.
///
/// Grouping them here makes the "frozen, no lock needed" contract explicit in
/// the type and allows the tables to be shared across scheduler threads via
/// `Arc<BifDispatch>` without any lock.
///
/// Accessors: `env.bifs.bif_table`, `env.bifs.process_bif_table`, etc.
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
    /// Holds BIFs that need access to the `ProcessTable` at call time:
    /// `erlang:spawn/3`, `erlang:send/2`, `erlang:self/0`. Separate from
    /// `bif_table` because their function signature carries `&mut ProcessTable`
    /// which the pure `BifFn` type cannot accommodate.
    pub process_bif_table: ProcessBifTable,

    /// Higher-order `lists:*` BIF dispatch table.
    pub lists_ho_bif_table: ListsHoBifTable,

    /// Higher-order `maps:*` BIF dispatch table.
    pub maps_ho_bif_table: MapsHoBifTable,

    /// ETS BIF dispatch table.
    ///
    /// Routes `ets:*` external calls (new, insert, lookup, ...) through the
    /// `EtsRegistry` at execution time. Shared read-only; each slot's
    /// `ProcessBifCtx` borrows from this.
    pub ets_bif_table: EtsBifTable,

    /// ETS higher-order BIF dispatch table (`ets:foldl/3`, `ets:foldr/3`).
    pub ets_ho_bif_table: EtsHoBifTable,

    /// Higher-order `ssl:*` BIF dispatch table.
    ///
    /// Routes `ssl:filter_cipher_suites/2` through synchronous `apply_fun`.
    pub ssl_ho_bif_table: SslHoBifTable,
}

impl BifDispatch {
    /// Whether an MFA is implemented by any native dispatch table.
    ///
    /// Call sites that enter an MFA without first executing a bytecode call
    /// instruction use this to preserve the same native-before-stub precedence
    /// as the interpreter. The inventory itself lives once, on
    /// [`dreamvm_interp::NativeMfaTables`], because the interpreter's hibernate
    /// resume point asks the same question about the same tables.
    pub(crate) fn is_native_target(&self, module: &str, function: &str, arity: u32) -> bool {
        dreamvm_interp::NativeMfaTables {
            bif_table: Some(&self.bif_table),
            process_bif_table: Some(&self.process_bif_table),
            lists_ho_bif_table: Some(&self.lists_ho_bif_table),
            maps_ho_bif_table: Some(&self.maps_ho_bif_table),
            ets_bif_table: Some(&self.ets_bif_table),
            ets_ho_bif_table: Some(&self.ets_ho_bif_table),
            ssl_ho_bif_table: Some(&self.ssl_ho_bif_table),
        }
        .implements(module, function, arity)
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
            NativeCodeServiceShutdownState::Open(Some(owner)) => {
                Some(Arc::clone(owner.plan()))
            }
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
                        let previous = std::mem::replace(
                            &mut *state,
                            NativeCodeServiceShutdownState::Closing,
                        );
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
    /// Sole opaque native-code service owner for this VM.
    ///
    /// The shutdown coordinator moves the owner out exactly once and makes
    /// concurrent shutdown callers wait for that close to complete. It is
    /// never touched by scheduler dispatch. Native worker and product teardown
    /// therefore completes before any caller may begin closing the term domain.
    native_code_service: NativeCodeServiceShutdown,

    // -----------------------------------------------------------------------
    // Atom table
    // -----------------------------------------------------------------------
    /// Atom table shared between the scheduler and the `ProcessTable`.
    ///
    /// Wrapped in `Arc` so both parties intern atoms into the same underlying
    /// table, keeping atom indices comparable across the two subsystems. The
    /// `AtomTable` uses interior mutability (`intern(&self)`), so the `Arc`
    /// is sufficient without an additional lock wrapper.
    pub atom_table: Arc<AtomTable>,

    // -----------------------------------------------------------------------
    // BIF dispatch tables (built once; read-only after construction)
    // -----------------------------------------------------------------------
    /// All 7 BIF dispatch tables, frozen after `Scheduler::build`.
    ///
    /// Behind `Arc` so scheduler threads can share them by clone
    /// without locking. Access via `self.env.bifs.bif_table` etc.
    pub bifs: Arc<BifDispatch>,

    // -----------------------------------------------------------------------
    // Mutable VM-wide state
    // -----------------------------------------------------------------------
    /// Per-VM ETS registry.
    ///
    /// Owns all live ETS tables for this scheduler's VM.  The directory
    /// (table map, name map, next-id counter) is behind an `RwLock`:
    ///
    /// - Directory-mutating ops (`new_table`, `delete_table`, `rename`,
    ///   `handle_owner_exit`) acquire a write lock.
    /// - Data ops and directory-read ops (`insert`, `lookup`, `select`, …,
    ///   `first`, `next`) acquire a read lock; per-table data is protected
    ///   by the per-`Table` `Arc<RwLock<Table>>` layer inside `EtsRegistry`.
    ///
    /// Lock ordering:
    ///   controllers -> **ets_registry** -> code_server -> code_path -> modules
    ///
    /// No lock is held across an ETS BIF dispatch call or across a fold
    /// snapshot; the read guard is dropped before re-entering the interpreter
    /// to eliminate any risk of re-entrant acquisition.
    ///
    /// The inner `Arc` lets a slot own the registry handle without retaining an
    /// `Environment` borrow.
    pub ets_registry: Arc<RwLock<EtsRegistry>>,

    /// Per-VM module and export view.
    ///
    /// Bundles the cross-module dispatch table (used by `CallExt` /
    /// `CallExtOnly` and by `register_module`) with the per-Scheduler
    /// `erlang:function_exported/3` answer-set.
    ///
    /// The lock disciplines the OTP code-index reader-snapshot invariant: callers that
    /// need the dispatch table for a slot take a **read** lock only long enough
    /// to `Arc::clone` the inner `Arc<HashMap>`, then release the lock and run
    /// against that lock-free snapshot for the rest of the slot. A load / purge
    /// takes a **write** lock only across the `Arc<HashMap>` swap -- held for
    /// microseconds. Readers never block readers; a load briefly blocks new
    /// snapshot-takers (identical to OTP's active code-index flip).
    ///
    /// Lock ordering (per the design doc):
    ///   controllers → ets_registry → code_server → code_path → **modules**
    pub modules: RwLock<ModuleRegistry>,

    /// Generation for the cross-module dispatch snapshot.
    ///
    /// Incremented after every dispatch-table swap. A scheduler slot caches the
    /// last `Arc<HashMap<...>>` it cloned and refreshes only when this generation
    /// changes, so compute slots do not take the `modules` read lock just to
    /// clone an unchanged snapshot. The module lock still owns the authoritative
    /// table and preserves the OTP code-index snapshot rule.
    pub module_generation: AtomicU64,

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

    /// Live TLS resources and client session state owned by this VM.
    pub tls_registry: Arc<dreamvm_bif_ssl::TlsRegistry>,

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

    /// Sole owner of this VM's term-publication domain.
    ///
    /// The owner coordinates cold publication admission only. It never owns or
    /// discovers scheduler-local term storage. Each scheduler's non-cloneable
    /// lease retains that storage lifetime independently, so a retained
    /// `Arc<Environment>` cannot keep the domain nonterminal after the final
    /// scheduler lease retires.
    #[cfg(feature = "term-heap-kernel-migration")]
    term_domain_owner: dreamvm_term::TermDomainOwner,

    /// Runtime BEAM-scheduler count (`+S`), the single source of truth for
    /// `erlang:system_info(schedulers / schedulers_online)`. Each slot copies
    /// this into `ProcessBifCtx::scheduler_info`.
    ///
    /// `AtomicU32` for `Arc<Environment>` readiness; `Relaxed` load/store --
    /// the count is set once at boot before BEAM code runs and never races a
    /// reader after that.
    pub scheduler_count: AtomicU32,

    /// Post-migration `pid -> home-scheduler-index` override directory.
    ///
    /// The default home resolver is the pure function `pid.id() % N`. Once a process
    /// migrates off its spawn scheduler it no longer lives where that function
    /// says, so the resolver consults this directory after the pure function:
    /// `home_of(pid) = override.get(pid).unwrap_or(pid.id() % N)`.
    ///
    /// The map is the one piece of state the N schedulers coordinate on for
    /// migration, so it is `Arc`-shared via the `Environment` (the same place the
    /// halt cell and scheduler count live). It is **empty until the first
    /// migration**: at N=1 nothing migrates, so no entry is ever written, the
    /// `is_empty()` fast-path guard is always true, and the resolver is
    /// identical to the pure function. See
    /// [`dreamvm_resources::cross_sched::MigrationOverride`].
    pub migration_override: Arc<MigrationOverride>,

    /// Total cross-table migrations applied across the VM's lifetime.
    /// Incremented once per `Migrate` handoff a thief installs
    /// (`install_migration`). The fairness oracle asserts this stays
    /// under a `K * M` ceiling -- a livelocking steal policy would blow it, the
    /// anti-thrash guards keep it bounded. `AtomicU64` because N scheduler threads
    /// increment it; `Relaxed` is sufficient (a monotonic counter with no
    /// happens-before obligation on other state).
    ///
    /// Stays `0` at N=1 (nothing migrates) -- byte-identical.
    pub migration_count: AtomicU64,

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

    /// Borrow the atom table shared between the Scheduler and ProcessTable.
    ///
    /// Same accessor shape as `Scheduler::atom_table`; tests and helpers
    /// that hold an `&Environment` (e.g. via `sched.env`) use this without
    /// having to reach into the `Arc<AtomTable>` field directly.
    pub fn atom_table(&self) -> &AtomTable {
        &self.atom_table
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
        let native_close = self.native_code_service.close();
        #[cfg(feature = "term-heap-kernel-migration")]
        self.term_domain_owner.begin_close();
        if let Err(payload) = native_close {
            std::panic::resume_unwind(payload);
        }
    }

    /// Publish one VM-global halt through the shutdown authority.
    ///
    /// `SharedHaltCell::request` is private to this module so every halt writer
    /// must pass this seal before making the halt visible to sibling workers.
    pub(crate) fn request_global_halt(&self, code: i32, kind: HaltKind) -> bool {
        self.begin_vm_shutdown();
        self.halt_cell.request(code, kind)
    }

    /// Admit one freshly constructed scheduler into this VM's term domain.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn acquire_scheduler_term_lease(
        &self,
    ) -> Result<dreamvm_term::SchedulerTermLease, dreamvm_term::SchedulerTermLeaseRejection> {
        self.term_domain_owner.acquire_scheduler_lease()
    }

    /// Snapshot cold term-domain lifecycle accounting for migration proofs.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn term_domain_lifecycle_snapshot(
        &self,
    ) -> dreamvm_term::TermDomainLifecycleSnapshot {
        self.term_domain_owner.lifecycle_snapshot()
    }

    /// Construct the VM environment from its constituent parts.
    ///
    /// Called once from `Scheduler::build`. The atom table, BIF tables, and
    /// registries are all pre-built by the caller; this just bundles them
    /// together under the `Environment` seam.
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
    pub fn new(
        mut native_code_service: Option<dreamvm_native_code::NativeCodeServiceOwner>,
        atom_table: Arc<AtomTable>,
        bif_table: BifTable,
        dispatch_table: Arc<
            std::collections::HashMap<dreamvm_term::AtomIndex, Arc<dreamvm_ir::DreamModule>>,
        >,
        export_registry: Arc<ExportRegistry>,
        ets_registry: EtsRegistry,
        vm_registries: Arc<VmRegistries>,
        logging_backend: Arc<dreamvm_logging::Backend>,
        identity_domain: dreamvm_term::VmIdentityDomain,
        #[cfg(feature = "term-heap-kernel-migration")]
        term_domain_owner: dreamvm_term::TermDomainOwner,
    ) -> Self {
        // Process-aware BIFs: `ProcessBifTable` collects the entire
        // `ProcessBifRegistration` inventory linked into this binary -- both
        // `dreamvm-bif-erlang`'s `erlang:*` surface and `dreamvm-bif-ssl`'s
        // `ssl:controlling_process/2` (which needs `&mut ProcessTable` for the
        // mailbox-flush owner-handover). No manual per-crate aggregation: the
        // old `extend_from(dreamvm_bif_ssl::PROCESS_BIF_REGISTRY)` step is gone
        // now that both crates submit against the shared inventory. `-inet` and
        // `-pg` have no process-aware BIFs (inet's `controlling_process/2` is a
        // stateless `BifFn`; pg dispatches through its own async path).
        // The stateless table retains the executable-embedded cost overlay
        // used for its inventory and extensions. Hand that SAME immutable
        // overlay to both process-context poles before freezing the tables;
        // dispatch never performs an overlay lookup.
        let process_bif_table = ProcessBifTable::with_cost_overlay(bif_table.cost_overlay());

        let bifs = Arc::new(BifDispatch {
            bif_table: Arc::new(bif_table),
            process_bif_table,
            lists_ho_bif_table: ListsHoBifTable::new(),
            maps_ho_bif_table: MapsHoBifTable::new(),
            ets_bif_table: EtsBifTable::new(),
            ets_ho_bif_table: EtsHoBifTable::new(),
            ssl_ho_bif_table: SslHoBifTable::new(),
        });
        vm_registries
            .services
            .install_logging(Arc::clone(&logging_backend))
            .unwrap_or_else(|_| panic!("logging backend installed twice during VM construction"));

        let code_server = match native_code_service.as_mut() {
            Some(owner) => {
                let grant = owner.take_code_server_grant().expect(
                    "native-code owner retains its one-shot code-server construction grant",
                );
                CodeServer::new_with_native_code(grant)
            }
            None => CodeServer::new(),
        };

        #[cfg(feature = "test-observability")]
        let code_service_observation =
            Arc::new(dreamvm_interp::code_service_observation::CodeServiceObservation::default());

        Self {
            native_code_service: NativeCodeServiceShutdown::new(native_code_service),
            atom_table,
            bifs,
            ets_registry: Arc::new(RwLock::new(ets_registry)),
            modules: RwLock::new(ModuleRegistry::new(dispatch_table, export_registry)),
            module_generation: AtomicU64::new(0),
            code_load_epoch: Arc::new(dreamvm_interp::CodeLoadEpoch::new()),
            code_server: Arc::new(Mutex::new(code_server)),
            code_path: Arc::new(RwLock::new(CodePath::new())),
            autoload: Mutex::new(AutoloadCoordinator::new(identity_domain.clone())),
            code_operations: Arc::new(Mutex::new(crate::code_service::CodeOperationQueue::new(
                #[cfg(feature = "test-observability")]
                Arc::clone(&code_service_observation),
            ))),
            code_operation_pending: Arc::new(AtomicBool::new(false)),
            #[cfg(feature = "test-observability")]
            code_service_observation,
            persistent_term_table: Arc::new(PtTable::new()),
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
            tls_registry: Arc::new(dreamvm_bif_ssl::TlsRegistry::new()),
            init_args: RwLock::new(Arc::new(dreamvm_interp::InitArgs::new())),
            init_started_gate: Arc::new(dreamvm_interp::InitStartedGate::new()),
            init_args_generation: AtomicU64::new(0),
            boot_mode: AtomicBootMode::new(BootMode::Interactive),
            dist_buf_busy_limit: AtomicU64::new(1_048_576),
            halt_cell: SharedHaltCell::new(),
            #[cfg(feature = "term-heap-kernel-migration")]
            term_domain_owner,
            // Scheduler-set construction replaces this with the configured `+S`.
            scheduler_count: AtomicU32::new(1),
            // Empty until the first cross-table migration registers an entry.
            // At N=1 it stays empty forever -- the byte-identical fast path.
            migration_override: Arc::new(MigrationOverride::new(identity_domain)),
            // Zero until the first steal-on-idle migration installs.
            migration_count: AtomicU64::new(0),
            // No scheduler is active until one picks up work under an attached
            // profiler; stays 0 whenever no profiler is attached.
            active_scheduler_count: AtomicU32::new(0),
        }
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        // Fail-safe teardown preserves the same order as explicit shutdown.
        // Consume the opaque service so its worker joins and text retires
        // before the term-domain owner begins its terminal transition.
        let _ = self.native_code_service.close();
        #[cfg(feature = "term-heap-kernel-migration")]
        self.term_domain_owner.begin_close();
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
