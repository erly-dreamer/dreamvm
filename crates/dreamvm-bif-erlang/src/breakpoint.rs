//! Debugger breakpoint registry: the `erts_debug:breakpoint/2` reroute set.
//!
//! # What this is
//!
//! OTP's `int`/`debugger` makes a module "interpreted" by calling the native
//! BIF `erts_debug:breakpoint({Mod, '_', '_'}, true)`. In the C BEAM this
//! reroutes every call to the matched MFAs so they land in
//! `error_handler:breakpoint(M, F, A)` instead of the module's native code.
//! `error_handler:breakpoint/3` then calls `(int()):eval(M, F, A)` then
//! `dbg_debugged:eval/3` then `dbg_ieval:eval/3`, the pure-Erlang
//! meta-interpreter. The meta-interpreter reads the module's abstract code
//! from `dbg_iserver` (loaded by `int:i/1` via `code:load_binary`); it never
//! calls the module's native bytecode, so the reroute does not recurse
//! through the interpreted module.
//!
//! DREAM supplies the reroute; OTP's pure-Erlang `dbg_ieval`, `dbg_iserver`,
//! and `dbg_iload` do the rest. This registry is the bridge: the
//! `erts_debug:breakpoint/2` intercept populates it, and the interpreter's
//! call-dispatch choke-point (`dispatch_resolved_mfa`) checks it, gated by
//! [`any_breakpoint_active`] so the lookup is a single relaxed atomic load
//! (near-free) when no module is interpreted, which is the overwhelmingly
//! common case.
//!
//! # Granularity
//!
//! The registry keys on **module**: an entry means "calls into this module
//! reroute to `error_handler:breakpoint/3`". OTP's `int:i/1` always installs
//! the whole-module wildcard `{Mod, '_', '_'}`, and once `dbg_ieval` takes
//! over the entire call is meta-interpreted (local calls included, evaluated
//! from abstract code), so module granularity at the external-call boundary
//! is exactly what the debugger needs. The per-MFA `{Mod, F, A}` form is
//! still counted correctly for the BIF return value (see the intercept) but
//! the reroute set is whole-module: a single matched MFA marks its module
//! interpreted, mirroring the fact that the debugger never interprets a
//! strict subset of a module.

use std::sync::atomic::Ordering;

use erly_symbols::Atom;

use crate::vm_registries::{current_or_fallback, with_current_or_fallback};

/// True when at least one module is marked interpreted.
///
/// The interpreter's call-dispatch choke-point gates the per-call reroute
/// lookup on this -- a single relaxed atomic load on the per-VM
/// `interpreted_count`, so the breakpoint mechanism is free when no debug
/// session is active. Reads through [`with_current_or_fallback`] (a
/// thread-local borrow, no `Arc` clone) to keep the per-call hot path
/// clone-free.
#[inline]
pub fn any_breakpoint_active() -> bool {
    with_current_or_fallback(|vm| vm.interpreted_count.load(Ordering::Relaxed) != 0)
}

/// True when calls into `module` should reroute to
/// `error_handler:breakpoint/3`.
///
/// Callers MUST gate on [`any_breakpoint_active`] first; this acquires the
/// per-VM registry read lock and is only cheap relative to that gate.
///
/// # Panics
///
/// Panics if the per-VM breakpoint registry's `RwLock` is poisoned, i.e. a
/// prior holder of the read or write lock panicked while holding it.
pub fn is_interpreted(module: &Atom) -> bool {
    if !any_breakpoint_active() {
        return false;
    }
    with_current_or_fallback(|vm| {
        vm.breakpoints
            .read()
            .expect("breakpoint registry poisoned")
            .contains(module)
    })
}

/// Mark `module` interpreted (its calls reroute). Returns `true` if this was a
/// new entry (the module was not already interpreted).
///
/// # Panics
///
/// Panics if the per-VM breakpoint registry's `RwLock` is poisoned, i.e. a
/// prior holder of the read or write lock panicked while holding it.
pub fn set_interpreted(module: Atom) -> bool {
    let vm = current_or_fallback();
    let inserted = vm
        .breakpoints
        .write()
        .expect("breakpoint registry poisoned")
        .insert(module);
    if inserted {
        vm.interpreted_count.fetch_add(1, Ordering::Relaxed);
    }
    inserted
}

/// Clear `module`'s interpreted mark (its calls run natively again). Returns
/// `true` if an entry was removed.
///
/// # Panics
///
/// Panics if the per-VM breakpoint registry's `RwLock` is poisoned, i.e. a
/// prior holder of the read or write lock panicked while holding it.
pub fn clear_interpreted(module: &Atom) -> bool {
    let vm = current_or_fallback();
    let removed = vm
        .breakpoints
        .write()
        .expect("breakpoint registry poisoned")
        .remove(module);
    if removed {
        vm.interpreted_count.fetch_sub(1, Ordering::Relaxed);
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("ascii atom")
    }

    /// Run `f` against a fresh per-test `VmRegistries` so each test owns its
    /// own breakpoint registry; the read/write helpers route through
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
    fn empty_registry_is_inactive() {
        with_test_vm(|| {
            assert!(!any_breakpoint_active());
            assert!(!is_interpreted(&atom("nonexistent_mod_xyz")));
        });
    }

    #[test]
    fn set_then_query_then_clear() {
        with_test_vm(|| {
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
            assert!(!any_breakpoint_active());
        });
    }
}
