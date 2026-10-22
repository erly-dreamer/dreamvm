//! Embedded `.beam` boot fixtures + `OnceLock` parse caches.
//!
//! The DREAM-shipped modules that every `Scheduler` preloads at
//! construction time:
//!
//! - `dreamvm_boot_driver` -- boot-script driver (`BootExecutor::run` spawns
//!   this on a stable long-lived process with `trap_exit = true`, mirroring
//!   OTP `init.erl::do_boot/2`).
//! - `dreamvm_native_apply`: original-pid native apply tail-call entry.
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
//! never serialise on a shared lock. Lowering stays VM-free; destination atom
//! and literal activation happens later through the primary scheduler.
//!
//! The fixtures live with the OTP controllers they support.

use std::sync::{Arc, OnceLock};

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::DreamModule;

// ---------------------------------------------------------------------------
// Embedded fixture bytes
// ---------------------------------------------------------------------------

/// DREAM-shipped boot-script driver (`dreamvm_boot_driver.beam`).
///
/// Pre-registered by `Scheduler::new` so `BootExecutor::run` can always
/// find it regardless of the configured code path.
pub const BOOT_DRIVER_BEAM: &[u8] = include_bytes!("../../fixtures/dreamvm_boot_driver.beam");

/// DREAM-shipped lightweight io_server for `user` + `standard_error`
/// (`dreamvm_user_io.beam`).
///
/// Pre-registered by `Scheduler::new` (the module). The daemon boot calls
/// `dreamvm_user_io:ensure_kernel_io/0`
/// (`daemon_cmd.rs::register_kernel_io_processes`) for the `-noinput`/
/// `-noshell` compat modes, which spawns + registers a server under
/// `standard_error` (output routed to host stderr) and, when no `user` is yet
/// registered, under `user` (output to host stdout). The result:
/// `whereis(standard_error)` + `whereis(user)` return live pids after boot,
/// so `erl_compile`'s `group_leader(whereis(standard_error), self())` and
/// every `io:format/2` route correctly without starting the interactive OTP
/// `user_drv` + `group` + `prim_tty` stack. Interactive commands use that
/// real stack separately.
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

static ERTS_INTERNAL_REPR: OnceLock<Arc<dreamvm_loader::ModuleRepr>> = OnceLock::new();
static NATIVE_APPLY_REPR: OnceLock<Arc<dreamvm_loader::ModuleRepr>> = OnceLock::new();
static BOOT_DRIVER_REPR: OnceLock<Arc<dreamvm_loader::ModuleRepr>> = OnceLock::new();
static DREAM_LOG_HANDLER_REPR: OnceLock<Arc<dreamvm_loader::ModuleRepr>> = OnceLock::new();
static USER_IO_REPR: OnceLock<Arc<dreamvm_loader::ModuleRepr>> = OnceLock::new();
static DIST_AC_REPR: OnceLock<Arc<dreamvm_loader::ModuleRepr>> = OnceLock::new();
static NET_KERNEL_REPR: OnceLock<Arc<dreamvm_loader::ModuleRepr>> = OnceLock::new();

fn erts_internal_repr() -> &'static dreamvm_loader::ModuleRepr {
    ERTS_INTERNAL_REPR
        .get_or_init(|| {
            let mut module = dreamvm_loader::parse_beam(include_bytes!(
                "../../../dreamvm-test-fixtures/fixtures/otp/erts_internal.beam"
            ))
            .expect("pinned erts_internal.beam must parse");
            // The original ERTS preloaded source has no executable line origin.
            module.line_table = None;
            for function in &mut module.functions {
                for instruction in &mut function.instructions {
                    instruction.location = None;
                }
            }
            Arc::new(module)
        })
        .as_ref()
}

fn native_apply_repr() -> &'static dreamvm_loader::ModuleRepr {
    NATIVE_APPLY_REPR
        .get_or_init(|| {
            Arc::new(
                dreamvm_loader::parse_beam(include_bytes!(
                    "../../fixtures/dreamvm_native_apply.beam"
                ))
                .expect("dreamvm_native_apply.beam: committed fixture failed to parse"),
            )
        })
        .as_ref()
}

fn boot_driver_repr() -> &'static dreamvm_loader::ModuleRepr {
    BOOT_DRIVER_REPR
        .get_or_init(|| {
            Arc::new(
                dreamvm_loader::parse_beam(BOOT_DRIVER_BEAM)
                    .expect("dreamvm_boot_driver.beam: committed fixture failed to parse"),
            )
        })
        .as_ref()
}

fn dist_ac_repr() -> &'static dreamvm_loader::ModuleRepr {
    DIST_AC_REPR
        .get_or_init(|| {
            Arc::new(
                dreamvm_loader::parse_beam(DIST_AC_BEAM)
                    .expect("dreamvm_dist_ac.beam: committed fixture failed to parse"),
            )
        })
        .as_ref()
}

pub(crate) fn net_kernel_repr() -> &'static dreamvm_loader::ModuleRepr {
    NET_KERNEL_REPR
        .get_or_init(|| {
            Arc::new(
                dreamvm_loader::parse_beam(NET_KERNEL_BEAM)
                    .expect("dreamvm_net_kernel.beam: committed fixture failed to parse"),
            )
        })
        .as_ref()
}

fn dreamvm_log_handler_repr() -> &'static dreamvm_loader::ModuleRepr {
    DREAM_LOG_HANDLER_REPR
        .get_or_init(|| {
            Arc::new(
                dreamvm_loader::parse_beam(dreamvm_logging::DREAMVM_LOG_HANDLER_BEAM)
                    .expect("dreamvm_log_handler.beam: committed fixture failed to parse"),
            )
        })
        .as_ref()
}

fn user_io_repr() -> &'static dreamvm_loader::ModuleRepr {
    USER_IO_REPR
        .get_or_init(|| {
            Arc::new(
                dreamvm_loader::parse_beam(USER_IO_BEAM)
                    .expect("dreamvm_user_io.beam: committed fixture failed to parse"),
            )
        })
        .as_ref()
}

/// Lower every DREAM-shipped boot fixture into a portable module owner.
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
/// serialise. Lowering is VM-free; the primary scheduler activates the
/// resulting modules through its exact CodeServer claim and term lease before
/// publishing either the code-server generation or dispatch metadata.
pub fn preload_dream_fixtures(bif_table: &BifTable) -> Vec<Arc<DreamModule>> {
    preload_embedded_modules(
        &[
            // The real OTP await_result receive is required by canonical
            // foreign process_info even in a bare BEAM composition.
            ("erts_internal", erts_internal_repr()),
            ("dreamvm_boot_driver", boot_driver_repr()),
            // Real tail-call coordinates for original-pid native apply entry.
            ("dreamvm_native_apply", native_apply_repr()),
            // The DREAM OTP logger handler: `dreamvm_log_handler:log/2` is
            // called by `logger_backend` for every event that passes the
            // handler-chain filters. Preloaded so it is available immediately
            // after `logger_server` starts (before any `ensure_all_started`).
            ("dreamvm_log_handler", dreamvm_log_handler_repr()),
            // Lightweight io_server for `user` (stdout) + `standard_error`
            // (stderr). The daemon boot calls `dreamvm_user_io:
            // ensure_kernel_io/0` to register both names for the compat
            // tools (`erlc`/`escript`/Elixir IO). Interactive commands choose
            // the real OTP user_drv path instead.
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
        bif_table,
    )
}

fn preload_embedded_modules(
    modules: &[(&'static str, &'static dreamvm_loader::ModuleRepr)],
    bif_table: &BifTable,
) -> Vec<Arc<DreamModule>> {
    let mut lowered = Vec::with_capacity(modules.len());
    for (label, repr) in modules {
        let module = dreamvm_ir::lower(repr, bif_table)
            .unwrap_or_else(|e| panic!("{label}.beam: committed fixture failed to lower: {e:?}"));
        lowered.push(Arc::new(module));
    }
    lowered
}
