//! Env-gated dispatch instrumentation (Phase 0, task #71).
//!
//! The empirical OTP/Elixir/Phoenix boot loop (plan Phases 3-5) is a "boot
//! -> observe next `undef` -> implement -> repeat" cycle; to be tractable
//! each iteration must name its own next target. This trace surface is the
//! instrument: when `DREAMVM_TRACE_DISPATCH=1` is set in the environment,
//! every cross-module dispatch decision emits a single line to stderr with
//! the dispatch site, the target `M:F/A`, and the outcome
//! (`bif` / `process_bif` / `user_module` / `autoload` / `undef`).
//!
//! Disabled by default: when the env var is unset / empty / `0`, every
//! `trace(...)` call is an inlined atomic load + early return (no
//! formatting cost). One reflection-style check at process startup
//! latches the decision via `OnceLock`.
//!
//! Output shape:
//!
//! ```text
//! dreamvm-dispatch CallExt lists:member/2 -> bif
//! dreamvm-dispatch Apply foo:bar/1 -> autoload
//! dreamvm-dispatch CallExtOnly missing_mod:nope/0 -> undef
//! ```
//!
//! Why stderr (not `tracing`): the trace is a diagnostic for the
//! interpreter's hottest path; pulling the `tracing` crate into
//! `dreamvm-interp` would add a feature-gated dep solely for this. A bare
//! `eprintln!` keeps the surface contained and the cost zero when the gate
//! is off.

use std::cell::Cell;
use std::sync::OnceLock;

thread_local! {
    /// The currently-dispatching process's pid label, for the trace line.
    ///
    /// Iter-36 follow-up: the iter 32 diagnostic needed me to grep dispatch
    /// trace output by pid to disentangle the parent's and child's calls
    /// (no pid in the line meant manually correlating with `id:` substring
    /// matches). A thread-local holding the current pid lets the existing
    /// `trace(...)` call sites stay unchanged while every emitted line
    /// gains a `pid=...` field.
    ///
    /// Set at the top of `dispatch_loop` (via [`set_current_pid`]); read
    /// by [`trace`] when the env gate is on. Disabled (`None`) outside a
    /// dispatch slot -- the trace line simply omits the pid field then.
    /// Holding a `u64` (the pid id) avoids cloning a `Pid` term on a
    /// thread-local; the id is sufficient for grep-correlation.
    static CURRENT_PID: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Set the trace-thread-local pid label. Called by the dispatch loop at
/// every slot entry; the value lives until the slot returns. Cleared on
/// slot end via the [`TracePidGuard`]-style guard the dispatch loop installs.
pub fn set_current_pid(pid: Option<u64>) {
    CURRENT_PID.with(|c| c.set(pid));
}

/// Read the current trace-thread-local pid label.
///
/// Used by [`TracePidGuard`] to save the prior pid at install time so it
/// can be restored on drop. Cheap atomic load on the thread-local.
pub fn current_pid() -> Option<u64> {
    CURRENT_PID.with(|c| c.get())
}

/// RAII guard around the trace-pid thread-local.
///
/// `TracePidGuard::install(pid)` saves the prior thread-local value and
/// writes `pid`; the guard's `Drop` restores the prior value. This makes
/// nested dispatch_loop re-entries (the `apply_fun` recursion path) save
/// and restore correctly, and -- crucially -- clears the thread-local
/// when the outermost guard drops, so any post-dispatch trace site fires
/// with a fresh `None` rather than the stale pid of the last slot that
/// happened to dispatch on this thread.
///
/// Iter-36 follow-up: the bare `set_current_pid` left the thread-local
/// set forever after the first slot; if a `trace(...)` call ever fired
/// outside a dispatch slot (a BIF body run from a test, a future code
/// path) it would mis-attribute to whichever process was the last
/// dispatcher's pid.
#[must_use = "TracePidGuard restores the prior thread-local on drop; binding it as `_` would drop immediately"]
pub struct TracePidGuard {
    prior: Option<u64>,
}

impl TracePidGuard {
    /// Install `pid` as the current trace-thread-local value, returning a
    /// guard whose drop restores whatever was there before.
    pub fn install(pid: u64) -> Self {
        let prior = current_pid();
        set_current_pid(Some(pid));
        Self { prior }
    }
}

impl Drop for TracePidGuard {
    fn drop(&mut self) {
        set_current_pid(self.prior);
    }
}

/// Dispatch outcome emitted on a trace line.
#[derive(Debug, Clone, Copy)]
pub enum DispatchOutcome {
    /// Dispatched as a `BifTable` BIF (the static registry, e.g. `lists:member/2`).
    Bif,
    /// Dispatched as a `ProcessBifTable` BIF (e.g. `erlang:spawn/3`).
    ProcessBif,
    /// Dispatched into a hard-coded interpreter intercept that bypasses the
    /// BIF tables (`application_controller:*` -> Rust controller,
    /// `code:*` -> Rust code-server registry, scheduler-state-aware
    /// `erlang:*` / `erts_internal:*` -- see `dispatch_runtime_bif`, etc.).
    /// The module name in the trace line names which intercept fired.
    Intercept,
    /// Dispatched into a loaded user module's body.
    UserModule,
    /// Module is absent from the loaded set; auto-load signalled.
    Autoload,
    /// Module loaded but the export is missing, OR no auto-load possible.
    Undef,
}

impl DispatchOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Bif => "bif",
            Self::ProcessBif => "process_bif",
            Self::Intercept => "intercept",
            Self::UserModule => "user_module",
            Self::Autoload => "autoload",
            Self::Undef => "undef",
        }
    }
}

/// One-time check of the `DREAMVM_TRACE_DISPATCH` env var.
///
/// Truthy values (`1`, `true`, case-insensitive, leading/trailing whitespace
/// ignored): trace is on. Anything else (including unset): off.
///
/// **Process-lifetime latch.** The decision is read from the environment on
/// the first `trace(...)` call and cached in `ENABLED` for the rest of the
/// process. A test that programmatically toggles `DREAMVM_TRACE_DISPATCH`
/// after the first dispatch will see no effect; the env var must be set
/// *before* the process starts. This is intentional: the alternative is a
/// per-call `std::env::var` lookup on the interpreter's hottest path, which
/// would defeat the zero-cost-when-off claim. The diagnostic is invoked from
/// the command line at process start (`DREAMVM_TRACE_DISPATCH=1 cargo test
/// ...`) and there is no in-process use case for toggling it.
fn trace_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| match std::env::var("DREAMVM_TRACE_DISPATCH") {
        Ok(v) => {
            let s = v.trim().to_ascii_lowercase();
            matches!(s.as_str(), "1" | "true" | "yes" | "on")
        }
        Err(_) => false,
    })
}

/// Emit a dispatch-trace line if `DREAMVM_TRACE_DISPATCH` is enabled.
///
/// `site` is the opcode arm or intercept name (e.g. `"CallExt"`, `"Apply"`,
/// `"erlang:apply/3 (call)"`); `module`/`function`/`arity` is the target
/// MFA the dispatch resolved to.
///
/// `#[inline(always)]` so the trace-enabled atomic-load + early-return
/// folds into each dispatch arm at any opt level; the zero-cost claim
/// becomes a compiler obligation rather than an optimizer wager.
#[inline(always)]
pub fn trace(site: &str, module: &str, function: &str, arity: u32, outcome: DispatchOutcome) {
    if !trace_enabled() {
        return;
    }
    let pid_label = CURRENT_PID.with(|c| c.get());
    match pid_label {
        Some(pid) => eprintln!(
            "dreamvm-dispatch pid={pid} {site} {module}:{function}/{arity} -> {outcome}",
            outcome = outcome.as_str()
        ),
        None => eprintln!(
            "dreamvm-dispatch {site} {module}:{function}/{arity} -> {outcome}",
            outcome = outcome.as_str()
        ),
    }
}

/// Emit an autoload-failure diagnostic if `DREAMVM_TRACE_DISPATCH` is enabled.
///
/// Distinct from [`trace`]'s per-dispatch-site stream: this fires from the
/// scheduler's autoload arm when `ensure_module_loaded` returned `Err(_)`
/// (a real load failure -- parse / lower / I/O), as opposed to `Ok(false)`
/// (NoFile, the OTP-compat "undef without a corresponding `.beam`" path).
///
/// Without this, a lower failure on one module (e.g. `os.beam`'s lower
/// raising `UnknownBif { erlang:band/2 }`) silently arms the
/// `failed_autoload` hint, and the dispatch site raises undef on the
/// *unrelated* MFA the caller was resolving -- making the trace read
/// "autoload-then-undef on an exported function" when the real cause was
/// a load failure on a different file. Surfacing the error here cuts
/// diagnosis time from "write a one-shot probe to load the suspect .beam"
/// to "read the trace line."
///
/// The shape is `dreamvm-autoload-error {module}: {detail}` on stderr so
/// it interleaves with the existing `dreamvm-dispatch` stream and is grep-
/// addressable.
pub fn trace_autoload_error(module: &str, error: &str) {
    if !trace_enabled() {
        return;
    }
    eprintln!("dreamvm-autoload-error {module}: {error}");
}

/// Emit an autoload-entry diagnostic when `DREAMVM_TRACE_DISPATCH` is enabled.
///
/// Paired with [`trace_autoload_exit`] to bracket the time spent inside
/// `ensure_module_loaded`. Without the bracket pair, a parked autoload (a
/// transitive chain that fans out into many `.beam` lowerings, or a slow
/// lowering) and a hung post-autoload execution path look identical from the
/// outside: the dispatch trace shows the `-> autoload` line and then nothing.
/// With the bracket, the empirical iter loop can tell apart "autoload took
/// 5s" from "autoload was fast but the next instruction stalled."
pub fn trace_autoload_entry(module: &str) {
    if !trace_enabled() {
        return;
    }
    eprintln!("dreamvm-autoload-entry {module}");
}

/// Emit an autoload-exit diagnostic.
///
/// Fires after `ensure_module_loaded` returns regardless of outcome
/// (success, NoFile, or Err); the outcome string discriminates. Paired
/// with [`trace_autoload_entry`] so a trace can be timed by counting
/// `dreamvm-dispatch` lines between the entry and exit, or by reading
/// the wall-clock between them.
pub fn trace_autoload_exit(module: &str, outcome: &str) {
    if !trace_enabled() {
        return;
    }
    eprintln!("dreamvm-autoload-exit {module} -> {outcome}");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The trace is env-gated: a single one-shot smoke test over the in-process
    /// `trace_enabled` decision proves the latch + outcome rendering at least
    /// compiles and produces the documented shape. Cannot exercise the
    /// env-on branch directly because `OnceLock` would latch a per-process
    /// answer for every later test in this binary, so we drive the formatting
    /// half independently of the gate.
    #[test]
    fn outcome_strings_match_documented_shape() {
        assert_eq!(DispatchOutcome::Bif.as_str(), "bif");
        assert_eq!(DispatchOutcome::ProcessBif.as_str(), "process_bif");
        assert_eq!(DispatchOutcome::Intercept.as_str(), "intercept");
        assert_eq!(DispatchOutcome::UserModule.as_str(), "user_module");
        assert_eq!(DispatchOutcome::Autoload.as_str(), "autoload");
        assert_eq!(DispatchOutcome::Undef.as_str(), "undef");
    }

    /// The trace-pid thread-local starts cleared, an outermost guard
    /// drop returns it to `None`, and nested guards save/restore the
    /// outer value (so apply_fun re-entry, which constructs a nested
    /// Dispatcher with the same pid, behaves correctly). Runs all
    /// assertions on a fresh thread to avoid leaking state into other
    /// tests in this binary.
    #[test]
    fn trace_pid_guard_save_restore_nests_and_clears() {
        std::thread::spawn(|| {
            assert_eq!(current_pid(), None, "thread starts clean");

            {
                let _outer = TracePidGuard::install(7);
                assert_eq!(current_pid(), Some(7));

                {
                    let _inner = TracePidGuard::install(7);
                    assert_eq!(current_pid(), Some(7));
                }
                assert_eq!(current_pid(), Some(7), "inner drop restores outer pid");

                {
                    // Different inner pid (would only happen if a
                    // cross-process re-entry ever existed; defensive).
                    let _inner = TracePidGuard::install(99);
                    assert_eq!(current_pid(), Some(99));
                }
                assert_eq!(
                    current_pid(),
                    Some(7),
                    "inner drop restores outer pid even after pid change"
                );
            }

            assert_eq!(current_pid(), None, "outermost drop clears");
        })
        .join()
        .expect("trace pid guard test thread should complete cleanly");
    }
}
