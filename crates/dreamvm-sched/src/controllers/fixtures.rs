//! Embedded `.beam` boot fixtures + `OnceLock` parse caches.
//!
//! The five DREAM-shipped modules that every `Scheduler` preloads at
//! construction time:
//!
//! - `dreamvm_app_master` -- application-master boot protocol bridge.
//! - `dreamvm_boot_driver` -- boot-script driver (`BootExecutor::run` spawns
//!   this on a stable long-lived process with `trap_exit = true`, mirroring
//!   OTP `init.erl::do_boot/2`).
//! - `dreamvm_log_handler` -- DREAM OTP logger handler.
//! - `dreamvm_user_io` -- lightweight io_server for `user` + `standard_error`.
//! - `dreamvm_dist_ac` -- distributed-application controller skeleton.
//! - `dreamvm_net_kernel` -- net_kernel surrogate for `net_adm:ping/1` + `is_auth`.
//!
//! # Parse cache
//!
//! `Scheduler::new` is called repeatedly across the test suite (every
//! `Vm::run_scheduled` builds a fresh `Scheduler`), and BEAM binary decoding
//! is the dominant construction cost.  Each fixture's `ModuleRepr` is cached
//! in its own `OnceLock<Arc<ModuleRepr>>`; concurrent `Scheduler::new` calls
//! never serialise on a shared lock.  The lowering step still runs
//! per-`Scheduler` because it embeds the caller's `atom_table` + `bif_table`
//! references in the resulting `DreamModule`.
//!
//! See `docs/design/sched-decomposition.md` Phase 2.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifTable, ExportRegistry};
use dreamvm_ir::DreamModule;
use dreamvm_term::AtomIndex;

use crate::run_loop::helpers::SchedAtomLowerer;

// ---------------------------------------------------------------------------
// Embedded fixture bytes
// ---------------------------------------------------------------------------

/// DREAM-shipped boot-script driver (`dreamvm_boot_driver.beam`).
///
/// Pre-registered by `Scheduler::new` so `BootExecutor::run` can always
/// find it regardless of the configured code path. Moved here from
/// `dreamvm-application` on ADR 0012 (Rust-AC sunset).
pub const BOOT_DRIVER_BEAM: &[u8] = include_bytes!("../../fixtures/dreamvm_boot_driver.beam");

/// DREAM-shipped application-master boot protocol (`dreamvm_app_master.beam`).
///
/// Pre-registered by `Scheduler::new`. The `dreamvm_app_master` BEAM module
/// is the callback bridge used by the Rust-AC's `start_application` redirect.
/// It is still pre-loaded so that any residual reference to it (e.g. in a
/// loaded `.beam` from the OTP path that calls `whereis(dreamvm_app_master)`)
/// does not produce `undef`. Moved here from `dreamvm-application` on ADR
/// 0012 (Rust-AC sunset).
pub const APP_MASTER_BEAM: &[u8] = include_bytes!("../../fixtures/dreamvm_app_master.beam");

/// DREAM-shipped lightweight io_server for `user` + `standard_error`
/// (`dreamvm_user_io.beam`).
///
/// Pre-registered by `Scheduler::new` (the module). The daemon boot calls
/// `dreamvm_user_io:ensure_kernel_io/0`
/// (`daemon_cmd.rs::register_kernel_io_processes`) for the `-noinput`/
/// `-noshell` compat modes, which spawns + registers a server under
/// `standard_error` (output routed to host stderr) and, when no `user` is yet
/// registered, under `user` (output to host stdout). The result:
/// `whereis(standard_error)` + `whereis(user)` return live pids after boot --
/// so `erl_compile`'s `group_leader(whereis(standard_error), self())` and
/// every `io:format/2` route correctly without the full OTP `user_drv` +
/// `group` + `prim_tty` stack (which DREAM does not implement: OTP's real
/// `standard_error` kernel_sup child dies on the `prim_tty` NIF load --
/// see `docs/process/user-drv-remsh-investigation.md` Phase A and
/// `docs/design/compat-binary-tree.md` CB-1).
pub const USER_IO_BEAM: &[u8] = include_bytes!("../../fixtures/dreamvm_user_io.beam");

/// DREAM-shipped distributed-application controller skeleton
/// (`dreamvm_dist_ac.beam`).
///
/// Pre-registered by `Scheduler::new` so that boot scripts can start it as a
/// `kernelProcess(dist_ac, dreamvm_dist_ac, start_link, [])` directive without
/// requiring it to be on the configured code path.  The module registers under
/// the `dist_ac` name (matching the OTP registered name) so that
/// `application_controller` can reach it via `whereis(dist_ac)`.
///
/// OTP reference: `lib/kernel/src/dist_ac.erl` -- start_link/0 (line 108),
/// init/1 (line 199), handle_info({nodedown, Node}, ...) (line 621).
pub const DIST_AC_BEAM: &[u8] = include_bytes!("../../fixtures/dreamvm_dist_ac.beam");

/// DREAM-shipped `net_kernel` surrogate (`dreamvm_net_kernel.beam`).
///
/// Pre-registered by `Scheduler::new`. The daemon boot starts it as a
/// `KernelProcess` (registered under `net_kernel`) when the node runs
/// distributed, so that `net_adm:ping/1` gets a `yes` reply from the
/// registered `net_kernel` process on this node (OTP `net_adm.erl:101`
/// sends `{is_auth, CallerNode}` to `{net_kernel, PeerNode}` and expects
/// `yes` -- matching `net_kernel.erl:1229`).
///
/// DREAM withholds `-name`/`-sname` from `init` args so OTP's own
/// `net_kernel` gen_server never starts (it would try `prim_inet`-backed
/// TCP dist, which DREAM stubs out). This shim fills the `is_auth` gap.
pub const NET_KERNEL_BEAM: &[u8] = include_bytes!("../../fixtures/dreamvm_net_kernel.beam");

// ---------------------------------------------------------------------------
// Per-fixture parse caches (OnceLock<Arc<ModuleRepr>>)
//
// Parsing is a pure function of the embedded bytes.  Each fixture has its
// own `OnceLock` so concurrent `Scheduler::new` calls never serialise on a
// shared lock: the first caller for a given fixture pays the parse cost;
// every subsequent caller gets the cached `Arc` with a single atomic load.
// The lowering step still runs per-`Scheduler` because it folds in the
// caller's `atom_table` + `bif_table` references.
// ---------------------------------------------------------------------------

static APP_MASTER_REPR: OnceLock<Arc<dreamvm_loader::ModuleRepr>> = OnceLock::new();
static BOOT_DRIVER_REPR: OnceLock<Arc<dreamvm_loader::ModuleRepr>> = OnceLock::new();
static DREAM_LOG_HANDLER_REPR: OnceLock<Arc<dreamvm_loader::ModuleRepr>> = OnceLock::new();
static USER_IO_REPR: OnceLock<Arc<dreamvm_loader::ModuleRepr>> = OnceLock::new();
static DIST_AC_REPR: OnceLock<Arc<dreamvm_loader::ModuleRepr>> = OnceLock::new();
static NET_KERNEL_REPR: OnceLock<Arc<dreamvm_loader::ModuleRepr>> = OnceLock::new();

fn app_master_repr() -> Arc<dreamvm_loader::ModuleRepr> {
    Arc::clone(APP_MASTER_REPR.get_or_init(|| {
        Arc::new(
            dreamvm_loader::parse_beam(APP_MASTER_BEAM)
                .expect("dreamvm_app_master.beam: committed fixture failed to parse"),
        )
    }))
}

fn boot_driver_repr() -> Arc<dreamvm_loader::ModuleRepr> {
    Arc::clone(BOOT_DRIVER_REPR.get_or_init(|| {
        Arc::new(
            dreamvm_loader::parse_beam(BOOT_DRIVER_BEAM)
                .expect("dreamvm_boot_driver.beam: committed fixture failed to parse"),
        )
    }))
}

fn dist_ac_repr() -> Arc<dreamvm_loader::ModuleRepr> {
    Arc::clone(DIST_AC_REPR.get_or_init(|| {
        Arc::new(
            dreamvm_loader::parse_beam(DIST_AC_BEAM)
                .expect("dreamvm_dist_ac.beam: committed fixture failed to parse"),
        )
    }))
}

pub(crate) fn net_kernel_repr() -> Arc<dreamvm_loader::ModuleRepr> {
    Arc::clone(NET_KERNEL_REPR.get_or_init(|| {
        Arc::new(
            dreamvm_loader::parse_beam(NET_KERNEL_BEAM)
                .expect("dreamvm_net_kernel.beam: committed fixture failed to parse"),
        )
    }))
}

fn dreamvm_log_handler_repr() -> Arc<dreamvm_loader::ModuleRepr> {
    Arc::clone(DREAM_LOG_HANDLER_REPR.get_or_init(|| {
        Arc::new(
            dreamvm_loader::parse_beam(dreamvm_logging::DREAMVM_LOG_HANDLER_BEAM)
                .expect("dreamvm_log_handler.beam: committed fixture failed to parse"),
        )
    }))
}

fn user_io_repr() -> Arc<dreamvm_loader::ModuleRepr> {
    Arc::clone(USER_IO_REPR.get_or_init(|| {
        Arc::new(
            dreamvm_loader::parse_beam(USER_IO_BEAM)
                .expect("dreamvm_user_io.beam: committed fixture failed to parse"),
        )
    }))
}

/// Lower + register every DREAM-shipped boot fixture into a fresh module table.
///
/// Called once by [`crate::Scheduler`]'s `build` constructor; an error is an
/// unrecoverable wiring fault (the workspace shipped a broken `.beam` -- bytes
/// are embedded via `include_bytes!` against committed files, so a parse/lower
/// failure means the committed fixture is corrupt). Fail-fast keeps the
/// invariant loud: every `Scheduler` either has every embedded module ready,
/// or it never constructed at all.
///
/// **Parse cache.** `Scheduler::new` is called repeatedly across the test
/// suite (every `Vm::run_scheduled` builds a fresh Scheduler), and BEAM
/// binary decoding (atom-table / literal / chunk parsing) is the dominant
/// cost of preload. Each fixture's `ModuleRepr` is cached in its own
/// `OnceLock<Arc<ModuleRepr>>`; concurrent `Scheduler::new` calls never
/// serialise. The lowering step still runs per-Scheduler because it embeds
/// the caller's `atom_table` + `bif_table` references in the resulting
/// `DreamModule`.
pub fn preload_dream_fixtures(
    atom_table: &AtomTable,
    bif_table: &BifTable,
    export_registry: &ExportRegistry,
) -> Arc<HashMap<AtomIndex, Arc<DreamModule>>> {
    preload_embedded_modules(
        &[
            ("dreamvm_app_master", app_master_repr()),
            ("dreamvm_boot_driver", boot_driver_repr()),
            // The DREAM OTP logger handler: `dreamvm_log_handler:log/2` is
            // called by `logger_backend` for every event that passes the
            // handler-chain filters. Preloaded so it is available immediately
            // after `logger_server` starts (before any `ensure_all_started`).
            ("dreamvm_log_handler", dreamvm_log_handler_repr()),
            // Lightweight io_server for `user` (stdout) + `standard_error`
            // (stderr). The daemon boot calls `dreamvm_user_io:
            // ensure_kernel_io/0` to register both names for the compat
            // tools (`erlc`/`escript`/Elixir IO). See Phase A in
            // `docs/process/user-drv-remsh-investigation.md` and
            // `docs/design/compat-binary-tree.md` CB-1.
            ("dreamvm_user_io", user_io_repr()),
            // The distributed-application controller skeleton. Registered as
            // `dreamvm_dist_ac` so boot scripts can start it; it self-
            // registers under `dist_ac` (the OTP name) on start_link.
            ("dreamvm_dist_ac", dist_ac_repr()),
            // The net_kernel surrogate. Registered as `dreamvm_net_kernel` so
            // the daemon boot can start it as a KernelProcess under the name
            // `net_kernel`, letting `net_adm:ping/1` get `yes` for `is_auth`.
            ("dreamvm_net_kernel", net_kernel_repr()),
        ],
        atom_table,
        bif_table,
        export_registry,
    )
}

fn preload_embedded_modules(
    modules: &[(&'static str, Arc<dreamvm_loader::ModuleRepr>)],
    atom_table: &AtomTable,
    bif_table: &BifTable,
    export_registry: &ExportRegistry,
) -> Arc<HashMap<AtomIndex, Arc<DreamModule>>> {
    let mut map: HashMap<AtomIndex, Arc<DreamModule>> = HashMap::new();
    for (label, repr) in modules {
        let module = dreamvm_ir::lower(repr, &SchedAtomLowerer(atom_table), bif_table)
            .unwrap_or_else(|e| panic!("{label}.beam: committed fixture failed to lower: {e:?}"));
        let name_idx = atom_table
            .intern(repr.name.as_str())
            .unwrap_or_else(|_| panic!("atom table cap exceeded interning {label}"));
        // Register exports so `erlang:function_exported/3` returns `true`
        // for functions in preloaded user modules (e.g. `dreamvm_log_handler:log/2`),
        // and the full function set so `trace_pattern({M,'_','_'}, ...)` can
        // enumerate the match count.
        {
            let mod_name = module.name.atom().as_str();
            let exports: Vec<(&str, u32)> = module
                .metadata
                .exports
                .iter()
                .map(|(f, a): &(AtomIndex, u32)| (f.atom().as_str(), *a))
                .collect();
            export_registry.register_module_exports(mod_name, &exports);
            let functions: Vec<(&str, u32)> = module
                .functions
                .iter()
                .map(|f| (f.name.atom().as_str(), f.arity))
                .collect();
            export_registry.register_module_functions_str(mod_name, &functions);
        }
        map.insert(name_idx, Arc::new(module));
    }
    Arc::new(map)
}
