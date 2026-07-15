//! OTP-path boot-script executor (ADR 0011, v0.5 Phase 2 + Phase 3
//! architectural follow-up).
//!
//! Drives a parsed `.boot` instruction stream through the DREAM-shipped
//! `dreamvm_boot_driver` BEAM process -- the analogue of OTP
//! `init.erl::do_boot/2`. Each directive runs *inline* on the long-lived
//! driver process with `trap_exit = true`, matching OTP semantics:
//!
//! - **`self()`** is stable across the whole script (every apply observes
//!   the same driver pid where OTP would observe `init`'s pid).
//! - **`trap_exit`** is on for the duration of boot, so a linked-process
//!   abnormal exit during a directive becomes a `{'EXIT', ...}` message the
//!   driver can absorb rather than a death cascade through the executor.
//!
//! The driver implements the directive vocabulary:
//!
//! - `primLoad(mods)` -> `code:ensure_loaded/1` per module (intercepts into
//!   [`Scheduler::ensure_module_loaded`], reading + parsing + lowering the
//!   `.beam` off the runtime code path per ADR 0010).
//! - `kernelProcess(name, mfa)` -> `apply` the start MFA inline, extract the
//!   returned `{ok, Pid}` / `{ok, Pid, _}` / bare pid (OTP
//!   `init.erl::start_in_kernel/5`), then `register(name, Pid)`.
//! - `apply(mfa)` -> `apply` inline; the return value is discarded per OTP's
//!   `init.erl::eval_script` semantics.
//!
//! Once the `apply` directives have started `init`, the real OTP
//! `application_controller`, and the kernel/stdlib supervision tree, every
//! subsequent `application:start/1` is an ordinary interpreted call. DREAM
//! hosts the BEAM; it does not reimplement the controller (ADR 0011).
//!
//! ## Why a BEAM driver rather than a Rust walker
//!
//! The previous executor walked the script in Rust and spawned a fresh
//! process per `apply`/`kernelProcess` directive. That model diverged from
//! OTP in two observable ways: `self()` was different per directive, and
//! `trap_exit` was `false` in the apply'd MFA. The empirical Phase 3 loop
//! was on track to surface both as real failures (the moment an apply
//! linked to anything during boot). The driver here closes both at the
//! substrate level rather than per-iteration -- the directive vocabulary
//! is encoded as `dreamvm_boot_driver.erl` and `BootExecutor::run` simply
//! constructs a script Term, spawns the driver, and drives it to terminal
//! state.
//!
//! Typed [`BootExecError`] variants are extracted from the driver's exit
//! reason: the driver `exit({boot_failed, Reason})` with a well-defined
//! `Reason` shape; anything else (a panic during boot the driver did not
//! catch) collapses to [`BootExecError::ApplyFailed`] with the formatted
//! reason.
//!
//! ## Runtime path
//!
//! This is the canonical boot-script executor when the scheduler's `beam`
//! capability is enabled. It runs OTP's `init` and `application_controller`
//! modules through the embedded BEAM interpreter. There is no alternate
//! boot-script executor or runtime controller selector on `main` (ADR 0012).

use std::sync::Arc;

use dreamvm_code_server::{BootInstruction, BootScript, BootScriptError};
use dreamvm_etf::etf_to_dream;
use dreamvm_process::{ExitReason, ProcessStatus, SpawnOpts};
use dreamvm_term::{ReprView, Term};
use erly_symbols::{Atom, Pid as ErlPid};

use crate::{EntryPoint, InterpError, RunResult, Scheduler};

/// A caller-supplied idle hook invoked by `drive_until_exit` each time the
/// run queue drains while the boot driver is still alive.
///
/// The hook is handed the live `&mut Scheduler` and returns `true` when it made
/// progress that may unblock a parked process (so the driver naps briefly and
/// re-drives `run_one` rather than treating the drain as a wedge), or `false`
/// when it had nothing to do (so the existing trap/port/timer wedge handling
/// runs unchanged).
///
/// The only consumer is the non-daemon `dreamvm erl` boot path, which supplies a
/// hook that brings DREAM's own distribution up on-demand when a boot-eval
/// expression calls `net_kernel:start/1,2` (the hook drains the
/// `net_kernel:start` request queue, binds the listener, and serves a dist
/// step). The hook lives entirely in `dreamvm-cli`; this crate knows nothing of
/// distribution or tokio -- it only calls the closure on drain. In-process boots
/// (daemon boot directives, tests) pass no hook, so the drain arm stays
/// byte-identical there.
pub type BootIdleHook<'a> = dyn FnMut(&mut Scheduler) -> bool + 'a;

// ---------------------------------------------------------------------------
// BootExecError
// ---------------------------------------------------------------------------

/// Errors surfaced by a live `.boot`-script run.
///
/// Parse-time errors come back as [`BootScriptError`] (re-emitted as
/// `BootExecError::Script`); side-effects during interpretation produce the
/// remaining variants. The executor stops at the first fatal error -- a real
/// OTP boot cannot recover from a kernel-process spawn failure or a missing
/// preloaded module.
#[derive(Debug, thiserror::Error)]
pub enum BootExecError {
    /// Parsing or interpreting the script structure itself failed.
    #[error("boot script: {0}")]
    Script(#[from] BootScriptError),

    /// `primLoad` could not resolve a module on the code path.
    #[error("boot script: primLoad {module}: {reason}")]
    PrimLoad {
        /// The module name whose preload failed.
        module: String,
        /// The underlying reason (e.g. `not on code path (NoFile)`).
        reason: String,
    },

    /// `kernelProcess` could not start: the module/function did not resolve,
    /// or the spawn raised before producing a runnable pid.
    #[error("boot script: kernelProcess {server}: {module}:{function}/{arity}: {reason}")]
    KernelProcess {
        /// The server name the kernel process would have been registered under.
        server: String,
        /// The module of the kernel-process MFA.
        module: String,
        /// The function of the kernel-process MFA.
        function: String,
        /// Argument count of the kernel-process MFA.
        arity: usize,
        /// Underlying reason (load error, registration failure, ...).
        reason: String,
    },

    /// `apply` crashed (the spawned process exited abnormally or raised an
    /// uncaught exception). The reason term is rendered via `Display` (OTP's
    /// `~p` term notation) for diagnostic purposes only; downstream callers
    /// should match on the variant, not on the formatted string.
    #[error("boot script: apply {module}:{function}/{arity} failed: {reason}")]
    ApplyFailed {
        /// The module of the failed apply directive.
        module: String,
        /// The function of the failed apply directive.
        function: String,
        /// Argument count of the failed apply directive.
        arity: usize,
        /// Crash reason (rendered for diagnostics).
        reason: String,
    },

    /// `apply` did not reach a terminal state within the slot budget. A bound
    /// to prevent a wedged boot from hanging the daemon under a regression;
    /// real kernel apply directives finish in well under the budget.
    #[error("boot script: apply {module}:{function}/{arity} exceeded slot budget ({budget})")]
    ApplyWedged {
        /// The module of the over-budget apply directive.
        module: String,
        /// The function of the over-budget apply directive.
        function: String,
        /// Argument count of the over-budget apply directive.
        arity: usize,
        /// The slot budget that was exceeded.
        budget: usize,
    },

    /// Spawn-rate watchdog tripped: the live process count grew past the
    /// configured cap mid-boot, which strongly suggests a supervised
    /// restart loop (e.g. the iter-49 25-GiB instance:
    /// `rpc:start_nodes_observer` respawn cascade when a BIF returns the
    /// wrong type and trips a guard in the spawned child's init body). A
    /// fast-fail bound to keep a regression from OOM-ing the host while
    /// the BootExecutor's outer `apply_slot_budget` is still counting up.
    #[error(
        "boot script: spawn-loop suspected: process count grew to {process_count} mid-boot \
         (cap={cap}); see backlog.md *Known bugs (latent)* `Spawn-restart loop class`"
    )]
    SpawnLoopSuspected {
        /// The live process count when the watchdog tripped.
        process_count: usize,
        /// The configured cap.
        cap: usize,
    },

    /// ETF argument did not convert to a DREAM `Term`. The arg list in an
    /// `.apply` / `.kernelProcess` directive is verbatim ETF; an unconvertible
    /// shape (e.g. an unsupported reference form) becomes this.
    #[error("boot script: ETF arg conversion: {0}")]
    ArgConversion(String),

    /// `erlang:halt/0,1,2` (or `init:stop/0,1`) was called during the boot
    /// script, arming the scheduler's halt-drain. This is NOT a failure --
    /// it is the normal exit path for scripts like
    /// `erl -noshell -eval 'halt().'` or `erl -noshell -s init stop`. The
    /// code is the raw OTP exit code (0 for `halt()/init:stop(0)`, other
    /// values for explicit `halt(N)` calls).
    ///
    /// Callers that run a boot script on behalf of a full node (like
    /// `run_erl_shim_flags`) must treat this as a clean early-exit signal,
    /// not an error.
    #[error("boot script: halt requested (code={0})")]
    HaltRequested(i32),

    /// The scheduler's start-type policy took the node down mid-script: a
    /// non-`temporary` application's top process exited and the OTP
    /// `application_controller` stopped (OTP
    /// `application_controller.erl::handle_info({'EXIT',...})` ->
    /// `{stop, to_string({application_terminated, App, Reason}), _}`). The
    /// emulator then halts via `init:crash("Kernel pid terminated",
    /// [application_controller, Reason])` with OS exit code 1.
    ///
    /// Callers that run a boot script on behalf of a full node (like
    /// `run_erl_shim_flags`) must reproduce that observable: exit code 1 and the
    /// `Kernel pid terminated (application_controller) (Reason)` line -- NOT a
    /// generic boot-load error. The string is the reason rendered as OTP's `~p`
    /// (`Display for Term`), matching what `init:crash`'s
    /// `erts_internal:term_to_string` produces for the `things_to_string` slot.
    #[error("Kernel pid terminated (application_controller) ({0})")]
    NodeTerminated(String),
}

// ---------------------------------------------------------------------------
// BootExecutor
// ---------------------------------------------------------------------------

/// Default cap on `run_one` slots an individual `apply` directive may consume
/// before the executor surfaces [`BootExecError::ApplyWedged`]. Real kernel
/// apply directives finish in well under this; the cap is a wedge-detector
/// for regressions, not an expected-traffic bound.
pub const DEFAULT_APPLY_SLOT_BUDGET: usize = 1_000_000;

/// Default cap on the live process-table count during a boot script. A
/// healthy kernel + Elixir + logger boot reaches ~30-40 processes; a
/// spawn-restart loop reaches the thousands within seconds. Tripping
/// this surfaces [`BootExecError::SpawnLoopSuspected`] before the
/// host runs out of memory. The cap is well above the expected-traffic
/// ceiling so legitimate boots are not flagged; a regression that breaks
/// this bound is genuinely pathological.
pub const DEFAULT_SPAWN_LOOP_CAP: usize = 1000;

const BOOT_DRIVER_MODULE: &str = "dreamvm_boot_driver";
const BOOT_DRIVER_FUNCTION: &str = "run";

/// Live `.boot`-script executor. Holds a mutable borrow of a [`Scheduler`]
/// for the duration of a single [`BootExecutor::run`] call; not stored
/// long-term. Single-threaded by construction (the scheduler is).
pub struct BootExecutor<'a> {
    scheduler: &'a mut Scheduler,
    /// Total slot budget the driver process is allowed to consume across the
    /// whole script. Real boot drivers finish well under this; the cap is a
    /// wedge-detector for regressions, not an expected-traffic bound.
    apply_slot_budget: usize,
    /// The release (or OTP install) root directory used to expand `$ROOT`
    /// (and other `$Var`) variable references in `{path, [Dir]}` boot
    /// directives. In an OTP release this is the release root (the directory
    /// containing `bin/`, `lib/`, `releases/`). In a bare `erl -boot` run it
    /// is the OTP install root (`code:root_dir()`).
    ///
    /// OTP source: `init.erl::get_boot_vars/2` seeds `<<"ROOT">> => Root` in
    /// the `Vars` map that `fix_path/2` / `add_var/2` consult; DREAM mirrors
    /// that expansion here, at the Rust level, rather than routing through the
    /// BEAM boot driver.
    root_dir: Option<std::path::PathBuf>,
    /// Additional boot-script variables (`-boot_var Var Dir`) that expand
    /// `$Var/...` references in `{path, [Dir]}` directives, beyond the always-
    /// available `$ROOT`. An embedded `mix`/`rebar3` release passes
    /// `-boot_var RELEASE_LIB <root>/lib`; the start.script's per-app ebins
    /// (`$RELEASE_LIB/<app>/ebin`) and the consolidated-protocols dir are placed
    /// via these.
    ///
    /// OTP source: `init.erl::get_boot_vars/2` folds each `-boot_var Var Dir`
    /// into the `Vars` map keyed by the variable name; `fix_path/2` / `add_var/2`
    /// then substitute `$Var` from it. DREAM mirrors that map here.
    boot_vars: std::collections::HashMap<String, std::path::PathBuf>,
    /// Optional on-drain hook (see [`BootIdleHook`]). `None` for in-process
    /// boots; supplied by the non-daemon `dreamvm erl` path to drive on-demand
    /// `net_kernel:start` distribution bring-up.
    idle_hook: Option<&'a mut BootIdleHook<'a>>,
}

impl<'a> BootExecutor<'a> {
    /// Construct a new executor wrapping `scheduler`. The borrow is held for
    /// the duration of [`Self::run`].
    pub fn new(scheduler: &'a mut Scheduler) -> Self {
        Self {
            scheduler,
            apply_slot_budget: DEFAULT_APPLY_SLOT_BUDGET,
            root_dir: None,
            boot_vars: std::collections::HashMap::new(),
            idle_hook: None,
        }
    }

    /// Install an on-drain [`BootIdleHook`]. The hook fires whenever the run
    /// queue drains with the boot driver still alive; it lets the caller drive
    /// out-of-band work (the on-demand `net_kernel:start` distribution bring-up)
    /// that a parked boot-eval expression is waiting on. Without a hook the
    /// drain arm is unchanged.
    pub fn with_idle_hook(mut self, hook: &'a mut BootIdleHook<'a>) -> Self {
        self.idle_hook = Some(hook);
        self
    }

    /// Override the default slot budget. Mainly useful for tests that want a
    /// tighter wedge detection than the production default.
    pub fn with_apply_slot_budget(mut self, budget: usize) -> Self {
        self.apply_slot_budget = budget;
        self
    }

    /// Set the root directory for `$ROOT` (and other `$Var`) expansion in
    /// `{path, [Dir]}` boot directives.
    ///
    /// For a mix/rebar3 release this is the release root (the directory
    /// containing `bin/`, `lib/`, `releases/`). For a bare OTP node boot
    /// it is the OTP install root (`code:root_dir()`).
    ///
    /// Without a root dir, path directives whose entries contain `$ROOT` are
    /// silently skipped (the substitution cannot be performed). Entries with
    /// no variable references are always applied regardless.
    pub fn with_root_dir(mut self, root: std::path::PathBuf) -> Self {
        self.root_dir = Some(root);
        self
    }

    /// Register `-boot_var Var Dir` bindings for `$Var` expansion in
    /// `{path, [Dir]}` boot directives. `$ROOT` (set via [`Self::with_root_dir`])
    /// is always available regardless; this adds the rest (notably `$RELEASE_LIB`
    /// for an embedded mix/rebar3 release). Keys are variable names without the
    /// leading `$`; later entries override earlier ones for the same name.
    ///
    /// OTP source: `init.erl::get_boot_vars/2` (`-boot_var` flag -> `Vars` map).
    pub fn with_boot_vars(
        mut self,
        vars: impl IntoIterator<Item = (String, std::path::PathBuf)>,
    ) -> Self {
        self.boot_vars.extend(vars);
        self
    }

    /// Run `script` end-to-end on the embedded `dreamvm_boot_driver` BEAM
    /// process. Each directive (`primLoad` / `kernelProcess` / `apply`) is
    /// executed inline on the driver -- the OTP-faithful equivalent of
    /// `init.erl::do_boot/2` walking the script with `trap_exit = true`.
    ///
    /// Returns:
    /// - `Ok(())` -- the driver reached the end of the script and exited
    ///   normally.
    /// - `Err(BootExecError::*)` -- the driver exited with
    ///   `{boot_failed, Reason}` (typed back to the matching variant) or the
    ///   slot budget was exceeded.
    pub fn run(self, script: &BootScript) -> Result<(), BootExecError> {
        let Self {
            scheduler,
            apply_slot_budget,
            root_dir,
            boot_vars,
            idle_hook,
        } = self;

        // Seed `erl_prim_loader`'s loader config before the boot script runs.
        // The C emulator starts the `erl_prim_loader` server before `init`
        // walks the boot script; its `start_efile/1` does
        // `set_loader_config({efile, undefined})`
        // (`persistent_term:put(erl_prim_loader, {efile, undefined})`). DREAM
        // does not run that server, so the persistent_term key is absent unless
        // seeded. The interactive `code_server:init/3` boot path then does
        // `create_namedb -> insert_dir -> absname -> erl_prim_loader:get_cwd/0
        // -> get_loader_config/0`, and `get_loader_config/0` is
        // `persistent_term:get(erl_prim_loader)`, which raises `badarg` on a
        // missing key -- crashing kernel boot. Seeding here, at the single
        // chokepoint every boot path (daemon AND in-process) flows through,
        // closes the gap. (The daemon also seeds this earlier for the
        // relative-`-pa` code-path-assembly window; a redundant put is a no-op
        // overwrite with the identical value.)
        //
        // OTP reference: `erts/preloaded/src/erl_prim_loader.erl`
        // (`start_efile/1` -> `set_loader_config({efile, undefined})`;
        // `get_loader_config/0` = `persistent_term:get(?MODULE)`).
        seed_prim_loader_config(scheduler);

        // Apply `{path, [Dir]}` directives to the scheduler's code path
        // before the script runs.
        //
        // OTP's `init.erl::eval_script` handles `{path, Path}` (when
        // `Es#es.path =:= false`, meaning no `-path` override was supplied)
        // by calling `erl_prim_loader:set_path(make_path(Pa, Pz, Path, Vars))`
        // -- `make_path/4` = `Pa ++ fix_path(Path, Vars) ++ Pz`. DREAM does
        // not run `erl_prim_loader`, so the equivalent is to add the
        // (variable-expanded) dirs to the scheduler's `CodePath` directly.
        //
        // Ordering is script order: path directives in an OTP release boot
        // script appear BEFORE the `primLoad` / `apply` items that depend on
        // them. Applying them upfront (in one pass here) is correct: they
        // are all consumed before the script proper runs, and no `primLoad`
        // or `apply` directive intervenes to change the path mid-run in any
        // real boot script.
        //
        // OTP source: `init.erl:1323-1332` (`eval_script` `{path,...}` arm),
        // `init.erl:1417-1418` (`make_path/4`), `init.erl:1420-1444`
        // (`fix_path/2` / `add_var/2`).
        apply_path_directives(scheduler, script, root_dir.as_deref(), &boot_vars);

        let starts_application_controller = script.instructions.iter().any(|instruction| {
            matches!(
                instruction,
                BootInstruction::KernelProcess(entry)
                    if entry.name.as_str() == "application_controller"
            )
        });
        let script_term =
            build_script_term(scheduler, script).map_err(BootExecError::ArgConversion)?;

        // Look up the embedded driver module. It is registered by
        // Scheduler::new from `dreamvm_application::BOOT_DRIVER_BEAM`; an
        // absent entry would be a wiring fault and is surfaced as a typed
        // error rather than a panic so the caller can render it cleanly.
        let driver_module = {
            let driver_idx = scheduler
                .atom_table()
                .intern(BOOT_DRIVER_MODULE)
                .expect("atom table cap exceeded interning boot driver name");
            match scheduler.module_table().get(&driver_idx) {
                Some(m) => Arc::clone(m),
                None => {
                    return Err(BootExecError::PrimLoad {
                        module: BOOT_DRIVER_MODULE.to_string(),
                        reason: "embedded boot driver not registered (Scheduler::new wiring bug)"
                            .to_string(),
                    });
                }
            }
        };

        let run_atom = Atom::from_utf8(BOOT_DRIVER_FUNCTION.as_bytes())
            .expect("dreamvm_boot_driver function is ascii");
        let function_idx = scheduler
            .atom_table()
            .intern(run_atom.as_str())
            .expect("atom table cap exceeded interning boot driver function");
        let driver_pid = scheduler.spawn(
            (*driver_module).clone(),
            EntryPoint {
                function: function_idx,
                args: vec![script_term],
            },
            SpawnOpts::default(),
        );
        if starts_application_controller {
            // Kernel processes started inline by the driver retain this pid as
            // their OTP parent identity even after the driver exits. Graceful
            // shutdown later sends application_controller the matching special
            // `{'EXIT', Parent, shutdown}` message so its real terminate callback
            // can stop applications sequentially. Eval and escript boot drivers
            // must not replace that identity.
            scheduler.record_boot_parent(driver_pid.clone());
        }

        // Seed the boot/root process's `initial_call` to `{erlang, apply, 2}`.
        //
        // OTP starts the `-run`/`-s` boot-MFA and the escript `main/1` entry
        // through `erlang:apply/2` (init runs the boot entries via `apply`, and
        // escript's runtime invokes `main/1` via apply), so the root process
        // reports `process_info(self(), initial_call) = {erlang, apply, 2}` --
        // observed by recon / observer_cli / the shell's `i()`. DREAM dispatches
        // the boot driver directly via `Scheduler::spawn` (an MFA entry into
        // `dreamvm_boot_driver`), which leaves `initial_call` unset -> reported
        // as `undefined`, diverging from OTP. Pre-seed the OTP value here so the
        // root process matches. (The fun-spawn BIFs do the equivalent via
        // `seed_fun_initial_call`; this is the separate root-creation path.)
        //
        // OTP source: `erts/preloaded/src/init.erl` (boot entries run via
        // `apply`) + `erts/emulator/beam/erl_bif_info.c` `ERTS_PI_IX_INITIAL_CALL`.
        if let (Ok(erlang_idx), Ok(apply_idx)) = (
            scheduler.atom_table().intern("erlang"),
            scheduler.atom_table().intern("apply"),
        ) && let Some(driver_proc) = scheduler.process_table_mut().get_mut(&driver_pid)
        {
            driver_proc.initial_call = Some((erlang_idx, apply_idx, 2));
        }

        // K-A: pin the boot driver to the driving (primary) scheduler. This loop
        // (`drive_until_exit`) tracks the driver target's terminal state on THIS
        // scheduler; if steal-on-idle re-homed it onto a sibling at `+S N`, the
        // drive loop could no longer observe its exit and would spuriously declare a
        // wedge. Pinning keeps the coordinator local while its spawned compute
        // children are freely stolen across siblings (the parallel-compute win).
        // `migration_pinned` carries the pin without the `is_system_process/1`
        // observability so the driver stays a plain process to BEAM code. Inert at
        // N=1 (no migration path).
        if let Some(driver_proc) = scheduler.process_table_mut().get_mut(&driver_pid) {
            driver_proc.flags.migration_pinned = true;
        }

        // Boot-process group leader == `user`.
        //
        // `Scheduler::spawn` is parentless, so the boot driver lands with no
        // group leader and `group_leader/0` self-falls-back to the driver's
        // own pid (`ProcessTable::spawn_impl` GL-inheritance comment). That is
        // wrong for the OTP `-run` / `-s` boot-MFA process: under C BEAM its
        // `group_leader()` is `whereis(user)` (the `user`/`user_drv` io server),
        // inherited from `init`, which OTP starts AFTER the kernel io tree is up
        // (`erts/preloaded/src/init.erl::do_boot/3` runs the `-run`/`-s` entries
        // last; `user`/`user_drv` is a kernel-supervised child started earlier).
        //
        // The self-GL is not merely cosmetic: the boot driver runs every
        // `apply` directive inline (stable `self()`), so a directive that
        // `io:format`s from a *spawned child* hands that child the driver's pid
        // as its inherited GL. The child's io_request then targets a pid that
        // is not an io server and never replies -- the child parks, the run
        // queue drains, and `drive_until_exit` reports the wedge. (This is the
        // B-CT-GL Common-Test blocker and the old B-RUN-DRAIN symptom.)
        //
        // Mirror OTP: when `user` is already registered (the daemon brings the
        // kernel io tree up via `register_kernel_io_processes` *before*
        // dispatching `-run`/`-s`), adopt it as the boot driver's GL. When it
        // is not yet registered -- notably the `dreamvm_user_io:ensure_kernel_io`
        // bring-up boot itself, which is what *establishes* `user` -- leave the
        // GL unset so the self-fallback (-> stdout fast path) holds. The fallback
        // stays the defensive default for genuinely GL-less processes.
        //
        // OTP source: `erts/emulator/beam/bif.c::group_leader_0` reads
        // `BIF_P->group_leader`; `erts/preloaded/src/init.erl` (boot order:
        // io server before `-run`/`-s`).
        if let Some(user_pid) = resolve_user_io_server(scheduler)
            && let Some(driver_proc) = scheduler.process_table_mut().get_mut(&driver_pid)
        {
            driver_proc.group_leader = Some(user_pid);
        }

        match drive_until_exit(scheduler, &driver_pid, apply_slot_budget, idle_hook) {
            DriveOutcome::Returned(_value) => Ok(()),
            DriveOutcome::HaltRequested(code) => Err(BootExecError::HaltRequested(code)),
            DriveOutcome::Abnormal(reason_term) => Err(boot_failed_to_error(&reason_term)),
            DriveOutcome::Crashed(reason) => Err(BootExecError::ApplyFailed {
                module: BOOT_DRIVER_MODULE.to_string(),
                function: BOOT_DRIVER_FUNCTION.to_string(),
                arity: 1,
                reason,
            }),
            DriveOutcome::NodeDown(reason) => {
                // Render the reason as OTP's `~p` (Display for Term). For the
                // real OTP AC path this is the flattened charlist
                // `"{application_terminated,App,Reason}"`; for the native-AC
                // shim it is the `{application_terminated, App, Reason}` tuple.
                // Either way it matches OTP's `init:crash` terminal-line slot.
                Err(BootExecError::NodeTerminated(format!("{reason}")))
            }
            DriveOutcome::Wedged(snapshot) => Err(BootExecError::ApplyFailed {
                module: BOOT_DRIVER_MODULE.to_string(),
                function: BOOT_DRIVER_FUNCTION.to_string(),
                arity: 1,
                reason: format!("run queue drained while boot driver still alive\n{snapshot}"),
            }),
            DriveOutcome::BudgetExceeded => Err(BootExecError::ApplyWedged {
                module: BOOT_DRIVER_MODULE.to_string(),
                function: BOOT_DRIVER_FUNCTION.to_string(),
                arity: 1,
                budget: apply_slot_budget,
            }),
            DriveOutcome::SpawnLoop { process_count, cap } => {
                Err(BootExecError::SpawnLoopSuspected { process_count, cap })
            }
        }
    }
}

/// Resolve `whereis(user)` to a local pid, if a `user` io server is registered.
///
/// Returns `None` when `user` is not interned, not registered, or registered to
/// a port rather than a process. Used to set the boot-MFA driver's group leader
/// to the `user` io server (OTP `-run`/`-s` boot-process GL parity); the `None`
/// case keeps the GL self-fallback for the kernel-io bring-up boot that runs
/// before `user` exists.
fn resolve_user_io_server(scheduler: &Scheduler) -> Option<ErlPid> {
    let user_idx = scheduler.atom_table().intern("user").ok()?;
    match scheduler.process_table().whereis_name(&user_idx) {
        Some(dreamvm_process::RegName::Pid(pid)) => Some(pid),
        _ => None,
    }
}

/// Seed `erl_prim_loader`'s loader config persistent_term the way the C
/// emulator's `erl_prim_loader:start_efile/1` does before `init` runs the boot
/// script: `persistent_term:put(erl_prim_loader, {efile, undefined})`. Without
/// it, `erl_prim_loader:get_loader_config/0` (`persistent_term:get(?MODULE)`)
/// raises `badarg`, crashing the interactive `code_server:init/3`
/// `create_namedb -> absname -> get_cwd` boot chain. Idempotent: re-seeding
/// overwrites with the identical `{efile, undefined}` value.
///
/// OTP reference: `erts/preloaded/src/erl_prim_loader.erl` `start_efile/1` ->
/// `set_loader_config({efile, undefined})`.
fn seed_prim_loader_config(scheduler: &Scheduler) {
    let intern = |s: &str| {
        Term::atom_indexed(
            scheduler
                .atom_table()
                .intern(s)
                .expect("atom table cap exceeded interning erl_prim_loader config atom"),
        )
    };
    let key = intern("erl_prim_loader");
    let value = Term::tuple(vec![intern("efile"), intern("undefined")]);
    scheduler.persistent_term_table().put(key, value);
}

// ---------------------------------------------------------------------------
// {path, [Dir]} application
// ---------------------------------------------------------------------------

/// Apply every `{path, [Dir]}` directive in `script` to the scheduler's code
/// path, in script order.
///
/// This mirrors OTP's `init.erl::eval_script` handling of `{path, Path}` when
/// no `-path` override is set: it calls `erl_prim_loader:set_path(RealPath)`
/// where `RealPath = make_path(Pa, Pz, Path, Vars)` = `Pa ++ fix_path(Path,
/// Vars) ++ Pz`. DREAM does not run `erl_prim_loader`, so we apply the
/// equivalent to the scheduler's `CodePath` directly.
///
/// `root_dir` is the value that `$ROOT` expands to (the release root or OTP
/// install root, depending on context); the `-boot_var Var Dir` registry
/// supplies every other `$Var`. When a placeholder cannot be resolved (a
/// `$ROOT` path with no `root_dir`, or an unknown `$Var`), the boot-script path
/// seed is skipped rather than crashing the boot -- OTP `exit`s here, DREAM
/// degrades gracefully.
///
/// Each `{path, [Dir]}` directive's dirs are appended to the code path in
/// order (matching OTP's `set_path` semantics inside `eval_script`: the path
/// directives accumulate rather than replace, because each directive in the
/// OTP start.script only covers a subset of the libs).
///
/// OTP source: `erts/preloaded/src/init.erl:1323-1332` + `1417-1444`.
fn apply_path_directives(
    scheduler: &mut Scheduler,
    script: &BootScript,
    root_dir: Option<&std::path::Path>,
    boot_vars: &std::collections::HashMap<String, std::path::PathBuf>,
) {
    // OTP keeps `$ROOT` and every `-boot_var Var Dir` binding in one `Vars` map
    // (`init.erl::get_boot_vars/2`). Assemble it as owned strings so erly's
    // resolver closure can hand back `&str` bindings: `$ROOT` from the
    // boot-file-derived root, the rest from the `-boot_var` registry.
    let mut vars: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    if let Some(root) = root_dir {
        vars.insert("ROOT", root.to_string_lossy().into_owned());
    }
    for (name, dir) in boot_vars {
        vars.insert(name.as_str(), dir.to_string_lossy().into_owned());
    }

    // Delegate `$ROOT` / `$<Var>` expansion to erly's `resolve_path` (OTP
    // `init.erl::fix_path/2` -> `add_var/2` parity) via `resolved_path_dirs`
    // rather than re-rolling the substitution here. An unresolvable placeholder
    // stops resolution; DREAM skips the whole boot-script path seed and lets the
    // module that needs the dir fail at primLoad with a useful diagnostic.
    let dirs = match script.resolved_path_dirs(|v| vars.get(v).map(String::as_str)) {
        Ok(dirs) => dirs,
        Err(e) => {
            tracing::debug!(
                error = %e,
                "boot {{path,...}} directive: unresolvable variable reference; \
                 skipping boot-script path seed (no root_dir / -boot_var binding)"
            );
            return;
        }
    };

    if !dirs.is_empty() {
        // Append to the existing code path (OTP `set_path` accumulation for
        // boot-script dirs). `add_pathz` de-duplicates within the existing path.
        let mut cp = scheduler.code_path_mut();
        for dir in dirs {
            cp.add_pathz(dir);
        }
    }
}

// ---------------------------------------------------------------------------
// Script-term construction
// ---------------------------------------------------------------------------

/// Build the script Term the boot driver consumes. See [`BootExecutor::run`].
fn build_script_term(scheduler: &Scheduler, script: &BootScript) -> Result<Term, String> {
    let atom_table = scheduler.arc_atom_table();
    let intern = |s: &str| {
        Term::atom_indexed(
            scheduler
                .atom_table()
                .intern(s)
                .expect("atom table cap exceeded interning boot-script atom"),
        )
    };
    let intern_owned = |a: &Atom| intern(a.as_str());
    let mut items: Vec<Term> = Vec::with_capacity(script.instructions.len());

    // Mirror `init.erl::eval_script`'s `prim_load` flag. The boot script's
    // `{kernel_load_completed}` marker separates the kernel bootstrap set
    // (everything before it, always force-loaded) from the stdlib remainder
    // (everything after it). Before the marker `prim_load` is true; at the
    // marker it flips to `(Mode == embedded)`:
    //
    //     eval_script([{kernel_load_completed}|T], #es{load_mode=Mode}=Es) ->
    //         eval_script(T, Es#es{prim_load=(Mode == embedded)});
    //     eval_script([{primLoad,Mods}|T], #es{prim_load=PrimLoad}=Es) ->
    //         case PrimLoad of
    //             true  -> load_modules(Mods, Init);
    //             false -> ok  %% code_server loads dynamically on first use
    //         end, ...
    //
    // In interactive mode (the OTP default, and what `escript`/`erlc`/the
    // Elixir launchers boot with) the post-marker `primLoad`s are SKIPPED and
    // loaded lazily by the `ModuleNotLoaded` auto-load hook on first call.
    // Eager-loading them was the cause of DREAM's boot-resident set carrying
    // ~92 more stdlib modules than C BEAM (`timer`, `dets`, `inet_tcp`, `pg`,
    // ...), which broke `code:is_loaded/1`, `erlang:function_exported/3`, and
    // `code:all_loaded/0` for any not-yet-used module. In embedded mode the
    // flag stays true, so every `primLoad` force-loads exactly as before.
    let embedded = scheduler.env.boot_mode.get() == dreamvm_config::BootMode::Embedded;
    let mut prim_load = true;

    for instr in &script.instructions {
        match instr {
            BootInstruction::PrimLoad(modules) => {
                if prim_load {
                    let list = proper_list(modules.iter().map(&intern_owned).collect());
                    items.push(tuple(vec![intern("prim_load"), list]));
                }
                // else: deferred to the on-demand code-server load path,
                // exactly as `init.erl` does in interactive mode.
            }
            BootInstruction::KernelLoadCompleted => {
                // Flip to embedded-only loading for the remainder of the script.
                prim_load = embedded;
            }
            BootInstruction::KernelProcess(entry) => {
                let mfa = build_mfa_term(&atom_table, &entry.module, &entry.function, &entry.args)?;
                items.push(tuple(vec![
                    intern("kernel_process"),
                    intern_owned(&entry.name),
                    mfa,
                ]));
            }
            BootInstruction::Apply(entry) => {
                let mfa = build_mfa_term(&atom_table, &entry.module, &entry.function, &entry.args)?;
                items.push(tuple(vec![intern("apply"), mfa]));
            }
            BootInstruction::PreLoaded(_)
            | BootInstruction::Progress(_)
            | BootInstruction::Path(_) => {
                // informational; nothing for the driver to do
            }
        }
    }
    Ok(proper_list(items))
}

/// Build a `{Mod, Fun, Args}` tuple term from a directive's ETF args.
fn build_mfa_term(
    atom_table: &Arc<dreamvm_atom_table::AtomTable>,
    module: &Atom,
    function: &Atom,
    args: &[erly_etf::Term],
) -> Result<Term, String> {
    let module_term = Term::atom_indexed(
        atom_table
            .intern(module.as_str())
            .expect("atom table cap exceeded interning boot-script module"),
    );
    let function_term = Term::atom_indexed(
        atom_table
            .intern(function.as_str())
            .expect("atom table cap exceeded interning boot-script function"),
    );
    let arg_terms: Vec<Term> = args
        .iter()
        .map(|a| etf_to_dream(a, atom_table).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;
    let arg_list = proper_list(arg_terms);
    Ok(tuple(vec![module_term, function_term, arg_list]))
}

/// Construct a tuple term.
fn tuple(elems: Vec<Term>) -> Term {
    Term::tuple(elems)
}

/// Construct a proper Erlang list term (cons cells terminated by nil) from a
/// Rust `Vec<Term>`.
fn proper_list(items: Vec<Term>) -> Term {
    let mut acc = Term::nil();
    for item in items.into_iter().rev() {
        acc = Term::cons(item, acc);
    }
    acc
}

// ---------------------------------------------------------------------------
// Drive loop
// ---------------------------------------------------------------------------

/// Outcome of [`drive_until_exit`].
enum DriveOutcome {
    /// Target process exited normally. Carries the X[0] return value.
    Returned(Term),
    /// Target process exited with `exit({...})` -- a structured abnormal exit
    /// where the reason term can be inspected for `{boot_failed, _}`
    /// envelopes.
    Abnormal(Term),
    /// Target process crashed in a way that produced a non-structured reason
    /// (uncaught exception in interpreter machinery, kill).
    /// The string is a diagnostic only.
    Crashed(String),
    /// The scheduler's start-type policy took the node down mid-script: a
    /// non-`temporary` application's top process exited and the OTP
    /// `application_controller` (the `kernel` pid) stopped, halting the node.
    /// Carries the reason term OTP threads into `init:crash("Kernel pid
    /// terminated", [application_controller, Reason])` -- the
    /// `{application_terminated, App, Reason}` tuple (native-AC shim) or the
    /// flattened `to_string(...)` charlist (real OTP AC). Surfaced as a typed
    /// outcome so the caller can reproduce OTP's exit code (1) + terminal line
    /// rather than collapsing to a generic boot-load error.
    NodeDown(Term),
    /// Scheduler drained with the target still alive (nothing else can wake it).
    /// Carries a rendered snapshot of every live process at the drain point
    /// (`pid status module ip` per line) -- iter 36 wedge diagnostic.
    Wedged(String),
    /// Slot budget exhausted; the target did not reach a terminal state.
    BudgetExceeded,
    /// Live process-count grew past the watchdog cap; a spawn-restart loop
    /// is suspected. Carries the observed count and the cap.
    SpawnLoop { process_count: usize, cap: usize },
    /// `erlang:halt/0,1,2` (or `init:stop/0,1`) was called during the script.
    /// This is a clean exit, not a boot failure. Carries the raw OTP exit code.
    HaltRequested(i32),
}

/// Park the boot-eval driver thread for up to `wait_ms`, returning early the
/// moment its socket-delivery unpark waker fires (a `gen_tcp`/`ssl` trap
/// resolved). Returns the actual milliseconds elapsed (clamped to `1..=wait_ms`)
/// so the idle-wedge budgets measure real idle time: a stream woken promptly on
/// every delivery barely spends its budget, while a genuinely stuck trap that
/// never wakes still accrues the full interval and trips the wedge on schedule.
///
/// This is the `block_on`-free analogue of the `park_for_io` notify-select the
/// main scheduler loop uses (`drive_until_exit` runs inside
/// `runtime.block_on(run_node(..))`, so it cannot nest another `block_on`). A
/// spurious `park_timeout` wakeup at worst costs one extra `run_one` re-poll.
fn park_idle(wait_ms: u64) -> u64 {
    let start = std::time::Instant::now();
    std::thread::park_timeout(std::time::Duration::from_millis(wait_ms));
    (start.elapsed().as_millis() as u64).clamp(1, wait_ms.max(1))
}

/// Drive the scheduler until `target` reaches a terminal state. Other
/// runnable processes interleave; `target` may park on a `receive` and only
/// progress when another process sends it a message (a normal kernel boot
/// pattern). The slot budget bounds the wait so a regression that wedges
/// fails loudly rather than hanging.
fn drive_until_exit(
    scheduler: &mut Scheduler,
    target: &ErlPid,
    budget: usize,
    mut idle_hook: Option<&mut BootIdleHook<'_>>,
) -> DriveOutcome {
    // Separate wall-clock budget for time spent sleeping on Drained retries
    // (TrapWaiting trap-resume / receive-after timer pump). Without this cap,
    // the slot budget interacts pathologically with the sleep paths: 1_000_000
    // slots * 1 ms = ~16 minutes worst-case for a stalled trap, or
    // 1_000_000 * 60 s = ~277 hours for a pinned receive-after. Healthy boots
    // never approach this; a stalled regression should fail loud in seconds.
    //
    // Surfaced by docs/process/fresh-eyes-v4-findings.md F11.
    const RETRY_SLEEP_BUDGET_MS: u64 = 30_000;
    // Poll interval the deadline-sleep is capped to while a socket delivery is
    // registered, so an in-flight `{tcp,..}`/`{ssl,..}` payload is re-checked
    // promptly rather than stranded behind a far-off `receive...after` timer.
    // Matches the `park_for_io(10)` idle-poll idiom used by the main scheduler
    // loop in `Scheduler::run`/`run_entry`.
    const SOCKET_POLL_INTERVAL_MS: u64 = 10;
    // K-A multi-scheduler wait: the wall-clock budget the boot driver waits for
    // sibling schedulers (steal-on-idle) to deliver a cross-scheduler result back
    // to a parked target before declaring a wedge. Generous (a heavy parallel
    // compute legitimately takes a while; the healthy path exits the moment the
    // target's `receive` is satisfied), but bounded so a genuine all-thread stall
    // still fails loudly rather than hanging. The park wakes early on a delivery,
    // so a fast compute does not pay the full interval.
    const MSCHEDULER_WAIT_BUDGET_MS: u64 = 600_000;
    const MSCHEDULER_POLL_INTERVAL_MS: u64 = 10;
    let mut mscheduler_wait_ms_total: u64 = 0;
    let mut retry_sleep_ms_total: u64 = 0;

    // Socket-trap wakeup seam (task #32): the idle branches below blind-poll on
    // `Drained` because this driver runs inside `runtime.block_on(run_node(..))`
    // and so cannot `park_for_io`/`block_on` again (nested-runtime panic) the way
    // `Scheduler::run`/`run_entry` do. Without a wakeup a `gen_tcp`/`ssl` trap
    // resumed only on the NEXT poll tick -- a ~10ms per-op tax that compounds a
    // sustained one-directional stream into a multi-second stall (the "52nd
    // packet" deadlock). `trap_io` fires the socket-delivery registry's fan-out
    // waker the instant an I/O future resolves; register an `unpark` of THIS
    // driver thread there so the `park_idle` naps below wake immediately on a
    // trap completion instead of sleeping their full interval. `Thread::unpark`
    // is safe to fire after this thread finishes (a no-op), and the registry
    // holds the closure type-erased (`Fn()`), so no tokio name crosses the layer.
    // The poll interval stays as the backstop for the non-socket idle cases
    // (cross-scheduler compute, timers, ports), which do not fire this waker.
    scheduler
        .socket_delivery_registry()
        .register_waker(std::sync::Arc::new({
            let driver = std::thread::current();
            move || driver.unpark()
        }));
    // Spawn-rate watchdog: sample the live process count every 64 slots and
    // bail out if it crossed DEFAULT_SPAWN_LOOP_CAP. The check is cheap
    // (one `len()` call) and runs infrequently enough that healthy boots
    // pay essentially nothing. Documents and protects against the iter-49
    // spawn-restart class: a BIF returning the wrong type trips a guard in
    // a supervised child's init body, the parent restarts the child via
    // `{'DOWN', ...}`, and the new child fails the same way -- 10k+
    // pids/sec, 25+ GiB consumed before the regular `apply_slot_budget`
    // bound notices anything is wrong. Tripping this surface fails fast
    // with a typed diagnostic naming the count, the cap, and the backlog
    // entry that describes the bug class.
    const WATCHDOG_INTERVAL: usize = 64;
    let cap = DEFAULT_SPAWN_LOOP_CAP;
    for slot in 0..budget {
        if slot % WATCHDOG_INTERVAL == 0 {
            let n = scheduler.process_count();
            if n > cap {
                return DriveOutcome::SpawnLoop {
                    process_count: n,
                    cap,
                };
            }
        }
        match scheduler.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if pid == *target => {
                return DriveOutcome::Returned(value);
            }
            RunResult::Exited(pid, ExitReason::Abnormal(reason), _) if pid == *target => {
                return DriveOutcome::Abnormal(reason);
            }
            RunResult::Exited(pid, ExitReason::Kill, _) if pid == *target => {
                return DriveOutcome::Crashed("killed".to_string());
            }
            RunResult::Exception(pid, InterpError::Exception(exc)) if pid == *target => {
                // The scheduler reports an uncaught exception via
                // `RunResult::Exception` even when it has already marked the
                // process Exited(Abnormal). The exit reason at the BEAM
                // level is the exception's *value* term -- that is OTP's
                // observable exit reason (the second argument to
                // `exit/1` / the raised error term). Surface it as
                // `Abnormal(value)` so `boot_failed_to_error` can pattern-
                // match on the `{boot_failed, _}` envelope the driver
                // emits, rather than collapsing to a stringified Crashed.
                return DriveOutcome::Abnormal(exc.value);
            }
            RunResult::Exception(pid, err) if pid == *target => {
                return DriveOutcome::Crashed(format!("{err:?}"));
            }
            RunResult::NodeTerminated(reason) => {
                return DriveOutcome::NodeDown(reason);
            }
            RunResult::HaltRequested(code) => {
                // A halt during the boot script is the normal exit path for
                // `-noshell -eval 'halt().'` and `-s init stop`. Surface it
                // as a typed outcome so callers can treat it as a clean exit
                // rather than a boot failure.
                return DriveOutcome::HaltRequested(code);
            }
            RunResult::Drained => {
                // On-demand `net_kernel:start` bring-up. The idle hook is
                // supplied only by the non-daemon `dreamvm erl` boot path; it
                // drains the `net_kernel:start` request queue, brings DREAM's
                // own distribution up, and serves one dist step. A
                // `net_kernel:start` issued from the boot-eval expression itself
                // traps the boot driver -- without this the driver parks
                // `TrapWaiting`, the run queue drains, and the boot hangs to the
                // retry budget (the bug this fixes). When the hook reports
                // progress (it brought distribution up or served a step), nap
                // briefly so the next `run_one`'s `resume_completed_traps`
                // re-polls the now-resolvable trap and the parked driver wakes,
                // then loop -- the same bounded-retry idiom the trap/port/timer
                // branches below use. This MUST precede the cross-scheduler
                // branch so an on-demand start issued at `+S N` (outbox
                // installed) is still serviced rather than parked. Inert when no
                // hook is installed (in-process boots, tests): `idle_hook` is
                // `None`, so the arm below is byte-identical there.
                if let Some(hook) = idle_hook.as_deref_mut()
                    && hook(scheduler)
                {
                    if retry_sleep_ms_total >= RETRY_SLEEP_BUDGET_MS {
                        return DriveOutcome::Wedged(scheduler.render_process_snapshot());
                    }
                    retry_sleep_ms_total += park_idle(1);
                    continue;
                }
                // K-A multi-scheduler retry (must precede the trap/port/timer
                // branches below): at `+S N` (N>1, `has_cross_sched_outbox`) the
                // sibling scheduler threads run RUNNABLE processes this driver loop
                // hands them via steal-on-idle, so the PRIMARY's run queue can
                // legitimately drain while the boot driver's target is parked in a
                // `receive` awaiting a result a sibling is still computing. A drained
                // primary queue is then NOT a wedge -- a sibling is making progress
                // and will route a message back onto this scheduler's inbox. Park on
                // cross-scheduler IO (the park wakes on the inbox notify the sibling
                // pokes after a cross-sched route, and on timers/socket delivery, the
                // same idle park the main scheduler loop uses) and retry within a
                // GENEROUS wall-clock budget. This takes precedence over the
                // single-scheduler trap/port/timer branches so a far-future kernel
                // timer does not spin the 30 s `retry_sleep` budget to a spurious
                // wedge while siblings are still computing -- the K-A parallel-compute
                // hang. A genuine all-thread stall still fails loudly at the budget.
                if scheduler.process_table().has_cross_sched_outbox()
                    && scheduler.process_table().get(target).is_some()
                {
                    if mscheduler_wait_ms_total >= MSCHEDULER_WAIT_BUDGET_MS {
                        return DriveOutcome::Wedged(scheduler.render_process_snapshot());
                    }
                    // `park_idle` (NOT `park_for_io_public`): this driver runs on the
                    // daemon's boot-pump thread, ITSELF inside
                    // `runtime.block_on(run_node(..))`, so `park_for_io_public` would
                    // nest a `tokio::Handle::block_on` (runtime-within-runtime panic).
                    // `park_idle` is the block_on-free equivalent: it wakes early on
                    // the socket-delivery unpark (task #32 -- a `gen_tcp`/`ssl` trap
                    // that completed on this drained-primary target, the case this
                    // cross-scheduler branch also swallows), and the poll interval is
                    // the backstop for the genuine cross-scheduler case (a sibling
                    // routing a result back pokes this scheduler's inbox, drained by
                    // the next `run_one` at slot entry -- observed within one interval).
                    mscheduler_wait_ms_total += park_idle(MSCHEDULER_POLL_INTERVAL_MS);
                    continue;
                }
                // When the run queue is empty, check whether any processes are
                // `TrapWaiting` (parked on a `NativeOutcome::Trap` async I/O BIF).
                // If so, sleep briefly to let the tokio blocking thread
                // complete and then retry -- `resume_completed_traps` fires
                // at the top of the next `run_one` call and wakes the process.
                //
                // Without this retry a boot script that does async file I/O
                // (e.g. `dets:open_file`) wedges: all processes wait on the
                // trap result; the pool is empty; `Drained` exits the loop
                // before tokio delivers the result.
                //
                // A 1 ms sleep is sufficient: `spawn_blocking` tasks on local
                // SSDs complete in microseconds; the sleep just yields the
                // thread so the tokio thread-pool can do its work.
                let has_trap_waiting = scheduler.process_table().iter_pids().any(|pid| {
                    scheduler
                        .process_table()
                        .get(&pid)
                        .map(|p| p.status == ProcessStatus::TrapWaiting)
                        .unwrap_or(false)
                });
                if has_trap_waiting {
                    if retry_sleep_ms_total >= RETRY_SLEEP_BUDGET_MS {
                        return DriveOutcome::Wedged(scheduler.render_process_snapshot());
                    }
                    retry_sleep_ms_total += park_idle(1);
                    continue;
                }
                // Port-output liveness: when the run queue drains while a
                // `{spawn, Cmd}` / `{spawn_executable, Path}` port is open, the
                // owner is typically parked in a `receive` waiting for the port's
                // `{data, _}` / `eof` / `{exit_status, _}` messages. Those are
                // produced on a tokio reader thread and pushed into the port
                // table asynchronously; `run_one` drains them into the owner's
                // mailbox (`deliver_async_io_messages`) at the top of its next
                // call, but only once we loop back. Without this retry the boot
                // executor declares the run wedged (or, when a `receive...after`
                // timetrap is also pending, spins the timer branch until the slot
                // budget exhausts) before the reader thread ever delivers -- the
                // exact deadlock `os:cmd/1` and `rebar_utils:sh/2` (`open_port` +
                // blocking receive) hit on the `-s`/`-eval`/`-run` boot path, and
                // the same shape `common_test`'s `test_server` timetrap port
                // takes. Mirror the trap-waiting retry: a parked owner + an open
                // port means an in-flight delivery, so sleep briefly and re-drain
                // rather than surfacing a spurious wedge. The main scheduler loop
                // (`Scheduler::run`) already gets this for free via its
                // `data_notify`-driven idle park (mod.rs ~2804); the inline boot
                // driver did not.
                if !scheduler.port_table_mut().is_empty() {
                    if retry_sleep_ms_total >= RETRY_SLEEP_BUDGET_MS {
                        return DriveOutcome::Wedged(scheduler.render_process_snapshot());
                    }
                    retry_sleep_ms_total += park_idle(1);
                    continue;
                }
                // A4 (boot-executor mirror): if a `receive ... after T` timer is
                // pending (e.g. a probe's post-detach `after 500 -> ok` path),
                // sleep until the nearest deadline and loop so `run_one`'s
                // `expire_timers` fires the timer and wakes the parked process.
                // Without this, `Drained` is returned immediately and the boot
                // executor reports a spurious "run queue drained while boot driver
                // still alive" wedge even though the probe is on the correct path.
                //
                // This mirrors `Scheduler::run()` and `run_entry()` which both call
                // `park_until_next_timer()` on `Drained` before surfacing the
                // idle result. `park_until_next_timer` is private to `Scheduler`;
                // replicate the essential logic (sleep + loop) inline here.
                if let Some(deadline) = scheduler.process_table_mut().next_timer_deadline() {
                    let now = dreamvm_timer::now_ms();
                    if deadline > now {
                        if retry_sleep_ms_total >= RETRY_SLEEP_BUDGET_MS {
                            return DriveOutcome::Wedged(scheduler.render_process_snapshot());
                        }
                        let remaining = RETRY_SLEEP_BUDGET_MS - retry_sleep_ms_total;
                        let mut wait_ms = (deadline - now).min(60_000).min(remaining);
                        // Socket-delivery liveness: a `{tcp,..}`/`{ssl,..}` payload
                        // can land in `socket_delivery_registry` between this drain
                        // and the timer deadline. `run_one` re-drains the registry
                        // and wakes the owner at the top of the next iteration, but
                        // only once we loop back -- so when a registration is in
                        // flight, cap the nap to a short poll interval instead of
                        // sleeping all the way to a far-off `receive...after`
                        // deadline (which would strand the payload until that timer
                        // fired, or forever). No registrations: keep the full
                        // deadline sleep so the common idle case does not busy-poll.
                        // 10 ms matches the crate's `park_for_io(10)` idle-poll
                        // idiom in `Scheduler::run`/`run_entry`.
                        if scheduler.socket_delivery_registry().registration_count() > 0 {
                            wait_ms = wait_ms.min(SOCKET_POLL_INTERVAL_MS);
                        }
                        retry_sleep_ms_total += park_idle(wait_ms);
                    }
                    continue;
                }
                // Wakeup-loss recovery (the boot-pump enforcement of the
                // documented process-status invariant: "a message arriving for a
                // `Waiting` process re-enqueues it" -- `process.rs` `Waiting`
                // doc). If the run queue drained while a process is parked
                // `Waiting` with a NON-EMPTY mailbox, a message was delivered but
                // the producing slot's wakeup did not flip it `Runnable` -- a
                // deliver-vs-receive-cursor race the main scheduler loop would
                // also have to survive, but which a single-threaded boot pump
                // turns into a hard wedge because nothing else will re-poke it.
                //
                // This surfaced when a real `code_server` gen_server boots (its
                // `init/3` now completes since `erl_prim_loader:get_cwd/0` is
                // served): a `{code_call, From, {dir,{lib_dir,App}}}` lands in its
                // mailbox, but it stays `Waiting` and the boot wedges. `code_server`'s
                // `loop/1` matches `{code_call,_,_}` first (non-selective), so
                // re-enqueuing it lets it consume the pending message and reply.
                //
                // Push every such process onto `pending_wakeups`; the next
                // `run_one`'s `drain_table_signal_wakeups` flips it `Waiting ->
                // Runnable` and enqueues it (the Category-B producer contract).
                // Bounded by the retry-sleep budget so a genuinely stuck boot
                // (a process `Waiting` on a message that will never arrive) still
                // fails loudly rather than spinning. Only fires when there is at
                // least one such process, so a true wedge (no actionable mailbox)
                // falls straight through to the snapshot below.
                let stuck_waiters: Vec<ErlPid> = scheduler
                    .process_table()
                    .iter_pids()
                    .filter(|pid| {
                        scheduler
                            .process_table()
                            .get(pid)
                            .map(|p| p.wake_eligible() && !p.inbox.message_is_empty())
                            .unwrap_or(false)
                    })
                    .collect();
                if !stuck_waiters.is_empty() {
                    if retry_sleep_ms_total >= RETRY_SLEEP_BUDGET_MS {
                        return DriveOutcome::Wedged(scheduler.render_process_snapshot());
                    }
                    for pid in stuck_waiters {
                        scheduler.process_table_mut().pending_wakeups.push(pid);
                    }
                    // No sleep needed -- the wakeup is local and immediate; the
                    // next `run_one` drains `pending_wakeups` at slot entry. Spend
                    // a small slice of the retry budget so a wakeup that does NOT
                    // make progress (the process re-parks `Waiting` with the same
                    // unconsumed message) cannot spin forever.
                    retry_sleep_ms_total += 1;
                    continue;
                }
                return DriveOutcome::Wedged(scheduler.render_process_snapshot());
            }
            // Yielded / Waiting / other process's Exited|Exception -- keep
            // driving.
            _ => continue,
        }
    }
    DriveOutcome::BudgetExceeded
}

// ---------------------------------------------------------------------------
// Reason -> BootExecError extraction
// ---------------------------------------------------------------------------

/// Translate the driver's `exit({boot_failed, Reason})` envelope into a typed
/// [`BootExecError`]. Anything that doesn't match the envelope (the driver
/// crashed in an unanticipated way) collapses to
/// [`BootExecError::ApplyFailed`] tagged against the driver itself, with the
/// raw reason rendered for diagnostics.
fn boot_failed_to_error(reason: &Term) -> BootExecError {
    if let Some(inner) = unpack_boot_failed(reason) {
        if let Some(err) = decode_prim_load(inner) {
            return err;
        }
        if let Some(err) = decode_kernel_process(inner) {
            return err;
        }
        if let Some(err) = decode_apply(inner) {
            return err;
        }
    }
    BootExecError::ApplyFailed {
        module: BOOT_DRIVER_MODULE.to_string(),
        function: BOOT_DRIVER_FUNCTION.to_string(),
        arity: 1,
        reason: format!("{reason}"),
    }
}

/// Match `{boot_failed, Inner}` and return `Inner`.
fn unpack_boot_failed(reason: &Term) -> Option<&Term> {
    let ReprView::Tuple(elems) = reason.view() else {
        return None;
    };
    if elems.len() != 2 {
        return None;
    }
    let tag = atom_str(&elems[0])?;
    if tag != "boot_failed" {
        return None;
    }
    Some(&elems[1])
}

/// Match `{prim_load, Module, Reason}` from the driver.
fn decode_prim_load(inner: &Term) -> Option<BootExecError> {
    let ReprView::Tuple(elems) = inner.view() else {
        return None;
    };
    if elems.len() != 3 || atom_str(&elems[0])? != "prim_load" {
        return None;
    }
    let module = atom_str(&elems[1])?.to_string();
    let reason = format!("{}", elems[2]);
    Some(BootExecError::PrimLoad { module, reason })
}

/// Match `{kernel_process, Server, Mod, Fun, Arity, FailReason}`.
fn decode_kernel_process(inner: &Term) -> Option<BootExecError> {
    let ReprView::Tuple(elems) = inner.view() else {
        return None;
    };
    if elems.len() != 6 || atom_str(&elems[0])? != "kernel_process" {
        return None;
    }
    let server = atom_str(&elems[1])?.to_string();
    let module = atom_str(&elems[2])?.to_string();
    let function = atom_str(&elems[3])?.to_string();
    let arity = small_int(&elems[4])? as usize;
    let reason = format!("{}", elems[5]);
    Some(BootExecError::KernelProcess {
        server,
        module,
        function,
        arity,
        reason,
    })
}

/// Match `{apply, Mod, Fun, Arity, FailReason}`.
fn decode_apply(inner: &Term) -> Option<BootExecError> {
    let ReprView::Tuple(elems) = inner.view() else {
        return None;
    };
    if elems.len() != 5 || atom_str(&elems[0])? != "apply" {
        return None;
    }
    let module = atom_str(&elems[1])?.to_string();
    let function = atom_str(&elems[2])?.to_string();
    let arity = small_int(&elems[3])? as usize;
    let reason = format!("{}", elems[4]);
    Some(BootExecError::ApplyFailed {
        module,
        function,
        arity,
        reason,
    })
}

/// Read an atom term as `&str` for shape matching.
fn atom_str(t: &Term) -> Option<&str> {
    match t.view() {
        ReprView::Atom(a) => Some(a.atom().as_str()),
        _ => None,
    }
}

/// Read a small integer term as i64.
fn small_int(t: &Term) -> Option<i64> {
    match t.view() {
        ReprView::Int(n) => Some(n),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{AtomLowerer, DreamModule, lower};
    use dreamvm_process::SpawnOpts;
    use dreamvm_resources::socket_delivery::{ActiveMode, SocketKind, SocketMessage};
    use dreamvm_term::Pid as TermPid;

    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};

    use crate::EntryPoint;

    /// Build a minimal single-`apply` boot script targeting `mod:fun/0`.
    fn apply_script(module: &str, function: &str) -> BootScript {
        BootScript {
            name: "gl_test".into(),
            version: "1.0".into(),
            instructions: vec![BootInstruction::Apply(ApplyEntry {
                module: Atom::from_utf8(module.as_bytes()).expect("ascii module"),
                function: Atom::from_utf8(function.as_bytes()).expect("ascii function"),
                args: vec![],
            })],
        }
    }

    /// Register the headless `user` io server (`dreamvm_user_io` is a preloaded
    /// `Scheduler::new` fixture) by running its `ensure_kernel_io/0` bring-up
    /// through the boot executor -- exactly what the daemon does before it
    /// dispatches `-run`/`-s`. After this, `whereis(user)` is a live pid.
    fn bring_up_user_io(sched: &mut Scheduler) -> ErlPid {
        BootExecutor::new(sched)
            .run(&apply_script("dreamvm_user_io", "ensure_kernel_io"))
            .expect("dreamvm_user_io:ensure_kernel_io must register user");
        let user_idx = sched.atom_table().intern("user").expect("intern user");
        match sched.process_table().whereis_name(&user_idx) {
            Some(dreamvm_process::RegName::Pid(pid)) => pid,
            other => panic!("user must be registered to a pid after bring-up, got {other:?}"),
        }
    }

    /// B-CT-GL regression: the `-run`/`-s` boot-MFA process must run under the
    /// `user` io server as its group leader, not under its own pid (the parentless
    /// `Scheduler::spawn` self-fallback).
    ///
    /// The self-GL bug is not cosmetic: the boot driver runs every `apply`
    /// directive inline (stable `self()`), so a directive that spawns a child
    /// which calls `io:format` hands that child the driver's pid as its inherited
    /// GL. The child's io_request then targets a pid that is not an io server and
    /// never replies -- the child parks, the run queue drains, and the executor
    /// reports a wedge. This is the dominant Common-Test blocker (B-CT-GL) and the
    /// old B-RUN-DRAIN symptom.
    ///
    /// With the fix the boot driver adopts `whereis(user)` as its GL, the child
    /// inherits it, the io_request reaches the live `user` server and is answered,
    /// and the boot returns normally -- matching C BEAM's `erl -run mod go`.
    ///
    /// Real boot, no mocks: a real `user` io server (`dreamvm_user_io`) is brought
    /// up first, then a real `erlc`-compiled `.beam` is driven through the real
    /// `BootExecutor` / `Scheduler` path.
    #[test]
    fn boot_process_child_io_format_does_not_wedge_under_user_gl() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.1 not installed");
            return;
        };
        let dir = unique_tmpdir("gl-child-io");

        // go/0 spawns a child that calls io:format, then blocks until the child
        // signals completion. The child's io:format inherits go/0's GL; if that
        // GL is the boot driver's own pid (the bug), the io_request never gets a
        // reply and the whole tree wedges. A monitor + receive makes go/0 wait
        // for the child rather than racing ahead to a normal return.
        compile(
            &erlc,
            &dir,
            "gltest_child_io",
            "-module(gltest_child_io).\n\
             -export([go/0]).\n\
             go() ->\n\
                 Parent = self(),\n\
                 {_C, Ref} = spawn_monitor(fun() ->\n\
                     io:format(\"hi from child~n\"),\n\
                     Parent ! child_done\n\
                 end),\n\
                 receive child_done -> ok after 10000 -> exit(child_io_wedged) end,\n\
                 receive {'DOWN', Ref, process, _, _} -> ok after 10000 -> ok end,\n\
                 ok.\n",
        );

        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
        let user_pid = bring_up_user_io(&mut sched);
        // Real io_lib must be loadable so the child's io:format actually renders
        // and the `user` server replies `ok` -- otherwise io_lib:format is undef,
        // the server answers `{error, request}`, and io:format raises (the
        // honest OTP behaviour for a failed format). Seeding stdlib keeps this
        // test exercising a genuine io round-trip rather than masking an undef.
        seed_otp_stdlib_code_path(&sched);

        let module = load_beam(&mut sched, &dir, "gltest_child_io");
        sched.register_module(Arc::new(module));

        // Drive the boot. Without the fix this surfaces a wedge (the child's
        // io_request is stranded on the non-io-server boot driver pid); with the
        // fix the child reaches the live `user` server and the boot returns Ok.
        BootExecutor::new(&mut sched)
            .with_apply_slot_budget(2_000_000)
            .run(&apply_script("gltest_child_io", "go"))
            .expect(
                "boot-process child io:format must reach the user io server and return \
                 (B-CT-GL: boot driver GL must be `user`, not self)",
            );

        // The user io server must still be alive (the child's io_request was
        // answered by it, not stranded on a dead pid).
        assert!(
            sched.process_table().get(&user_pid).is_some(),
            "user io server must remain live after serving the boot child io_request"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `io:format("~s", [Chardata])` with a codepoint > 255 must raise
    /// `error:badarg` (the latin1 bound), matching OTP 29.0.1. OTP's `~s`
    /// control gates list integers on `0 =< C =< 255`; DREAM previously
    /// accepted any valid codepoint and returned `ok`.
    ///
    /// This exercises the io_server round-trip path (the `user` group leader):
    /// the GL applies `io_lib:format/2`, which raises on the over-255 `~s`
    /// argument; its catch arm replies `{io_reply, Ref, {error, request}}`,
    /// which `io.erl::o_request/2` maps to `error:badarg` via `conv_reason/1`.
    /// The reverted attempt folded that raise into the shared discard-reply
    /// future and wedged the normal `ok` completion path; the rework raises
    /// ONLY for a genuine `{error, _}` reply on the format path.
    ///
    /// Failing-first: before the `IoReplyORequest` fix, `io:format("~s~n",
    /// [[916]])` returned `ok`, so `expect_badarg` hit `exit(no_badarg_raised)`
    /// and the boot failed. With the fix the raise is caught and the boot
    /// returns Ok.
    ///
    /// Real boot, no mocks: same harness as the wedge test -- a real
    /// `dreamvm_user_io` server, a real erlc-compiled `.beam`, the real
    /// `BootExecutor` / `Scheduler` path. The boot-MFA process runs under the
    /// `user` GL (see `boot_process_group_leader_is_user`), so its `io:format`
    /// takes the io_server round-trip rather than a direct-to-stdout fast path.
    #[test]
    fn boot_io_format_tilde_s_codepoint_over_255_raises_badarg_under_user_gl() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.1 not installed");
            return;
        };
        let dir = unique_tmpdir("tilde-s-latin1");

        // go/0 asserts both `~s` over-255 cases raise error:badarg; a returned
        // `ok` (the pre-fix bug) becomes `exit(no_badarg_raised)`, failing the
        // boot. `~ts` is the unicode form and is intentionally NOT exercised
        // here (it accepts codepoints > 255 -- a separate, unchanged path).
        compile(
            &erlc,
            &dir,
            "tilde_s_latin1",
            "-module(tilde_s_latin1).\n\
             -export([go/0]).\n\
             go() ->\n\
                 %% A plain format MUST succeed (proves io_lib is loaded, so a\n\
                 %% ~s raise below is the genuine latin1 bound, not an undef).\n\
                 ok = io:format(\"plain ~p line~n\", [ok]),\n\
                 %% A latin1 ~s codepoint (<= 255) is fine.\n\
                 ok = io:format(\"~s~n\", [[200]]),\n\
                 %% Codepoints > 255 under ~s must raise error:badarg.\n\
                 ok = expect_badarg(fun() -> io:format(\"~s~n\", [[916]]) end),\n\
                 ok = expect_badarg(fun() -> io:format(\"~s\", [[300]]) end),\n\
                 ok.\n\
             expect_badarg(F) ->\n\
                 try F() of\n\
                     _ -> exit(no_badarg_raised)\n\
                 catch\n\
                     error:badarg -> ok\n\
                 end.\n",
        );

        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
        let _user_pid = bring_up_user_io(&mut sched);
        // Real io_lib must load so the raise comes from the genuine `~s`
        // latin1-bound enforcement (erly io_lib_format), NOT from an undef
        // io_lib (which would also surface as badarg and make the test prove
        // nothing). A plain io:format must succeed here; only the over-255 `~s`
        // argument may raise.
        seed_otp_stdlib_code_path(&sched);

        let module = load_beam(&mut sched, &dir, "tilde_s_latin1");
        sched.register_module(Arc::new(module));

        BootExecutor::new(&mut sched)
            .with_apply_slot_budget(2_000_000)
            .run(&apply_script("tilde_s_latin1", "go"))
            .expect(
                "io:format(\"~s\", [Chardata with codepoint > 255]) must raise error:badarg \
                 under the user GL (latin1 bound; OTP io.erl o_request -> conv_reason(request) \
                 -> badarg)",
            );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// B-CT-GL, direct GL-identity proof: `group_leader()` observed by the
    /// boot-MFA process must equal `whereis(user)`, matching OTP's `-run`/`-s`
    /// boot process (whose GL is `whereis(user)`, inherited from `init`).
    ///
    /// go/0 reads its own `group_leader()` and `whereis(user)`; if they differ it
    /// `exit({gl_mismatch, GL, User})`, turning the BEAM-level invariant into a
    /// boot failure the executor surfaces. Under the bug GL is go/0's own (the
    /// driver's) pid, so the match fails; under the fix they are equal and the
    /// boot returns Ok.
    #[test]
    fn boot_process_group_leader_is_user() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.1 not installed");
            return;
        };
        let dir = unique_tmpdir("gl-is-user");

        compile(
            &erlc,
            &dir,
            "gltest_gl_user",
            "-module(gltest_gl_user).\n\
             -export([go/0]).\n\
             go() ->\n\
                 GL = group_leader(),\n\
                 User = whereis(user),\n\
                 case GL =:= User of\n\
                     true -> ok;\n\
                     false -> exit({gl_mismatch, GL, User})\n\
                 end.\n",
        );

        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
        let _user_pid = bring_up_user_io(&mut sched);

        let module = load_beam(&mut sched, &dir, "gltest_gl_user");
        sched.register_module(Arc::new(module));

        BootExecutor::new(&mut sched)
            .run(&apply_script("gltest_gl_user", "go"))
            .expect("boot-process group_leader() must equal whereis(user) (B-CT-GL)");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The kernel-io bring-up boot (`dreamvm_user_io:ensure_kernel_io/0`) runs
    /// *before* `user` exists -- it is what registers it. The GL resolution must
    /// gracefully no-op in that window (leave the boot driver's GL unset so the
    /// self-fallback / stdout fast path holds) rather than failing. This proves
    /// the `None` branch of `resolve_user_io_server`.
    #[test]
    fn kernel_io_bring_up_boot_succeeds_with_no_user_yet() {
        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
        let user_idx = sched.atom_table().intern("user").expect("intern user");
        // Precondition: no `user` registered yet.
        assert!(
            sched.process_table().whereis_name(&user_idx).is_none(),
            "user must be unregistered before the bring-up boot"
        );

        BootExecutor::new(&mut sched)
            .run(&apply_script("dreamvm_user_io", "ensure_kernel_io"))
            .expect("kernel-io bring-up must succeed even though user is not yet registered");

        // Postcondition: the bring-up registered `user`.
        assert!(
            matches!(
                sched.process_table().whereis_name(&user_idx),
                Some(dreamvm_process::RegName::Pid(_))
            ),
            "ensure_kernel_io must register user"
        );
    }

    /// Locate `erlc` in the OTP installation selected by `dreamvm-test`.
    fn erlc_path() -> Option<PathBuf> {
        let erlc = dreamvm_test::otp_root().ok()?.join("bin/erlc");
        erlc.is_file().then_some(erlc)
    }

    /// Seed the scheduler's code path with the pinned OTP's `stdlib` + `kernel`
    /// `ebin` dirs so on-demand loading can resolve real stdlib modules (e.g.
    /// `io_lib`) in a unit harness. Without this an `apply(io_lib, format, _)`
    /// inside `dreamvm_user_io` raises `undef`, which the server catches and
    /// answers `{error, request}` -- a real `io:format` failure that a
    /// discard-the-reply io path would silently swallow.
    fn seed_otp_stdlib_code_path(sched: &Scheduler) {
        let Ok(root) = dreamvm_test::otp_root() else {
            return;
        };
        let lib = root.join("lib");
        let Ok(entries) = std::fs::read_dir(&lib) else {
            return;
        };
        let mut cp = sched.code_path_mut();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("stdlib-") || name.starts_with("kernel-") {
                let ebin = entry.path().join("ebin");
                if ebin.is_dir() {
                    cp.add_pathz(ebin);
                }
            }
        }
    }

    fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
        let erl = dir.join(format!("{name}.erl"));
        std::fs::write(&erl, src).expect("write .erl source");
        let status = Command::new(erlc)
            .arg("-o")
            .arg(dir)
            .arg(&erl)
            .status()
            .expect("spawn erlc");
        assert!(status.success(), "erlc failed for {name}");
    }

    fn unique_tmpdir(tag: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "dreamvm-boot-exec-{tag}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).expect("mkdir tmp");
        p
    }

    fn load_beam(sched: &mut Scheduler, dir: &Path, name: &str) -> DreamModule {
        struct L<'a>(&'a AtomTable);
        impl AtomLowerer for L<'_> {
            fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
                self.0.intern(atom.as_str()).expect("atom table cap")
            }
        }
        let bytes = std::fs::read(dir.join(format!("{name}.beam"))).expect("read .beam");
        let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
        lower(&repr, &L(sched.atom_table()), &BifTable::new()).expect("lower .beam")
    }

    /// Regression test for the boot-executor async-delivery race (Audit round
    /// 2): when no process is `TrapWaiting` but a socket delivery is in flight,
    /// the `Drained` deadline-sleep must NOT sleep all the way to a far-off
    /// `receive ... after` deadline -- the in-flight `{tcp, ...}` payload would
    /// be stranded until that timer fired. The fix caps the nap to
    /// `SOCKET_POLL_INTERVAL_MS` whenever `registration_count() > 0`, so the
    /// next `run_one` re-drains the socket registry promptly.
    ///
    /// The test drives the real `drive_until_exit` production path with a real
    /// `.beam` target parked in `receive {tcp, _, D} -> {ok, D} after 60000`.
    /// The socket data is pushed from a background thread *after* the target has
    /// had time to park (so the buggy deadline-sleep block is actually
    /// exercised, not short-circuited by data already buffered on first slot).
    /// Without the fix the target waits ~30s (the retry-sleep budget) and
    /// surfaces `Wedged`; with the fix it returns the payload in well under a
    /// second.
    #[test]
    fn socket_delivery_not_stranded_behind_far_receive_after_deadline() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.1 not installed");
            return;
        };
        let dir = unique_tmpdir("socket-race");

        // The target parks in a long `receive ... after`. A `{tcp, _, D}`
        // delivery must wake it; the 60s `after` is the far-off deadline the
        // buggy sleep would otherwise wait on.
        compile(
            &erlc,
            &dir,
            "boot_socket_race",
            "-module(boot_socket_race).\n\
             -export([go/0]).\n\
             go() ->\n\
                 receive\n\
                     {tcp, _S, D} -> {ok, D}\n\
                 after 60000 -> timeout\n\
                 end.\n",
        );

        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
        let module = load_beam(&mut sched, &dir, "boot_socket_race");
        sched.register_module(Arc::new(module.clone()));

        let go_idx = sched.atom_table().intern("go").expect("intern go");
        let target = sched.spawn(
            module,
            EntryPoint {
                function: go_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Arm an active:once socket owned by the target. The channel is fed
        // from a background thread after a short delay so the target parks in
        // `receive ... after 60000` first -- exercising the deadline-sleep
        // block rather than finding the message already buffered on slot 0.
        let socket_term = Term::atom(erly_symbols::Atom::from_utf8(b"race_sock").expect("atom"));
        let (tx, rx) = channel();
        let reg = sched.socket_delivery_registry();
        let owner = TermPid::new(target.clone());
        let id = reg.register(owner.clone(), socket_term, SocketKind::Tcp);
        reg.arm(id, ActiveMode::Once, owner, Some(rx));

        let feeder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            let _ = tx.send(SocketMessage::Data(b"woke_up".to_vec()));
        });

        let start = Instant::now();
        let outcome = drive_until_exit(&mut sched, &target, DEFAULT_APPLY_SLOT_BUDGET, None);
        let elapsed = start.elapsed();
        feeder.join().expect("feeder thread");

        match outcome {
            DriveOutcome::Returned(value) => match value.view() {
                ReprView::Tuple(elems) if elems.len() == 2 && atom_str(&elems[0]) == Some("ok") => {
                    assert!(
                        matches!(elems[1].view(), ReprView::Binary(b) if b == b"woke_up"),
                        "payload binary must round-trip through the socket delivery, got {:?}",
                        elems[1]
                    );
                }
                other => panic!("expected {{ok, <<\"woke_up\">>}}, got {other:?}"),
            },
            DriveOutcome::Wedged(snapshot) => panic!(
                "socket delivery stranded behind the far `receive ... after` deadline \
                 (the race regressed): drive wedged with snapshot:\n{snapshot}"
            ),
            DriveOutcome::Abnormal(_)
            | DriveOutcome::Crashed(_)
            | DriveOutcome::NodeDown(_)
            | DriveOutcome::BudgetExceeded
            | DriveOutcome::SpawnLoop { .. }
            | DriveOutcome::HaltRequested(_) => {
                panic!("socket delivery must wake the parked target to a normal return")
            }
        }

        // The whole drive must complete promptly -- the 10 ms poll cap means
        // delivery latency is bounded by one poll interval plus the 50 ms feeder
        // delay, never the 60s `after`. A generous 5s ceiling still fails loud
        // if the buggy full-deadline sleep regresses.
        assert!(
            elapsed < Duration::from_secs(5),
            "socket payload was stranded behind the far `receive ... after` deadline: \
             drive took {elapsed:?} (expected well under 5s)"
        );

        reg.deregister(id);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Wakeup-loss recovery regression: a process parked `Waiting` in a plain
    /// `receive` with a message ALREADY in its mailbox -- but no `pending_wakeup`
    /// and no socket/port/timer/trap in flight -- must NOT wedge the boot. The
    /// boot pump re-enqueues it (the documented "a message arriving for a
    /// `Waiting` process re-enqueues it" invariant) so it consumes the message
    /// and returns.
    ///
    /// This is the exact shape that regressed `beam_lib_epp_lint_diff` once a
    /// real `code_server` gen_server boots (its `init/3` completes since
    /// `erl_prim_loader:get_cwd/0` is served): a `{code_call, _, _}` lands in
    /// code_server's mailbox while it is parked `Waiting`, but the producing
    /// slot's wakeup did not flip it `Runnable`, so the single-threaded boot
    /// pump drained and surfaced a spurious `Wedged`. The recovery branch in
    /// `drive_until_exit` re-wakes any `Waiting`-with-mailbox process before
    /// declaring a wedge.
    ///
    /// The lost wakeup is reproduced deterministically: the target is driven to
    /// its `receive` park, then a message is pushed straight into its mailbox
    /// (`push_with_token`, the no-wake delivery primitive `ProcessTable::send`
    /// uses) WITHOUT enqueuing a wakeup -- the precise post-race state. Before
    /// the fix this `Wedged`; after it the target returns `{ok, woke}`.
    #[test]
    fn waiting_with_pending_message_recovers_instead_of_wedging() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.1 not installed");
            return;
        };
        let dir = unique_tmpdir("wakeup-loss");

        // A plain `receive Msg -> {ok, Msg}` -- no `after`, no socket, no port,
        // no trap. The only way this target ever runs again after parking is a
        // mailbox wakeup, so a lost wakeup is a hard wedge without the fix.
        compile(
            &erlc,
            &dir,
            "boot_wakeup_loss",
            "-module(boot_wakeup_loss).\n\
             -export([go/0]).\n\
             go() ->\n\
                 receive\n\
                     Msg -> {ok, Msg}\n\
                 end.\n",
        );

        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
        let module = load_beam(&mut sched, &dir, "boot_wakeup_loss");
        sched.register_module(Arc::new(module.clone()));

        let go_idx = sched.atom_table().intern("go").expect("intern go");
        let target = sched.spawn(
            module,
            EntryPoint {
                function: go_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Drive slots until the target has parked `Waiting` on its `receive`.
        // (Bounded so a never-parking target fails the test rather than looping.)
        let mut parked = false;
        for _ in 0..10_000 {
            let _ = sched.run_one();
            if sched
                .process_table()
                .get(&target)
                .map(|p| p.status == ProcessStatus::Waiting)
                .unwrap_or(false)
            {
                parked = true;
                break;
            }
        }
        assert!(parked, "target must park Waiting on its receive");

        // Reproduce the lost wakeup: deliver a message straight into the
        // mailbox with NO wakeup enqueued and the status left `Waiting` -- the
        // exact post-race state the regression produced. `push_with_token` is
        // the same no-wake delivery primitive `ProcessTable::send` uses; the
        // scheduler normally pairs it with a `pending_wakeups` push, which we
        // deliberately omit here.
        let woke = Term::atom(erly_symbols::Atom::from_utf8(b"woke").expect("atom"));
        {
            let proc = sched
                .process_table_mut()
                .get_mut(&target)
                .expect("target alive");
            proc.push_with_token(woke, None);
            assert_eq!(
                proc.status,
                ProcessStatus::Waiting,
                "precondition: target Waiting with a delivered-but-unwoken message"
            );
        }
        assert!(
            sched.process_table().pending_wakeups.is_empty(),
            "precondition: no pending wakeup queued for the target (the lost wakeup)"
        );

        // The boot pump must recover the stranded waiter rather than wedging.
        let outcome = drive_until_exit(&mut sched, &target, DEFAULT_APPLY_SLOT_BUDGET, None);
        match outcome {
            DriveOutcome::Returned(value) => match value.view() {
                ReprView::Tuple(elems) if elems.len() == 2 && atom_str(&elems[0]) == Some("ok") => {
                    assert_eq!(
                        atom_str(&elems[1]),
                        Some("woke"),
                        "the recovered receive must consume the delivered message"
                    );
                }
                other => panic!("expected {{ok, woke}}, got {other:?}"),
            },
            DriveOutcome::Wedged(snapshot) => panic!(
                "a Waiting process with a pending mailbox message wedged the boot \
                 (wakeup-loss recovery regressed):\n{snapshot}"
            ),
            DriveOutcome::Abnormal(_)
            | DriveOutcome::Crashed(_)
            | DriveOutcome::NodeDown(_)
            | DriveOutcome::BudgetExceeded
            | DriveOutcome::SpawnLoop { .. }
            | DriveOutcome::HaltRequested(_) => {
                panic!("expected a normal {{ok, woke}} return from the recovered receive")
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Park-not-spin regression for **B-CT-TSSPIN**: when the only outstanding
    /// work is a pending `receive ... after T` timer (the `test_server`
    /// timetrap shape), the boot driver must PARK on the timer deadline -- it
    /// must not busy-spin the `Drained`-retry loop, burning one slot per
    /// iteration until the budget is gone.
    ///
    /// Slot consumption is the discriminator, not wall time: a park and a spin
    /// both finish at ~T wall, so elapsed time alone cannot tell them apart. A
    /// parking driver costs only a handful of slots regardless of T -- boot to
    /// the `receive`, ONE slot to sleep the full span to the deadline, one to
    /// fire the timer and return. A spin burns one slot per loop iteration: the
    /// interp-level `WaitTimeout` regression that kept the process Runnable
    /// (the original B-CT-TSSPIN cause) exhausts the budget in microseconds, and
    /// a timer branch reduced to a short-sleep poll would need ~T/poll slots to
    /// reach the deadline. So we hand `drive_until_exit` a SMALL slot budget
    /// that a park clears with room to spare but any spin exhausts long before
    /// the 400 ms timer fires, and assert a normal return rather than
    /// `BudgetExceeded` (spun) or `Wedged` (timer branch gone).
    ///
    /// Real boot, no mocks: a real `erlc`-compiled `.beam` parks in a no-clause
    /// `receive after 400 -> ok end` and is driven through the real
    /// `drive_until_exit` production path.
    #[test]
    fn boot_driver_parks_on_pending_timer_does_not_spin() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.1 not installed");
            return;
        };
        let dir = unique_tmpdir("timer-park");

        // The only outstanding work after this parks is the `after 400` timer:
        // no mailbox clause, no socket, no port, no trap. A no-clause
        // `receive ... after T` is exactly the test_server timetrap shape whose
        // `WaitTimeout`-not-`LoopRec` resume once spun.
        compile(
            &erlc,
            &dir,
            "boot_timer_park",
            "-module(boot_timer_park).\n\
             -export([go/0]).\n\
             go() ->\n\
                 receive after 400 -> ok end.\n",
        );

        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
        let module = load_beam(&mut sched, &dir, "boot_timer_park");
        sched.register_module(Arc::new(module.clone()));

        let go_idx = sched.atom_table().intern("go").expect("intern go");
        let target = sched.spawn(
            module,
            EntryPoint {
                function: go_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // A park reaches the `receive` and sleeps the whole span to the deadline
        // in a single slot, so the whole drive costs only a handful of slots. A
        // spin burns one slot per loop iteration: a 1 ms-poll regression would
        // need ~400 slots to reach the 400 ms deadline, and a busy (zero-sleep)
        // spin exhausts this in microseconds. 256 sits comfortably above the
        // park cost and far below any spin's.
        const PARK_BUDGET: usize = 256;

        let start = Instant::now();
        let outcome = drive_until_exit(&mut sched, &target, PARK_BUDGET, None);
        let elapsed = start.elapsed();

        match outcome {
            DriveOutcome::Returned(value) => {
                assert_eq!(
                    atom_str(&value),
                    Some("ok"),
                    "the `after` body must return `ok`"
                );
            }
            DriveOutcome::BudgetExceeded => panic!(
                "boot driver SPUN on the pending timer: it exhausted the \
                 {PARK_BUDGET}-slot budget instead of parking on the deadline \
                 (B-CT-TSSPIN regressed)"
            ),
            DriveOutcome::Wedged(snapshot) => panic!(
                "boot driver wedged on the pending timer instead of parking on \
                 the deadline:\n{snapshot}"
            ),
            DriveOutcome::Abnormal(_)
            | DriveOutcome::Crashed(_)
            | DriveOutcome::NodeDown(_)
            | DriveOutcome::SpawnLoop { .. }
            | DriveOutcome::HaltRequested(_) => {
                panic!("expected a normal `ok` return from the after-body")
            }
        }

        // The timer really fired -- the driver waited on the deadline rather
        // than returning early -- and it did not oversleep into a stall.
        assert!(
            elapsed >= Duration::from_millis(300),
            "timer fired too early ({elapsed:?}); the driver did not actually \
             wait on the deadline"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "drive overran the 400 ms timer ({elapsed:?})"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Port-output liveness regression: a process driven through the boot
    /// executor that opens a `{spawn, Cmd}` port and blocks in a `receive` for
    /// the port's `{data, _}` / `{exit_status, _}` messages must be woken when
    /// the tokio reader thread delivers them -- it must NOT wedge.
    ///
    /// This is the exact shape `os:cmd/1` and `rebar_utils:sh/2` take on the
    /// `-s`/`-eval`/`-run` boot path, and the shape `common_test`'s
    /// `test_server` port watchdog takes. Before the fix, when the run queue
    /// drained with the owner parked on the port `receive` (no `TrapWaiting`,
    /// no `receive...after` timer, no in-flight socket), `drive_until_exit`
    /// declared the run `Wedged` -- the port reader thread never got a slot to
    /// deliver into. The fix adds a port-aware retry: an open port + a drained
    /// queue means an in-flight delivery, so sleep briefly and re-drain.
    ///
    /// Real boot, no mocks: a real `erlc`-compiled `.beam` opens a real
    /// `{spawn, "echo dreamvm_port_live"}` port and is driven through the real
    /// `BootExecutor` under a real tokio runtime (the port reader runs on a
    /// tokio blocking thread). C BEAM delivers `{exit_status, 0}`; DREAM must
    /// too, returning the normal `ok` rather than wedging.
    #[test]
    fn boot_process_blocking_on_spawn_port_is_woken_not_wedged() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.1 not installed");
            return;
        };
        // `{spawn, "echo ..."}` runs the command via /bin/sh -c; skip if absent.
        if !Path::new("/bin/sh").exists() {
            eprintln!("skipping: /bin/sh not found");
            return;
        }

        // The port reader task runs on tokio; `open_port` calls
        // `Handle::try_current()` in its BIF body, so an entered runtime is
        // required (same contract as `tests/port_bif_wiring.rs`).
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let _guard = rt.enter();

        let dir = unique_tmpdir("spawn-port-live");

        // go/0 opens a spawn port and blocks in a selective receive for the
        // port's data + exit_status. Without the port-drain retry the queue
        // drains while go/0 is parked here and the executor reports a wedge.
        // The `after 10000 -> exit(port_wedged)` makes a stranded receive a
        // loud failure rather than a hang.
        compile(
            &erlc,
            &dir,
            "boot_spawn_port_live",
            "-module(boot_spawn_port_live).\n\
             -export([go/0]).\n\
             go() ->\n\
                 P = open_port({spawn, \"echo dreamvm_port_live\"},\n\
                               [exit_status, binary, eof]),\n\
                 collect(P, []).\n\
             collect(P, Acc) ->\n\
                 receive\n\
                     {P, {data, D}} -> collect(P, [D | Acc]);\n\
                     {P, eof} -> collect(P, Acc);\n\
                     {P, {exit_status, 0}} -> ok;\n\
                     {P, {exit_status, S}} -> {bad_exit, S}\n\
                 after 10000 -> exit(port_wedged)\n\
                 end.\n",
        );

        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
        let module = load_beam(&mut sched, &dir, "boot_spawn_port_live");
        sched.register_module(Arc::new(module));

        let outcome = BootExecutor::new(&mut sched)
            .with_apply_slot_budget(2_000_000)
            .run(&apply_script("boot_spawn_port_live", "go"));

        match outcome {
            Ok(()) => {}
            Err(BootExecError::ApplyFailed { reason, .. })
                if reason.contains("run queue drained") =>
            {
                panic!(
                    "spawn-port owner wedged: the run queue drained while the owner was \
                     parked on the port receive and the reader thread never delivered \
                     (the port-drain retry regressed):\n{reason}"
                );
            }
            Err(BootExecError::ApplyWedged { .. }) => {
                panic!(
                    "spawn-port owner spun the slot budget: the parked owner was never woken \
                     by a port delivery (the port-drain retry regressed)"
                );
            }
            Err(e) => panic!("spawn-port boot must return ok, got {e}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    // -----------------------------------------------------------------------
    // {path, [Dir]} directive: code-path application
    // -----------------------------------------------------------------------

    /// A `{path, [Dir]}` boot directive must add `Dir` to the scheduler's code
    /// path so that modules living there are resolvable.
    ///
    /// Root cause: `build_script_term` previously treated `BootInstruction::Path`
    /// as informational (a no-op). An embedded mix release's `start.boot`
    /// contains ~10 `{path, Dirs}` directives that ARE the Elixir/release app
    /// ebin dirs; without executing them, every `primLoad` and `apply` for a
    /// release module fails with `undef` (the module is never on the code path).
    ///
    /// Contract: a script containing only `{path, [Dir]}` followed by
    /// `{apply, {Mod, fun, []}}` where `Mod.beam` lives in `Dir` must boot
    /// successfully. Without the fix it fails (`Mod:fun/0 undef`); with the fix
    /// the dir is on the code path and the apply succeeds.
    #[test]
    fn boot_path_directive_adds_dir_to_code_path_so_apply_can_load_module() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.1 not installed");
            return;
        };

        // Compile a trivial module into a dedicated "ebin" dir so the path
        // directive is the ONLY way it gets onto the code path.
        let root = unique_tmpdir("path-directive");
        let ebin = root.join("myapp").join("ebin");
        std::fs::create_dir_all(&ebin).expect("mkdir ebin");
        compile(
            &erlc,
            &ebin,
            "path_directive_probe",
            "-module(path_directive_probe).\n\
             -export([go/0]).\n\
             go() -> ok.\n",
        );

        // Script: {path, [ebin_dir]}, then {apply, {path_directive_probe, go, []}}.
        // The path directive is the only thing that puts `ebin` on the code path.
        let script = BootScript {
            name: "path_test".into(),
            version: "1.0".into(),
            instructions: vec![
                BootInstruction::Path(vec![ebin.to_string_lossy().into_owned()]),
                BootInstruction::Apply(ApplyEntry {
                    module: Atom::from_utf8(b"path_directive_probe").expect("ascii"),
                    function: Atom::from_utf8(b"go").expect("ascii"),
                    args: vec![],
                }),
            ],
        };

        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
        // No -pa / pre-seeded code path: the ebin dir is NOT on the path yet.
        assert!(
            sched.code_path().is_empty()
                || !sched.code_path().get_path().iter().any(|p| p == &ebin),
            "ebin must NOT be on the code path before the boot script runs"
        );

        // Run without root_dir. The ebin entry has no $VAR so it is applied directly.
        let result = BootExecutor::new(&mut sched)
            .with_apply_slot_budget(2_000_000)
            .run(&script);

        assert!(
            result.is_ok(),
            "{{path,[...]}} boot directive must add ebin to the code path so \
             path_directive_probe:go/0 is loadable and the apply succeeds; \
             got: {result:?}"
        );

        // Postcondition: the ebin dir is now on the code path.
        assert!(
            sched.code_path().get_path().iter().any(|p| p == &ebin),
            "ebin must be on the code path after the boot script ran the {{path,...}} directive"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// `{path, ["$ROOT/lib/myapp/ebin"]}` with `with_root_dir(root)` must
    /// expand `$ROOT` to `root` and add `<root>/lib/myapp/ebin` to the code
    /// path. Without `root_dir` the entry is skipped (graceful, not a crash).
    #[test]
    fn boot_path_directive_expands_root_variable_with_root_dir() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.1 not installed");
            return;
        };

        // Layout: <root>/lib/rootapp/ebin/root_var_probe.beam
        let root = unique_tmpdir("root-var");
        let ebin = root.join("lib").join("rootapp").join("ebin");
        std::fs::create_dir_all(&ebin).expect("mkdir ebin");
        compile(
            &erlc,
            &ebin,
            "root_var_probe",
            "-module(root_var_probe).\n\
             -export([go/0]).\n\
             go() -> ok.\n",
        );

        // Script uses "$ROOT/lib/rootapp/ebin" -- the variable form.
        let script = BootScript {
            name: "root_var_test".into(),
            version: "1.0".into(),
            instructions: vec![
                BootInstruction::Path(vec!["$ROOT/lib/rootapp/ebin".to_string()]),
                BootInstruction::Apply(ApplyEntry {
                    module: Atom::from_utf8(b"root_var_probe").expect("ascii"),
                    function: Atom::from_utf8(b"go").expect("ascii"),
                    args: vec![],
                }),
            ],
        };

        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());

        // With root_dir: $ROOT expands correctly -> apply must succeed.
        let result = BootExecutor::new(&mut sched)
            .with_root_dir(root.clone())
            .with_apply_slot_budget(2_000_000)
            .run(&script);

        assert!(
            result.is_ok(),
            "$ROOT/lib/rootapp/ebin must expand to {ebin:?} and root_var_probe:go/0 \
             must be loadable; got: {result:?}"
        );

        assert!(
            sched.code_path().get_path().iter().any(|p| p == &ebin),
            "expanded ebin must be on the code path after boot"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Without `with_root_dir`, a `$ROOT/...` path entry is silently skipped
    /// (not a crash). An apply of a module that lives only in that dir then
    /// fails with undef -- the expected contract when no root is configured.
    /// This test documents the graceful-degradation behaviour.
    #[test]
    fn boot_path_directive_skips_root_variable_without_root_dir() {
        // Script uses "$ROOT/..." but no root_dir is provided.
        // The path directive is silently skipped; the apply fails with undef.
        let script = BootScript {
            name: "root_skip_test".into(),
            version: "1.0".into(),
            instructions: vec![
                BootInstruction::Path(vec!["$ROOT/lib/no_such/ebin".to_string()]),
                BootInstruction::Apply(ApplyEntry {
                    module: Atom::from_utf8(b"no_such_module").expect("ascii"),
                    function: Atom::from_utf8(b"go").expect("ascii"),
                    args: vec![],
                }),
            ],
        };

        let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
        // No root_dir: the $ROOT entry is skipped; no_such_module is never
        // on the path; the apply fails (not a crash of the executor itself).
        let result = BootExecutor::new(&mut sched).run(&script);
        assert!(
            result.is_err(),
            "apply of a module whose dir was skipped due to missing $ROOT must fail"
        );
        // The code path must NOT contain the un-expanded literal "$ROOT/..." string.
        let cp = sched.code_path();
        assert!(
            !cp.get_path()
                .iter()
                .any(|p| p.to_string_lossy().contains("$ROOT")),
            "un-expanded $ROOT path must not appear on the code path"
        );
    }
}
