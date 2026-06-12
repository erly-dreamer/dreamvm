//! Per-VM `Environment` -- the shared state that all schedulers in a VM
//! instance will eventually reference via `Arc<Environment>`.
//!
//! At Phase 3 of the `dreamvm-sched` god-object decomposition, `Environment`
//! is owned directly by `Scheduler` (single-scheduler, no `Arc`). The
//! synchronisation primitives described in the design doc (`Mutex`, `AtomicU64`,
//! `AtomicCell`) are deferred to Phase 5 / multi-scheduler prep. Every field
//! is conceptually "VM-wide state that should be shared across schedulers" --
//! contrast with the fields that stay on `Scheduler` directly (run-loop state:
//! `pool`, `table`, `controllers`, `io`).
//!
//! See `docs/design/sched-decomposition.md` for the full decomposition plan.
//! See `docs/design/scheduler-environment-decomposition.md` for the
//! multi-scheduler readiness series (Chunk 1: `BifDispatch` peer struct).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::VmRegistries;
use dreamvm_bif_erlang::{BifTable, ExportRegistry, ProcessBifTable};
use dreamvm_bif_lists::HoBifTable as ListsHoBifTable;
use dreamvm_bif_maps::HoBifTable as MapsHoBifTable;
use dreamvm_bif_ssl::SslHoBifTable;
use dreamvm_code_server::{CodePath, CodeServer};
use dreamvm_config::BootMode;
use dreamvm_ets::{EtsBifTable, EtsHoBifTable, EtsRegistry};
use dreamvm_persistent_term::PersistentTermTable as PtTable;
use dreamvm_resources::async_bif::AsyncBifVmState;
use dreamvm_resources::socket_delivery::SocketDeliveryRegistry;

use crate::module_registry::ModuleRegistry;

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
    /// BIF dispatch table (shared; all processes on this scheduler use it).
    pub bif_table: BifTable,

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
    /// Per-VM ETS registry (A5 fix-pass).
    ///
    /// Owns all live ETS tables for this scheduler's VM. Each process slot's
    /// `ProcessBifCtx` receives a `&mut EtsRegistry` borrow.
    pub ets_registry: EtsRegistry,

    /// Per-Scheduler module + export view (Phase 1 of the dreamvm-sched
    /// god-object decomposition; see `docs/design/sched-decomposition.md`).
    ///
    /// Bundles the cross-module dispatch table (used by `CallExt` /
    /// `CallExtOnly` and by `register_module`) with the per-Scheduler
    /// `erlang:function_exported/3` answer-set. The `Arc<HashMap>`
    /// snapshot inside is cloned into each `ProcessBifCtx` slot so all
    /// processes on this scheduler share the same dispatch view.
    pub modules: ModuleRegistry,

    /// On-demand code loading: the runtime module registry + search path (D1b).
    ///
    /// When a cross-module dispatch misses (the interpreter returns
    /// `InterpError::ModuleNotLoaded`), `run_one` resolves the module on
    /// `code_path`, reads + parses + lowers the `.beam`, registers it in both
    /// `code_server` (the two-version registry, for purge/reload) AND
    /// `module_table` (the interpreter's dispatch table), then re-runs the slot.
    pub code_server: CodeServer,

    /// The ordered list of `ebin` directories searched for `<module>.beam`.
    pub code_path: CodePath,

    /// Per-VM persistent-term store (Chain S Phase 1).
    pub persistent_term_table: Arc<PtTable>,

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

    /// Per-VM socket-delivery registry (task #39e -- Phase 2).
    ///
    /// Holds the active-mode socket registration table that previously lived
    /// as `dreamvm_resources::socket_delivery::REGISTRY`, a process-wide
    /// `OnceLock<Mutex<_>>`. The Scheduler installs this `Arc` into the
    /// per-thread `socket_delivery::CURRENT_REGISTRY` slot around every
    /// dispatch step, mirroring the `VmRegistries` discipline.
    pub socket_delivery_registry: Arc<SocketDeliveryRegistry>,

    /// Per-VM async-BIF attribution state (task #39e -- Phase 2).
    ///
    /// Holds the current-slot pid used by socket/TLS BIFs (`tcp.rs`,
    /// `tls.rs`) to stamp newly-created resources with their owner via
    /// `async_bif::owning_pid_attribution`.
    pub async_bif_vm_state: Arc<AsyncBifVmState>,

    /// The parsed command-line flags `init:get_argument/1` reads back.
    ///
    /// Defaults to empty. The CLI calls `Scheduler::set_init_args` after
    /// it parses the `--vm-args` file and any inline `-flag value` tokens.
    pub init_args: dreamvm_interp::InitArgs,

    /// Code-loading mode (`-mode interactive | embedded`), from `VmConfig::boot.boot_mode`.
    ///
    /// `Interactive` (the default) enables on-demand loading.
    /// `Embedded` disables on-demand loading.
    pub boot_mode: BootMode,

    /// Distribution buffer busy limit in bytes, from `+zdbbl`.
    ///
    /// Threaded into `ProcessBifCtx::scheduler_info` each slot so
    /// `erlang:system_info(dist_buf_busy_limit)` returns the configured value.
    /// Default: 1 048 576 (OTP's `ERTS_DE_BUSY_LIMIT`, dist.h:213).
    pub dist_buf_busy_limit: u64,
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
    ) -> Self {
        let bifs = Arc::new(BifDispatch {
            bif_table,
            process_bif_table: ProcessBifTable::new(),
            lists_ho_bif_table: ListsHoBifTable::new(),
            maps_ho_bif_table: MapsHoBifTable::new(),
            ets_bif_table: EtsBifTable::new(),
            ets_ho_bif_table: EtsHoBifTable::new(),
            ssl_ho_bif_table: SslHoBifTable::new(),
        });
        Self {
            atom_table,
            bifs,
            ets_registry,
            modules: ModuleRegistry::new(dispatch_table, export_registry),
            code_server: CodeServer::new(),
            code_path: CodePath::new(),
            persistent_term_table: Arc::new(PtTable::new()),
            vm_registries: Arc::new(VmRegistries::new()),
            socket_delivery_registry: Arc::new(SocketDeliveryRegistry::new()),
            async_bif_vm_state: Arc::new(AsyncBifVmState::new()),
            init_args: dreamvm_interp::InitArgs::new(),
            boot_mode: BootMode::Interactive,
            dist_buf_busy_limit: 1_048_576,
        }
    }
}
