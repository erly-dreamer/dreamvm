//! `erl_debugger` process-debugger registry (OTP 28+).
//!
//! # What this is
//!
//! OTP 28 shipped `erl_debugger` (`lib/kernel/src/erl_debugger.erl`), a
//! low-level process debugger. A single local process registers as *the*
//! debugger for the node (`erl_debugger:register/1`); it then sets line
//! breakpoints, and gets a `{debugger_event, Session, Event}` message every
//! time a process hits one. This module is DREAM's home for the two pieces
//! of VM-global state OTP keeps in `erts/emulator/beam/erl_debugger.c`:
//!
//!   1. the registered debugger pid + its session token
//!      (OTP's `static Eterm debugger_pid` / `static Uint32 debugger_ref`);
//!   2. the set of installed line breakpoints, keyed by `(module, line)`
//!      (OTP flips a per-line instruction flag in the code; DREAM keeps a
//!      side registry consulted by the interpreter's `line`-marker hook).
//!
//! # The hit / suspend / resume protocol (verified against OTP source)
//!
//! When a process hits an installed breakpoint, the compiler-instrumented
//! line calls the pure-Erlang `erts_internal:breakpoint(M, F, A, Line)`
//! (`erts/preloaded/src/erts_internal.erl`):
//!
//! ```erlang
//! breakpoint(Module, Function, Arity, Line) ->
//!     Me = self(),
//!     ResumeRef = make_ref(),
//!     ResumeAction = fun() -> Me ! ResumeRef, ok end,
//!     case notify_breakpoint_hit({Module, Function, Arity}, Line, ResumeAction) of
//!         ok -> receive ResumeRef -> ok end;
//!         _ -> ok
//!     end.
//! ```
//!
//! `notify_breakpoint_hit/3` (a NIF in OTP, an interpreter intercept in
//! DREAM) delivers `{debugger_event, Session, {breakpoint, Pid, {M,F,A},
//! Line, ResumeAction}}` to the registered debugger and returns `ok`; the
//! hitting process then *suspends itself* in an ordinary `receive ResumeRef`.
//! The debugger inspects state and calls `ResumeAction()`, which sends
//! `ResumeRef` back, releasing the `receive`. DREAM reuses its existing fun +
//! mailbox machinery for the suspend/resume -- no bespoke suspend primitive is
//! needed, because OTP's protocol is itself pure message passing.
//!
//! `notify_breakpoint_hit/3` returns `abort` when the *debugger itself* is the
//! caller (it must not deadlock on its own breakpoint) and `noproc` when no
//! debugger is registered; both make `breakpoint/4` fall through without
//! suspending, matching OTP.
//!
//! # State home
//!
//! Like [`crate::breakpoint`], this is a process-global registry rather than
//! per-`VmRegistries` state: OTP models exactly one debugger per node
//! (`debugger_pid` is a single global behind a rwlock), and DREAM is
//! single-tenant (CLAUDE.md trust model). The line-breakpoint lookup on the
//! interpreter hot path is gated by [`any_line_breakpoint`] -- a single
//! relaxed atomic load -- so a VM with no debugger attached pays nothing.
//!
//! OTP source:
//! - `erts/emulator/beam/erl_debugger.c` (register/unregister/whereis,
//!   `erts_send_debugger_event`, `erts_internal_notify_breakpoint_hit_3`,
//!   `erl_debugger_breakpoint_3`)
//! - `erts/preloaded/src/erts_internal.erl` (`breakpoint/4`,
//!   `notify_breakpoint_hit/3`)
//! - `lib/kernel/src/erl_debugger.erl` (the public API + event types)

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{OnceLock, RwLock};

use erly_symbols::{Atom, Pid};

/// Fast "is a debugger attached?" gate.
///
/// The interpreter's call choke-point (`dispatch_resolved_mfa`) reads this with
/// a single relaxed load before doing any string compare for
/// `erts_internal:breakpoint/4`, so a VM with no debugger attached pays one
/// atomic load. Mirrors the [`crate::breakpoint`] `INTERPRETED_COUNT` gate.
static DEBUGGER_ATTACHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// True when a debugger is currently registered.
///
/// Gate for the interpreter's `erts_internal:breakpoint/4` hit path.
#[inline]
pub fn attached() -> bool {
    DEBUGGER_ATTACHED.load(Ordering::Relaxed)
}

/// The registered debugger and its session token.
///
/// `None` when no process is registered as debugger (OTP's `debugger_pid ==
/// NIL`). Behind an `RwLock`: writes happen only on register/unregister
/// (rare), reads on every `notify_breakpoint_hit/3` (only while a process is
/// hitting a breakpoint, itself gated by an active debug session).
fn debugger() -> &'static RwLock<Option<(Pid, u32)>> {
    static DBG: OnceLock<RwLock<Option<(Pid, u32)>>> = OnceLock::new();
    DBG.get_or_init(|| RwLock::new(None))
}

/// Count of installed line breakpoints. The interpreter's `line`-marker hook
/// reads this with a single relaxed load before touching the registry lock;
/// when it is zero (the common case, no active breakpoint) the check falls
/// straight through.
static LINE_BP_COUNT: AtomicUsize = AtomicUsize::new(0);

/// The set of installed line breakpoints, keyed by `(module, line)`.
///
/// Behind an `RwLock`: writes only on `erl_debugger:breakpoint/3` (rare,
/// debugger-driven), reads only when [`any_line_breakpoint`] is already true.
fn line_breakpoints() -> &'static RwLock<HashSet<(Atom, u32)>> {
    static BP: OnceLock<RwLock<HashSet<(Atom, u32)>>> = OnceLock::new();
    BP.get_or_init(|| RwLock::new(HashSet::new()))
}

/// Register `pid` as the node debugger, returning its freshly minted session
/// token, or `None` if a live debugger is already registered.
///
/// OTP's `erl_debugger_register_1` returns `{error, already_exists}` when a
/// debugger is already registered; the caller maps `None` to that. The session
/// is a small integer (OTP uses `erts_sched_local_random`); DREAM increments a
/// monotonic counter, which is equally opaque to callers and keeps the token a
/// fixnum. `1` is the first session (never `0`, so a stale `0` can never be
/// mistaken for a valid token).
pub fn register(pid: Pid) -> Option<u32> {
    let mut guard = debugger().write().expect("debugger registry poisoned");
    if guard.is_some() {
        return None;
    }
    static SESSION_SEQ: AtomicUsize = AtomicUsize::new(1);
    let session = SESSION_SEQ.fetch_add(1, Ordering::Relaxed) as u32;
    *guard = Some((pid, session));
    DEBUGGER_ATTACHED.store(true, Ordering::Relaxed);
    Some(session)
}

/// Unregister `pid` iff it is the current debugger and `session` matches.
///
/// Returns `true` when the debugger was cleared, `false` otherwise. OTP's
/// `erl_debugger_unregister_2` returns `ok` regardless (the mismatch case is a
/// no-op there); the caller returns `ok` either way and uses the bool only to
/// decide whether to also clear breakpoints.
pub fn unregister(pid: &Pid, session: u32) -> bool {
    let mut guard = debugger().write().expect("debugger registry poisoned");
    if let Some((cur_pid, cur_session)) = guard.as_ref()
        && cur_pid == pid
        && *cur_session == session
    {
        *guard = None;
        DEBUGGER_ATTACHED.store(false, Ordering::Relaxed);
        return true;
    }
    false
}

/// The registered debugger pid, or `None`.
pub fn whereis() -> Option<Pid> {
    debugger()
        .read()
        .expect("debugger registry poisoned")
        .as_ref()
        .map(|(pid, _)| pid.clone())
}

/// The registered debugger pid and session, or `None`.
///
/// Read by `notify_breakpoint_hit/3` to build the `{debugger_event, Session,
/// ...}` envelope and route it to the debugger's mailbox.
pub fn registered() -> Option<(Pid, u32)> {
    debugger()
        .read()
        .expect("debugger registry poisoned")
        .clone()
}

/// True when at least one line breakpoint is installed.
///
/// The interpreter's `line`-marker hook gates on this -- a single relaxed
/// atomic load, so the breakpoint mechanism is free when none are set.
#[inline]
pub fn any_line_breakpoint() -> bool {
    LINE_BP_COUNT.load(Ordering::Relaxed) != 0
}

/// True when a breakpoint is installed at `(module, line)`.
///
/// Callers MUST gate on [`any_line_breakpoint`] first; this acquires the
/// registry read lock.
pub fn is_line_breakpoint(module: &Atom, line: u32) -> bool {
    if !any_line_breakpoint() {
        return false;
    }
    line_breakpoints()
        .read()
        .expect("debugger registry poisoned")
        .contains(&(module.clone(), line))
}

/// Install a breakpoint at `(module, line)`. Returns `true` if newly added.
pub fn set_line_breakpoint(module: Atom, line: u32) -> bool {
    let inserted = line_breakpoints()
        .write()
        .expect("debugger registry poisoned")
        .insert((module, line));
    if inserted {
        LINE_BP_COUNT.fetch_add(1, Ordering::Relaxed);
    }
    inserted
}

/// Remove the breakpoint at `(module, line)`. Returns `true` if one was there.
pub fn clear_line_breakpoint(module: &Atom, line: u32) -> bool {
    let removed = line_breakpoints()
        .write()
        .expect("debugger registry poisoned")
        .remove(&(module.clone(), line));
    if removed {
        LINE_BP_COUNT.fetch_sub(1, Ordering::Relaxed);
    }
    removed
}

/// Drop all debugger + breakpoint state. For tests: the registry is
/// process-global, so cases that assert on it must not interleave.
#[doc(hidden)]
pub fn clear_all_for_test() {
    *debugger().write().expect("debugger registry poisoned") = None;
    DEBUGGER_ATTACHED.store(false, Ordering::Relaxed);
    let mut bp = line_breakpoints()
        .write()
        .expect("debugger registry poisoned");
    let n = bp.len();
    bp.clear();
    LINE_BP_COUNT.fetch_sub(n, Ordering::Relaxed);
}

/// Shared serialization lock for every test that touches the process-global
/// debugger registry -- across BOTH this module's tests and
/// [`crate::erl_debugger`]'s (they run in the same test binary and mutate the
/// same statics, so a per-module lock would not prevent cross-module races).
#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("ascii atom")
    }

    fn a_pid() -> Pid {
        // A synthetic local pid; the registry never dereferences it.
        Pid::new(atom("nonode@nohost"), 42, 0, 0)
    }

    #[test]
    fn register_is_single_holder() {
        let _guard = test_lock();
        clear_all_for_test();
        assert!(whereis().is_none());
        let s1 = register(a_pid()).expect("first register succeeds");
        assert_eq!(whereis(), Some(a_pid()));
        // Second register is rejected while one is live.
        assert!(register(a_pid()).is_none());
        // Wrong session does not unregister.
        assert!(!unregister(&a_pid(), s1.wrapping_add(1)));
        assert!(whereis().is_some());
        // Correct session clears it; a fresh register then succeeds.
        assert!(unregister(&a_pid(), s1));
        assert!(whereis().is_none());
        assert!(register(a_pid()).is_some());
        clear_all_for_test();
    }

    #[test]
    fn line_breakpoint_set_query_clear() {
        let _guard = test_lock();
        clear_all_for_test();
        let m = atom("dbg_test_mod");
        assert!(!any_line_breakpoint());
        assert!(!is_line_breakpoint(&m, 10));

        assert!(set_line_breakpoint(m.clone(), 10));
        assert!(any_line_breakpoint());
        assert!(is_line_breakpoint(&m, 10));
        assert!(!is_line_breakpoint(&m, 11));
        // Idempotent re-set.
        assert!(!set_line_breakpoint(m.clone(), 10));

        assert!(clear_line_breakpoint(&m, 10));
        assert!(!is_line_breakpoint(&m, 10));
        assert!(!any_line_breakpoint());
        assert!(!clear_line_breakpoint(&m, 10));
        clear_all_for_test();
    }
}
