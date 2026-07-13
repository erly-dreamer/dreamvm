//! Per-VM `Environment` -- the shared state that all schedulers in a VM
//! instance will eventually reference via `Arc<Environment>`.
//!
//! ## Global lock ordering
//!
//! To prevent deadlock, locks must always be acquired in this fixed order:
//!
//!   `Scheduler::controllers` (outermost) → `Environment::ets_registry` →
//!   `Environment::code_server` → `Environment::code_path` →
//!   `Environment::modules` (innermost)
//!
//! Any acquisition that inverts this order is a deadlock. The `controllers`
//! mutex lives on `Scheduler`, not `Environment`, but it is the outermost
//! lock in the global chain; never acquire it while holding any
//! `Environment` lock. See `Scheduler::controllers` field doc and
//! `docs/design/scheduler-environment-decomposition.md` Chunk 6.
//!
//! ## Chunk history
//!
//! Chunk 2 converts the three boot-time scalar fields to interior-mutable
//! types:
//!
//! - `boot_mode`: `AtomicBootMode` (an `AtomicU8` newtype); load/store use
//!   `Ordering::Relaxed` because these scalars are independent config values
//!   written once before BEAM code runs and read on the hot path. There is no
//!   happens-before dependency between them and any other shared state, so
//!   Relaxed is correct and avoids unnecessary memory barriers on the hot
//!   scheduler path (per the design doc's ordering note).
//! - `dist_buf_busy_limit`: `AtomicU64`; same Relaxed rationale.
//! - `init_args`: `RwLock<InitArgs>`; read-mostly (set once at boot, read once
//!   per slot to build `ProcessBifCtx`). `RwLock` is chosen over `ArcSwap`
//!   to avoid adding a new dependency (the design doc, Open Question 1,
//!   defaults to `RwLock<Arc<T>>` unless a benchmark shows it matters).
//!
//! See `docs/design/scheduler-environment-decomposition.md` for the
//! full rationale and migration sequence.

use std::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering},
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
use dreamvm_process::SpawnDefaultsStore;
use dreamvm_resources::ResourceOwnerRegistry;
use dreamvm_resources::cross_sched::MigrationOverride;
use dreamvm_resources::inet_async_inbox::InetAsyncInbox;
use dreamvm_resources::socket_delivery::SocketDeliveryRegistry;

use crate::module_registry::ModuleRegistry;

// ---------------------------------------------------------------------------
// AtomicBootMode -- atomic wrapper for BootMode (Chunk 2)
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
/// every scheduler slot entry (see `docs/design/scheduler-environment-decomposition.md`
/// Chunk 2).
pub struct AtomicBootMode(AtomicU8);

impl AtomicBootMode {
    pub fn new(mode: BootMode) -> Self {
        Self(AtomicU8::new(mode as u8))
    }

    pub fn get(&self) -> BootMode {
        match self.0.load(Ordering::Relaxed) {
            0 => BootMode::Interactive,
            1 => BootMode::Embedded,
            _ => BootMode::Minimal,
        }
    }

    pub fn set(&self, mode: BootMode) {
        self.0.store(mode as u8, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// SharedHaltCell -- VM-global halt trigger (multi-scheduler R5 / decomp H7)
// ---------------------------------------------------------------------------

/// VM-global halt trigger shared across every scheduler thread.
///
/// At N>1 any scheduler can run `init:stop/{0,1}`, `init:reboot/0`, or
/// `erlang:halt/{0,1}`; the halt must take down the *whole* VM, not just the
/// requesting scheduler. This cell is the publication point: the scheduler that
/// observes a halt request publishes the code here (first-writer-wins, matching
/// OTP's "first `init:stop` wins" semantics -- later requests land in a dead
/// init mailbox), and every scheduler polls it at slot entry so a sibling's
/// halt arms a local drain on each of them.
///
/// Encoded as an `AtomicI64`: the halt code is an `i32` (`>= 0` exit code, `-1`
/// reboot), so the full negative `i32` range is a valid code and cannot serve
/// as the "unset" sentinel. We reserve `i64::MIN` as `UNSET` and store codes
/// widened from `i32`. Load/store/CAS are `Relaxed`: a halt is a one-way latch,
/// there is no other state to order against it, and the slot-boundary poll on
/// every scheduler bounds the publication-to-observation latency to one slot
/// (the same bound the existing dist-inbox / signal-wakeup drains accept).
///
/// At **N=1** this cell is published *and* read by the same scheduler that runs
/// the halt, and that scheduler's existing `pending_halt -> halt_drain` path
/// already armed the drain before the poll runs -- so the poll is a strict
/// no-op and N=1 behaviour is byte-identical. The cell becomes load-bearing
/// only at the R6 N>1 flip, where sibling schedulers have no local
/// `pending_halt` and learn of the halt solely through this poll.
pub struct SharedHaltCell(AtomicI64);

impl SharedHaltCell {
    /// The "no halt requested" sentinel. `i64::MIN` is outside the `i32` code
    /// range, so it can never collide with a real halt code.
    const UNSET: i64 = i64::MIN;

    pub fn new() -> Self {
        Self(AtomicI64::new(Self::UNSET))
    }

    /// Publish a halt code, first-writer-wins. Returns `true` if this call set
    /// the cell (it was previously unset), `false` if a halt was already
    /// pending (the earlier code stands -- OTP's first-`init:stop`-wins).
    pub fn request(&self, code: i32) -> bool {
        self.0
            .compare_exchange(
                Self::UNSET,
                code as i64,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
    }

    /// Read the pending halt code, or `None` if no halt is pending.
    pub fn get(&self) -> Option<i32> {
        match self.0.load(Ordering::Relaxed) {
            Self::UNSET => None,
            code => Some(code as i32),
        }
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
/// the type and allows the tables to be shared across N scheduler threads via
/// `Arc<BifDispatch>` without any lock. This resolves sched-decomposition
/// Open Question 1 in favour of a peer struct (Chunk 1 of
/// `docs/design/scheduler-environment-decomposition.md`).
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
    /// ~126 kB of heap PER PROCESS on its first slot (the dominant per-process
    /// RSS component measured by `scripts/perf-spawn-rss.sh`).
    pub bif_table: Arc<BifTable>,

    /// Process-aware BIF dispatch table.
    ///
    /// Holds BIFs that need access to the `ProcessTable` at call time:
    /// `erlang:spawn/3`, `erlang:send/2`, `erlang:self/0`. Separate from
    /// `bif_table` because their function signature carries `&mut ProcessTable`
    /// which the pure `BifFn` type cannot accommodate.
    pub process_bif_table: ProcessBifTable,

    /// Higher-order `lists:*` BIF dispatch table (v0.4 A4).
    pub lists_ho_bif_table: ListsHoBifTable,

    /// Higher-order `maps:*` BIF dispatch table (v0.4 A4).
    pub maps_ho_bif_table: MapsHoBifTable,

    /// ETS BIF dispatch table (A5 fix-pass).
    ///
    /// Routes `ets:*` external calls (new, insert, lookup, ...) through the
    /// `EtsRegistry` at execution time. Shared read-only; each slot's
    /// `ProcessBifCtx` borrows from this.
    pub ets_bif_table: EtsBifTable,

    /// ETS higher-order BIF dispatch table (A5 fix-pass: ets:foldl/3, ets:foldr/3).
    pub ets_ho_bif_table: EtsHoBifTable,

    /// Higher-order `ssl:*` BIF dispatch table.
    ///
    /// Routes `ssl:filter_cipher_suites/2` through synchronous `apply_fun`.
    pub ssl_ho_bif_table: SslHoBifTable,
}

// ---------------------------------------------------------------------------
// Environment
// ---------------------------------------------------------------------------

/// VM environment: the subset of `Scheduler` state that should be shared
/// across schedulers once multi-scheduler is introduced.
///
/// At Phase 3 this is owned directly by `Scheduler`. At Phase 5 it becomes
/// `Arc<Environment>` (and the mutable interior fields gain `Mutex` /
/// `AtomicU64` / `AtomicCell` wrappers for safe concurrent access).
///
/// The `bifs` field holds all 7 frozen-after-build BIF dispatch tables behind
/// a single `Arc<BifDispatch>`, enabling future scheduler threads to share them
/// by `Arc::clone` with no locking (Chunk 1 of the multi-scheduler readiness
/// series; see `docs/design/scheduler-environment-decomposition.md`).
pub struct Environment {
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
    /// Behind `Arc` so future scheduler threads can share them by clone
    /// without locking. Access via `self.env.bifs.bif_table` etc.
    pub bifs: Arc<BifDispatch>,

    // -----------------------------------------------------------------------
    // Mutable VM-wide state
    // -----------------------------------------------------------------------
    /// Per-VM ETS registry (A5 fix-pass; Chunk 3 of sched-decomposition).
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
    /// Lock ordering (per `docs/design/scheduler-environment-decomposition.md`):
    ///   controllers → **ets_registry** → code_server → code_path → modules
    ///
    /// No lock is held across an ETS BIF dispatch call or across a fold
    /// snapshot; the read guard is dropped before re-entering the interpreter
    /// to eliminate any risk of re-entrant acquisition.
    ///
    /// Chunk 8: wrapped in `Arc` so the per-slot `ProcessBifCtx` holds an owned
    /// `Arc<RwLock<EtsRegistry>>` clone (a cheap `Arc::clone`, no borrow of the
    /// shared `Environment`). With `Environment` now `Arc<Environment>`, the
    /// `&Environment` reached through the outer `Arc` cannot hand out an
    /// `&'a RwLock` tied to a slot; the inner `Arc` clone is the share handle.
    pub ets_registry: Arc<RwLock<EtsRegistry>>,

    /// Per-Scheduler module + export view (Phase 1 of the dreamvm-sched
    /// god-object decomposition; see `docs/design/sched-decomposition.md`).
    ///
    /// Bundles the cross-module dispatch table (used by `CallExt` /
    /// `CallExtOnly` and by `register_module`) with the per-Scheduler
    /// `erlang:function_exported/3` answer-set.
    ///
    /// Wrapped in `RwLock` for `Arc<Environment>` readiness (Chunk 5 of
    /// `docs/design/scheduler-environment-decomposition.md`). The lock
    /// disciplines the OTP code-index reader-snapshot invariant: callers that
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
    /// Wrapped in `Mutex<CodeServer>` for `Arc<Environment>` readiness (Chunk 4
    /// of `docs/design/scheduler-environment-decomposition.md`). Load/purge
    /// operations are serialised VM-wide, matching OTP's code-change model where
    /// code loading is a global staging operation (`code_ix.h`). The mutex is
    /// held only for the duration of the operation (load, purge, finish_after_on_load),
    /// not for the full scheduler slot.
    ///
    /// Lock ordering (per the design doc):
    ///   controllers -> ets_registry -> **code_server** -> code_path -> modules
    ///
    /// Chunk 8: wrapped in `Arc` so the per-slot `ProcessBifCtx` holds an owned
    /// `Arc<Mutex<CodeServer>>` clone instead of an `&'a Mutex` borrow.
    pub code_server: Arc<Mutex<CodeServer>>,

    /// The ordered list of `ebin` directories searched for `<module>.beam`.
    ///
    /// Wrapped in `RwLock<CodePath>` for `Arc<Environment>` readiness (Chunk 4
    /// of `docs/design/scheduler-environment-decomposition.md`). Reads are
    /// frequent (every on-demand load resolution); writes are rare (only
    /// `code:add_path*/1` and boot-time `set_path`). A `RwLock` gives
    /// lock-free concurrent reads once multi-scheduler is active.
    ///
    /// Lock ordering (per the design doc):
    ///   controllers -> ets_registry -> code_server -> **code_path** -> modules
    ///
    /// Chunk 8: wrapped in `Arc` so the per-slot `ProcessBifCtx` holds an owned
    /// `Arc<RwLock<CodePath>>` clone instead of an `&'a RwLock` borrow.
    pub code_path: Arc<RwLock<CodePath>>,

    /// Per-VM persistent-term store (Chain S Phase 1).
    pub persistent_term_table: Arc<PtTable>,

    /// Process defaults changed by `erlang:system_flag/2` in this VM.
    ///
    /// Process-table shards and [`VmRegistries`] hold clones of this exact
    /// `Arc`, joining spawn-time application with stacktrace construction.
    pub spawn_defaults: Arc<SpawnDefaultsStore>,

    /// Per-VM diagnostics and strict posture for linked native imports.
    ///
    /// The registration inventory is immutable process-wide data; validation
    /// results depend on this VM's loaded modules and therefore live here.
    pub native_imports: Arc<NativeImportState>,

    /// Per-VM lifecycle + trace registries (task #39 -- Phase 1.5).
    ///
    /// Holds the cookie store, `is_alive` override, live-node atom, and
    /// trace pattern registry that previously lived as process-wide
    /// `OnceLock` statics in `dreamvm_bif_erlang::{lifecycle, trace}`.
    /// The Scheduler installs this Arc into the per-thread
    /// `vm_registries::CURRENT_VM` slot around every dispatch step so
    /// BIFs that previously read the static globals now route through
    /// the VM-local state.
    pub vm_registries: Arc<VmRegistries>,

    /// Per-VM structured logging backend. The same handle is attached to
    /// `vm_registries.services`, allowing synchronous BIFs to resolve it from
    /// the existing current-VM context without another thread-local source.
    pub logging_backend: Arc<dreamvm_logging::Backend>,

    /// Per-VM socket-delivery registry (task #39e -- Phase 2).
    ///
    /// Holds the active-mode socket registration table that previously lived
    /// as `dreamvm_resources::socket_delivery::REGISTRY`, a process-wide
    /// `OnceLock<Mutex<_>>`. The Scheduler installs this `Arc` into the
    /// per-thread `socket_delivery::CURRENT_REGISTRY` slot around every
    /// dispatch step, mirroring the `VmRegistries` discipline.
    pub socket_delivery_registry: Arc<SocketDeliveryRegistry>,

    /// Per-VM owner-down registry for NIF resources (NIF-3).
    ///
    /// Maps an owning pid to the `OnOwnerDown` resources it created (as `Weak`
    /// handles). The Scheduler installs this `Arc` into the per-thread
    /// `resource_registry::CURRENT_REGISTRY` slot around every dispatch step
    /// (so resource creation in a BIF body registers here) and fires a dying
    /// process's hooks from it during the exit sweep -- the generic analog of
    /// `close_owned_sockets_for_owner`. Same per-VM install discipline as
    /// `socket_delivery_registry`.
    pub resource_owner_registry: Arc<ResourceOwnerRegistry>,

    /// Per-VM `prim_inet:async_accept/2` completion inbox.
    ///
    /// Holds the `{inet_async, ...}` (and `prim_tty` `enif_select`) completion
    /// buffer that previously lived as a process-wide `OnceLock<Mutex<Vec>>`
    /// in `dreamvm_resources::inet_async_inbox`. The Scheduler installs this
    /// `Arc` into the per-thread `inet_async_inbox::CURRENT_INBOX` slot around
    /// every dispatch step, mirroring the `socket_delivery_registry`
    /// discipline. Lifting it per-VM stops two Schedulers sharing one process
    /// from stealing each other's like-numbered-pid completions (the
    /// intermittent `{error, closed}` the eldap / ftp lanes hit under parallel
    /// cargo-test threads).
    pub inet_async_inbox: Arc<InetAsyncInbox>,

    /// Live UDP resources owned by this VM.
    pub udp_registry: Arc<dreamvm_bif_inet::UdpRegistry>,

    /// Live TCP listener and socket resources owned by this VM.
    pub tcp_registry: Arc<dreamvm_bif_inet::TcpRegistry>,

    /// Live modern `socket` resources owned by this VM.
    pub prim_socket_registry: Arc<dreamvm_bif_inet::PrimSocketRegistry>,

    /// Live TLS resources and client session state owned by this VM.
    pub tls_registry: Arc<dreamvm_bif_ssl::TlsRegistry>,

    /// The parsed command-line flags `init:get_argument/1` reads back.
    ///
    /// Defaults to empty. The CLI calls `Scheduler::set_init_args` after
    /// it parses the `--vm-args` file and any inline `-flag value` tokens.
    ///
    /// Wrapped in `RwLock<Arc<InitArgs>>` for `Arc<Environment>` readiness
    /// (Chunk 2 + Chunk 7 of `docs/design/scheduler-environment-decomposition.md`).
    /// Written once at boot before BEAM code runs. At slot entry the scheduler
    /// takes a **brief** read lock, clones the `Arc<InitArgs>`, and drops the
    /// lock -- the slot's `ProcessBifCtx` holds the `Arc` snapshot for the rest
    /// of the slot without holding any lock (Chunk 7 per-op discipline: no
    /// slot-long Environment borrow).
    ///
    /// `RwLock<Arc<T>>` (not `ArcSwap`) per design doc Open Question 1:
    /// dependency-free unless a slot-entry microbenchmark shows the read lock
    /// matters.
    pub init_args: RwLock<Arc<dreamvm_interp::InitArgs>>,

    /// Interactive boot-completion state shared by this VM's schedulers.
    ///
    /// Fresh VMs start disarmed. The interactive CLI explicitly arms its
    /// scheduler's handle; each process slot carries the same handle into the
    /// `init:notify_when_started/1` intercept.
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
    /// `AtomicBootMode` for `Arc<Environment>` readiness (Chunk 2).
    /// Load/store use `Ordering::Relaxed`; see `AtomicBootMode` doc.
    pub boot_mode: AtomicBootMode,

    /// Distribution buffer busy limit in bytes, from `+zdbbl`.
    ///
    /// Threaded into `ProcessBifCtx::scheduler_info` each slot so
    /// `erlang:system_info(dist_buf_busy_limit)` returns the configured value.
    /// Default: 1 048 576 (OTP's `ERTS_DE_BUSY_LIMIT`, dist.h:213).
    ///
    /// `AtomicU64` for `Arc<Environment>` readiness (Chunk 2). Load/store
    /// use `Ordering::Relaxed`; see module-level doc for ordering rationale.
    pub dist_buf_busy_limit: AtomicU64,

    /// DREAM-only mailbox hard cap (`[resilience] max_message_queue_len`).
    ///
    /// `0` (the default) means OFF / unbounded: the mailbox path is byte-for-
    /// byte C BEAM, so a conforming program observes BEAM semantics unchanged.
    /// A non-zero `N` arms the additive cap: a process whose mailbox length
    /// reaches `N` is terminated with `{message_queue_overflow, N}` at its next
    /// scheduler slot boundary (the O3-colocated check in `run_loop`). Messages
    /// are never dropped or reordered.
    ///
    /// VM-wide rather than per-process: there is no per-process override in
    /// v0.6 scope (deferred in the design -- a `process_flag` C BEAM rejects
    /// with `badarg` would be non-additive), so a per-process field that every
    /// process shares unchanged would be a costume. The single-tenant
    /// operator sets one policy; this atomic is its single source of truth.
    ///
    /// `AtomicU64` for `Arc<Environment>` readiness; `Ordering::Relaxed` per
    /// the module-level rationale. See `docs/design/mailbox-oom-resilience.md`.
    pub max_message_queue_len: AtomicU64,

    /// DREAM-only off-heap (in-transit) signal-queue hard cap (M5; the
    /// `max_message_queue_len` sibling for the outer signal queue).
    ///
    /// `0` (the default) means OFF / unbounded: the signal-queue path is
    /// byte-for-byte C BEAM. OTP places NO length bound on the in-transit
    /// signal queue (`sig_inq` is an unbounded linked list; `erl_message.h`
    /// `ErtsSignalInQueue` carries no length field, and `erl_proc_sig_queue.c`
    /// never rejects an enqueue), so this is an additive DREAM correctness
    /// bound, not an OTP-mirrored one.
    ///
    /// A non-zero `N` arms the cap: a process whose typed signal queue
    /// (`Process::signal_queue` -- the not-yet-folded Exit / Down / Monitor /
    /// Link / Unlink signals) reaches `N` is terminated with
    /// `{signal_queue_overflow, N}` at its next scheduler slot boundary (the
    /// M3-colocated check in `run_loop`). Signals are never dropped or
    /// reordered: the whole queue is reclaimed as part of teardown. Every
    /// signal push that targets a parked process wakes it (Waiting -> Runnable),
    /// so a flooded target always gets a slot for the check to fire.
    ///
    /// VM-wide rather than per-process for the same reason as
    /// [`Self::max_message_queue_len`]: the single-tenant operator sets one
    /// policy; a per-process field every process shares unchanged would be a
    /// costume. `AtomicU64` for `Arc<Environment>` readiness; `Relaxed` per the
    /// module-level rationale.
    pub max_signal_queue_len: AtomicU64,

    /// VM-global halt trigger (multi-scheduler R5 / decomposition H7).
    ///
    /// Set by whichever scheduler observes a halt request (`init:stop`,
    /// `init:reboot`, `erlang:halt`); polled by every scheduler at slot entry so
    /// a sibling's halt arms a drain on all of them. See [`SharedHaltCell`].
    /// N=1 byte-identical: the publishing scheduler already armed its own drain
    /// via the existing `pending_halt` path before its poll runs, so the poll
    /// is a no-op until N>1.
    pub halt_cell: SharedHaltCell,

    /// Runtime BEAM-scheduler count (`+S`), the single source of truth for
    /// `erlang:system_info(schedulers / schedulers_online)` (multi-scheduler
    /// R5). Each slot copies this into `ProcessBifCtx::scheduler_info` so the
    /// `system_info` reader returns the live value rather than a literal. At
    /// v0.6 R5 this is fixed at 1; the R6 N>1 flip sets it once here when
    /// spawning N scheduler threads, and every `system_info` reply follows.
    ///
    /// `AtomicU32` for `Arc<Environment>` readiness; `Relaxed` load/store --
    /// the count is set once at boot before BEAM code runs and never races a
    /// reader after that.
    pub scheduler_count: AtomicU32,

    /// Post-migration `pid -> home-scheduler-index` override directory
    /// (multi-scheduler M1, the "sharded override" ADR 0014 reserved).
    ///
    /// R6's home resolver is the pure function `pid.id() % N`. Once a process
    /// migrates off its spawn scheduler it no longer lives where that function
    /// says, so the resolver consults this directory after the pure function:
    /// `home_of(pid) = override.get(pid).unwrap_or(pid.id() % N)`.
    ///
    /// The map is the one piece of state the N schedulers coordinate on for
    /// migration, so it is `Arc`-shared via the `Environment` (the same place the
    /// halt cell and scheduler count live). It is **empty until the first
    /// migration**: at N=1 nothing migrates, so no entry is ever written, the
    /// `is_empty()` fast-path guard is always true, and the resolver is
    /// byte-identical to R6's pure function. See
    /// [`dreamvm_resources::cross_sched::MigrationOverride`].
    pub migration_override: Arc<MigrationOverride>,

    /// Total cross-table migrations applied across the VM's lifetime
    /// (multi-scheduler M2). Incremented once per `Migrate` handoff a thief
    /// installs (`install_migration`). The fairness oracle (M4) asserts this stays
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
    /// Borrow the atom table shared between the Scheduler and ProcessTable.
    ///
    /// Same accessor shape as `Scheduler::atom_table`; tests and helpers
    /// that hold an `&Environment` (e.g. via `sched.env`) use this without
    /// having to reach into the `Arc<AtomTable>` field directly.
    pub fn atom_table(&self) -> &AtomTable {
        &self.atom_table
    }

    /// Construct the VM environment from its constituent parts.
    ///
    /// Called once from `Scheduler::build`. The atom table, BIF tables, and
    /// registries are all pre-built by the caller; this just bundles them
    /// together under the `Environment` seam.
    pub fn new(
        atom_table: Arc<AtomTable>,
        bif_table: BifTable,
        dispatch_table: Arc<
            std::collections::HashMap<dreamvm_term::AtomIndex, Arc<dreamvm_ir::DreamModule>>,
        >,
        export_registry: Arc<ExportRegistry>,
        ets_registry: EtsRegistry,
        vm_registries: Arc<VmRegistries>,
        logging_backend: Arc<dreamvm_logging::Backend>,
    ) -> Self {
        // Process-aware BIFs: `ProcessBifTable::new` collects the entire
        // `ProcessBifRegistration` inventory linked into this binary -- both
        // `dreamvm-bif-erlang`'s `erlang:*` surface and `dreamvm-bif-ssl`'s
        // `ssl:controlling_process/2` (which needs `&mut ProcessTable` for the
        // mailbox-flush owner-handover). No manual per-crate aggregation: the
        // old `extend_from(dreamvm_bif_ssl::PROCESS_BIF_REGISTRY)` step is gone
        // now that both crates submit against the shared inventory. `-inet` and
        // `-pg` have no process-aware BIFs (inet's `controlling_process/2` is a
        // stateless `BifFn`; pg dispatches through its own async path).
        let process_bif_table = ProcessBifTable::new();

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

        Self {
            atom_table,
            bifs,
            ets_registry: Arc::new(RwLock::new(ets_registry)),
            modules: RwLock::new(ModuleRegistry::new(dispatch_table, export_registry)),
            module_generation: AtomicU64::new(0),
            code_load_epoch: Arc::new(dreamvm_interp::CodeLoadEpoch::new()),
            code_server: Arc::new(Mutex::new(CodeServer::new())),
            code_path: Arc::new(RwLock::new(CodePath::new())),
            persistent_term_table: Arc::new(PtTable::new()),
            spawn_defaults: Arc::clone(&vm_registries.spawn_defaults),
            native_imports: Arc::new(NativeImportState::from_env()),
            vm_registries,
            logging_backend,
            socket_delivery_registry: Arc::new(SocketDeliveryRegistry::new()),
            resource_owner_registry: Arc::new(ResourceOwnerRegistry::new()),
            inet_async_inbox: Arc::new(InetAsyncInbox::new()),
            udp_registry: Arc::new(dreamvm_bif_inet::UdpRegistry::new()),
            tcp_registry: Arc::new(dreamvm_bif_inet::TcpRegistry::new()),
            prim_socket_registry: Arc::new(dreamvm_bif_inet::PrimSocketRegistry::new()),
            tls_registry: Arc::new(dreamvm_bif_ssl::TlsRegistry::new()),
            init_args: RwLock::new(Arc::new(dreamvm_interp::InitArgs::new())),
            init_started_gate: Arc::new(dreamvm_interp::InitStartedGate::new()),
            init_args_generation: AtomicU64::new(0),
            boot_mode: AtomicBootMode::new(BootMode::Interactive),
            dist_buf_busy_limit: AtomicU64::new(1_048_576),
            max_message_queue_len: AtomicU64::new(0),
            max_signal_queue_len: AtomicU64::new(0),
            halt_cell: SharedHaltCell::new(),
            // R5: single-scheduler at v0.6. The R6 flip sets this to `+S`.
            scheduler_count: AtomicU32::new(1),
            // M1: empty until the first cross-table migration registers an entry.
            // At N=1 it stays empty forever -- the byte-identical fast path.
            migration_override: Arc::new(MigrationOverride::new()),
            // M2: 0 until the first steal-on-idle migration installs.
            migration_count: AtomicU64::new(0),
            // No scheduler is active until one picks up work under an attached
            // profiler; stays 0 whenever no profiler is attached.
            active_scheduler_count: AtomicU32::new(0),
        }
    }
}

// ---------------------------------------------------------------------------
// Send + Sync gate (Chunk 8)
// ---------------------------------------------------------------------------

/// Compile-time proof that `Environment` is `Send + Sync`, the precondition for
/// wrapping it in `Arc<Environment>` and sharing it across scheduler threads
/// (Chunk 8 of `docs/design/scheduler-environment-decomposition.md`).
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
    use super::SharedHaltCell;

    #[test]
    fn halt_cell_starts_unset() {
        let cell = SharedHaltCell::new();
        assert_eq!(cell.get(), None, "a fresh halt cell must report no halt");
    }

    #[test]
    fn halt_cell_request_publishes_code() {
        let cell = SharedHaltCell::new();
        assert!(cell.request(0), "the first request must win");
        assert_eq!(cell.get(), Some(0), "exit code 0 must be readable");
    }

    #[test]
    fn halt_cell_first_writer_wins() {
        // OTP's init consumes one `{stop, _}`; a later request lands in a dead
        // mailbox and the earlier code stands. The cell mirrors that: the first
        // `request` wins, a second returns `false` and leaves the code intact.
        let cell = SharedHaltCell::new();
        assert!(cell.request(7), "first request wins");
        assert!(!cell.request(42), "second request must NOT overwrite");
        assert_eq!(cell.get(), Some(7), "the first code stands");
    }

    #[test]
    fn halt_cell_roundtrips_reboot_sentinel() {
        // `-1` is the reboot code -- a valid negative `i32`, NOT the unset
        // sentinel (`i64::MIN`). It must round-trip as `Some(-1)`, proving the
        // sentinel choice does not collide with a real code.
        let cell = SharedHaltCell::new();
        assert!(cell.request(-1), "reboot request wins");
        assert_eq!(
            cell.get(),
            Some(-1),
            "reboot (-1) must not be mistaken for the unset sentinel"
        );
    }

    #[test]
    fn halt_cell_roundtrips_extreme_codes() {
        // The full i32 range is a valid code; none may collide with the
        // i64::MIN unset sentinel.
        for code in [i32::MIN, i32::MIN + 1, -2, 0, 255, i32::MAX] {
            let cell = SharedHaltCell::new();
            assert!(
                cell.request(code),
                "request({code}) must win on a fresh cell"
            );
            assert_eq!(cell.get(), Some(code), "code {code} must round-trip");
        }
    }
}
