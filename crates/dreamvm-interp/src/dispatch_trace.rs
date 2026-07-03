//! Structured dispatch instrumentation via the `tracing` crate.
//!
//! The empirical OTP/Elixir/Phoenix boot loop (plan Phases 3-5) is a "boot
//! -> observe next `undef` -> implement -> repeat" cycle; to be tractable
//! each iteration must name its own next target. This trace surface is the
//! instrument: every cross-module dispatch decision emits a `tracing::trace!`
//! event at target `"dreamvm_interp::dispatch"`.
//!
//! Disabled by default: `tracing`'s callsite-filter mechanism gates the
//! events at compile-callsite level -- when no subscriber has enabled the
//! target+level, the cost is a single atomic load (cheaper than the old
//! `OnceLock` gate). Enable for a run via any entry point that installs
//! the dreamvm-logging subscriber (the CLI does; bare `cargo test`
//! binaries do not):
//!
//! ```sh
//! DREAM_LOG=dreamvm_interp=trace dream erl -- -noshell
//! ```
//!
//! ## Event fields
//!
//! - `pid` -- the dispatching process's id (u64), if inside a dispatch slot.
//! - `site` -- the opcode arm or intercept name (e.g. `"CallExt"`, `"Apply"`).
//! - `module` / `function` / `arity` -- the target MFA.
//! - `outcome` -- one of `bif`, `process_bif`, `intercept`, `user_module`,
//!   `autoload`, `undef`.
//!
//! ## Send events (`dreamvm_interp::send`)
//!
//! Message sends get their own target, gated separately from the
//! dispatch stream because of volume: a busy node sends orders of
//! magnitude more messages than it resolves cross-module calls, and a
//! diagnosis that needs dispatch events usually drowns in send events
//! (and vice versa). One event fires per send op -- the `!` operator
//! (`Instruction::Send`) and the `erlang:send/2,3` BIF -- via
//! [`trace_send`] / [`trace_send_bif`]. Enable with:
//!
//! ```text
//! DREAM_LOG=dreamvm_interp::send=trace
//! ```
//!
//! (`DREAM_LOG=dreamvm_interp=trace` enables both targets.)
//!
//! Fields:
//!
//! - `site` -- `"Send"` for the `!` opcode; the dispatch-site label
//!   (`"CallExt"`, `"Apply"`, ...) for the `erlang:send` BIF routes.
//! - `from` -- the sending process's pid id (u64).
//! - `to` -- a cheap target summary: `pid<N>`, `name:foo`,
//!   `name:foo@node`, `alias`, `port`, or a type tag.
//! - `msg` -- a cheap payload summary (type tag + tuple arity + atom
//!   head, e.g. `tuple/4:io_request`), NOT the full term. Whole-term
//!   formatting of arbitrary payloads is unbounded work; the summary
//!   keeps an enabled trace run usable on high-volume send paths.
//!
//! Both summaries are computed only after the callsite-filter check
//! passes, so the disabled-path cost stays the single atomic load this
//! module promises.
//!
//! ## Pid attribution
//!
//! `TracePidGuard::install(pid)` is called by the dispatch loop at every slot
//! entry and records the current pid in a thread-local. `trace(...)` reads it
//! to add the `pid` field. Nested guards (the `apply_fun` recursion path) save
//! and restore the outer value so re-entries attribute correctly.

use std::cell::Cell;

use dreamvm_term::{ReprView, Term};

thread_local! {
    /// The currently-dispatching process's pid label, for the trace event.
    ///
    /// Iter-36 follow-up: the iter 32 diagnostic needed me to grep dispatch
    /// trace output by pid to disentangle the parent's and child's calls
    /// (no pid in the line meant manually correlating with `id:` substring
    /// matches). A thread-local holding the current pid lets the existing
    /// `trace(...)` call sites stay unchanged while every emitted event
    /// gains a `pid` field.
    ///
    /// Set at the top of `dispatch_loop` (via [`set_current_pid`]); read
    /// by [`trace`] on each event. Disabled (`None`) outside a dispatch
    /// slot. Holding a `u64` (the pid id) avoids cloning a `Pid` term on a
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

/// Dispatch outcome emitted as a structured field on each trace event.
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
    /// The module name in the trace event names which intercept fired.
    Intercept,
    /// Dispatched into a loaded user module's body.
    UserModule,
    /// Module is absent from the loaded set; auto-load signalled.
    Autoload,
    /// Module loaded but the export is missing, OR no auto-load possible.
    Undef,
}

impl DispatchOutcome {
    pub(crate) fn as_str(self) -> &'static str {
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

/// Emit a structured dispatch trace event at `tracing::Level::TRACE`.
///
/// `site` is the opcode arm or intercept name (e.g. `"CallExt"`, `"Apply"`,
/// `"erlang:apply/3 (call)"`); `module`/`function`/`arity` is the target
/// MFA the dispatch resolved to.
///
/// The event target is `"dreamvm_interp::dispatch"` so subscribers can
/// filter it independently of other interp traces. Enable with:
///
/// ```text
/// DREAM_LOG=dreamvm_interp::dispatch=trace
/// ```
///
/// or at the broader interp level:
///
/// ```text
/// DREAM_LOG=dreamvm_interp=trace
/// ```
#[inline(always)]
pub fn trace(site: &str, module: &str, function: &str, arity: u32, outcome: DispatchOutcome) {
    // Gate BEFORE the thread-local read: the disabled-path cost must stay
    // the callsite-filter atomic load alone. Reading CURRENT_PID first made
    // every dispatch site pay a TLS access even with tracing off.
    if !tracing::enabled!(target: "dreamvm_interp::dispatch", tracing::Level::TRACE) {
        return;
    }
    let pid = CURRENT_PID.with(|c| c.get());
    match pid {
        Some(pid) => tracing::trace!(
            target: "dreamvm_interp::dispatch",
            pid,
            site,
            module,
            function,
            arity,
            outcome = outcome.as_str(),
            "dispatch"
        ),
        None => tracing::trace!(
            target: "dreamvm_interp::dispatch",
            site,
            module,
            function,
            arity,
            outcome = outcome.as_str(),
            "dispatch"
        ),
    }
}

/// Emit an `Intercept`-outcome trace for a `CallExt` / `CallExtOnly` opcode arm.
///
/// By far the most common dispatch-site shape: every hard-coded interpreter
/// intercept that resolves at the `op_call_ext` path (the runtime-state,
/// code-server, pdict, `net_kernel`, ... arms) emits the same event with the
/// tail/non-tail `site` split and [`DispatchOutcome::Intercept`]. Folding the
/// repeated six-line [`trace`] call into one keeps those arms readable and
/// keeps the `if is_tail { "CallExtOnly" } else { "CallExt" }` label in a
/// single place. The disabled-path cost is unchanged -- it forwards to
/// [`trace`], whose callsite-filter gate runs before anything else.
#[inline(always)]
pub fn trace_call_ext_intercept(is_tail: bool, module: &str, function: &str, arity: u32) {
    trace(
        if is_tail { "CallExtOnly" } else { "CallExt" },
        module,
        function,
        arity,
        DispatchOutcome::Intercept,
    );
}

/// Emit an autoload-failure diagnostic trace event.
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
/// to "read the trace event."
pub fn trace_autoload_error(module: &str, error: &str) {
    tracing::trace!(
        target: "dreamvm_interp::dispatch",
        module,
        error,
        "autoload-error"
    );
}

/// Emit an autoload-entry trace event.
///
/// Paired with [`trace_autoload_exit`] to bracket the time spent inside
/// `ensure_module_loaded`. Without the bracket pair, a parked autoload (a
/// transitive chain that fans out into many `.beam` lowerings, or a slow
/// lowering) and a hung post-autoload execution path look identical from the
/// outside: the dispatch trace shows the `-> autoload` event and then nothing.
/// With the bracket, the empirical iter loop can tell apart "autoload took
/// 5s" from "autoload was fast but the next instruction stalled."
pub fn trace_autoload_entry(module: &str) {
    tracing::trace!(
        target: "dreamvm_interp::dispatch",
        module,
        "autoload-entry"
    );
}

/// Emit an autoload-exit trace event.
///
/// Fires after `ensure_module_loaded` returns regardless of outcome
/// (success, NoFile, or Err); the outcome string discriminates. Paired
/// with [`trace_autoload_entry`] so a trace can be timed by counting
/// `dreamvm_interp::dispatch` events between the entry and exit.
pub fn trace_autoload_exit(module: &str, outcome: &str) {
    tracing::trace!(
        target: "dreamvm_interp::dispatch",
        module,
        outcome,
        "autoload-exit"
    );
}

/// Emit a message-send trace event at target `"dreamvm_interp::send"`.
///
/// Call site: the `!` operator (`Instruction::Send` -- `site = "Send"`).
/// The BIF routes go through [`trace_send_bif`] instead, which filters
/// on the dispatched MFA.
///
/// Disabled-path cost is the callsite-filter atomic load; the `to`/`msg`
/// summaries are only computed once a subscriber has enabled the
/// target+level (see the module docs for the field shapes).
#[inline(always)]
pub fn trace_send(site: &str, from: u64, to: &Term, msg: &Term) {
    if !tracing::enabled!(target: "dreamvm_interp::send", tracing::Level::TRACE) {
        return;
    }
    emit_send(site, from, to, msg);
}

/// Emit a send trace event iff the dispatched process BIF is
/// `erlang:send/2,3`.
///
/// Call sites: every `process_bif_table.dispatch` path (`CallExt`,
/// `CallExtOnly`, `Apply`, `ApplyLast`, the `erlang:apply/2,3`
/// intercepts, `CallFun`/`CallFun2` external funs). Placing the MFA
/// filter here keeps the dispatch sites one-liners and keeps the
/// disabled-path cost at the single callsite-filter atomic load --
/// the name comparison only runs when the target is enabled.
#[inline(always)]
pub fn trace_send_bif(site: &str, module: &str, function: &str, from: u64, args: &[Term]) {
    if !tracing::enabled!(target: "dreamvm_interp::send", tracing::Level::TRACE) {
        return;
    }
    if module == "erlang"
        && function == "send"
        && let [to, msg, ..] = args
    {
        emit_send(site, from, to, msg);
    }
}

/// Shared emission body for [`trace_send`] / [`trace_send_bif`].
///
/// `#[cold]`: callers have already passed the enabled-check, so this
/// runs only under an active subscriber; keeping the formatting out of
/// the inlined fast path keeps the send opcode's disabled-path code
/// size small.
#[cold]
fn emit_send(site: &str, from: u64, to: &Term, msg: &Term) {
    tracing::trace!(
        target: "dreamvm_interp::send",
        site,
        from,
        to = %send_target_summary(to),
        msg = %payload_summary(msg),
        "send"
    );
}

/// Cheap summary of a send target: `pid<N>` / `name:foo` /
/// `name:foo@node` / `alias` / `port`, falling back to the payload
/// type tag for malformed targets (the send itself will badarg; the
/// trace still names the shape).
fn send_target_summary(to: &Term) -> String {
    match to.view() {
        ReprView::Pid(p) => format!("pid<{}>", p.inner().id()),
        ReprView::Atom(a) => format!("name:{}", a.atom()),
        ReprView::Tuple(e) if e.len() == 2 => match (e[0].view(), e[1].view()) {
            (ReprView::Atom(name), ReprView::Atom(node)) => {
                format!("name:{}@{}", name.atom(), node.atom())
            }
            _ => "tuple/2".to_string(),
        },
        ReprView::Ref(_) => "alias".to_string(),
        ReprView::Port(_) => "port".to_string(),
        _ => payload_summary(to),
    }
}

/// Cheap summary of a message payload: a type tag plus the most useful
/// disambiguator (tuple arity + atom head, atom name, binary byte
/// length). Deliberately NOT a full term formatting -- payloads are
/// unbounded and the send target is high-volume even when enabled.
fn payload_summary(t: &Term) -> String {
    match t.view() {
        ReprView::Int(_) | ReprView::BigInt(_) => "integer".to_string(),
        ReprView::Float(_) => "float".to_string(),
        ReprView::Atom(a) => format!("atom:{}", a.atom()),
        ReprView::Ref(_) => "ref".to_string(),
        ReprView::Fun(_) => "fun".to_string(),
        ReprView::Port(_) => "port".to_string(),
        ReprView::Resource(_) => "resource".to_string(),
        ReprView::Pid(_) => "pid".to_string(),
        ReprView::Tuple(e) => match e.first().map(|h| h.view()) {
            Some(ReprView::Atom(a)) => format!("tuple/{}:{}", e.len(), a.atom()),
            _ => format!("tuple/{}", e.len()),
        },
        ReprView::Map(_) | ReprView::HamtMap(_) => "map".to_string(),
        ReprView::Nil => "[]".to_string(),
        ReprView::Cons(_, _) => "list".to_string(),
        ReprView::Binary(b) => format!("binary/{}", b.len()),
        _ => "term".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The outcome strings remain stable -- they are the `outcome` field
    /// values consumers filter on in their subscriber configs.
    #[test]
    fn outcome_strings_match_documented_shape() {
        assert_eq!(DispatchOutcome::Bif.as_str(), "bif");
        assert_eq!(DispatchOutcome::ProcessBif.as_str(), "process_bif");
        assert_eq!(DispatchOutcome::Intercept.as_str(), "intercept");
        assert_eq!(DispatchOutcome::UserModule.as_str(), "user_module");
        assert_eq!(DispatchOutcome::Autoload.as_str(), "autoload");
        assert_eq!(DispatchOutcome::Undef.as_str(), "undef");
    }

    /// The send-event summaries stay cheap and stable: a type tag plus
    /// the named disambiguators, never a full term rendering. Consumers
    /// grep these shapes (`tuple/4:io_request`, `name:rex@kryten`) out
    /// of boot traces, so the formats are part of the trace contract.
    #[test]
    fn send_summaries_match_documented_shape() {
        let atom = |s: &str| {
            Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid test atom"))
        };

        // Payload summaries.
        assert_eq!(payload_summary(&Term::int(42)), "integer");
        assert_eq!(payload_summary(&atom("smeghead")), "atom:smeghead");
        assert_eq!(
            payload_summary(&Term::tuple(vec![
                atom("io_request"),
                Term::int(1),
                Term::int(2),
                Term::nil(),
            ])),
            "tuple/4:io_request"
        );
        assert_eq!(
            payload_summary(&Term::tuple(vec![Term::int(3), Term::int(4)])),
            "tuple/2"
        );
        assert_eq!(payload_summary(&Term::nil()), "[]");
        assert_eq!(
            payload_summary(&Term::cons(Term::int(1), Term::nil())),
            "list"
        );
        assert_eq!(payload_summary(&Term::binary(vec![1, 2, 3])), "binary/3");

        // Target summaries.
        assert_eq!(send_target_summary(&atom("rex")), "name:rex");
        assert_eq!(
            send_target_summary(&Term::tuple(vec![atom("rex"), atom("kryten")])),
            "name:rex@kryten"
        );
        let node = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("static node name is a valid atom");
        let pid = Term::pid(dreamvm_term::Pid::new(erly_symbols::Pid::new(
            node, 79, 0, 0,
        )));
        assert_eq!(send_target_summary(&pid), "pid<79>");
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
