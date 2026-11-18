//! Execute OTP boot scripts on the DREAM scheduler.
//!
//! [`BootExecutor`] drives a parsed [`.boot`](BootScript) instruction stream
//! through the embedded `dreamvm_boot_driver` BEAM process. The driver plays
//! the role of OTP's `init.erl::do_boot/2`: it keeps one process identity and
//! enables `trap_exit` while it executes the script.
//!
//! The supported directives follow `init.erl::eval_script`:
//!
//! - `primLoad(mods)` -> one `code:ensure_modules_loaded/1` cohort through the
//!   scheduler-owned code service. Normal modules prepare and activate in
//!   parallel; authored positions and on-load barriers retain script order.
//! - `kernelProcess(name, mfa)` -> apply the start MFA and accept `{ok, Pid}`,
//!   `{ok, Pid, _}`, a bare pid, or `ignore`, as
//!   `init.erl::start_in_kernel/5` does. The started MFA owns registration.
//! - `apply(mfa)` -> `apply` inline; the return value is discarded per OTP's
//!   `init.erl::eval_script` semantics.
//!
//! Once the script has started OTP's `application_controller` and the
//! kernel/stdlib supervision tree, every subsequent `application:start/1` is an
//! ordinary interpreted call. DREAM hosts those modules rather than
//! reimplementing their controller behavior.
//!
//! The executor does not create primordial I/O services implicitly. For a
//! kernel application boot on a bare scheduler, first run a separate script
//! applying `dreamvm_user_io:ensure_init_relay/0` and
//! `dreamvm_user_io:ensure_kernel_io_no_user/0`. The subsequent driver inherits
//! that group leader at admission, while kernel `user_sup` owns startup of
//! `user`. A script without those services may have its own driver as group
//! leader, for which OTP I/O correctly raises `calling_self`.
//!
//! Typed [`BootExecError`] variants are extracted from the driver's exit
//! reason. Recognized BEAM failures retain detached, inspectable terms;
//! interpreter failures and liveness bounds use diagnostic variants.

#[cfg(test)]
use std::sync::Arc;

use dreamvm_code_server::{BootInstruction, BootScript, BootScriptError};

use dreamvm_nif::OwnedTerm;

#[cfg(test)]
use dreamvm_process::ProcessStatus;

use erly_symbols::Atom;

use crate::{RunResult, Scheduler};

struct BootReasonDisplay<'reason>(&'reason OwnedTerm);

impl std::fmt::Display for BootReasonDisplay<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        dreamvm_nif::format_owned_reason(self.0, formatter)
    }
}

fn boot_reason_display(reason: &OwnedTerm) -> BootReasonDisplay<'_> {
    BootReasonDisplay(reason)
}

/// A caller-supplied idle hook invoked by `drive_until_exit` each time the
/// run queue drains while the boot driver is still alive.
///
/// The hook receives the live scheduler and returns `true` after making
/// progress that may unblock a parked process. The executor then drives another
/// slot instead of treating the drained queue as a wedge.
///
/// The CLI uses this seam to service on-demand distribution startup without
/// adding distribution or async-runtime dependencies to the scheduler.
pub type BootIdleHook<'a> = dyn FnMut(&mut Scheduler) -> bool + 'a;

/// Caller-supplied progress hook invoked before every boot scheduler slot.
///
/// Unlike [`BootIdleHook`], this serves out-of-band work that must keep moving
/// even while the boot run queue never drains. The CLI uses it only for an
/// `erl -master` child's already-connected distribution runtime: OTP file/user
/// relay boot can keep runnable kernel processes in the queue for longer than a
/// distribution tick interval.
pub type BootProgressHook<'a> = dyn FnMut(&mut Scheduler) + 'a;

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
    #[error("boot script: primLoad {module}: {}", boot_reason_display(reason))]
    PrimLoad {
        /// The module name whose preload failed.
        module: String,
        /// The detached reason returned by `code:ensure_loaded/1`.
        reason: OwnedTerm,
    },

    /// `kernelProcess` could not start: the module/function did not resolve,
    /// or the spawn raised before producing a runnable pid.
    #[error(
        "boot script: kernelProcess {server}: {module}:{function}/{arity}: {}",
        boot_reason_display(reason)
    )]
    KernelProcess {
        /// The server name the kernel process would have been registered under.
        server: String,
        /// The module of the kernel-process MFA.
        module: String,
        /// The function of the kernel-process MFA.
        function: String,
        /// Argument count of the kernel-process MFA.
        arity: usize,
        /// The detached exception or bad-return reason.
        reason: OwnedTerm,
    },

    /// Explicit OTP bring-up did not publish a live local init process.
    #[error("boot script: no live local init identity after relay bring-up")]
    InitIdentityUnavailable,

    /// `apply` raised an uncaught exception.
    ///
    /// Display renders its immutable caught reason with bounded BEAM term
    /// notation, with explicit markers when unavailable or truncated.
    #[error(
        "boot script: apply {module}:{function}/{arity} failed: {}",
        boot_reason_display(reason)
    )]
    ApplyFailed {
        /// The module of the failed apply directive.
        module: String,
        /// The function of the failed apply directive.
        function: String,
        /// Argument count of the failed apply directive.
        arity: usize,
        /// The detached `{Class, Reason, Stacktrace}` caught by the boot driver.
        reason: OwnedTerm,
    },

    /// `apply` did not reach a terminal state within the slot budget.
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

    /// ETF argument did not convert to a DREAM `Term`. The arg list in an
    /// `.apply` / `.kernelProcess` directive is verbatim ETF; an unconvertible
    /// shape (e.g. an unsupported reference form) becomes this.
    #[error("boot script: ETF arg conversion: {0}")]
    ArgConversion(String),

    /// The private boot-driver candidate could not be admitted.
    #[error("boot script: driver admission failed: {0}")]
    DriverAdmission(crate::DirectSpawnError),

    /// The embedded boot-driver module was absent from the scheduler.
    #[error("boot script: embedded driver {module} is unavailable: {reason}")]
    DriverUnavailable {
        /// The embedded module expected by the executor.
        module: String,
        /// Wiring diagnostic supplied by the scheduler.
        reason: String,
    },

    /// The fixed `erl_prim_loader` persistent-term seed could not be built or
    /// published before the embedded boot driver started.
    #[error("boot script: erl_prim_loader persistent config is unavailable: {reason}")]
    PrimLoaderConfigUnavailable {
        /// Typed construction or selected-table publication diagnostic.
        reason: String,
    },

    /// The boot driver exited abnormally without the `{boot_failed, Reason}`
    /// envelope used by a recognized directive failure.
    #[error(
        "boot script: driver exited abnormally: {}",
        boot_reason_display(reason)
    )]
    DriverFailed {
        /// The detached unexpected exit reason.
        reason: OwnedTerm,
    },

    /// Interpreter machinery crashed the driver without producing a BEAM
    /// exit term.
    #[error("boot script: driver crashed: {reason}")]
    DriverCrashed {
        /// Diagnostic emitted by the interpreter boundary.
        reason: String,
    },

    /// The run queue drained while the boot driver was still alive.
    ///
    /// `waiter` names what the drive loop was still allowing to wake the node
    /// when it gave up. Without it every drain-point wedge -- a genuinely
    /// quiescent node, an unfinished host callback, a trap that never
    /// completed -- produced the same anonymous report, and the reader had to
    /// re-derive the difference from the process snapshot.
    #[error(
        "boot script: driver wedged after the run queue drained, waiting on {}\n{snapshot}",
        waiter.describe()
    )]
    DriverWedged {
        /// What the drive loop was waiting on at the drain point.
        waiter: BootWaiter,
        /// Snapshot of live processes at the drain point.
        snapshot: String,
    },

    /// `erlang:halt/0,1,2` (or `init:stop/0,1`) was called during the boot
    /// script, arming the scheduler's halt drain. This is a normal exit path
    /// for scripts such as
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
    /// `Kernel pid terminated (application_controller) (Reason)` line rather
    /// than a generic boot-load error. The reason remains inspectable; `Display`
    /// renders it in OTP term notation for the launcher diagnostic.
    #[error(
        "Kernel pid terminated (application_controller) ({})",
        boot_reason_display(.0)
    )]
    NodeTerminated(OwnedTerm),
}

// ---------------------------------------------------------------------------
// BootExecutor
// ---------------------------------------------------------------------------

/// Default cap on `run_one` slots an individual `apply` directive may consume
/// before the executor surfaces [`BootExecError::ApplyWedged`].
///
/// Unbounded by default, because `elixir` and `escript` hand the user's ENTIRE
/// program to one `apply` directive. A finite default is therefore a ceiling on
/// how much a user program may compute, which OTP does not impose -- `erl
/// -eval` runs until it finishes. The previous 1 000 000 was documented as "a
/// liveness bound, not an expected amount of application work", which is the
/// right intent, but total slots is not a measure of liveness: it killed
/// `warning_test.exs` at 66 of 117 cases once the `standard_error` capture fix
/// let those tests do their real work rather than failing instantly.
///
/// Liveness is bounded by mechanisms that actually measure it, and they stay:
/// the `Drained` arm of `drive_until_exit` gives every idle reason
/// (autoload, hosted ingress, cross-scheduler, trap-waiting, ports, timers) its
/// own wall-clock budget and returns `DriveOutcome::Wedged`.
///
/// What no longer self-terminates is a genuinely-running infinite loop, which
/// OTP does not terminate either. Embedders that drive untrusted bytecode and
/// need that backstop set an explicit bound with
/// [`BootExecutor::with_apply_slot_budget`]; the tests here do exactly that.
pub const DEFAULT_APPLY_SLOT_BUDGET: usize = usize::MAX;

/// How long the drive loop may sit on a DRAINED run queue, without the node
/// moving, before it calls the boot driver wedged.
///
/// A streak, not a lifetime total: any scheduler slot that runs a process
/// restarts it. Accumulated across a program's whole life the counter measures
/// how much that program has slept, which says nothing about liveness -- OTP
/// bounds neither.
///
/// Parameterised into [`drive_until_exit`] rather than read there directly so a
/// test can prove the restart with a small budget instead of idling for the
/// production one.
const RETRY_SLEEP_BUDGET_MS: u64 = 30_000;

const BOOT_DRIVER_MODULE: &str = "dreamvm_boot_driver";
const BOOT_DRIVER_FUNCTION: &str = "run";

/// Live `.boot`-script executor. Holds a mutable borrow of a [`Scheduler`]
/// for one [`BootExecutor::run`] call.
pub struct BootExecutor<'a> {
    scheduler: &'a mut Scheduler,
    /// Total slot budget the driver process is allowed to consume across the
    /// whole script. This is a liveness bound, not a work quota.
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
    /// Optional per-slot progress hook (see [`BootProgressHook`]).
    progress_hook: Option<&'a mut BootProgressHook<'a>>,
    init_status: InitStatusLifecycle,
}

/// Whether, and how, a boot reports its progress and completion to init.
#[derive(Clone, Copy, PartialEq, Eq)]
enum InitStatusLifecycle {
    /// An ordinary apply helper: init's status is not touched.
    Unpublished,
    /// The boot's exit completes startup (`init:get_status/0` becomes `started`).
    Completing,
    /// More startup (`-eval`, `-s`, `-run`, an escript) follows; this boot's
    /// exit leaves the status at `starting`.
    Deferring,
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
            progress_hook: None,
            init_status: InitStatusLifecycle::Unpublished,
        }
    }

    /// Publish this system startup's progress and actual completion through init.
    ///
    /// Use this for the system boot script or its application-controller
    /// bootstrap. Ordinary apply helpers retain the existing init lifecycle.
    #[must_use]
    pub fn with_init_status_lifecycle(mut self) -> Self {
        self.init_status = InitStatusLifecycle::Completing;
        self
    }

    /// Like [`Self::with_init_status_lifecycle`] for a boot that is followed
    /// by startup flags run in a later executor: OTP evaluates those inside
    /// the boot process, so init stays `starting` until the last of them
    /// finishes. The later executor completes startup.
    #[must_use]
    pub fn with_deferred_init_status_lifecycle(mut self) -> Self {
        self.init_status = InitStatusLifecycle::Deferring;
        self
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

    /// Install a per-slot [`BootProgressHook`].
    pub fn with_progress_hook(mut self, hook: &'a mut BootProgressHook<'a>) -> Self {
        self.progress_hook = Some(hook);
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

    /// Start `script` on a tracked boot-driver process without driving it.
    ///
    /// This is the concurrent counterpart to [`Self::run`]. The caller must
    /// keep driving the scheduler and observe the returned pid's terminal
    /// [`RunResult`]; an uncaught boot apply is fatal to that tracked runner.
    /// It is intended for startup MFAs that may park on work serviced by the
    /// caller's outer event loop, such as distribution.
    ///
    /// # Errors
    ///
    /// Returns [`BootExecError`] when the script cannot be converted or the
    /// embedded boot driver is unavailable. Runtime apply failures surface
    /// later through the returned pid's terminal [`RunResult`].
    pub fn start_concurrent(
        scheduler: &mut Scheduler,
        script: &BootScript,
    ) -> Result<dreamvm_term::Pid, BootExecError> {
        start_boot_driver(scheduler, script, None, &std::collections::HashMap::new())
    }

    /// [`Self::start_concurrent`] for the startup flags that complete init's
    /// status: init reports `started` when the returned driver exits.
    ///
    /// # Errors
    ///
    /// As [`Self::start_concurrent`].
    pub fn start_concurrent_completing_init_status(
        scheduler: &mut Scheduler,
        script: &BootScript,
    ) -> Result<dreamvm_term::Pid, BootExecError> {
        let pid = start_boot_driver_with_init_status(
            scheduler,
            script,
            None,
            &std::collections::HashMap::new(),
            InitStatusLifecycle::Completing,
        )?;
        scheduler.env.init_started_gate.admit_relay_lifecycle();
        Ok(pid)
    }

    /// Run `script` on the embedded `dreamvm_boot_driver` BEAM process.
    ///
    /// Each `primLoad`, `kernelProcess`, and `apply` directive executes inline
    /// under the driver's stable process identity with `trap_exit = true`, as
    /// in `init.erl::do_boot/2`.
    ///
    /// # Errors
    ///
    /// Returns [`BootExecError`] when the script is invalid, a directive fails,
    /// the driver fails, or a liveness bound is reached.
    ///
    /// Run the original boot instructions through their terminal replies.
    /// Local process timers and interpreted node-monitor waits remain live
    /// while hosted-service ingress is polled. An otherwise unwakeable boot
    /// still reports its original waiter when the idle budget is exhausted.
    ///
    /// # Panics
    ///
    /// Panics in the default composition if interning the fixed
    /// `erl_prim_loader` seed atoms, `BOOT_DRIVER_MODULE`, or
    /// `BOOT_DRIVER_FUNCTION` fails. All are short fixed ASCII literals, so
    /// the only reachable cause is this VM's atom table already sitting at its
    /// configured cap. The selected composition reports seed-atom exhaustion
    /// as [`BootExecError::PrimLoaderConfigUnavailable`].
    /// Also panics if the driver pid this call just spawned via
    /// `scheduler.spawn` does not resolve to a local pid under this VM's own
    /// identity domain -- a freshly spawned pid belonging to another VM
    /// would mean `Scheduler::spawn` itself is broken.
    pub fn run(self, script: &BootScript) -> Result<(), BootExecError> {
        let Self {
            scheduler,
            apply_slot_budget,
            root_dir,
            boot_vars,
            idle_hook,
            progress_hook,
            init_status,
        } = self;

        let driver_pid = start_boot_driver_with_init_status(
            scheduler,
            script,
            root_dir.as_deref(),
            &boot_vars,
            init_status,
        )?;
        if init_status != InitStatusLifecycle::Unpublished {
            scheduler.env.init_started_gate.admit_relay_lifecycle();
        }

        match drive_until_exit(
            scheduler,
            &driver_pid,
            apply_slot_budget,
            RETRY_SLEEP_BUDGET_MS,
            idle_hook,
            progress_hook,
        ) {
            DriveOutcome::Returned(_value) => Ok(()),
            DriveOutcome::HaltRequested(code) => Err(BootExecError::HaltRequested(code)),
            DriveOutcome::Abnormal(reason_term) => Err(boot_failed_to_error(&reason_term)),
            DriveOutcome::Crashed(reason) => Err(BootExecError::DriverCrashed { reason }),
            DriveOutcome::NodeDown(reason) => {
                // OTP's application controller supplies a flattened charlist
                // here. Keep it as a term so embedders can inspect the value;
                // BootExecError's Display still matches init:crash's terminal
                // line.

                Err(BootExecError::NodeTerminated(reason))
            }
            DriveOutcome::Wedged { waiter, snapshot } => {
                Err(BootExecError::DriverWedged { waiter, snapshot })
            }
            DriveOutcome::BudgetExceeded => Err(BootExecError::ApplyWedged {
                module: BOOT_DRIVER_MODULE.to_string(),
                function: BOOT_DRIVER_FUNCTION.to_string(),
                arity: 1,
                budget: apply_slot_budget,
            }),
        }
    }
}

/// Prepare and spawn the embedded boot driver without deciding how it is
/// driven. Both the synchronous executor and the CLI's tracked distributed
/// startup runner use this exact setup so process identity, group leader, and
/// boot-script path semantics cannot drift between them.
fn start_boot_driver(
    scheduler: &mut Scheduler,
    script: &BootScript,
    root_dir: Option<&std::path::Path>,
    boot_vars: &std::collections::HashMap<String, std::path::PathBuf>,
) -> Result<dreamvm_term::Pid, BootExecError> {
    start_boot_driver_with_init_status(
        scheduler,
        script,
        root_dir,
        boot_vars,
        InitStatusLifecycle::Unpublished,
    )
}

fn start_boot_driver_with_init_status(
    scheduler: &mut Scheduler,
    script: &BootScript,
    root_dir: Option<&std::path::Path>,
    boot_vars: &std::collections::HashMap<String, std::path::PathBuf>,
    init_status: InitStatusLifecycle,
) -> Result<dreamvm_term::Pid, BootExecError> {
    // OTP starts erl_prim_loader before init walks the boot script. DREAM does
    // not run that server, so seed its persistent config before any script can
    // reach code_server:init/3. Repeating this is harmless.
    ensure_prim_loader_config(scheduler)?;
    apply_path_directives(scheduler, script, root_dir, boot_vars);
    scheduler
        .code_server()
        .prepare_boot_load_plan(script)
        .map_err(|error| BootExecError::ArgConversion(format!("boot-load plan: {error:?}")))?;

    let starts_application_controller = script.instructions.iter().any(|instruction| {
        matches!(
            instruction,
            BootInstruction::KernelProcess(entry)
                if entry.name.as_str() == "application_controller"
        )
    });

    let script_term = build_script_etf(scheduler, script, init_status);

    let driver_idx = scheduler
        .atom_table()
        .intern(BOOT_DRIVER_MODULE)
        .expect("atom table cap exceeded interning boot driver name");
    let driver_module = scheduler
        .acquire_current_dispatch_module(&driver_idx)
        .ok_or_else(|| BootExecError::DriverUnavailable {
            module: BOOT_DRIVER_MODULE.to_string(),
            reason: "embedded boot driver not registered (Scheduler::new wiring bug)".to_string(),
        })?;
    let function_idx = scheduler
        .atom_table()
        .intern(BOOT_DRIVER_FUNCTION)
        .expect("atom table cap exceeded interning boot driver function");

    let entry = scheduler
        .prepare_selected_direct_entry(function_idx, &[script_term])
        .map_err(|error| BootExecError::ArgConversion(error.to_string()))?;
    let driver_pid = scheduler
        .try_spawn_activated_boot_driver(driver_module, entry)
        .map_err(BootExecError::DriverAdmission)?;
    driver_pid
        .local_parts(scheduler.vm_identity_domain())
        .expect("boot driver must belong to this VM");

    if starts_application_controller {
        // Kernel children retain this parent identity after the driver exits;
        // graceful shutdown uses it for the matching EXIT signal.
        scheduler.record_boot_parent(driver_pid.clone());
    }

    Ok(driver_pid)
}

/// Capture the original init identity after explicit relay bring-up.
///
/// Ordinary name registration never assigns this VM identity. Once admitted,
/// later name changes and process exit cannot replace it.
///
/// # Errors
///
/// Returns an error if the boot relay has not published a live local PID.
#[doc(hidden)]
pub fn admit_boot_init_identity(scheduler: &mut Scheduler) -> Result<(), BootExecError> {
    let name = scheduler
        .atom_table()
        .intern("init")
        .map_err(|_| BootExecError::InitIdentityUnavailable)?;
    let Some(dreamvm_process::RegName::Pid(pid)) = scheduler
        .kernel
        .with_resident_ops(|residents| residents.whereis_name(&name))
    else {
        return Err(BootExecError::InitIdentityUnavailable);
    };
    if !scheduler.kernel.state().live_set_handle().contains(&pid)
        || !scheduler.vm_identity_domain().admit_boot_init_process(&pid)
    {
        return Err(BootExecError::InitIdentityUnavailable);
    }
    Ok(())
}

#[doc(hidden)]
pub fn ensure_prim_loader_config(scheduler: &Scheduler) -> Result<(), BootExecError> {
    let intern = |name: &str| {
        scheduler.atom_table().intern(name).map_err(|_| {
            BootExecError::PrimLoaderConfigUnavailable {
                reason: format!("atom table cap exceeded interning {name}"),
            }
        })
    };
    let key = intern("erl_prim_loader")?;
    let efile = intern("efile")?;
    let undefined = intern("undefined")?;
    let seed = scheduler
        .kernel
        .state()
        .term_domain_lease()
        .build_prim_loader_persistent_term_seed(&key, &efile, &undefined)
        .map_err(|rejection| BootExecError::PrimLoaderConfigUnavailable {
            reason: rejection.to_string(),
        })?;
    let (key, value) = seed.into_parts();
    scheduler
        .persistent_term_table()
        .put_if_changed(key, value)
        .map(|_changed| ())
        .map_err(|failure| {
            let (key, value, rejection) = failure.into_parts();
            let retirement_incident = retire_selected_prim_loader_seed_owner(key)
                | retire_selected_prim_loader_seed_owner(value);
            let retirement = if retirement_incident {
                "; candidate retirement incident contained"
            } else {
                ""
            };
            BootExecError::PrimLoaderConfigUnavailable {
                reason: format!(
                    "selected persistent-term publication failed: {rejection:?}{retirement}"
                ),
            }
        })
}

fn retire_selected_prim_loader_seed_owner(owner: OwnedTerm) -> bool {
    let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(owner)))
    else {
        return false;
    };
    if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
    {
        std::mem::forget(incident);
    }
    true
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
    let mut vars: std::collections::HashMap<&str, std::borrow::Cow<'_, str>> =
        std::collections::HashMap::new();
    if let Some(root) = root_dir {
        vars.insert("ROOT", root.to_string_lossy());
    }
    for (name, dir) in boot_vars {
        vars.insert(name.as_str(), dir.to_string_lossy());
    }

    // Delegate `$ROOT` / `$<Var>` expansion to erly's `resolve_path` (OTP
    // `init.erl::fix_path/2` -> `add_var/2` parity) via `resolved_path_dirs`
    // rather than re-rolling the substitution here. An unresolvable placeholder
    // stops resolution; DREAM skips the whole boot-script path seed and lets the
    // module that needs the dir fail at primLoad with a useful diagnostic.
    let dirs = match script.resolved_path_dirs(|v| vars.get(v).map(|s| s.as_ref())) {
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

/// Build the portable selected script source without creating resident words.
fn build_script_etf(
    scheduler: &Scheduler,
    script: &BootScript,
    init_status: InitStatusLifecycle,
) -> erly_etf::Term {
    let atom = |name: &str| erly_etf::Term::Atom(Atom::known(name));
    let extra_status = usize::from(!matches!(init_status, InitStatusLifecycle::Unpublished));
    let mut items = Vec::with_capacity(script.instructions.len() + extra_status);
    let embedded = scheduler.env.boot_mode.get() == dreamvm_config::BootMode::Embedded;
    let mut prim_load = true;
    match init_status {
        InitStatusLifecycle::Unpublished => {}
        InitStatusLifecycle::Completing => items.push(atom("boot_status_begin")),
        InitStatusLifecycle::Deferring => items.push(atom("boot_status_begin_deferred")),
    }

    for instruction in &script.instructions {
        match instruction {
            BootInstruction::PrimLoad(modules) => {
                if prim_load {
                    items.push(erly_etf::Term::Tuple(vec![
                        atom("prim_load"),
                        etf_proper_list(
                            modules.iter().cloned().map(erly_etf::Term::Atom).collect(),
                        ),
                    ]));
                }
            }
            BootInstruction::KernelLoadCompleted => prim_load = embedded,
            BootInstruction::KernelProcess(entry) => {
                items.push(erly_etf::Term::Tuple(vec![
                    atom("kernel_process"),
                    erly_etf::Term::Atom(entry.name.clone()),
                    build_mfa_etf(&entry.module, &entry.function, &entry.args),
                ]));
            }
            BootInstruction::Apply(entry) => {
                items.push(erly_etf::Term::Tuple(vec![
                    atom("apply"),
                    build_mfa_etf(&entry.module, &entry.function, &entry.args),
                ]));
            }
            BootInstruction::Progress(info) => {
                if init_status != InitStatusLifecycle::Unpublished {
                    items.push(erly_etf::Term::Tuple(vec![atom("progress"), info.clone()]));
                }
            }
            BootInstruction::PreLoaded(_) | BootInstruction::Path(_) => {}
        }
    }
    etf_proper_list(items)
}

fn build_mfa_etf(module: &Atom, function: &Atom, args: &[erly_etf::Term]) -> erly_etf::Term {
    erly_etf::Term::Tuple(vec![
        erly_etf::Term::Atom(module.clone()),
        erly_etf::Term::Atom(function.clone()),
        etf_proper_list(args.to_vec()),
    ])
}

fn etf_proper_list(elements: Vec<erly_etf::Term>) -> erly_etf::Term {
    erly_etf::Term::List {
        elements,
        tail: Box::new(erly_etf::Term::Nil),
    }
}

// ---------------------------------------------------------------------------
// Drive loop
// ---------------------------------------------------------------------------

/// What the boot drive loop was still waiting on when it stopped making
/// progress.
///
/// The drive loop's `Drained` arm is a chain of "could something still wake
/// this node?" tests, and every one of them used to give up with the same
/// `Wedged(snapshot)`. That is a false report by omission: the snapshot shows
/// the node's processes but never says which of the loop's own waiters the
/// budget expired against, so a host-ingress capability latch and a genuinely
/// unwakeable receive read identically.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BootWaiter {
    /// A module-miss autoload was still resolving off-thread.
    Autoload,
    /// The caller's on-drain hook was still reporting progress.
    IdleHook,
    /// A hosted Rust service could still queue a reply through host ingress,
    /// or a process is waiting on an external host condition.
    HostedIngress,
    /// Selected callback or trace-delivery work retained a bounded next step.
    SelectedContinuation,
    /// A sibling scheduler could still route a signal to this one.
    SiblingScheduler,
    /// A process was parked `TrapWaiting` on an async-I/O BIF.
    TrapCompletion,
    /// A port was open and could still deliver data, eof, or an exit status.
    OpenPort,
    /// A waiting process held an unconsumed message and was repeatedly woken
    /// without consuming it.
    StuckWaiter,
    /// An armed process timer was pending.
    ProcessTimer,
    /// Nothing could wake the target: no autoload, trap, port, timer, sibling,
    /// or host ingress remained.
    Quiescent,
}

impl BootWaiter {
    /// Short human-readable name for the diagnostic line.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Autoload => "an in-flight module autoload",
            Self::IdleHook => "the caller's on-drain hook",
            Self::HostedIngress => "a hosted Rust service's ingress reply",
            Self::SelectedContinuation => "a retained selected continuation",
            Self::SiblingScheduler => "a sibling scheduler",
            Self::TrapCompletion => "an async-I/O trap completion",
            Self::OpenPort => "an open port",
            Self::StuckWaiter => "a waiting process that never consumed its message",
            Self::ProcessTimer => "an armed process timer",
            Self::Quiescent => "nothing (the node was quiescent)",
        }
    }
}

/// Poll interval the deadline-sleep is capped to while a socket delivery is
/// registered, so an in-flight `{tcp,..}`/`{ssl,..}` payload is re-checked
/// promptly rather than stranded behind a far-off `receive...after` timer.
/// Matches the `park_for_io(10)` idle-poll idiom used by the main scheduler
/// loop in `Scheduler::run`/`run_entry`.
const SOCKET_POLL_INTERVAL_MS: u64 = 10;
/// Cross-scheduler work has a separate wall-clock budget because a sibling
/// may legitimately compute while this scheduler's target is parked. The
/// park wakes as soon as a result arrives.
const MSCHEDULER_WAIT_BUDGET_MS: u64 = 600_000;
const MSCHEDULER_POLL_INTERVAL_MS: u64 = 10;

/// How the boot driver should park the thread before the next drain retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BootDrainPark {
    /// `park_idle(ms)`
    Sleep(u64),
    /// `scheduler.park_for_io_public(ms)`
    Io(u64),
    /// `park_scheduler_idle(scheduler, ms)`
    IdleWake(u64),
}

/// Which timeout budget a drain retry charges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BootDrainBudget {
    /// Do not increment `retries` or `ms_waits` (e.g. idle hook made immediate progress,
    /// or a future process timer deadline is still ahead).
    Uncharged,
    /// Legitimate external node/peer wait (`boot_external_wait_pending`); resets `ms_waits = 0`
    /// and only checks wall-clock `deadline` if one was configured.
    ExternalWait,
    /// Standard retry (`retries += 1`, bounded by `MAX_RETRIES` or `deadline`).
    Retry { reset_ms_waits: bool },
    /// Multi-scheduler sibling wait (`ms_waits += 1`, bounded by `MSCHEDULER_WAIT_BUDGET_MS` or `deadline`).
    SiblingWait,
}

/// Outcome of inspecting a drained scheduler for unresolved external conditions.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BootDrainDisposition {
    /// Recoverable stuck waiters were found (`init:boot` barrier or linked wait); wake them with `ok`.
    WakeStuck(Vec<dreamvm_term::Pid>),
    /// At least one unresolved external condition can still wake the computation.
    Wait {
        waiter: BootWaiter,
        park: BootDrainPark,
        budget: BootDrainBudget,
    },
    /// No external condition can wake any resident process and `target` has not exited.
    Quiescent,
}

/// Inspect a drained scheduler for unresolved external conditions.
pub(crate) fn classify_boot_drain(
    scheduler: &mut Scheduler,
    target: &dreamvm_term::Pid,
    observed_node_waiter: &mut Option<dreamvm_term::Pid>,
    idle_hook_progressed: bool,
) -> BootDrainDisposition {
    if scheduler.has_active_autoload() {
        return BootDrainDisposition::Wait {
            waiter: BootWaiter::Autoload,
            park: BootDrainPark::IdleWake(1),
            budget: BootDrainBudget::Retry {
                reset_ms_waits: false,
            },
        };
    }

    if idle_hook_progressed {
        return BootDrainDisposition::Wait {
            waiter: BootWaiter::IdleHook,
            park: BootDrainPark::Sleep(1),
            budget: BootDrainBudget::Uncharged,
        };
    }

    if scheduler.owner_transfer_pending() {
        return BootDrainDisposition::Wait {
            waiter: BootWaiter::SelectedContinuation,
            park: BootDrainPark::Io(10),
            budget: BootDrainBudget::Retry {
                reset_ms_waits: true,
            },
        };
    }

    if scheduler.selected_native_continuation_pending() {
        return BootDrainDisposition::Wait {
            waiter: BootWaiter::SelectedContinuation,
            park: BootDrainPark::Io(1),
            budget: BootDrainBudget::Retry {
                reset_ms_waits: true,
            },
        };
    }

    let hosted_io = scheduler.hosted_ingress_may_complete();
    let external_wait = hosted_io && scheduler.boot_external_wait_pending(observed_node_waiter);
    if external_wait {
        return BootDrainDisposition::Wait {
            waiter: BootWaiter::HostedIngress,
            park: BootDrainPark::Io(1),
            budget: BootDrainBudget::ExternalWait,
        };
    }

    let has_trap_waiting = scheduler.has_trap_waiting_resident();
    let sibling_may_compute = scheduler.sibling_may_compute_for(target);

    if has_trap_waiting {
        if sibling_may_compute {
            return BootDrainDisposition::Wait {
                waiter: BootWaiter::SiblingScheduler,
                park: BootDrainPark::Io(1),
                budget: BootDrainBudget::SiblingWait,
            };
        } else {
            return BootDrainDisposition::Wait {
                waiter: BootWaiter::TrapCompletion,
                park: BootDrainPark::Io(1),
                budget: BootDrainBudget::Retry {
                    reset_ms_waits: false,
                },
            };
        }
    }

    if sibling_may_compute {
        let next_timer_deadline = scheduler.next_process_timer_deadline();
        let poll_interval = if let Some(deadline) = next_timer_deadline {
            let now = dreamvm_timer::now_ms();
            if deadline > now {
                (deadline - now).min(MSCHEDULER_POLL_INTERVAL_MS)
            } else {
                0
            }
        } else {
            MSCHEDULER_POLL_INTERVAL_MS
        };
        let park = if hosted_io {
            BootDrainPark::Io(1)
        } else {
            BootDrainPark::IdleWake(poll_interval)
        };
        return BootDrainDisposition::Wait {
            waiter: BootWaiter::SiblingScheduler,
            park,
            budget: BootDrainBudget::SiblingWait,
        };
    }

    if !scheduler.port_table_mut().is_empty() {
        let park = if hosted_io {
            BootDrainPark::Io(1)
        } else {
            BootDrainPark::Sleep(1)
        };
        return BootDrainDisposition::Wait {
            waiter: BootWaiter::OpenPort,
            park,
            budget: BootDrainBudget::Retry {
                reset_ms_waits: false,
            },
        };
    }

    if hosted_io {
        return BootDrainDisposition::Wait {
            waiter: BootWaiter::HostedIngress,
            park: BootDrainPark::Io(1),
            budget: BootDrainBudget::Retry {
                reset_ms_waits: true,
            },
        };
    }

    if let Some(deadline) = scheduler.next_process_timer_deadline() {
        let now = dreamvm_timer::now_ms();
        if deadline > now {
            let mut wait_ms = (deadline - now).min(60_000);
            if scheduler.socket_delivery_registry().registration_count() > 0 {
                wait_ms = wait_ms.min(SOCKET_POLL_INTERVAL_MS);
            }
            return BootDrainDisposition::Wait {
                waiter: BootWaiter::ProcessTimer,
                park: BootDrainPark::IdleWake(wait_ms),
                budget: BootDrainBudget::Uncharged,
            };
        } else {
            return BootDrainDisposition::Wait {
                waiter: BootWaiter::ProcessTimer,
                park: BootDrainPark::Sleep(0),
                budget: BootDrainBudget::Uncharged,
            };
        }
    }

    let stuck_waiters = scheduler.recoverable_stuck_waiters();
    if !stuck_waiters.is_empty() {
        return BootDrainDisposition::WakeStuck(stuck_waiters);
    }

    BootDrainDisposition::Quiescent
}

/// Outcome of [`drive_until_exit`].
#[derive(Debug)]
enum DriveOutcome {
    /// Target process exited normally. Carries the X[0] return value.
    Returned(BootDriveTerm),
    /// Target process exited with `exit({...})` -- a structured abnormal exit
    /// where the reason term can be inspected for `{boot_failed, _}`
    /// envelopes.
    Abnormal(BootDriveTerm),
    /// Target process crashed in a way that produced a non-structured reason
    /// (uncaught exception in interpreter machinery, kill).
    /// The string is a diagnostic only.
    Crashed(String),
    /// The scheduler's start-type policy took the node down mid-script: a
    /// non-`temporary` application's top process exited and the OTP
    /// `application_controller` (the `kernel` pid) stopped, halting the node.
    /// Carries the reason term OTP threads into `init:crash("Kernel pid
    /// terminated", [application_controller, Reason])`. The OTP controller
    /// supplies a flattened `to_string(...)` charlist. Surfaced as a typed
    /// outcome so the caller can reproduce OTP's exit code and terminal line.
    NodeDown(BootDriveTerm),
    /// Scheduler drained with the target still alive. Carries the waiter the
    /// loop gave up on and a rendered snapshot of every live process at the
    /// drain point for the wedge diagnostic.
    Wedged {
        /// What the loop was still allowing to wake the node.
        waiter: BootWaiter,
        /// Snapshot of live processes at the drain point.
        snapshot: String,
    },
    /// Slot budget exhausted; the target did not reach a terminal state.
    BudgetExceeded,
    /// `erlang:halt/0,1,2` (or `init:stop/0,1`) was called during the script.
    /// This is a clean exit, not a boot failure. Carries the raw OTP exit code.
    HaltRequested(i32),
}

type BootDriveTerm = OwnedTerm;

/// Park the boot-eval driver thread for up to `wait_ms`, returning early the
/// moment its socket-delivery waker fires. Returns elapsed milliseconds,
/// clamped to `1..=wait_ms`, so liveness budgets charge the time actually spent
/// idle.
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

/// Build the terminal wedge outcome, naming the waiter the loop gave up on.
///
/// Rendering the snapshot is the expensive half and is identical everywhere;
/// the waiter is the half that differs per branch and used to be dropped.
fn wedged(scheduler: &mut Scheduler, waiter: BootWaiter) -> DriveOutcome {
    DriveOutcome::Wedged {
        waiter,
        snapshot: Scheduler::render_process_snapshot(scheduler),
    }
}

/// Park the boot-eval driver on the scheduler's own wake set for up to
/// `wait_ms`, returning elapsed milliseconds clamped the same way
/// [`park_idle`] clamps them.
///
/// Use this wherever the thing being waited for is produced by another
/// THREAD rather than by this scheduler. `park_idle` is
/// `thread::park_timeout`, and the only producer that can shorten it is the
/// socket-delivery registry's `unpark` callback -- so a sibling scheduler
/// routing a signal into this scheduler's inbox pokes `sched_inbox_notify`,
/// which `park_idle` does not listen to, and the signal waits out the whole
/// interval. `park_for_io` selects on that notify (plus port data, socket
/// delivery, and host ingress), so a cross-scheduler wake arrives as an
/// event, with `wait_ms` left as the backstop.
///
/// OTP wakes a sleeping scheduler the same way: enqueueing onto a sibling's
/// run queue calls `smp_notify_inc_runq` -> `wake_scheduler` -> `ssi_wake`
/// -> `erts_sched_finish_poke` (`erl_process.c`), which interrupts the
/// sleeper's pollset or sets its thread event. There is no polling interval
/// in that path.
///
/// `park_for_io` checks the Tokio runtime flavor itself and falls back to a
/// plain sleep when there is no multi-thread runtime to block on, so this is
/// safe inside `runtime.block_on(run_node(..))`.
fn park_scheduler_idle(scheduler: &mut Scheduler, wait_ms: u64) -> u64 {
    let start = std::time::Instant::now();
    scheduler.park_for_io_public(wait_ms);
    (start.elapsed().as_millis() as u64).clamp(1, wait_ms.max(1))
}

/// Drive the scheduler until `target` reaches a terminal state. Other
/// runnable processes interleave; `target` may park on a `receive` and only
/// progress when another process sends it a message. The slot budget keeps a
/// wedged boot finite.
fn drive_until_exit(
    scheduler: &mut Scheduler,
    target: &dreamvm_term::Pid,
    budget: usize,
    retry_sleep_budget_ms: u64,
    mut idle_hook: Option<&mut BootIdleHook<'_>>,
    mut progress_hook: Option<&mut BootProgressHook<'_>>,
) -> DriveOutcome {
    let mut scheduler = scheduler.drive_context();
    let mut mscheduler_wait_ms_total: u64 = 0;
    let mut retry_sleep_ms_total: u64 = 0;
    let mut observed_node_waiter = None;
    let mut node_termination: Option<(OwnedTerm, std::time::Instant)> = None;

    // This drive loop may already run inside an async runtime, so it cannot use
    // the scheduler's `block_on`-based I/O park. Register an `unpark` callback
    // with the socket-delivery registry instead. Other idle sources use the
    // polling intervals below as their backstop.
    let _boot_socket_waker = scheduler
        .socket_delivery_registry()
        .register_scoped_waker(std::sync::Arc::new({
            let driver = std::thread::current();
            move || driver.unpark()
        }));
    for _ in 0..budget {
        let result = loop {
            // Share boot's existing liveness allowance with the terminal
            // drain. Check every turn, including owner-action retries, so
            // continuously runnable work cannot withhold the final error.
            if node_termination.as_ref().is_some_and(|(_, started)| {
                started.elapsed() >= std::time::Duration::from_millis(retry_sleep_budget_ms)
            }) {
                scheduler.begin_vm_shutdown();
                return DriveOutcome::NodeDown(node_termination.take().unwrap().0);
            }
            if let Some(hook) = progress_hook.as_deref_mut() {
                hook(scheduler.scheduler_mut());
            }
            let result = scheduler.run_one_before_vm_close();
            if matches!(
                result,
                RunResult::ResidentActionWait(_)
                    | RunResult::ProfileDeliveryWait
                    | RunResult::TraceLifecycleWait
            ) {
                scheduler.park_for_io_public(MSCHEDULER_POLL_INTERVAL_MS);
                continue;
            }
            break result;
        };

        // A node-down verdict is final, but its original logger and teardown
        // work still needs ordinary code loading and term publication. Keep
        // the first reason and seal only after that work drains. OTP init's
        // terminate/3 likewise lets logger_simple_h finish before crash/2.
        if let RunResult::NodeTerminated(reason) = &result {
            node_termination.get_or_insert_with(|| (reason.clone(), std::time::Instant::now()));
            continue;
        }
        if node_termination.is_some() && !matches!(result, RunResult::HaltRequested(_)) {
            match result {
                RunResult::Drained => {
                    if scheduler.has_active_autoload()
                        || scheduler.owner_transfer_pending()
                        || scheduler.selected_native_continuation_pending()
                        || scheduler.has_trap_waiting_resident()
                    {
                        scheduler.park_for_io_public(MSCHEDULER_POLL_INTERVAL_MS);
                        continue;
                    }
                    scheduler.begin_vm_shutdown();
                    return DriveOutcome::NodeDown(node_termination.take().unwrap().0);
                }
                RunResult::ProcessCapacityWait(_) => {
                    // Capacity may never be released during terminal cleanup.
                    // Keep the original pending admission for the next turn,
                    // but do not await its epoch beyond the drain deadline.
                    scheduler.park_for_io_public(MSCHEDULER_POLL_INTERVAL_MS);
                }
                _ => {}
            }
            continue;
        }

        match result {
            RunResult::ProcessCapacityWait(wait) => {
                scheduler.park_for_process_capacity(wait);
                continue;
            }

            RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value) if pid == *target => {
                return DriveOutcome::Returned(value);
            }

            RunResult::Exited(pid, crate::SchedulerExitReason::Abnormal(reason), _)
                if pid == *target =>
            {
                return DriveOutcome::Abnormal(reason);
            }

            RunResult::Exception(pid, crate::SchedulerRunError::OwnedUncaughtException(exc))
                if pid == *target =>
            {
                return DriveOutcome::Abnormal(exc.reason().clone());
            }
            RunResult::Exception(pid, err) if pid == *target => {
                return DriveOutcome::Crashed(format!("{err:?}"));
            }
            RunResult::NodeTerminated(_) => unreachable!("node termination is retained above"),
            RunResult::HaltRequested(code) => {
                // A halt during the boot script is the normal exit path for
                // `-noshell -eval 'halt().'` and `-s init stop`. Surface it
                // as a typed outcome so callers can treat it as a clean exit
                // rather than a boot failure.
                if !scheduler.has_pending_init_stop() {
                    scheduler.begin_vm_shutdown();
                }
                return DriveOutcome::HaltRequested(code);
            }
            RunResult::Drained => {
                let idle_hook_progressed = if !scheduler.has_active_autoload() {
                    idle_hook
                        .as_deref_mut()
                        .is_some_and(|hook| hook(scheduler.scheduler_mut()))
                } else {
                    false
                };

                match classify_boot_drain(
                    scheduler.scheduler_mut(),
                    target,
                    &mut observed_node_waiter,
                    idle_hook_progressed,
                ) {
                    BootDrainDisposition::WakeStuck(stuck_waiters) => {
                        if retry_sleep_ms_total >= retry_sleep_budget_ms {
                            return wedged(scheduler.scheduler_mut(), BootWaiter::StuckWaiter);
                        }
                        for pid in stuck_waiters {
                            scheduler.queue_resident_wakeup(pid);
                        }
                        retry_sleep_ms_total += 1;
                        continue;
                    }
                    BootDrainDisposition::Quiescent => {
                        return wedged(scheduler.scheduler_mut(), BootWaiter::Quiescent);
                    }
                    BootDrainDisposition::Wait {
                        waiter,
                        park,
                        budget,
                    } => {
                        match budget {
                            BootDrainBudget::Uncharged => {}
                            BootDrainBudget::ExternalWait => {
                                mscheduler_wait_ms_total = 0;
                                retry_sleep_ms_total = retry_sleep_ms_total
                                    .saturating_add(1)
                                    .min(retry_sleep_budget_ms);
                            }
                            BootDrainBudget::Retry { reset_ms_waits } => {
                                if reset_ms_waits {
                                    mscheduler_wait_ms_total = 0;
                                }
                                if retry_sleep_ms_total >= retry_sleep_budget_ms {
                                    return wedged(scheduler.scheduler_mut(), waiter);
                                }
                            }
                            BootDrainBudget::SiblingWait => {
                                let next_timer_deadline = scheduler.next_process_timer_deadline();
                                if !scheduler.port_table_mut().is_empty()
                                    || next_timer_deadline.is_some()
                                {
                                    mscheduler_wait_ms_total = 0;
                                }
                                if mscheduler_wait_ms_total >= MSCHEDULER_WAIT_BUDGET_MS {
                                    return wedged(scheduler.scheduler_mut(), waiter);
                                }
                            }
                        }
                        let elapsed = match park {
                            BootDrainPark::Sleep(0)
                            | BootDrainPark::Io(0)
                            | BootDrainPark::IdleWake(0) => 0,
                            BootDrainPark::Sleep(ms) => park_idle(ms),
                            BootDrainPark::Io(ms) => {
                                scheduler.park_for_io_public(ms);
                                ms
                            }
                            BootDrainPark::IdleWake(ms) => {
                                park_scheduler_idle(scheduler.scheduler_mut(), ms)
                            }
                        };
                        match budget {
                            BootDrainBudget::Uncharged | BootDrainBudget::ExternalWait => {}
                            BootDrainBudget::Retry { .. } => {
                                retry_sleep_ms_total += elapsed;
                            }
                            BootDrainBudget::SiblingWait => {
                                mscheduler_wait_ms_total += elapsed;
                            }
                        }
                        continue;
                    }
                }
            }
            // Yielded / Waiting / other process's Exited|Exception -- keep
            // driving.
            //
            // A slot that ran a process ends the idle streak the two budgets
            // above measure, so both restart here. They bound how long this
            // loop may sit on a DRAINED queue without the node moving; a node
            // that just moved has not been sitting on anything.
            _ => {
                retry_sleep_ms_total = 0;
                mscheduler_wait_ms_total = 0;
                observed_node_waiter = None;
                continue;
            }
        }
    }
    if let Some((reason, _)) = node_termination {
        scheduler.begin_vm_shutdown();
        return DriveOutcome::NodeDown(reason);
    }
    DriveOutcome::BudgetExceeded
}

// ---------------------------------------------------------------------------
// Reason -> BootExecError extraction
// ---------------------------------------------------------------------------

fn boot_failed_to_error(reason: &OwnedTerm) -> BootExecError {
    if let Some(inner) = unpack_owned_boot_failed(reason) {
        if let Some(err) = decode_owned_prim_load(&inner) {
            return err;
        }
        if let Some(err) = decode_owned_kernel_process(&inner) {
            return err;
        }
        if let Some(err) = decode_owned_apply(&inner) {
            return err;
        }
    }
    BootExecError::DriverFailed {
        reason: reason.clone(),
    }
}

#[cfg(test)]
fn owned_tuple(source: &OwnedTerm) -> Option<Vec<erly_etf::Term>> {
    match &dreamvm_etf::owned_to_etf(source.clone()).ok()? {
        erly_etf::Term::Tuple(fields) => Some(fields.clone()),
        _ => None,
    }
}

fn owned_tuple_role(source: &OwnedTerm, index: usize) -> Option<OwnedTerm> {
    let path = dreamvm_term::OwnedTermRolePath::root()
        .tuple_field(index)
        .ok()?;
    let selected = source
        .clone()
        .select_same_backing_roles(Box::new([path]))
        .ok()?;
    selected.into_roles().pop()
}

#[cfg(test)]
fn etf_atom_str(term: &erly_etf::Term) -> Option<&str> {
    match term {
        erly_etf::Term::Atom(atom) => Some(atom.as_str()),
        _ => None,
    }
}

fn owned_protocol_event(source: &OwnedTerm) -> Option<dreamvm_term::OwnedTermBoundedVisitEvent> {
    struct FirstEvent(Option<dreamvm_term::OwnedTermBoundedVisitEvent>);
    impl dreamvm_term::OwnedTermBoundedVisitor for FirstEvent {
        type Error = ();
        fn visit(&mut self, event: dreamvm_term::OwnedTermBoundedVisitEvent) -> Result<(), ()> {
            self.0 = Some(event);
            Err(())
        }
    }
    let mut cursor = dreamvm_term::OwnedTermVisitCursor::new_with_deferred_magic(source.clone());
    cursor.reserve_work_capacity(8).ok()?;
    let mut first = FirstEvent(None);
    let _ = cursor.resume(&mut first, 1);
    first.0
}

fn owned_protocol_tuple(source: &OwnedTerm, arity: usize) -> bool {
    matches!(owned_protocol_event(source), Some(dreamvm_term::OwnedTermBoundedVisitEvent::BeginTuple { arity: actual }) if actual == arity)
}

fn owned_protocol_atom(source: &OwnedTerm, index: usize) -> Option<Atom> {
    match owned_protocol_event(&owned_tuple_role(source, index)?)? {
        dreamvm_term::OwnedTermBoundedVisitEvent::Atom(atom) => Some(atom),
        _ => None,
    }
}

fn owned_protocol_arity(source: &OwnedTerm, index: usize) -> Option<usize> {
    match owned_protocol_event(&owned_tuple_role(source, index)?)? {
        dreamvm_term::OwnedTermBoundedVisitEvent::Small(value) => usize::try_from(value).ok(),
        _ => None,
    }
}

fn unpack_owned_boot_failed(reason: &OwnedTerm) -> Option<OwnedTerm> {
    if !owned_protocol_tuple(reason, 2) || owned_protocol_atom(reason, 0)?.as_str() != "boot_failed"
    {
        return None;
    }
    owned_tuple_role(reason, 1)
}

fn decode_owned_prim_load(inner: &OwnedTerm) -> Option<BootExecError> {
    if !owned_protocol_tuple(inner, 3) || owned_protocol_atom(inner, 0)?.as_str() != "prim_load" {
        return None;
    }
    Some(BootExecError::PrimLoad {
        module: owned_protocol_atom(inner, 1)?.as_str().to_string(),
        reason: owned_tuple_role(inner, 2)?,
    })
}

fn decode_owned_kernel_process(inner: &OwnedTerm) -> Option<BootExecError> {
    if !owned_protocol_tuple(inner, 6)
        || owned_protocol_atom(inner, 0)?.as_str() != "kernel_process"
    {
        return None;
    }
    Some(BootExecError::KernelProcess {
        server: owned_protocol_atom(inner, 1)?.as_str().to_string(),
        module: owned_protocol_atom(inner, 2)?.as_str().to_string(),
        function: owned_protocol_atom(inner, 3)?.as_str().to_string(),
        arity: owned_protocol_arity(inner, 4)?,
        reason: owned_tuple_role(inner, 5)?,
    })
}

fn decode_owned_apply(inner: &OwnedTerm) -> Option<BootExecError> {
    if !owned_protocol_tuple(inner, 5) || owned_protocol_atom(inner, 0)?.as_str() != "apply" {
        return None;
    }
    Some(BootExecError::ApplyFailed {
        module: owned_protocol_atom(inner, 1)?.as_str().to_string(),
        function: owned_protocol_atom(inner, 2)?.as_str().to_string(),
        arity: owned_protocol_arity(inner, 3)?,
        reason: owned_tuple_role(inner, 4)?,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_apply_failure_retains_native_resource_reason() {
        std::thread::Builder::new()
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                let payload = Arc::new(());
                let weak = Arc::downgrade(&payload);
                let resource = dreamvm_resources::Resource::new_unregistered(payload);
                let reference = resource.as_resource_ref();
                let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new())
                    .expect("qualified test VM clock");
                scheduler
                    .kernel
                    .claim_resident_home()
                    .expect("the regression publishes on its actual owner thread");
                let target = scheduler.test_admit_resident(SpawnOpts::default());
                let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                    let reason = builder.resource(reference.clone())?;
                    let tag = builder.atom(Atom::known("apply"))?;
                    let module = builder.atom(Atom::known("boot_resource_probe"))?;
                    let function = builder.atom(Atom::known("start"))?;
                    let arity = builder.small(0)?;
                    let inner = builder.tuple(&[tag, module, function, arity, reason])?;
                    let outer_tag = builder.atom(Atom::known("boot_failed"))?;
                    let outer = builder.tuple(&[outer_tag, inner])?;
                    builder.select_result(outer)
                })
                .expect("the actual resource directive plan is valid");
                assert!(
                    scheduler
                        .kernel
                        .publish_selected_message_build_plan(&target, plan, false)
                        .expect("the selected mailbox publishes the directive")
                        .is_some()
                );
                let envelope = (0..64)
                    .find_map(|_| match scheduler.test_take_mailbox_message(&target) {
                        Ok(Some(value)) => Some(value),
                        Ok(None) => None,
                        Err(
                            crate::process_kernel::SelectedFileDeviceMailboxTakeFailure::Source(
                                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                            ),
                        ) => None,
                        Err(error) => panic!("directive observation failed: {error:?}"),
                    })
                    .expect("the actual owned directive arrives");
                let inner = owned_tuple_role(&envelope, 1).expect("inner directive role");
                let original = owned_tuple_role(&inner, 4).expect("original resource reason role");
                let BootExecError::ApplyFailed {
                    module,
                    function,
                    arity,
                    reason,
                } = boot_failed_to_error(&envelope)
                else {
                    panic!("the native resource must not prevent directive classification");
                };
                assert_eq!(
                    (module.as_str(), function.as_str(), arity),
                    ("boot_resource_probe", "start", 0)
                );
                assert!(reason.has_same_retained_root(&original));
                assert!(
                    reason
                        .as_resource_ref()
                        .expect("valid retained resource")
                        .is_some()
                );
                drop(original);
                drop(inner);
                drop(envelope);
                drop(reference);
                drop(resource);
                drop(scheduler);
                assert!(
                    weak.upgrade().is_some(),
                    "the returned reason keeps its resource alive"
                );
                drop(reason);
                assert!(
                    weak.upgrade().is_none(),
                    "dropping the final reason releases its resource"
                );
            })
            .expect("canonical test thread starts")
            .join()
            .expect("resource protocol regression succeeds");
    }

    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript};
    use dreamvm_ir::lower;
    use dreamvm_process::SpawnOpts;
    use dreamvm_resources::socket_delivery::{ActiveMode, SocketKind, SocketMessage};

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

    fn load_io_dependencies(sched: &mut Scheduler) {
        for name in ["erlang", "lists"] {
            let bytes = dreamvm_test_fixtures::otp_fixture_bytes(name)
                .expect("pinned I/O dependency fixture present");
            let repr = dreamvm_loader::parse_beam(bytes).expect("parse pinned I/O dependency");
            let module = lower(&repr, &BifTable::new()).expect("lower pinned I/O dependency");
            sched
                .activate_portable_module(Arc::new(module))
                .expect("activate pinned I/O dependency");
        }
    }

    /// Register the embedded `user` I/O server before dispatching `-run` or
    /// `-s`. After this, `whereis(user)` resolves to a live pid.
    fn bring_up_user_io(sched: &mut Scheduler) -> dreamvm_term::Pid {
        let user = bring_up_user_io_unadmitted(sched);
        admit_boot_init_identity(sched).expect("original I/O boot admits its init relay");
        user
    }

    /// Everything `bring_up_user_io` does except admitting the init relay as
    /// the boot init identity.
    fn bring_up_user_io_unadmitted(sched: &mut Scheduler) -> dreamvm_term::Pid {
        load_io_dependencies(sched);
        // Atom formatting reaches erl_features through erl_scan. Once the
        // relay exists, init queries use the real wrapper and that owner.
        let init = dreamvm_loader::parse_beam(
            dreamvm_test_fixtures::otp_fixture_bytes("init")
                .expect("pinned init wrapper fixture present"),
        )
        .expect("parse pinned init wrapper");
        let init = lower(&init, &BifTable::new()).expect("lower pinned init wrapper");
        sched
            .activate_portable_module(Arc::new(init))
            .expect("activate pinned init wrapper");
        BootExecutor::new(sched)
            .run(&apply_script("dreamvm_user_io", "ensure_kernel_io"))
            .unwrap_or_else(|error| {
                panic!("dreamvm_user_io:ensure_kernel_io must register user: {error}")
            });
        let user_idx = sched.atom_table().intern("user").expect("intern user");
        match sched.test_with_resident_ops(|residents| residents.whereis_name(&user_idx)) {
            Some(dreamvm_process::RegName::Pid(pid)) => pid,
            other => panic!("user must be registered to a pid after bring-up, got {other:?}"),
        }
    }

    /// A `-run` or `-s` boot process uses the `user` I/O server as its group
    /// leader, matching OTP.
    ///
    /// The driver executes each `apply` inline, so spawned children inherit its
    /// group leader. This test has a child call `io:format/1` and waits for its
    /// reply; a self-led driver would strand the I/O request and wedge the boot.
    #[test]
    fn boot_process_child_io_format_does_not_wedge_under_user_gl() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("I/O test runtime");
        let _runtime_context = runtime.enter();
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
            return;
        };
        let dir = unique_tmpdir("gl-child-io");

        // The monitor and receive keep the parent alive until the child's I/O
        // request completes.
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

        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut sched =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        let user_pid = bring_up_user_io(&mut sched);
        // Load `io_lib` from stdlib so the test covers a successful I/O
        // round-trip rather than an `undef` failure.
        seed_otp_stdlib_code_path(&sched);

        load_beam(&mut sched, &dir, "gltest_child_io");

        BootExecutor::new(&mut sched)
            .with_apply_slot_budget(2_000_000)
            .run(&apply_script("gltest_child_io", "go"))
            .unwrap_or_else(|error| panic!("boot-process child io:format must reach the user I/O server and return: {error}"));

        // The user io server must still be alive (the child's io_request was
        // answered by it, not stranded on a dead pid).
        assert!(
            sched.test_contains_resident(&user_pid),
            "user io server must remain live after serving the boot child io_request"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `io:format("~s", [Chardata])` with a codepoint > 255 must raise
    /// `error:badarg` at the Latin-1 bound, matching the pinned OTP. OTP's `~s`
    /// control accepts list integers only in `0..=255`.
    ///
    /// This exercises the io_server round-trip path (the `user` group leader):
    /// the GL applies `io_lib:format/2`, which raises on the over-255 `~s`
    /// argument; its catch arm replies `{io_reply, Ref, {error, request}}`,
    /// which `io.erl::o_request/2` maps to `error:badarg` via `conv_reason/1`.
    /// The boot process runs under the `user` group leader, so the assertion
    /// covers the I/O-server request and reply path rather than the direct
    /// stdout fallback.
    #[test]
    fn boot_io_format_tilde_s_codepoint_over_255_raises_badarg_under_user_gl() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("I/O test runtime");
        let _runtime_context = runtime.enter();
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
            return;
        };
        let dir = unique_tmpdir("tilde-s-latin1");

        // `~ts` is the Unicode form and intentionally accepts codepoints above
        // 255; this test covers only the Latin-1 `~s` control.
        compile(
            &erlc,
            &dir,
            "tilde_s_latin1",
            "-module(tilde_s_latin1).\n\
             -export([go/0]).\n\
             go() ->\n\
                 %% A plain format proves io_lib is loaded, so a\n\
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

        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut sched =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        let _user_pid = bring_up_user_io(&mut sched);
        // `~p` formats atoms through `erl_features`, which asks the loaded OTP
        // `init` for its arguments. Only the admitted boot init process may
        // project them, as in the daemon; otherwise its sink drops the query
        // and the user io server waits on it forever.
        admit_boot_init_identity(&mut sched).expect("the init sink is the boot init identity");
        // Loading `io_lib` ensures `badarg` comes from the `~s` bound rather
        // than an unavailable formatter.
        seed_otp_stdlib_code_path(&sched);

        load_beam(&mut sched, &dir, "tilde_s_latin1");

        BootExecutor::new(&mut sched)
            .with_apply_slot_budget(2_000_000)
            .run(&apply_script("tilde_s_latin1", "go"))
            .unwrap_or_else(|error| {
                panic!(
                    "io:format(\"~s\", [Chardata with codepoint > 255]) must raise error:badarg \
                     under the user GL (latin1 bound; OTP io.erl o_request -> conv_reason(request) \
                     -> badarg): {error}"
                )
            });

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// OTP's `init` answers every public query. A sink that is not the admitted
    /// boot init identity cannot project the launch arguments, and must say so
    /// to the caller rather than drop the request and leave it waiting forever.
    #[test]
    fn unadmitted_init_sink_fails_the_caller_instead_of_hanging_it() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("I/O test runtime");
        let _runtime_context = runtime.enter();
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
            return;
        };
        let dir = unique_tmpdir("init-unadmitted");

        compile(
            &erlc,
            &dir,
            "init_unadmitted",
            "-module(init_unadmitted).\n\
             -export([go/0]).\n\
             go() ->\n\
                 {Pid, Ref} = spawn_monitor(fun() -> init:get_arguments() end),\n\
                 receive\n\
                     {'DOWN', Ref, process, Pid, {init_identity_not_admitted, get_arguments}} -> ok;\n\
                     {'DOWN', Ref, process, Pid, Other} -> exit({wrong_reason, Other})\n\
                 after 5000 -> exit(init_query_hung)\n\
                 end.\n",
        );

        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut sched =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        let _user_pid = bring_up_user_io_unadmitted(&mut sched);
        seed_otp_stdlib_code_path(&sched);

        load_beam(&mut sched, &dir, "init_unadmitted");

        BootExecutor::new(&mut sched)
            .with_apply_slot_budget(2_000_000)
            .run(&apply_script("init_unadmitted", "go"))
            .unwrap_or_else(|error| {
                panic!("an unadmitted init sink must fail its caller: {error}")
            });

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The boot process observes `whereis(user)` as its group leader, matching
    /// OTP's `-run` and `-s` processes.
    ///
    /// The fixture exits with `{gl_mismatch, GL, User}` if the identities differ,
    /// turning the BEAM invariant into an executor failure.
    #[test]
    fn boot_process_group_leader_is_user() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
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

        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut sched =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        let _user_pid = bring_up_user_io(&mut sched);

        load_beam(&mut sched, &dir, "gltest_gl_user");

        BootExecutor::new(&mut sched)
            .run(&apply_script("gltest_gl_user", "go"))
            .expect("boot-process group_leader() must equal whereis(user)");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The kernel-io bring-up boot (`dreamvm_user_io:ensure_kernel_io/0`) runs
    /// *before* `user` exists -- it is what registers it. The GL resolution must
    /// gracefully no-op in that window (leave the boot driver's GL unset so the
    /// self-fallback / stdout fast path holds) rather than failing. This proves
    /// the neither-`user`-nor-`init` branch of `BootDriverPreparation::snapshot`.
    #[test]
    fn kernel_io_bring_up_boot_succeeds_with_no_user_yet() {
        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
        let _ = dreamvm_bif_maps::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut sched =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        load_io_dependencies(&mut sched);
        let user_idx = sched.atom_table().intern("user").expect("intern user");
        // Precondition: no `user` registered yet.
        assert!(
            sched
                .test_with_resident_ops(|residents| residents.whereis_name(&user_idx))
                .is_none(),
            "user must be unregistered before the bring-up boot"
        );

        BootExecutor::new(&mut sched)
            .run(&apply_script("dreamvm_user_io", "ensure_kernel_io"))
            .unwrap_or_else(|error| {
                panic!("kernel-io bring-up must succeed before user registration: {error}")
            });

        // Postcondition: the bring-up registered `user`.
        assert!(
            matches!(
                sched.test_with_resident_ops(|residents| residents.whereis_name(&user_idx)),
                Some(dreamvm_process::RegName::Pid(_))
            ),
            "ensure_kernel_io must register user"
        );
    }

    /// A minimal scheduler does not boot init implicitly. Both immutable ETF
    /// conversion and later BEAM metadata observe explicit boot admission,
    /// even when the original closure predates that boot.
    #[test]
    fn preinit_local_fun_projects_the_original_explicit_boot_identity() {
        let mut sched =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("test VM clock");
        load_io_dependencies(&mut sched);
        let fixture = dreamvm_test_fixtures::fixture_path("convergence_fun_identity");
        let owner = load_beam(
            &mut sched,
            fixture.parent().unwrap(),
            "convergence_fun_identity",
        );
        let function = sched.atom_table().intern("make_local").unwrap();
        let entry = sched
            .prepare_selected_direct_entry(function, &[erly_etf::Term::SmallInteger(7)])
            .unwrap();
        let pid = sched.spawn_activated_module(owner, entry, SpawnOpts::default());
        let mut original_fun = None;
        for _ in 0..1_000 {
            match sched.run_one() {
                RunResult::Exited(exited, _, value) if exited == pid => {
                    original_fun = Some(value);
                    break;
                }
                RunResult::Exception(exited, error) if exited == pid => {
                    panic!("original fun creation failed: {error:?}");
                }
                _ => {}
            }
        }
        let original_fun = original_fun.expect("real pre-init closure completes");
        let init_name = sched.atom_table().intern("init").unwrap();
        assert!(
            sched
                .test_with_resident_ops(|ops| ops.whereis_name(&init_name))
                .is_none()
        );
        assert_eq!(
            sched
                .vm_identity_domain()
                .init_process_pid()
                .local_parts(sched.vm_identity_domain()),
            Some((0, 0)),
        );
        BootExecutor::new(&mut sched)
            .run(&apply_script(
                "convergence_fun_identity",
                "store_preinit_fun",
            ))
            .expect("minimal application execution does not create init");
        BootExecutor::new(&mut sched)
            .run(&apply_script("dreamvm_user_io", "ensure_init_relay"))
            .expect("explicit original init relay bring-up");
        admit_boot_init_identity(&mut sched).expect("original boot caller admits its relay");
        let init = sched.vm_identity_domain().init_process_pid();
        assert!(sched.kernel.state().live_set_handle().contains(&init));
        let erly_etf::Term::NewFun(ref encoded) = dreamvm_etf::owned_to_etf(original_fun).unwrap()
        else {
            panic!("the original detached value remains a local fun");
        };
        assert_eq!(encoded.pid, init.to_erly());
        BootExecutor::new(&mut sched)
            .run(&apply_script(
                "convergence_fun_identity",
                "stored_init_identity",
            ))
            .expect("pre-init closure metadata and selected ETF retain stable boot identity");
    }

    /// Before `user` exists the boot driver adopts `init` as its group leader,
    /// which is the state OTP boots into: `init:boot/1` registers `init` before
    /// it reads the boot script (`erts/preloaded/src/init.erl`), so everything
    /// the script starts already has `init` as its group leader.
    ///
    /// That inheritance is what `application_master:init/3` tests -- it records
    /// the atom `init` only when `group_leader() == whereis(init)` holds at its
    /// start, and only that atom makes `relay_to_group_leader/2` re-read
    /// `whereis(user)` per request (`lib/kernel/src/application_master.erl`).
    /// With no fallback the driver stays its own group leader, that test fails,
    /// and every application master relays io to a pid that dies with the
    /// driver.
    ///
    /// The fixture exits with `{gl_mismatch, GL, Init, User}` if the driver's
    /// group leader is not the registered `init`, turning the BEAM invariant
    /// into an executor failure.
    #[test]
    fn boot_process_group_leader_falls_back_to_init_before_user_exists() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
            return;
        };
        let dir = unique_tmpdir("gl-is-init");

        compile(
            &erlc,
            &dir,
            "gltest_gl_init",
            "-module(gltest_gl_init).\n\
             -export([go/0]).\n\
             go() ->\n\
                 GL = group_leader(),\n\
                 Init = whereis(init),\n\
                 User = whereis(user),\n\
                 case GL =:= Init andalso User =:= undefined of\n\
                     true -> ok;\n\
                     false -> exit({gl_mismatch, GL, Init, User})\n\
                 end.\n",
        );

        let mut sched =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        BootExecutor::new(&mut sched)
            .run(&apply_script("dreamvm_user_io", "ensure_init_relay"))
            .expect("ensure_init_relay must register init without registering user");
        let init_idx = sched.atom_table().intern("init").expect("intern init");
        let init_pid =
            match sched.test_with_resident_ops(|residents| residents.whereis_name(&init_idx)) {
                Some(dreamvm_process::RegName::Pid(pid)) => pid,
                other => panic!("init must be registered to a pid after bring-up, got {other:?}"),
            };

        load_beam(&mut sched, &dir, "gltest_gl_init");

        BootExecutor::new(&mut sched)
            .run(&apply_script("gltest_gl_init", "go"))
            .expect("boot-process group_leader() must equal whereis(init) before user exists");

        // Idempotence: the later kernel-io bring-up guards the same name, so a
        // second pass must keep the identity the application masters recorded.
        BootExecutor::new(&mut sched)
            .run(&apply_script("dreamvm_user_io", "ensure_init_relay"))
            .expect("ensure_init_relay must be idempotent");
        assert_eq!(
            sched.test_with_resident_ops(|residents| residents.whereis_name(&init_idx)),
            Some(dreamvm_process::RegName::Pid(init_pid)),
            "a second ensure_init_relay must not replace the registered init"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_port_registration_is_not_a_boot_group_leader() {
        let mut sched =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let user_idx = sched.atom_table().intern("user").expect("intern user");
        let port = sched
            .vm_identity_domain()
            .mint_port(7)
            .expect("valid VM-local user port");
        sched
            .test_with_resident_ops(|residents| residents.register_port(user_idx, port))
            .expect("register user port");

        let script = apply_script("dreamvm_user_io", "ensure_kernel_io");
        let driver =
            start_boot_driver(&mut sched, &script, None, &std::collections::HashMap::new())
                .expect("prepare boot driver");
        assert_eq!(
            sched
                .test_with_resident(&driver, |process| process.group_leader.clone())
                .expect("resident boot driver"),
            None
        );
    }

    #[test]
    fn boot_driver_is_observable_before_its_first_slot() {
        let mut sched =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let script = apply_script("dreamvm_user_io", "ensure_kernel_io");
        let driver =
            start_boot_driver(&mut sched, &script, None, &std::collections::HashMap::new())
                .expect("prepare boot driver");
        let (module, function, arity) = sched
            .test_with_resident(&driver, |process| process.initial_call.clone())
            .flatten()
            .expect("fixed boot initial-call atoms are interned");

        assert_eq!(module.atom().as_str(), "erlang");
        assert_eq!(function.atom().as_str(), "apply");
        assert_eq!(arity, 2);
    }

    /// Locate `erlc` in the pinned OTP test installation.
    fn erlc_path() -> Option<PathBuf> {
        let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
            .ok()?
            .executable("erlc")
            .ok()?;
        erlc.is_file().then_some(erlc)
    }

    /// Seed the scheduler's code path with the pinned OTP's `stdlib` and `kernel`
    /// `ebin` dirs, plus `init.beam`, so on-demand loading can resolve real stdlib modules (e.g.
    /// `io_lib`) in a unit harness. Without this an `apply(io_lib, format, _)`
    /// inside `dreamvm_user_io` raises `undef`, which the server catches and
    /// answers `{error, request}` -- a real `io:format` failure that a
    /// discard-the-reply io path would silently swallow.
    fn seed_otp_stdlib_code_path(sched: &Scheduler) {
        let Ok(otp) = dreamvm_test_toolchain::OtpInstallation::discover() else {
            return;
        };
        let lib = otp.root().join("lib");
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
            // Public `init:*` queries run through the loaded OTP `init` module
            // (the registered relay serves its request/reply), and `~p` reaches
            // it via `erl_scan` -> `erl_features:init_features/0`. Offer only
            // `init.beam`: the rest of `erts` would shadow the harness's own
            // runtime modules.
            if name.starts_with("erts-") {
                let init = entry.path().join("ebin").join("init.beam");
                let only_init = unique_tmpdir("init-ebin");
                if init.is_file() && std::fs::copy(&init, only_init.join("init.beam")).is_ok() {
                    cp.add_pathz(only_init);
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

    #[test]
    fn boot_parallel_prim_load_preserves_order_hooks_status_and_failure_prefix() {
        std::thread::Builder::new()
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                let erlc = erlc_path().expect("pinned OTP compiler");
                let dir = unique_tmpdir("parallel-prim-load");
                for name in ["boot_parallel_z", "boot_parallel_a", "boot_parallel_later"] {
                    compile(
                        &erlc,
                        &dir,
                        name,
                        &format!("-module({name}).\n-export([go/0]).\ngo() -> ok.\n"),
                    );
                }
                compile(
                    &erlc,
                    &dir,
                    "boot_parallel_hook",
                    r#"
-module(boot_parallel_hook).
-on_load(init/0).
-export([go/0]).
init() ->
    ok = boot_parallel_z:go(),
    ok = boot_parallel_a:go(),
    false = erlang:function_exported(boot_parallel_later, go, 0),
    ok.
go() -> ok.
"#,
                );
                compile(
                    &erlc,
                    &dir,
                    "boot_parallel_observer",
                    r#"
-module(boot_parallel_observer).
-export([go/0, complete/0]).
go() ->
    {starting, parallel_phase} = init:get_status(),
    ok = boot_parallel_hook:go(),
    ok = boot_parallel_later:go().
complete() ->
    {started, parallel_phase} = init:get_status(),
    true = unregister(erl_prim_loader),
    {ok, _} = erl_prim_loader:start(),
    {ok, _} = code_server:start_link(["/", embedded]),
    Loaded = code:all_loaded(),
    true = lists:keymember(boot_parallel_z, 1, Loaded),
    true = lists:keymember(boot_parallel_a, 1, Loaded),
    true = lists:keymember(boot_parallel_hook, 1, Loaded),
    true = lists:keymember(boot_parallel_later, 1, Loaded),
    ok.
"#,
                );
                let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
                load_io_dependencies(&mut scheduler);
                seed_otp_stdlib_code_path(&scheduler);
                scheduler.code_path_mut().add_patha(dir.clone());
                BootExecutor::new(&mut scheduler)
                    .run(&apply_script("dreamvm_user_io", "ensure_init_relay"))
                    .unwrap();
                admit_boot_init_identity(&mut scheduler).unwrap();
                let otp = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
                let erts = std::fs::read_dir(otp.root().join("lib")).unwrap()
                    .map(|entry| entry.unwrap().path())
                    .find(|path| path.file_name().unwrap().to_string_lossy().starts_with("erts-"))
                    .unwrap();
                load_beam(&mut scheduler, &erts.join("ebin"), "erl_prim_loader");
                let names = [
                    "boot_parallel_z",
                    "boot_parallel_a",
                    "boot_parallel_z",
                    "boot_parallel_hook",
                    "boot_parallel_later",
                    "boot_parallel_observer",
                ];
                let mut script = apply_script("boot_parallel_observer", "go");
                script.instructions.insert(
                    0,
                    BootInstruction::PrimLoad(names.iter().map(|name| Atom::known(name)).collect()),
                );
                script.instructions.insert(
                    0,
                    BootInstruction::Progress(erly_etf::Term::Atom(Atom::known("parallel_phase"))),
                );
                BootExecutor::new(&mut scheduler)
                    .with_init_status_lifecycle()
                    .run(&script)
                    .unwrap_or_else(|error| panic!("{error}"));
                let mut server = scheduler.env.code_server.lock().unwrap();
                let claim = server.claim_boot_loaded().unwrap();
                let notified: Vec<_> = claim
                    .entries()
                    .map(|entry| entry.module.as_str().to_owned())
                    .collect();
                assert_eq!(
                    notified,
                    [
                        "boot_parallel_hook",
                        "boot_parallel_z",
                        "boot_parallel_a",
                        "boot_parallel_hook",
                        "boot_parallel_later",
                        "boot_parallel_observer"
                    ]
                );
                assert!(claim.entries().all(|entry| entry.filename == dir.join(format!("{}.beam", entry.module.as_str()))));
                server.cancel_boot_loaded_claim(claim).unwrap();
                drop(server);
                BootExecutor::new(&mut scheduler)
                    .run(&apply_script("boot_parallel_observer", "complete"))
                    .unwrap_or_else(|error| panic!("{error}"));

                let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
                scheduler.code_path_mut().add_pathz(dir.clone());
                let mut script = apply_script("boot_parallel_a", "go");
                script.instructions = vec![BootInstruction::PrimLoad(
                    [
                        "boot_parallel_z",
                        "boot_missing_z",
                        "boot_missing_a",
                        "boot_parallel_a",
                    ]
                    .iter()
                    .map(|name| Atom::known(name))
                    .collect(),
                )];
                match BootExecutor::new(&mut scheduler).run(&script).unwrap_err() {
                    BootExecError::PrimLoad { module, reason } => {
                        assert_eq!(module, "boot_missing_z");
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(reason).unwrap(),
                            erly_etf::Term::Atom(Atom::known("nofile"))
                        );
                    }
                    error => panic!("expected the first authored missing module: {error:?}"),
                }
                let mut server = scheduler.env.code_server.lock().unwrap();
                assert!(server.is_loaded(&Atom::known("boot_parallel_z")));
                assert!(!server.is_loaded(&Atom::known("boot_parallel_a")));
                let claim = server.claim_boot_loaded().unwrap();
                assert_eq!(
                    claim
                        .entries()
                        .map(|entry| entry.module.clone())
                        .collect::<Vec<_>>(),
                    vec![Atom::known("boot_parallel_z")]
                );
                server.cancel_boot_loaded_claim(claim).unwrap();
                drop(server);
                let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
                scheduler.code_path_mut().add_pathz(dir.clone());
                load_beam(&mut scheduler, &dir, "boot_parallel_z");
                let mut script = apply_script("boot_parallel_a", "go");
                script.instructions.clear();
                BootExecutor::new(&mut scheduler).run(&script).unwrap();
                let epoch = scheduler.env.modules.code_load_epoch();
                let before = epoch.load();
                let modules = ["boot_parallel_a", "boot_parallel_z", "boot_parallel_later"]
                    .map(Atom::known).to_vec();
                let callable_updates = {
                    let server = scheduler.env.code_server.lock().unwrap();
                    modules.iter().filter(|module| !server.is_loaded(module)).count() as u64
                };
                script.instructions = vec![BootInstruction::PrimLoad(modules)];
                BootExecutor::new(&mut scheduler).run(&script).unwrap();
                // ModuleEntry::set_callable advances this shared invalidation
                // epoch for each new callable. The remaining debit must be
                // exactly one dispatch-snapshot publication for the cohort.
                assert_eq!(
                    epoch.load() - before - callable_updates, 1,
                    "normal cohort has one generation publication, including already-loaded positions"
                );
                let mut server = scheduler.env.code_server.lock().unwrap();
                let claim = server.claim_boot_loaded().unwrap();
                assert_eq!(
                    claim.entries().map(|entry| entry.module.clone()).collect::<Vec<_>>(),
                    vec![Atom::known("boot_parallel_a"), Atom::known("boot_parallel_later")]
                );
                server.cancel_boot_loaded_claim(claim).unwrap();
                drop(server);
                compile(
                    &erlc, &dir, "boot_parallel_reloader", r#"
-module(boot_parallel_reloader).
-on_load(init/0).
-export([go/0]).
init() -> true = code:delete(boot_parallel_z), ok.
go() -> ok.
"#);
                let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
                scheduler.code_path_mut().add_pathz(dir.clone());
                load_beam(&mut scheduler, &dir, "boot_parallel_z");
                script.instructions = vec![BootInstruction::PrimLoad(
                    ["boot_parallel_reloader", "boot_parallel_z"]
                        .iter().map(|name| Atom::known(name)).collect()
                )];
                BootExecutor::new(&mut scheduler).run(&script).unwrap();
                assert!(
                    scheduler.env.code_server.lock().unwrap().is_loaded(&Atom::known("boot_parallel_z")),
                    "hook deletion refreshes an initially loaded tail member"
                );

                compile(
                    &erlc, &dir, "boot_parallel_bad_hook", r#"
-module(boot_parallel_bad_hook).
-on_load(init/0).
-export([go/0]).
init() -> rejected.
go() -> ok.
"#);
                let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
                scheduler.code_path_mut().add_pathz(dir.clone());
                script.instructions = vec![BootInstruction::PrimLoad(
                    ["boot_parallel_z", "boot_parallel_bad_hook", "boot_parallel_a"]
                        .iter().map(|name| Atom::known(name)).collect()
                )];
                match BootExecutor::new(&mut scheduler).run(&script).unwrap_err() {
                    BootExecError::PrimLoad { module, reason } => {
                        assert_eq!(module, "boot_parallel_bad_hook");
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(reason).unwrap(),
                            erly_etf::Term::Atom(Atom::known("on_load_failure"))
                        );
                    }
                    error => panic!("expected the failing hook: {error:?}"),
                }
                let server = scheduler.env.code_server.lock().unwrap();
                assert!(server.is_loaded(&Atom::known("boot_parallel_z")));
                assert!(!server.is_loaded(&Atom::known("boot_parallel_bad_hook")));
                assert!(!server.is_loaded(&Atom::known("boot_parallel_a")));
                drop(server);
                std::fs::remove_dir_all(dir).unwrap();
            })
            .unwrap()
            .join()
            .unwrap();
    }

    fn load_beam(
        sched: &mut Scheduler,
        dir: &Path,
        name: &str,
    ) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
        let bytes = std::fs::read(dir.join(format!("{name}.beam"))).expect("read .beam");
        let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
        let module = lower(&repr, &BifTable::new()).expect("lower .beam");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("portable fixture activates and publishes atomically")
    }

    /// A boot-eval stop notice precedes runtime application cleanup. The
    /// controller drive context must preserve actual callback admission until
    /// the runtime completes the retained stop transaction. A real I/O reply
    /// through init is required before the callback returns its built tuple.
    #[test]
    fn boot_stop_notice_preserves_callback_admission_until_completion() {
        std::thread::Builder::new()
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()
                    .expect("stop admission runtime");
                let _runtime_context = runtime.enter();
                let Some(erlc) = erlc_path() else {
                    eprintln!("skipping: mise OTP 29.0.5 not installed");
                    return;
                };
                let dir = unique_tmpdir("stop-admission");
                compile(
                    &erlc,
                    &dir,
                    "boot_stop_admission",
                    "-module(boot_stop_admission).\n\
                     -export([go/0, callback/1]).\n\
                     go() -> init:stop(), receive after infinity -> ok end.\n\
                     callback(Value) -> ok = io:format(whereis(init), \"shutdown callback~n\", []), {Value, [1,2,3]}.\n",
                );
                let mut bifs = BifTable::new();
                bifs.extend_process_bif_resolver();
                let mut scheduler = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
                load_io_dependencies(&mut scheduler);
                let otp = dreamvm_test_toolchain::OtpInstallation::discover()
                    .expect("the pinned compiler installation remains available");
                let init_bytes = std::fs::read(
                    otp.app_ebin("erts").expect("preloaded module directory").join("init.beam"),
                ).expect("read real OTP init wrapper");
                let init_repr = dreamvm_loader::parse_beam(&init_bytes).expect("parse real init");
                let init_module = lower(&init_repr, &BifTable::new()).expect("lower real init");
                scheduler.activate_portable_module(Arc::new(init_module))
                    .expect("activate real init stop sender");
                BootExecutor::new(&mut scheduler)
                    .with_apply_slot_budget(128)
                    .run(&apply_script("dreamvm_user_io", "ensure_init_relay"))
                    .expect("register the shipped init receiver");
                // Install the actual user server before accepting stop. The
                // callback deliberately addresses init, exercising its shutdown
                // forwarding phase rather than a direct user request.
                BootExecutor::new(&mut scheduler)
                    .with_apply_slot_budget(128)
                    .run(&apply_script("dreamvm_user_io", "ensure_kernel_io"))
                    .expect("install the shipped user I/O receiver");
                seed_otp_stdlib_code_path(&scheduler);
                let module = load_beam(&mut scheduler, &dir, "boot_stop_admission");
                assert!(matches!(
                    BootExecutor::new(&mut scheduler)
                        .with_apply_slot_budget(128)
                        .run(&apply_script("boot_stop_admission", "go")),
                    Err(BootExecError::HaltRequested(0))
                ));
                assert!(scheduler.has_pending_init_stop());
                scheduler.begin_cooperative_shutdown();
                let callback = scheduler.atom_table().intern("callback").expect("callback atom");
                let callback_pid = scheduler.try_spawn_activated_module(
                    module,
                    EntryPoint {
                        function: callback,
                        args: vec![OwnedTerm::portable_atom(Atom::known("after_stop"))],
                    },
                    SpawnOpts::default(),
                ).expect("the stop notice must not seal actual callback admission");
                let returned = match drive_until_exit(
                    &mut scheduler, &callback_pid, 128, RETRY_SLEEP_BUDGET_MS, None, None,
                ) {
                    DriveOutcome::Returned(value) => value,
                    _ => panic!("admitted callback must receive its real I/O reply and build its tuple"),
                };
                assert_eq!(
                    dreamvm_etf::owned_to_etf(returned).expect("callback result is plain ETF"),
                    erly_etf::Term::Tuple(vec![
                        erly_etf::Term::Atom(Atom::known("after_stop")),
                        etf_proper_list(vec![
                            erly_etf::Term::SmallInteger(1),
                            erly_etf::Term::SmallInteger(2),
                            erly_etf::Term::SmallInteger(3),
                        ]),
                    ])
                );
                assert!(scheduler.has_pending_init_stop());
                assert!(matches!(
                    scheduler.advance_init_stop_completion(),
                    crate::InitStopCompletion::Complete(0)
                ));
                assert!(!scheduler.has_pending_init_stop());
                let _ = std::fs::remove_dir_all(dir);
            })
            .expect("start actual stop admission owner thread")
            .join()
            .expect("boot stop admission regression succeeds");
    }

    /// The optional progress hook is absent from ordinary boot execution and,
    /// when installed, runs once before each scheduler invocation. This busy
    /// fixture has no retained service waits, so invocations equal its slot budget.
    #[test]
    fn progress_hook_is_opt_in_and_bounded_by_scheduler_slots() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
            return;
        };
        let dir = unique_tmpdir("progress-hook");

        compile(
            &erlc,
            &dir,
            "boot_progress_hook",
            "-module(boot_progress_hook).\n\
             -export([go/0]).\n\
             go() -> go().\n",
        );

        let mut sched =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let module = load_beam(&mut sched, &dir, "boot_progress_hook");
        let go_idx = sched.atom_table().intern("go").expect("intern go");

        let ordinary_target = sched.spawn_activated_module(
            Arc::clone(&module),
            EntryPoint {
                function: go_idx.clone(),
                args: vec![],
            },
            SpawnOpts::default(),
        );
        assert!(matches!(
            drive_until_exit(
                &mut sched,
                &ordinary_target,
                1,
                RETRY_SLEEP_BUDGET_MS,
                None,
                None
            ),
            DriveOutcome::BudgetExceeded
        ));

        let hooked_target = sched.spawn_activated_module(
            module,
            EntryPoint {
                function: go_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        const SLOT_BUDGET: usize = 7;
        let mut hook_calls = 0usize;
        let mut hook = |_scheduler: &mut Scheduler| hook_calls += 1;
        assert!(matches!(
            drive_until_exit(
                &mut sched,
                &hooked_target,
                SLOT_BUDGET,
                RETRY_SLEEP_BUDGET_MS,
                None,
                Some(&mut hook),
            ),
            DriveOutcome::BudgetExceeded
        ));
        assert_eq!(
            hook_calls, SLOT_BUDGET,
            "progress service must run exactly once for each scheduler slot"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An in-flight socket delivery wakes a target before its far-future
    /// `receive ... after` deadline.
    ///
    /// The background thread sends only after the target has parked, ensuring
    /// `drive_until_exit` must recheck the socket registry instead of sleeping
    /// until the 60-second timer.
    #[test]
    fn socket_delivery_not_stranded_behind_far_receive_after_deadline() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
            return;
        };
        let dir = unique_tmpdir("socket-race");

        // The 60-second timeout makes a premature deadline sleep observable.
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

        let mut sched =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let module = load_beam(&mut sched, &dir, "boot_socket_race");

        let go_idx = sched.atom_table().intern("go").expect("intern go");
        let target = sched.spawn_activated_module(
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
        let socket = dreamvm_resources::Resource::new_unregistered(()).as_resource_ref();
        let (tx, rx) = channel();
        let reg = sched.socket_delivery_registry();
        let owner = target.clone();
        let id = reg
            .register(owner.clone(), socket, SocketKind::Tcp)
            .expect("the socket registration fits the VM-local id space");
        reg.arm(id, ActiveMode::Once, owner, Some(rx));

        let feeder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            let _ = tx.send(SocketMessage::Data(b"woke_up".to_vec()));
        });

        let start = Instant::now();
        let outcome = drive_until_exit(
            &mut sched,
            &target,
            DEFAULT_APPLY_SLOT_BUDGET,
            RETRY_SLEEP_BUDGET_MS,
            None,
            None,
        );
        let elapsed = start.elapsed();
        feeder.join().expect("feeder thread");

        match outcome {
            DriveOutcome::Returned(value) => match owned_tuple(&value) {
                Some(elems) if elems.len() == 2 && etf_atom_str(&elems[0]) == Some("ok") => {
                    assert!(
                        matches!(&elems[1], erly_etf::Term::Binary(b) if b == b"woke_up"),
                        "payload binary must round-trip through the socket delivery, got {:?}",
                        elems[1]
                    );
                }
                other => panic!("expected {{ok, <<\"woke_up\">>}}, got {other:?}"),
            },
            DriveOutcome::Wedged { waiter, snapshot } => panic!(
                "socket delivery stranded behind the far `receive ... after` deadline \
                 and the drive wedged on {waiter:?} with snapshot:\n{snapshot}"
            ),
            DriveOutcome::Abnormal(_)
            | DriveOutcome::Crashed(_)
            | DriveOutcome::NodeDown(_)
            | DriveOutcome::BudgetExceeded
            | DriveOutcome::HaltRequested(_) => {
                panic!("socket delivery must wake the parked target to a normal return")
            }
        }

        // The 10 ms poll cap plus the 50 ms feeder delay should remain well
        // below this generous ceiling.
        assert!(
            elapsed < Duration::from_secs(5),
            "socket payload was stranded behind the far `receive ... after` deadline: \
             drive took {elapsed:?} (expected well under 5s)"
        );

        reg.deregister(id);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The idle budget measures one drained-queue STREAK, so a program that
    /// idles repeatedly never accumulates its way into a false wedge. OTP
    /// places no bound at all on how much a program may sleep.
    ///
    /// The hook always claims progress, which keeps the drive on the idle-hook
    /// branch so the budget is charged per park rather than per timer deadline.
    /// Twelve 80 ms naps then charge roughly 80 each; a 400 ms budget sits
    /// comfortably above one nap and far below their sum, so the assertion
    /// turns on the restart and not on park timing.
    #[test]
    fn repeated_naps_do_not_accumulate_into_a_false_wedge() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
            return;
        };
        let dir = unique_tmpdir("idle-streak");

        compile(
            &erlc,
            &dir,
            "boot_idle_streak",
            "-module(boot_idle_streak).\n\
             -export([go/0]).\n\
             go() -> nap(12).\n\
             nap(0) -> done;\n\
             nap(N) ->\n\
                 receive\n\
                 after 80 -> ok\n\
                 end,\n\
                 nap(N - 1).\n",
        );

        let mut sched =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let module = load_beam(&mut sched, &dir, "boot_idle_streak");

        let go_idx = sched.atom_table().intern("go").expect("intern go");
        let target = sched.spawn_activated_module(
            module,
            EntryPoint {
                function: go_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        let mut always_progressed = |_scheduler: &mut Scheduler| true;
        let outcome = drive_until_exit(
            &mut sched,
            &target,
            DEFAULT_APPLY_SLOT_BUDGET,
            400,
            Some(&mut always_progressed),
            None,
        );

        match outcome {
            DriveOutcome::Returned(value) => assert_eq!(
                value.as_portable_atom().map(erly_symbols::Atom::as_str),
                Some("done"),
                "the napping target must run to completion"
            ),
            DriveOutcome::Wedged { waiter, snapshot } => panic!(
                "a program that naps twelve times is not wedged; the idle budget \
                 accumulated across naps instead of restarting on progress \
                 (waiter: {waiter:?}):\n{snapshot}"
            ),
            DriveOutcome::Abnormal(_)
            | DriveOutcome::Crashed(_)
            | DriveOutcome::NodeDown(_)
            | DriveOutcome::BudgetExceeded
            | DriveOutcome::HaltRequested(_) => {
                panic!("the napping target must reach a normal return")
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `Waiting` process with a pending mailbox message is re-enqueued before
    /// the boot executor declares a wedge.
    ///
    /// The test constructs the receive-cursor race deterministically with
    /// `push_with_token`: it delivers a message without enqueueing the paired
    /// wakeup, then checks that the boot pump restores the scheduler invariant.
    #[test]
    fn waiting_with_pending_message_recovers_instead_of_wedging() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
            return;
        };
        let dir = unique_tmpdir("wakeup-loss");

        // No other timer or I/O source can wake this receive.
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

        let mut sched =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let module = load_beam(&mut sched, &dir, "boot_wakeup_loss");

        let go_idx = sched.atom_table().intern("go").expect("intern go");
        let target = sched.spawn_activated_module(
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
                .test_with_resident(&target, |process| process.status == ProcessStatus::Waiting)
                .unwrap_or(false)
            {
                parked = true;
                break;
            }
        }
        assert!(parked, "target must park Waiting on its receive");

        // Deliver directly into the mailbox and deliberately omit the wakeup
        // normally paired with this primitive.
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let woke = builder.atom(erly_symbols::Atom::known("woke"))?;
            builder.select_result(woke)
        })
        .expect("the selected wake payload plan is valid");
        assert!(
            sched
                .kernel
                .publish_selected_message_build_plan(&target, plan, false)
                .expect("the actual mailbox owner publishes without nominating a wake")
                .is_some()
        );
        sched
            .test_with_resident(&target, |process| {
                assert_eq!(
                    process.status,
                    ProcessStatus::Waiting,
                    "precondition: target Waiting with a delivered-but-unwoken message"
                );
            })
            .expect("target alive");
        assert!(
            !sched.has_runnable_work(),
            "precondition: no pending wakeup queued for the target (the lost wakeup)"
        );

        // The boot pump must recover the stranded waiter rather than wedging.
        let outcome = drive_until_exit(
            &mut sched,
            &target,
            DEFAULT_APPLY_SLOT_BUDGET,
            RETRY_SLEEP_BUDGET_MS,
            None,
            None,
        );
        match outcome {
            DriveOutcome::Returned(value) => match owned_tuple(&value) {
                Some(elems) if elems.len() == 2 && etf_atom_str(&elems[0]) == Some("ok") => {
                    assert_eq!(
                        etf_atom_str(&elems[1]),
                        Some("woke"),
                        "the recovered receive must consume the delivered message"
                    );
                }
                other => panic!("expected {{ok, woke}}, got {other:?}"),
            },
            DriveOutcome::Wedged { waiter, snapshot } => panic!(
                "a Waiting process with a pending mailbox message wedged the boot \
                 on {waiter:?}:\n{snapshot}"
            ),
            DriveOutcome::Abnormal(_)
            | DriveOutcome::Crashed(_)
            | DriveOutcome::NodeDown(_)
            | DriveOutcome::BudgetExceeded
            | DriveOutcome::HaltRequested(_) => {
                panic!("expected a normal {{ok, woke}} return from the recovered receive")
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When only a `receive ... after T` timer remains, the boot driver parks on
    /// the deadline instead of consuming one slot per retry.
    ///
    /// Slot consumption is the discriminator, not wall time: a park and a spin
    /// both finish near T. The small slot budget therefore distinguishes one
    /// deadline park from a short-sleep or busy-poll loop.
    #[test]
    fn boot_driver_parks_on_pending_timer_does_not_spin() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
            return;
        };
        let dir = unique_tmpdir("timer-park");

        // The timer is the only source that can make this process runnable.
        compile(
            &erlc,
            &dir,
            "boot_timer_park",
            "-module(boot_timer_park).\n\
             -export([go/0]).\n\
             go() ->\n\
                 receive after 400 -> ok end.\n",
        );

        let mut sched =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let module = load_beam(&mut sched, &dir, "boot_timer_park");

        let go_idx = sched.atom_table().intern("go").expect("intern go");
        let target = sched.spawn_activated_module(
            module,
            EntryPoint {
                function: go_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // 256 slots leave ample room for the normal drive but not for polling a
        // 400 ms timer at one slot per millisecond.
        const PARK_BUDGET: usize = 256;

        let start = Instant::now();
        let outcome = drive_until_exit(
            &mut sched,
            &target,
            PARK_BUDGET,
            RETRY_SLEEP_BUDGET_MS,
            None,
            None,
        );
        let elapsed = start.elapsed();

        match outcome {
            DriveOutcome::Returned(value) => {
                assert_eq!(
                    value.as_portable_atom().map(erly_symbols::Atom::as_str),
                    Some("ok"),
                    "the `after` body must return `ok`"
                );
            }
            DriveOutcome::BudgetExceeded => panic!(
                "boot driver exhausted the {PARK_BUDGET}-slot budget instead of \
                 parking on the pending timer"
            ),
            DriveOutcome::Wedged { waiter, snapshot } => panic!(
                "boot driver wedged on {waiter:?} instead of parking on the \
                 pending timer deadline:\n{snapshot}"
            ),
            DriveOutcome::Abnormal(_)
            | DriveOutcome::Crashed(_)
            | DriveOutcome::NodeDown(_)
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

    /// A process waiting for `{data, _}` and `{exit_status, _}` from a spawned
    /// port wakes when the reader thread delivers those messages.
    ///
    /// This covers the blocking port-receive shape used by `os:cmd/1`,
    /// `rebar_utils:sh/2`, and Common Test's `test_server`.
    #[test]
    fn boot_process_blocking_on_spawn_port_is_woken_not_wedged() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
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

        // The timeout turns a stranded port receive into a bounded failure.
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

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut sched =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        // The public callback wrapper owns the scheduled Ref receive and
        // error translation. Exercise it before the primitive Port boundary.
        let wrappers =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
                .expect("parse pinned OTP erlang wrappers");
        sched
            .activate_preloaded_module_batch(vec![wrappers])
            .expect("activate canonical public Port wrappers");
        load_beam(&mut sched, &dir, "boot_spawn_port_live");

        let outcome = BootExecutor::new(&mut sched)
            .with_apply_slot_budget(2_000_000)
            .run(&apply_script("boot_spawn_port_live", "go"));

        match outcome {
            Ok(()) => {}
            Err(BootExecError::DriverWedged { waiter, snapshot }) => {
                panic!(
                    "spawn-port owner wedged on {waiter:?}: the run queue drained while \
                     the owner was parked on the port receive and the reader thread \
                     never delivered:\n{snapshot}"
                );
            }
            Err(BootExecError::ApplyWedged { .. }) => {
                panic!(
                    "spawn-port owner exhausted the slot budget while waiting for port delivery"
                );
            }
            Err(e) => panic!("spawn-port boot must return ok, got {e}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    // -----------------------------------------------------------------------
    // {path, [Dir]} directive: code-path application
    // -----------------------------------------------------------------------

    /// A `{path, [Dir]}` directive makes modules in `Dir` loadable by later
    /// script instructions.
    ///
    /// Release boot scripts use these directives for application `ebin`
    /// directories, so the test leaves the fixture off the initial code path.
    #[test]
    fn boot_path_directive_adds_dir_to_code_path_so_apply_can_load_module() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
            return;
        };

        // Compile a trivial module into a dedicated "ebin" dir so the path
        // directive is the only way it reaches the code path.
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

        let mut sched =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        // No `-pa` or pre-seeded code path: the ebin dir is absent initially.
        assert!(
            sched.code_path().is_empty()
                || !sched.code_path().get_path().iter().any(|p| p == &ebin),
            "ebin must not be on the code path before the boot script runs"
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
            eprintln!("skipping: mise OTP 29.0.5 not installed");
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

        let mut sched =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");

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

        let mut sched =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        // No root_dir: the $ROOT entry is skipped; no_such_module is never
        // on the path; the apply fails (not a crash of the executor itself).
        let result = BootExecutor::new(&mut sched).run(&script);
        assert!(
            result.is_err(),
            "apply of a module whose dir was skipped due to missing $ROOT must fail"
        );
        // Never add the unresolved literal `$ROOT/...` path.
        let cp = sched.code_path();
        assert!(
            !cp.get_path()
                .iter()
                .any(|p| p.to_string_lossy().contains("$ROOT")),
            "un-expanded $ROOT path must not appear on the code path"
        );
    }

    /// Latch this scheduler into the state every real daemon and escript boot
    /// reaches: a native driver installed and an off-VM ingress sender handed
    /// out. `Scheduler::hosted_ingress_may_complete` is then permanently true.
    ///
    /// Both halves are one-way. `install_file_device_service` is how
    /// `dreamvm-host-runtime`'s file host attaches, and `host_op_sender` sets
    /// `external_ingress_active` and never clears it. So this is a capability
    /// latch -- "a host COULD still reply" -- not evidence that one is replying.
    fn latch_hosted_ingress(sched: &mut Scheduler) {
        struct QuietDevice;
        impl crate::FileDeviceServiceDriver for QuietDevice {
            fn type_name(&self) -> &'static str {
                "quiet_device"
            }
            fn drive(&mut self, _context: &mut crate::FileDeviceServiceContext<'_, '_>) -> u32 {
                0
            }
            fn is_closed(&self) -> bool {
                false
            }
        }
        sched.install_file_device_service(Box::new(QuietDevice));
        let _ingress = sched.host_op_sender();
        assert!(
            sched.hosted_ingress_may_complete(),
            "the probe must reach the state a booted node is in"
        );
    }

    /// A pending `receive ... after T` deadline is a SCHEDULED WAKE, not a
    /// stall, and must not be charged against the liveness budget.
    ///
    /// `RETRY_SLEEP_BUDGET_MS` documents itself as "how long the drive loop may
    /// sit on a DRAINED run queue, WITHOUT THE NODE MOVING". A pending timer is
    /// the node about to move: `expire_timers` fires it and the owner runs. The
    /// deadline branch nonetheless charged its own nap to that budget, so any
    /// boot-eval that slept longer than the budget was reported wedged --
    /// `erl -noshell -eval 'timer:sleep(35000)'` is a false wedge, where OTP
    /// simply sleeps.
    ///
    /// Both the plain scheduler and the original hosted-ingress latch must
    /// retain that scheduled wake. The latch still selects its notify-aware
    /// short park; it must not turn the same timer into a stalled callback.
    #[test]
    fn a_pending_receive_after_deadline_is_not_charged_against_the_liveness_budget() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
            return;
        };
        let dir = unique_tmpdir("timer-budget");

        // The sleep outlasts the liveness budget handed to `drive_until_exit`
        // below, which is the whole point: the budget bounds STALLS, and this
        // is not one.
        compile(
            &erlc,
            &dir,
            "boot_timer_budget",
            "-module(boot_timer_budget).\n\
             -export([go/0]).\n\
             go() -> receive never -> never after 300 -> slept end.\n",
        );

        let stock = Command::new("timeout")
            .arg("5s")
            .arg(erlc.with_file_name("erl"))
            .args(["+S", "1:1", "-noshell", "-pa"])
            .arg(&dir)
            .args(["-eval", "slept = boot_timer_budget:go(), halt()."])
            .output()
            .expect("run pinned receive timer control");
        assert!(
            stock.status.success(),
            "pinned receive timer failed: {}",
            String::from_utf8_lossy(&stock.stderr)
        );

        for latch_ingress in [false, true] {
            let mut sched = Scheduler::new(AtomTable::default(), BifTable::new())
                .expect("qualified test VM clock");
            if latch_ingress {
                latch_hosted_ingress(&mut sched);
            }
            let module = load_beam(&mut sched, &dir, "boot_timer_budget");
            let go_idx = sched.atom_table().intern("go").expect("intern go");
            let target = sched.spawn_activated_module(
                module,
                EntryPoint {
                    function: go_idx,
                    args: vec![],
                },
                SpawnOpts::default(),
            );

            // A budget far below the 300 ms sleep. Reaching the timer must not
            // depend on how generous this is.
            const TIGHT_LIVENESS_BUDGET_MS: u64 = 50;
            match drive_until_exit(
                &mut sched,
                &target,
                DEFAULT_APPLY_SLOT_BUDGET,
                TIGHT_LIVENESS_BUDGET_MS,
                None,
                None,
            ) {
                DriveOutcome::Returned(value) => assert_eq!(
                    value.as_portable_atom().map(erly_symbols::Atom::as_str),
                    Some("slept"),
                    "the receive must time out normally"
                ),
                DriveOutcome::Wedged { waiter, snapshot } => {
                    panic!(
                        "a scheduled timer wake was reported as a wedge on {waiter:?}:\n{snapshot}"
                    )
                }
                other => panic!("expected a normal timeout, got {other:?}"),
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A subscribed original caller may await an external node event without
    /// a receive timer. Advance that event through the same distribution inbox
    /// which feeds the normal boot progress hook, after the idle budget.
    #[test]
    fn a_subscribed_node_wait_outlasts_the_liveness_budget() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
            return;
        };
        let dir = unique_tmpdir("node-wait-budget");
        compile(
            &erlc,
            &dir,
            "boot_node_wait_budget",
            "-module(boot_node_wait_budget).\n\
             -export([go/0]).\n\
             go() ->\n\
                 ok = net_kernel:monitor_nodes(true),\n\
                 receive {nodeup, _} ->\n\
                     ok = net_kernel:monitor_nodes(false), observed\n\
                 end.\n",
        );
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
        let bytes = std::fs::read(otp.app_ebin("kernel").unwrap().join("net_kernel.beam"))
            .expect("read pinned net_kernel wrapper");
        let repr = dreamvm_loader::parse_beam(&bytes).expect("parse net_kernel");
        let wrapper = lower(&repr, &bifs).expect("lower net_kernel");
        let mut sched =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        latch_hosted_ingress(&mut sched);
        load_io_dependencies(&mut sched);
        sched
            .activate_portable_module(Arc::new(wrapper))
            .expect("activate original net_kernel monitor wrapper");
        let module = load_beam(&mut sched, &dir, "boot_node_wait_budget");
        let go_idx = sched.atom_table().intern("go").expect("intern go");
        let target = sched.spawn_activated_module(
            module,
            EntryPoint {
                function: go_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let mut waiting_since = None;
        let mut published = false;
        let mut progress = |scheduler: &mut Scheduler| {
            let waiting = scheduler
                .kernel
                .with_resident(&target, |process| {
                    process.status == dreamvm_process::ProcessStatus::Waiting
                        && !process.flags.monitor_nodes.is_empty()
                })
                .unwrap_or(false);
            if waiting
                && !published
                && waiting_since.get_or_insert_with(Instant::now).elapsed()
                    >= Duration::from_millis(300)
            {
                scheduler.dist_inbox_sender().push(
                    dreamvm_resources::dist_inbox::DistEvent::NodeUp {
                        is_hidden: false,
                        node: erly_symbols::NodeName::parse("peer@host").unwrap(),
                        connection_id: None,
                    },
                );
                published = true;
            }
        };
        let outcome = drive_until_exit(
            &mut sched,
            &target,
            DEFAULT_APPLY_SLOT_BUDGET,
            50,
            None,
            Some(&mut progress),
        );
        assert!(
            published,
            "the actual subscribed caller must await its node event"
        );
        match outcome {
            DriveOutcome::Returned(value) => assert_eq!(
                value.as_portable_atom().map(erly_symbols::Atom::as_str),
                Some("observed")
            ),
            other => panic!("original node observer did not complete: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A wedge report must name the waiter the drive loop gave up on.
    ///
    /// Ten branches returned a bare `Wedged(snapshot)`, so a genuinely
    /// quiescent node and a node still holding a live host-ingress capability
    /// produced byte-identical reports. Those two need different follow-up: the
    /// first says nothing can wake the target, the second says a host callback
    /// was still allowed to and never did.
    #[test]
    fn a_wedge_report_names_the_waiter_the_drive_loop_gave_up_on() {
        let Some(erlc) = erlc_path() else {
            eprintln!("skipping: mise OTP 29.0.5 not installed");
            return;
        };
        let dir = unique_tmpdir("wedge-waiter");

        // No timer, no port, no trap: the target can only be woken by a send
        // that never comes.
        compile(
            &erlc,
            &dir,
            "boot_wedge_waiter",
            "-module(boot_wedge_waiter).\n\
             -export([go/0]).\n\
             go() -> receive never -> never end.\n",
        );

        let mut waiters = Vec::new();
        for (latch_ingress, native_subscription) in [(false, false), (true, false), (true, true)] {
            let mut sched = Scheduler::new(AtomTable::default(), BifTable::new())
                .expect("qualified test VM clock");
            if latch_ingress {
                latch_hosted_ingress(&mut sched);
            }
            if native_subscription {
                // A background taskless subscriber is not an interpreted
                // caller waiting for external boot progress.
                let background = sched.test_admit_resident(SpawnOpts::default());
                assert!(sched.test_with_resident_ops(|residents| {
                    residents.subscribe_native_monitor_nodes(&background)
                }));
            }
            let module = load_beam(&mut sched, &dir, "boot_wedge_waiter");
            let go_idx = sched.atom_table().intern("go").expect("intern go");
            let target = sched.spawn_activated_module(
                module,
                EntryPoint {
                    function: go_idx,
                    args: vec![],
                },
                SpawnOpts::default(),
            );

            const TIGHT_LIVENESS_BUDGET_MS: u64 = 25;
            match drive_until_exit(
                &mut sched,
                &target,
                DEFAULT_APPLY_SLOT_BUDGET,
                TIGHT_LIVENESS_BUDGET_MS,
                None,
                None,
            ) {
                DriveOutcome::Wedged { waiter, .. } => waiters.push(waiter),
                other => panic!("an unwakeable receive must wedge, got {other:?}"),
            }
        }

        assert_eq!(
            waiters,
            vec![
                BootWaiter::Quiescent,
                BootWaiter::HostedIngress,
                BootWaiter::HostedIngress,
            ],
            "each wedge must name its own waiter rather than sharing one \
             anonymous report"
        );

        // The waiter must survive into the error a caller actually reads.
        let rendered = BootExecError::DriverWedged {
            waiter: BootWaiter::HostedIngress,
            snapshot: "live processes:\n".to_string(),
        }
        .to_string();
        assert!(
            rendered.contains(BootWaiter::HostedIngress.describe()),
            "the surfaced boot error must carry the waiter, got: {rendered}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn classify_boot_drain_attributes_specific_waiter_when_hosted_ingress_latched() {
        let mut sched =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        sched
            .kernel
            .claim_resident_home()
            .expect("claim resident home");
        latch_hosted_ingress(&mut sched);
        assert!(sched.hosted_ingress_may_complete());

        let target = sched.test_admit_resident(SpawnOpts::default());
        let mut observed_node_waiter = None;

        // 1. Unwakeable resident with no trap, sibling, or port classifies as HostedIngress.
        let disposition =
            classify_boot_drain(&mut sched, &target, &mut observed_node_waiter, false);
        assert_eq!(
            disposition,
            BootDrainDisposition::Wait {
                waiter: BootWaiter::HostedIngress,
                park: BootDrainPark::Io(1),
                budget: BootDrainBudget::Retry {
                    reset_ms_waits: true,
                },
            }
        );

        // 2. Resident in TrapWaiting classifies as TrapCompletion with BootDrainPark::Io(1).
        let trap_pid = sched.test_admit_resident(SpawnOpts::default());
        sched
            .test_with_resident_mut_rescheduled(&trap_pid, |process| {
                process.status = ProcessStatus::TrapWaiting;
            })
            .expect("target resident exists");
        assert!(sched.has_trap_waiting_resident());

        let disposition =
            classify_boot_drain(&mut sched, &target, &mut observed_node_waiter, false);
        assert_eq!(
            disposition,
            BootDrainDisposition::Wait {
                waiter: BootWaiter::TrapCompletion,
                park: BootDrainPark::Io(1),
                budget: BootDrainBudget::Retry {
                    reset_ms_waits: false,
                },
            }
        );

        // Clean up trap resident back to normal
        sched
            .test_with_resident_mut_rescheduled(&trap_pid, |process| {
                process.status = ProcessStatus::Exited;
            })
            .expect("target resident exists");
        assert!(!sched.has_trap_waiting_resident());

        // 3. Open port in port_table_mut() classifies as OpenPort with BootDrainPark::Io(1).
        let owner = sched
            .vm_identity_domain()
            .mint_pid(1, 0)
            .expect("owner pid");
        sched
            .port_table_mut()
            .register_ram_file(true, owner)
            .expect("open ram file port");
        assert!(!sched.port_table_mut().is_empty());

        let disposition =
            classify_boot_drain(&mut sched, &target, &mut observed_node_waiter, false);
        assert_eq!(
            disposition,
            BootDrainDisposition::Wait {
                waiter: BootWaiter::OpenPort,
                park: BootDrainPark::Io(1),
                budget: BootDrainBudget::Retry {
                    reset_ms_waits: false,
                },
            }
        );
    }
}
