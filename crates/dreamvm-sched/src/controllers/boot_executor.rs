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
//! ## Cargo feature gate
//!
//! The executor lives behind the `otp-interp-boot` feature on
//! `dreamvm-sched`. The pure-Rust single-binary build excludes the feature
//! and links only `dreamvm-application`'s Rust-native controller. The
//! workstation default has both compiled in; the
//! `dream.toml [boot] controller = "otp" | "rust"` knob picks at boot which
//! one drives.

use std::sync::Arc;

use dreamvm_code_server::{BootInstruction, BootScript, BootScriptError};
use dreamvm_etf::etf_to_dream;
use dreamvm_process::{ExitReason, ProcessStatus, SpawnOpts};
use dreamvm_term::{ReprView, Term};
use erly_symbols::{Atom, Pid as ErlPid};

use crate::{EntryPoint, InterpError, RunResult, Scheduler};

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
}

impl<'a> BootExecutor<'a> {
    /// Construct a new executor wrapping `scheduler`. The borrow is held for
    /// the duration of [`Self::run`].
    pub fn new(scheduler: &'a mut Scheduler) -> Self {
        Self {
            scheduler,
            apply_slot_budget: DEFAULT_APPLY_SLOT_BUDGET,
        }
    }

    /// Override the default slot budget. Mainly useful for tests that want a
    /// tighter wedge detection than the production default.
    pub fn with_apply_slot_budget(mut self, budget: usize) -> Self {
        self.apply_slot_budget = budget;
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
        } = self;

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

        match drive_until_exit(scheduler, &driver_pid, apply_slot_budget) {
            DriveOutcome::Returned(_value) => Ok(()),
            DriveOutcome::HaltRequested(code) => Err(BootExecError::HaltRequested(code)),
            DriveOutcome::Abnormal(reason_term) => Err(boot_failed_to_error(&reason_term)),
            DriveOutcome::Crashed(reason) => Err(BootExecError::ApplyFailed {
                module: BOOT_DRIVER_MODULE.to_string(),
                function: BOOT_DRIVER_FUNCTION.to_string(),
                arity: 1,
                reason,
            }),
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
    for instr in &script.instructions {
        match instr {
            BootInstruction::PrimLoad(modules) => {
                let list = proper_list(modules.iter().map(&intern_owned).collect());
                items.push(tuple(vec![intern("prim_load"), list]));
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
            | BootInstruction::Path(_)
            | BootInstruction::KernelLoadCompleted => {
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
    /// (uncaught exception in interpreter machinery, kill, NodeTerminated).
    /// The string is a diagnostic only.
    Crashed(String),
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

/// Drive the scheduler until `target` reaches a terminal state. Other
/// runnable processes interleave; `target` may park on a `receive` and only
/// progress when another process sends it a message (a normal kernel boot
/// pattern). The slot budget bounds the wait so a regression that wedges
/// fails loudly rather than hanging.
fn drive_until_exit(scheduler: &mut Scheduler, target: &ErlPid, budget: usize) -> DriveOutcome {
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
    let mut retry_sleep_ms_total: u64 = 0;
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
                return DriveOutcome::Crashed(format!("node terminated: {reason:?}"));
            }
            RunResult::HaltRequested(code) => {
                // A halt during the boot script is the normal exit path for
                // `-noshell -eval 'halt().'` and `-s init stop`. Surface it
                // as a typed outcome so callers can treat it as a clean exit
                // rather than a boot failure.
                return DriveOutcome::HaltRequested(code);
            }
            RunResult::Drained => {
                // When the run queue is empty, check whether any processes are
                // `TrapWaiting` (parked on a `BifReturn::Trap` async I/O BIF).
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
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    retry_sleep_ms_total += 1;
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
                        std::thread::sleep(std::time::Duration::from_millis(wait_ms));
                        retry_sleep_ms_total += wait_ms;
                    }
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
        reason: format!("{reason:?}"),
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
    let reason = format!("{:?}", elems[2]);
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
    let reason = format!("{:?}", elems[5]);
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
    let reason = format!("{:?}", elems[4]);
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

    use crate::EntryPoint;

    /// Locate the `mise`-pinned OTP `erlc`. Returns `None` when not installed --
    /// the calling test skips cleanly (same idiom as `tests/boot_executor.rs`).
    fn erlc_path() -> Option<PathBuf> {
        let home = std::env::var_os("HOME")?;
        let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
        erlc.is_file().then_some(erlc)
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
        let outcome = drive_until_exit(&mut sched, &target, DEFAULT_APPLY_SLOT_BUDGET);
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
}
