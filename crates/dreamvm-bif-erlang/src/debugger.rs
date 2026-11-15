//! `erl_debugger` process-debugger registry (OTP 28+).
//!
//! # What this is
//!
//! OTP 28 shipped `erl_debugger` (`lib/kernel/src/erl_debugger.erl`), a
//! low-level process debugger. A single local process registers as *the*
//! debugger for the node (`erl_debugger:register/1`); it then sets line
//! breakpoints, and gets a `{debugger_event, Session, Event}` message every
//! time a process hits one. This module is DREAM's home for the two pieces
//! of VM-global state OTP keeps in C:
//!
//!   1. the registered debugger pid + its session token
//!      (OTP's `static Eterm debugger_pid` / `static Uint32 debugger_ref`);
//!   2. the set of installed line breakpoints, keyed by `(module, line)`
//!      (OTP flips a per-line instruction flag in the code; DREAM keeps a
//!      side registry consulted by the interpreter's `line`-marker hook).
//!
//! # The hit / suspend / resume protocol
//!
//! When a process hits an installed breakpoint, the compiler-instrumented
//! line calls the pure-Erlang `erts_internal:breakpoint(M, F, A, Line)`:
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
//! Like [`crate::breakpoint`], this lives on the per-VM
//! [`crate::vm_registries::VmRegistries`]: OTP models exactly one debugger per
//! node (`debugger_pid` is a single global behind a rwlock), and DREAM mirrors
//! that one-per-VM. The line-breakpoint lookup on the interpreter hot path is
//! gated by [`any_line_breakpoint`] -- a single relaxed atomic load -- so a VM
//! with no debugger attached pays nothing.
//!
//! OTP source:
//! - `erts/emulator/beam/erl_debugger.c` (register/unregister/whereis,
//!   `erts_send_debugger_event`, `erts_internal_notify_breakpoint_hit_3`,
//!   `erl_debugger_breakpoint_3`)
//! - `erts/preloaded/src/erts_internal.erl` (`breakpoint/4`,
//!   `notify_breakpoint_hit/3`)
//! - `lib/kernel/src/erl_debugger.erl` (the public API + event types)

use std::sync::atomic::Ordering;

use dreamvm_term::Pid;
use erly_symbols::Atom;

use crate::vm_registries::{current_or_fallback, with_current_or_fallback};

/// True when a debugger is currently registered.
///
/// Gate for the interpreter's `erts_internal:breakpoint/4` hit path. Reads the
/// per-VM `debugger_attached` flag through [`with_current_or_fallback`] (a
/// thread-local borrow, no `Arc` clone) so the per-call hot path stays a single
/// relaxed load.
#[inline]
pub fn attached() -> bool {
    with_current_or_fallback(|vm| vm.debugger_attached.load(Ordering::Relaxed))
}

/// True when a debugger is currently registered in `vm`, avoiding thread-local
/// lookup when the caller already holds `&VmRegistries`.
#[doc(hidden)]
#[inline]
#[must_use]
pub fn attached_in(vm: &crate::vm_registries::VmRegistries) -> bool {
    vm.debugger_attached.load(Ordering::Relaxed)
}

/// Register `pid` as the node debugger, returning its freshly minted session
/// token, or `None` if the registry is occupied.
///
/// OTP's `erl_debugger_register_1` returns `{error, already_exists}` when a
/// debugger is already registered; the caller maps `None` to that. The session
/// is a small integer (OTP uses `erts_sched_local_random`); DREAM increments a
/// monotonic per-VM counter, which is equally opaque to callers and keeps the
/// token a fixnum. `1` is the first session (never `0`, so a stale `0` can
/// never be mistaken for a valid token). The BIF-facing caller checks liveness
/// and removes a stale registration before reaching this atomic registry
/// operation.
///
/// # Panics
///
/// Panics if the per-VM debugger registry's `RwLock` is poisoned, i.e. a
/// prior holder of the read or write lock panicked while holding it.
pub fn register(pid: Pid) -> Option<u32> {
    let vm = current_or_fallback();
    let mut guard = vm.debugger.write().expect("debugger registry poisoned");
    if guard.is_some() {
        return None;
    }
    let session = vm.debugger_session_seq.fetch_add(1, Ordering::Relaxed) as u32;
    *guard = Some((pid, session));
    vm.debugger_attached.store(true, Ordering::Relaxed);
    Some(session)
}

/// Unregister `pid` iff it is the current debugger and `session` matches.
///
/// Returns `true` when the debugger was cleared, `false` otherwise. OTP's
/// `erl_debugger_unregister_2` returns `ok` regardless (the mismatch case is a
/// no-op there); the caller returns `ok` either way and uses the bool only to
/// decide whether to also clear breakpoints.
///
/// # Panics
///
/// Panics if the per-VM debugger registry's `RwLock` is poisoned, i.e. a
/// prior holder of the read or write lock panicked while holding it.
pub fn unregister(pid: &Pid, session: u32) -> bool {
    let vm = current_or_fallback();
    let mut guard = vm.debugger.write().expect("debugger registry poisoned");
    if let Some((cur_pid, cur_session)) = guard.as_ref()
        && cur_pid == pid
        && *cur_session == session
    {
        *guard = None;
        vm.debugger_attached.store(false, Ordering::Relaxed);
        return true;
    }
    false
}

/// The registered debugger pid, or `None`.
///
/// # Panics
///
/// Panics if the per-VM debugger registry's `RwLock` is poisoned, i.e. a
/// prior holder of the read or write lock panicked while holding it.
pub fn whereis() -> Option<Pid> {
    let vm = current_or_fallback();
    vm.debugger
        .read()
        .expect("debugger registry poisoned")
        .as_ref()
        .map(|(pid, _)| pid.clone())
}

/// The registered debugger pid and session, or `None`.
///
/// Read by `notify_breakpoint_hit/3` to build the `{debugger_event, Session,
/// ...}` envelope and route it to the debugger's mailbox.
///
/// # Panics
///
/// Panics if the per-VM debugger registry's `RwLock` is poisoned, i.e. a
/// prior holder of the read or write lock panicked while holding it.
pub fn registered() -> Option<(Pid, u32)> {
    with_current_or_fallback(|vm| {
        vm.debugger
            .read()
            .expect("debugger registry poisoned")
            .clone()
    })
}

/// True when at least one line breakpoint is installed.
///
/// The interpreter's `line`-marker hook gates on this -- a single relaxed
/// atomic load on the per-VM `line_bp_count`, so the breakpoint mechanism is
/// free when none are set. Reads through [`with_current_or_fallback`] (no
/// `Arc` clone) for the same hot-path reason as [`attached`].
#[inline]
pub fn any_line_breakpoint() -> bool {
    with_current_or_fallback(|vm| vm.line_bp_count.load(Ordering::Relaxed) != 0)
}

/// True when a breakpoint is installed at `(module, line)`.
///
/// Callers MUST gate on [`any_line_breakpoint`] first; this acquires the
/// per-VM registry read lock.
///
/// # Panics
///
/// Panics if the per-VM debugger registry's `RwLock` is poisoned, i.e. a
/// prior holder of the read or write lock panicked while holding it.
pub fn is_line_breakpoint(module: &Atom, line: u32) -> bool {
    if !any_line_breakpoint() {
        return false;
    }
    with_current_or_fallback(|vm| {
        vm.line_breakpoints
            .read()
            .expect("debugger registry poisoned")
            .contains(&(module.clone(), line))
    })
}

/// Scoped capacity admission for one qualified line-breakpoint mutation.
///
/// The interpreter admits its original result before acquiring this loan.
/// Retaining the write guard prevents another insertion from consuming the
/// reserved capacity. The loan owns no additional registry or term source.
#[doc(hidden)]
pub struct PreparedLineBreakpoint<'a> {
    lines: std::sync::RwLockWriteGuard<'a, std::collections::HashSet<(Atom, u32)>>,
    count: &'a std::sync::atomic::AtomicUsize,
    install: bool,
}

/// Reserve the canonical registry capacity before a retained call commits.
///
/// # Errors
///
/// Returns allocation refusal without changing installed breakpoints.
///
/// # Panics
///
/// Panics if the canonical line-breakpoint lock is poisoned.
#[doc(hidden)]
pub fn prepare_line_breakpoint(
    vm: &crate::VmRegistries,
    install: bool,
) -> Result<PreparedLineBreakpoint<'_>, std::collections::TryReserveError> {
    let mut lines = vm
        .line_breakpoints
        .write()
        .expect("debugger registry poisoned");
    if install {
        lines.try_reserve(1)?;
    }
    Ok(PreparedLineBreakpoint {
        lines,
        count: &vm.line_bp_count,
        install,
    })
}

impl PreparedLineBreakpoint<'_> {
    /// Commit the original qualified mutation without allocating.
    ///
    /// # Panics
    ///
    /// Panics if the call changes its admitted install flag.
    pub fn commit(mut self, module: Atom, line: u32, install: bool) {
        assert_eq!(self.install, install, "one admitted breakpoint intent");
        if install {
            if self.lines.insert((module, line)) {
                self.count.fetch_add(1, Ordering::Relaxed);
            }
        } else if self.lines.remove(&(module, line)) {
            self.count.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Install a breakpoint at `(module, line)`. Returns `true` if newly added.
///
/// # Panics
///
/// Panics if the per-VM debugger registry's `RwLock` is poisoned, i.e. a
/// prior holder of the read or write lock panicked while holding it.
pub fn set_line_breakpoint(module: Atom, line: u32) -> bool {
    let vm = current_or_fallback();
    let inserted = vm
        .line_breakpoints
        .write()
        .expect("debugger registry poisoned")
        .insert((module, line));
    if inserted {
        vm.line_bp_count.fetch_add(1, Ordering::Relaxed);
    }
    inserted
}

/// Remove the breakpoint at `(module, line)`. Returns `true` if one was there.
///
/// # Panics
///
/// Panics if the per-VM debugger registry's `RwLock` is poisoned, i.e. a
/// prior holder of the read or write lock panicked while holding it.
pub fn clear_line_breakpoint(module: &Atom, line: u32) -> bool {
    let vm = current_or_fallback();
    let removed = vm
        .line_breakpoints
        .write()
        .expect("debugger registry poisoned")
        .remove(&(module.clone(), line));
    if removed {
        vm.line_bp_count.fetch_sub(1, Ordering::Relaxed);
    }
    removed
}

/// Drop all debugger + breakpoint state. For tests that target the fallback
/// `Arc<VmRegistries>` directly; per-test isolation is preferred (install a
/// fresh VM via `set_current_vm`).
#[doc(hidden)]
pub fn clear_all_for_test() {
    let vm = current_or_fallback();
    *vm.debugger.write().expect("debugger registry poisoned") = None;
    vm.debugger_attached.store(false, Ordering::Relaxed);
    let mut bp = vm
        .line_breakpoints
        .write()
        .expect("debugger registry poisoned");
    let n = bp.len();
    bp.clear();
    vm.line_bp_count.fetch_sub(n, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("ascii atom")
    }

    fn a_pid() -> Pid {
        // A synthetic local pid; the registry never dereferences it.
        Pid::external(erly_symbols::Pid::new(atom("nonode@nohost"), 42, 0, 0))
    }

    /// Run `f` against a fresh per-test `VmRegistries` so each test owns its
    /// own debugger + line-breakpoint registry; the helpers route through
    /// `current_or_fallback` to this fresh Arc, and the thread-local is
    /// per-thread, so parallel tests never share state.
    fn with_test_vm<F: FnOnce()>(f: F) {
        let vm = std::sync::Arc::new(
            crate::vm_registries::VmRegistries::new().expect("qualified test VM clock"),
        );
        crate::vm_registries::set_current_vm(vm);
        f();
        crate::vm_registries::clear_current_vm();
    }

    #[test]
    fn register_is_single_holder() {
        with_test_vm(|| {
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
        });
    }

    #[test]
    fn line_breakpoint_set_query_clear() {
        with_test_vm(|| {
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
        });
    }
}
