//! OTP-path boot-script executor (ADR 0011, v0.5 Phase 2).
//!
//! Implements [`BootContext`] against a live [`Scheduler`]. This is the
//! `dreamvm-code-server::boot.rs` *executor* the design archive specifies
//! and ADR 0011 names as the v0.5 headline boot driver. Walks the parsed
//! `.boot` instruction stream and drives the same load/spawn/apply that
//! `erl_init.c::erts_init_load_table` does in C BEAM:
//!
//! - `primLoad(mods)` -> [`Scheduler::ensure_module_loaded`] for each module,
//!   reading + parsing + lowering the `.beam` off the runtime code path
//!   (ADR 0010) and registering it in both the code server and the dispatch
//!   table.
//! - `kernelProcess(name, mfa)` -> spawn the MFA as a DREAM process and
//!   register the pid under `name`. OTP's `init.erl::start_in_kernel/5`.
//! - `apply(mfa)` -> spawn the MFA, drive [`Scheduler::run_one`] until that
//!   pid reaches a terminal state, surface a crash as [`BootExecError`].
//!   Synchronous per OTP semantics (`init.erl::eval_script` calls `apply/3`
//!   inline, line 1353).
//!
//! Once the `apply` directives have started `init`, the real OTP
//! `application_controller`, and the kernel/stdlib supervision tree, every
//! subsequent `application:start/1` is an ordinary interpreted call. DREAM
//! hosts the BEAM; it does not reimplement the controller (ADR 0011).
//!
//! ## OTP semantic divergence (Phase 3 blocker)
//!
//! **`apply` directives run in a fresh process, not in `init`'s `do_boot`
//! process.** OTP's `init.erl::eval_script/2` (line 1353) calls
//! `apply(Mod,Fun,Args)` *inline* on the `do_boot` process -- which runs
//! `process_flag(trap_exit, true)` first (`init.erl:1197`). DREAM's executor
//! [`spawn`](Scheduler::spawn)s a fresh process per directive instead, so:
//!
//! - **`self()`** inside the applied MFA yields the spawned-process pid, not
//!   the executor's pid. OTP boot code that takes `init`'s pid via `self()`
//!   (e.g. `start_in_kernel/5`'s `Init` parameter) would observe DREAM's
//!   spawn pid, not a stable `init` identity.
//! - **`trap_exit`** is `false` in the spawned MFA by default; OTP's `init`
//!   has it `true`. A linked-process exit during an apply that OTP would
//!   convert to a `{'EXIT', ...}` message becomes an uncaught exit in DREAM.
//!
//! This is fine for Phase 2 synthetic tests but will likely surface on a
//! real `start.boot` whose final apply is `init:boot/1`. The Phase 3
//! empirical loop will surface the first concrete symptom; the resolution
//! is to drive `apply` directives through an `init`-like long-lived
//! executor process (or load + use the real `init.beam`) rather than
//! spawning per directive. Tracked as a known Phase 3 task.
//!
//! ## Cargo feature gate
//!
//! The executor lives behind the `otp-interp-boot` feature on
//! `dreamvm-sched`. The pure-Rust single-binary build excludes the feature
//! and links only `dreamvm-application`'s Rust-native controller. The
//! workstation default has both compiled in; the
//! `dream.toml [boot] controller = "otp" | "rust"` knob picks at boot which
//! one drives.

use std::sync::Arc;

use dreamvm_code_server::{
    ApplyEntry, BootContext, BootScript, BootScriptError, KernelProcessEntry, interpret_boot_script,
};
use dreamvm_etf::etf_to_dream;
use dreamvm_ir::DreamModule;
use dreamvm_process::{ExitReason, ProcessStatus, SpawnOpts};
use dreamvm_term::{AtomIndex, Repr, Term};
use erly_symbols::{Atom, Pid as ErlPid};

use crate::{EntryPoint, RunResult, Scheduler};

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
    /// uncaught exception). The reason term is rendered to its `Debug` form
    /// for diagnostic purposes only; downstream callers should match on the
    /// variant, not on the formatted string.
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

    /// ETF argument did not convert to a DREAM `Term`. The arg list in an
    /// `.apply` / `.kernelProcess` directive is verbatim ETF; an unconvertible
    /// shape (e.g. an unsupported reference form) becomes this.
    #[error("boot script: ETF arg conversion: {0}")]
    ArgConversion(String),
}

// ---------------------------------------------------------------------------
// BootExecutor
// ---------------------------------------------------------------------------

/// Default cap on `run_one` slots an individual `apply` directive may consume
/// before the executor surfaces [`BootExecError::ApplyWedged`]. Real kernel
/// apply directives finish in well under this; the cap is a wedge-detector
/// for regressions, not an expected-traffic bound.
pub const DEFAULT_APPLY_SLOT_BUDGET: usize = 1_000_000;

/// Live `.boot`-script executor. Holds a mutable borrow of a [`Scheduler`]
/// for the duration of a single [`BootExecutor::run`] call; not stored
/// long-term. Single-threaded by construction (the scheduler is).
pub struct BootExecutor<'a> {
    scheduler: &'a mut Scheduler,
    /// First fatal error encountered during interpretation. Surfaced after
    /// `interpret_boot_script` returns; the trait surface forces a
    /// `Result<(), String>` shape, so the typed error is captured here and
    /// re-routed through `run`'s typed return.
    fatal: Option<BootExecError>,
    /// Per-apply slot budget (wedge-detection cap).
    apply_slot_budget: usize,
}

impl<'a> BootExecutor<'a> {
    /// Construct a new executor wrapping `scheduler`. The borrow is held for
    /// the duration of [`Self::run`].
    pub fn new(scheduler: &'a mut Scheduler) -> Self {
        Self {
            scheduler,
            fatal: None,
            apply_slot_budget: DEFAULT_APPLY_SLOT_BUDGET,
        }
    }

    /// Override the default per-apply slot budget. Mainly useful for tests
    /// that want a tighter wedge detection than the production default.
    pub fn with_apply_slot_budget(mut self, budget: usize) -> Self {
        self.apply_slot_budget = budget;
        self
    }

    /// Run `script` end-to-end. Drives every instruction in script order,
    /// blocking on `apply` directives until their MFAs reach a terminal
    /// state (or the slot budget is exceeded).
    pub fn run(mut self, script: &BootScript) -> Result<(), BootExecError> {
        let parse_outcome = interpret_boot_script(script, &mut self);
        if let Some(e) = self.fatal {
            // A typed fatal from inside an instruction handler always wins;
            // the string the trait surface forced is just its rendering.
            return Err(e);
        }
        // No typed fatal: surface any script-shape error from `interpret_boot_script`
        // unchanged (PrimLoadFailed / ApplyFailed wrappings carry the same
        // string content the handler returned, but here it means we never
        // populated `self.fatal` -- defensive).
        parse_outcome.map_err(BootExecError::Script)
    }

    /// Intern an `Atom` into the scheduler's atom table, yielding the in-VM
    /// [`AtomIndex`].
    fn intern(&self, atom: &Atom) -> AtomIndex {
        self.scheduler
            .atom_table()
            .intern(atom.as_str())
            .expect("atom table cap exceeded interning boot-script atom")
    }

    /// Spawn `Module:Function(Args)` and return the new pid. Ensures the
    /// module is loaded; returns the precise error otherwise.
    fn spawn_mfa(
        &mut self,
        module: &Atom,
        function: &Atom,
        args: &[erly_etf::Term],
    ) -> Result<(ErlPid, Arc<DreamModule>), SpawnFail> {
        let module_idx = self.intern(module);
        match self.scheduler.ensure_module_loaded(&module_idx) {
            Ok(true) => {}
            Ok(false) => return Err(SpawnFail::ModuleNotFound),
            Err(reason) => return Err(SpawnFail::ModuleLoadError(reason)),
        }
        let module_repr = self
            .scheduler
            .code_server()
            .lookup_current(module)
            .ok_or(SpawnFail::ModuleNotFound)?;
        let function_idx = self.intern(function);

        let atom_table = self.scheduler.arc_atom_table();
        let arg_terms: Vec<Term> = args
            .iter()
            .map(|a| etf_to_dream(a, &atom_table))
            .collect::<Result<_, _>>()
            .map_err(|e| SpawnFail::ArgConversion(e.to_string()))?;

        let pid = self.scheduler.spawn(
            (*module_repr).clone(),
            EntryPoint {
                function: function_idx,
                args: arg_terms,
            },
            SpawnOpts::default(),
        );
        // `Scheduler::spawn` can synchronously exit the freshly-registered
        // process when the entry MFA does not resolve (the `undef` path: the
        // function isn't exported, or the arity does not match). That process
        // is never enqueued, so a later `run_one` cannot surface an
        // `Exited(pid, ...)` event for it -- detect the dead-on-arrival case
        // here so the caller surfaces a precise diagnosis rather than a
        // misleading "run queue drained while target still alive" wedge.
        if let Some(reason) = exited_with_reason(self.scheduler, &pid) {
            return Err(SpawnFail::DeadOnArrival(reason));
        }
        Ok((pid, module_repr))
    }

    /// Drive the scheduler until `target` reaches a terminal state. Other
    /// runnable processes interleave; `target` may park on a `receive` and
    /// only progress when another process sends it a message (a normal kernel
    /// boot pattern). The slot budget bounds the wait so a regression that
    /// wedges fails loudly rather than hanging.
    ///
    /// Note: a `Waiting(target)` slot still consumes from `apply_slot_budget`;
    /// a real apply that stalls on `init_ack` for a long time will surface
    /// `BudgetExceeded` (i.e. `ApplyWedged`) rather than `Drained` (i.e.
    /// `Wedged`). The two map to different error variants but both mean
    /// "stuck"; tune `apply_slot_budget` if a legitimately long wait surfaces.
    fn drive_until_exit(&mut self, target: &ErlPid) -> DriveOutcome {
        for _ in 0..self.apply_slot_budget {
            match self.scheduler.run_one() {
                RunResult::Exited(pid, ExitReason::Normal, value) if pid == *target => {
                    return DriveOutcome::Returned(value);
                }
                RunResult::Exited(pid, ExitReason::Abnormal(reason), _) if pid == *target => {
                    return DriveOutcome::Crashed(format!("{reason:?}"));
                }
                RunResult::Exited(pid, ExitReason::Kill, _) if pid == *target => {
                    return DriveOutcome::Crashed("killed".to_string());
                }
                RunResult::Exception(pid, err) if pid == *target => {
                    return DriveOutcome::Crashed(format!("{err:?}"));
                }
                RunResult::NodeTerminated(reason) => {
                    return DriveOutcome::Crashed(format!("node terminated: {reason:?}"));
                }
                RunResult::Drained => {
                    // No runnable processes; if the target hasn't exited yet
                    // and nobody else can run, the boot is wedged.
                    return DriveOutcome::Wedged;
                }
                // Yielded / Waiting / other process's Exited|Exception -- keep
                // driving; the target may still be making progress (waiting on
                // a message, yielded on reductions, etc.).
                _ => continue,
            }
        }
        DriveOutcome::BudgetExceeded
    }
}

/// Reason a `spawn_mfa` could not produce a running pid.
enum SpawnFail {
    /// `<module>.beam` was not on the code path (or the trampoline `primLoad`
    /// did not preload it).
    ModuleNotFound,
    /// The `.beam` resolved but failed to read/parse/lower.
    ModuleLoadError(String),
    /// An ETF arg failed to convert into a DREAM `Term`.
    ArgConversion(String),
    /// `Scheduler::spawn` returned a pid that was already exited (the
    /// `undef` path: function not exported, or arity mismatch). The process
    /// is in the table but never enqueued, so `run_one` can't surface its
    /// exit -- detected at spawn time.
    DeadOnArrival(String),
}

/// Return a diagnostic if `pid` is already in a terminal state right after
/// `Scheduler::spawn` returns; `None` if it is still alive.
///
/// `ProcessTable::exit_process` *removes* a process from the table once its
/// link/monitor propagation runs (`table.rs:610`), so an `undef`-on-spawn
/// process is *absent* from the table by the time we look it up, not present
/// with an `Exited` status. Treat absent-immediately-after-spawn as
/// dead-on-arrival -- the only path that reaches here with `pid` absent is
/// `Scheduler::spawn`'s `entry_ip = None` arm.
fn exited_with_reason(scheduler: &Scheduler, pid: &ErlPid) -> Option<String> {
    match scheduler.process_table().get(pid) {
        Some(proc) => match &proc.status {
            ProcessStatus::Exiting(reason) => Some(format!("{reason:?}")),
            ProcessStatus::Exited => Some("already exited".to_string()),
            _ => None,
        },
        None => Some("undef (entry MFA does not resolve in the loaded module)".to_string()),
    }
}

/// Extract the registerable pid from an OTP `start_in_kernel`-shaped return
/// value. OTP `init.erl::start_in_kernel/5` (line 1437) accepts `{ok, Pid}`,
/// `{ok, Pid, _Info}`, and a bare `Pid`; this mirrors that envelope.
fn extract_kernel_process_pid(value: &Term) -> Option<ErlPid> {
    match &value.0 {
        Repr::Pid(p) => Some(p.inner().clone()),
        Repr::Tuple(elems) => {
            let head = elems.first()?;
            let is_ok = matches!(&head.0, Repr::Atom(a) if a.atom().as_str() == "ok");
            if !is_ok {
                return None;
            }
            match (elems.len(), elems.get(1)?) {
                (2, t) | (3, t) => match &t.0 {
                    Repr::Pid(p) => Some(p.inner().clone()),
                    _ => None,
                },
                _ => None,
            }
        }
        _ => None,
    }
}

/// Outcome of [`BootExecutor::drive_until_exit`].
enum DriveOutcome {
    /// Target process exited normally. Carries the apply return value -- the
    /// `apply` directive discards it (OTP's `eval_script` is fire-and-forget
    /// for `apply`), but `kernelProcess` consumes it to extract the
    /// gen_server `Pid` to register under the directive's `name` per OTP's
    /// `init.erl::start_in_kernel/5` clause.
    Returned(Term),
    /// Target process crashed (abnormal exit, kill, or uncaught exception).
    Crashed(String),
    /// Scheduler drained with the target still alive (nothing else can wake it).
    Wedged,
    /// Slot budget exhausted; the target did not reach a terminal state.
    BudgetExceeded,
}

// ---------------------------------------------------------------------------
// BootContext impl
// ---------------------------------------------------------------------------

impl BootContext for BootExecutor<'_> {
    fn prim_load(&mut self, modules: &[Atom]) -> Result<(), String> {
        // Early-out if a prior handler set a fatal: the trait surface forces
        // `interpret_boot_script` to keep iterating instructions even after a
        // failure that did not return `Err` (kernelProcess returns `()`), so
        // every handler guards its own entry. The first fatal wins; later
        // instructions are no-ops.
        if self.fatal.is_some() {
            return Ok(());
        }
        for module in modules {
            let module_idx = self.intern(module);
            match self.scheduler.ensure_module_loaded(&module_idx) {
                Ok(true) => continue,
                Ok(false) => {
                    let err = BootExecError::PrimLoad {
                        module: module.as_str().to_string(),
                        reason: "not on code path (NoFile)".to_string(),
                    };
                    let msg = err.to_string();
                    self.fatal = Some(err);
                    return Err(msg);
                }
                Err(reason) => {
                    let err = BootExecError::PrimLoad {
                        module: module.as_str().to_string(),
                        reason,
                    };
                    let msg = err.to_string();
                    self.fatal = Some(err);
                    return Err(msg);
                }
            }
        }
        Ok(())
    }

    fn kernel_process(&mut self, entry: &KernelProcessEntry) {
        // Early-out on a prior fatal (see prim_load): the trait can't signal
        // `Err` from this method, so we'd otherwise keep walking the script.
        if self.fatal.is_some() {
            return;
        }
        // OTP's `init.erl::start_in_kernel/5` (line 1437) does
        // `Res = apply(Mod, Fun, Args)` synchronously and then
        // `Pid = case Res of {ok, P} -> P; {ok, P, _} -> P; P when is_pid(P) -> P end`
        // -- the pid registered under `Server` is the one the MFA *returned*,
        // not the caller's pid. For a `gen_server:start_link`-shaped MFA
        // (e.g. `logger_server:start_link/0`), the caller spawns a child via
        // `proc_lib:start_link` and returns `{ok, ChildPid}`; if we register
        // the caller pid instead, later `whereis(Server)` resolves to a dead
        // pid (the caller exits Normal after returning) and every
        // `gen_server:call(Server, ...)` raises `noproc`.
        //
        // The Normal exit of the caller after returning `{ok, ChildPid}` does
        // NOT kill the child: BEAM ignores `Normal` link-exit signals at the
        // receiver (`erl_process.c` "trap_exit irrelevant for normal"), so
        // the gen_server stays alive without the caller having to remain.
        let arity = entry.args.len();
        let pid = match self.spawn_mfa(&entry.module, &entry.function, &entry.args) {
            Ok((pid, _)) => pid,
            Err(SpawnFail::ModuleNotFound) => {
                self.fatal.get_or_insert(BootExecError::KernelProcess {
                    server: entry.name.as_str().to_string(),
                    module: entry.module.as_str().to_string(),
                    function: entry.function.as_str().to_string(),
                    arity,
                    reason: "module not on code path".to_string(),
                });
                return;
            }
            Err(SpawnFail::ModuleLoadError(reason)) => {
                self.fatal.get_or_insert(BootExecError::KernelProcess {
                    server: entry.name.as_str().to_string(),
                    module: entry.module.as_str().to_string(),
                    function: entry.function.as_str().to_string(),
                    arity,
                    reason,
                });
                return;
            }
            Err(SpawnFail::ArgConversion(reason)) => {
                self.fatal
                    .get_or_insert(BootExecError::ArgConversion(reason));
                return;
            }
            Err(SpawnFail::DeadOnArrival(reason)) => {
                self.fatal.get_or_insert(BootExecError::KernelProcess {
                    server: entry.name.as_str().to_string(),
                    module: entry.module.as_str().to_string(),
                    function: entry.function.as_str().to_string(),
                    arity,
                    reason: format!("MFA does not resolve (undef): {reason}"),
                });
                return;
            }
        };
        // Drive the caller to completion and extract its return value.
        let returned = match self.drive_until_exit(&pid) {
            DriveOutcome::Returned(value) => value,
            DriveOutcome::Crashed(reason) => {
                self.fatal.get_or_insert(BootExecError::KernelProcess {
                    server: entry.name.as_str().to_string(),
                    module: entry.module.as_str().to_string(),
                    function: entry.function.as_str().to_string(),
                    arity,
                    reason: format!("start MFA crashed: {reason}"),
                });
                return;
            }
            DriveOutcome::Wedged => {
                self.fatal.get_or_insert(BootExecError::KernelProcess {
                    server: entry.name.as_str().to_string(),
                    module: entry.module.as_str().to_string(),
                    function: entry.function.as_str().to_string(),
                    arity,
                    reason: "run queue drained while start MFA still alive".to_string(),
                });
                return;
            }
            DriveOutcome::BudgetExceeded => {
                self.fatal.get_or_insert(BootExecError::ApplyWedged {
                    module: entry.module.as_str().to_string(),
                    function: entry.function.as_str().to_string(),
                    arity,
                    budget: self.apply_slot_budget,
                });
                return;
            }
        };
        let registerable = match extract_kernel_process_pid(&returned) {
            Some(p) => p,
            None => {
                self.fatal.get_or_insert(BootExecError::KernelProcess {
                    server: entry.name.as_str().to_string(),
                    module: entry.module.as_str().to_string(),
                    function: entry.function.as_str().to_string(),
                    arity,
                    reason: format!("start MFA returned a non-pid/{{ok,Pid}} value: {returned:?}"),
                });
                return;
            }
        };
        let server_idx = self.intern(&entry.name);
        if let Err(reg_err) = self
            .scheduler
            .process_table_mut()
            .register_name(server_idx, registerable)
        {
            self.fatal.get_or_insert(BootExecError::KernelProcess {
                server: entry.name.as_str().to_string(),
                module: entry.module.as_str().to_string(),
                function: entry.function.as_str().to_string(),
                arity,
                reason: format!("register_name failed: {reg_err:?}"),
            });
        }
    }

    fn apply(&mut self, entry: &ApplyEntry) -> Result<(), String> {
        if self.fatal.is_some() {
            return Ok(());
        }
        let arity = entry.args.len();
        let (pid, _module) = match self.spawn_mfa(&entry.module, &entry.function, &entry.args) {
            Ok(spawned) => spawned,
            Err(SpawnFail::ModuleNotFound) => {
                let err = BootExecError::ApplyFailed {
                    module: entry.module.as_str().to_string(),
                    function: entry.function.as_str().to_string(),
                    arity,
                    reason: "module not on code path".to_string(),
                };
                let msg = err.to_string();
                self.fatal = Some(err);
                return Err(msg);
            }
            Err(SpawnFail::ModuleLoadError(reason)) => {
                let err = BootExecError::ApplyFailed {
                    module: entry.module.as_str().to_string(),
                    function: entry.function.as_str().to_string(),
                    arity,
                    reason,
                };
                let msg = err.to_string();
                self.fatal = Some(err);
                return Err(msg);
            }
            Err(SpawnFail::ArgConversion(reason)) => {
                let err = BootExecError::ArgConversion(reason);
                let msg = err.to_string();
                self.fatal = Some(err);
                return Err(msg);
            }
            Err(SpawnFail::DeadOnArrival(reason)) => {
                let err = BootExecError::ApplyFailed {
                    module: entry.module.as_str().to_string(),
                    function: entry.function.as_str().to_string(),
                    arity,
                    reason: format!("MFA does not resolve (undef): {reason}"),
                };
                let msg = err.to_string();
                self.fatal = Some(err);
                return Err(msg);
            }
        };

        let budget = self.apply_slot_budget;
        match self.drive_until_exit(&pid) {
            DriveOutcome::Returned(_) => Ok(()),
            DriveOutcome::Crashed(reason) => {
                let err = BootExecError::ApplyFailed {
                    module: entry.module.as_str().to_string(),
                    function: entry.function.as_str().to_string(),
                    arity,
                    reason,
                };
                let msg = err.to_string();
                self.fatal = Some(err);
                Err(msg)
            }
            DriveOutcome::Wedged => {
                let err = BootExecError::ApplyFailed {
                    module: entry.module.as_str().to_string(),
                    function: entry.function.as_str().to_string(),
                    arity,
                    reason: "run queue drained while target still alive".to_string(),
                };
                let msg = err.to_string();
                self.fatal = Some(err);
                Err(msg)
            }
            DriveOutcome::BudgetExceeded => {
                let err = BootExecError::ApplyWedged {
                    module: entry.module.as_str().to_string(),
                    function: entry.function.as_str().to_string(),
                    arity,
                    budget,
                };
                let msg = err.to_string();
                self.fatal = Some(err);
                Err(msg)
            }
        }
    }
}
