//! Debugger breakpoint registry -- the `erts_debug:breakpoint/2` reroute set.
//!
//! # What this is
//!
//! OTP's `int`/`debugger` makes a module "interpreted" by calling the native
//! BIF `erts_debug:breakpoint({Mod, '_', '_'}, true)`. In the C BEAM this
//! reroutes *every call* to the matched MFAs so they land in
//! `error_handler:breakpoint(M, F, A)` instead of the module's native code.
//! `error_handler:breakpoint/3` then calls `(int()):eval(M, F, A)` ->
//! `dbg_debugged:eval/3` -> `dbg_ieval:eval/3`, the pure-Erlang
//! meta-interpreter. The meta-interpreter reads the module's abstract code
//! from `dbg_iserver` (loaded by `int:i/1` via `code:load_binary`); it never
//! calls the module's native bytecode, so the reroute does not recurse
//! through the interpreted module.
//!
//! DREAM supplies the reroute; OTP's pure-Erlang `dbg_ieval`/`dbg_iserver`/
//! `dbg_iload` do the rest. This registry is the bridge: the
//! `erts_debug:breakpoint/2` intercept populates it, and the interpreter's
//! call-dispatch choke-point (`dispatch_resolved_mfa`) checks it -- gated by
//! [`any_breakpoint_active`] so the lookup is a single relaxed atomic load
//! (near-free) when no module is interpreted, which is the overwhelmingly
//! common case.
//!
//! # Granularity
//!
//! The registry keys on **module**: an entry means "calls into this module
//! reroute to `error_handler:breakpoint/3`". OTP's `int:i/1` always installs
//! the whole-module wildcard `{Mod, '_', '_'}` (`int.erl:891`), and once
//! `dbg_ieval` takes over the *entire* call is meta-interpreted (local calls
//! included, evaluated from abstract code) -- so module granularity at the
//! external-call boundary is exactly what the debugger needs. The per-MFA
//! `{Mod, F, A}` form is still *counted* correctly for the BIF return value
//! (see the intercept) but the reroute set is whole-module: a single matched
//! MFA marks its module interpreted, mirroring the fact that the debugger
//! never interprets a strict subset of a module.
//!
//! OTP source:
//! - `erts/emulator/beam/beam_debug.c::erts_debug_breakpoint_2`
//! - `lib/kernel/src/erts_debug.erl:50-66` ("Reroutes calls to the given MFA
//!   to error_handler:breakpoint/3")
//! - `lib/kernel/src/error_handler.erl:133` (`breakpoint(M,F,A) ->
//!   (int()):eval(M,F,A)`)
//! - `lib/debugger/src/dbg_ieval.erl` (the meta-interpreter; reads abstract
//!   code, never re-enters native bytecode)

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{OnceLock, RwLock};

use erly_symbols::Atom;

/// Count of modules currently marked interpreted. The interpreter hot path
/// reads this with a single relaxed load before touching the registry lock;
/// when it is zero (the common case, no active debug session) the reroute
/// check costs one atomic load and falls straight through.
static INTERPRETED_COUNT: AtomicUsize = AtomicUsize::new(0);

/// The set of modules whose calls reroute to `error_handler:breakpoint/3`.
///
/// Behind an `RwLock`: writes happen only on `int:i/1` / `int:n/1`
/// (rare, human-driven), reads happen only when [`any_breakpoint_active`] is
/// already true (i.e. at least one module is interpreted), so the lock is
/// never contended on the no-debugger fast path.
fn registry() -> &'static RwLock<HashSet<Atom>> {
    static REG: OnceLock<RwLock<HashSet<Atom>>> = OnceLock::new();
    REG.get_or_init(|| RwLock::new(HashSet::new()))
}

/// True when at least one module is marked interpreted.
///
/// The interpreter's call-dispatch choke-point gates the per-call reroute
/// lookup on this -- a single relaxed atomic load, so the breakpoint
/// mechanism is free when no debug session is active.
#[inline]
pub fn any_breakpoint_active() -> bool {
    INTERPRETED_COUNT.load(Ordering::Relaxed) != 0
}

/// True when calls into `module` should reroute to
/// `error_handler:breakpoint/3`.
///
/// Callers MUST gate on [`any_breakpoint_active`] first; this acquires the
/// registry read lock and is only cheap relative to that gate.
pub fn is_interpreted(module: &Atom) -> bool {
    if !any_breakpoint_active() {
        return false;
    }
    registry()
        .read()
        .expect("breakpoint registry poisoned")
        .contains(module)
}

/// Mark `module` interpreted (its calls reroute). Returns `true` if this was a
/// new entry (the module was not already interpreted).
pub fn set_interpreted(module: Atom) -> bool {
    let inserted = registry()
        .write()
        .expect("breakpoint registry poisoned")
        .insert(module);
    if inserted {
        INTERPRETED_COUNT.fetch_add(1, Ordering::Relaxed);
    }
    inserted
}

/// Clear `module`'s interpreted mark (its calls run natively again). Returns
/// `true` if an entry was removed.
pub fn clear_interpreted(module: &Atom) -> bool {
    let removed = registry()
        .write()
        .expect("breakpoint registry poisoned")
        .remove(module);
    if removed {
        INTERPRETED_COUNT.fetch_sub(1, Ordering::Relaxed);
    }
    removed
}

/// Drop every interpreted mark. Used by tests to restore the global registry
/// to its pristine state between cases (the registry is process-global).
#[doc(hidden)]
pub fn clear_all_for_test() {
    let mut reg = registry().write().expect("breakpoint registry poisoned");
    let n = reg.len();
    reg.clear();
    INTERPRETED_COUNT.fetch_sub(n, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("ascii atom")
    }

    /// The registry is process-global, so the two tests that assert on
    /// `any_breakpoint_active` / `clear_all_for_test` must not interleave.
    /// Serialize them through a shared mutex (cargo runs tests in one binary
    /// across threads).
    fn test_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|p| p.into_inner())
    }

    #[test]
    fn empty_registry_is_inactive() {
        let _guard = test_lock();
        clear_all_for_test();
        assert!(!any_breakpoint_active());
        assert!(!is_interpreted(&atom("nonexistent_mod_xyz")));
    }

    #[test]
    fn set_then_query_then_clear() {
        let _guard = test_lock();
        clear_all_for_test();
        let m = atom("bp_test_mod_alpha");
        assert!(!is_interpreted(&m));

        assert!(set_interpreted(m.clone()));
        assert!(any_breakpoint_active());
        assert!(is_interpreted(&m));
        // A different module is not interpreted.
        assert!(!is_interpreted(&atom("bp_test_mod_beta")));

        // Re-setting an already-interpreted module is idempotent (no
        // double-count) and reports "not new".
        assert!(!set_interpreted(m.clone()));

        assert!(clear_interpreted(&m));
        assert!(!is_interpreted(&m));
        // Clearing again reports nothing removed.
        assert!(!clear_interpreted(&m));
        clear_all_for_test();
        assert!(!any_breakpoint_active());
    }
}
