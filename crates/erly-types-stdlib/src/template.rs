//! Per-thread stdlib-populated [`TypeCtx`] template + fork helpers.
//!
//! [`register_stdlib_types`](crate::register_stdlib_types) runs the
//! whole generated body registry (hundreds of lattice constructions),
//! which adds up on workloads
//! that spin up many short-lived per-SCC or per-module ctxs.
//!
//! [`fresh_ctx`] amortises that cost: it builds the stdlib-registered
//! ctx lazily once per thread and forks it (via
//! [`TypeCtx::fork`](erly_types::TypeCtx::fork)) on each call. A fork
//! freezes the populated stores into immutable snapshot layers shared
//! with the child, copying no arena nodes or map entries, and each
//! side grows independently through local overlays afterwards.
//!
//! Per-thread (not global) because [`TypeCtx`] uses interior
//! mutability and is `!Sync`. Threads that need the stdlib base
//! initialise their own template on first call.

use std::cell::RefCell;

use erly_types::{TypeCtx, WideningParams};

thread_local! {
    /// One stdlib-registered ctx per thread, initialised lazily and
    /// reused as the fork source. `RefCell` only because thread-locals
    /// give `&` access; reads here borrow immutably for `fork()`.
    static STDLIB_TEMPLATE: RefCell<Option<TypeCtx>> = const { RefCell::new(None) };
}

fn with_template<R>(f: impl FnOnce(&TypeCtx) -> R) -> R {
    STDLIB_TEMPLATE.with(|slot| {
        let mut borrow = slot.borrow_mut();
        if borrow.is_none() {
            let ctx = TypeCtx::new();
            crate::register_stdlib_types(&ctx);
            *borrow = Some(ctx);
        }
        f(borrow.as_ref().expect("template just initialised"))
    })
}

/// Build a fresh [`TypeCtx`] pre-populated with the OTP stdlib type
/// bodies (transparent `-type` resolutions).
///
/// The first call on a given thread pays the full stdlib-registration
/// cost; subsequent calls fork the cached template at a fraction of
/// that. Use this in place of `TypeCtx::new()` followed by an explicit
/// [`register_stdlib_types`](crate::register_stdlib_types) call when
/// the goal is "ctx that resolves stdlib aliases."
///
/// User-type bodies that come from the analysed program (not the
/// stdlib) should still be registered into the returned ctx via the
/// caller's own program-context loader.
pub fn fresh_ctx() -> TypeCtx {
    with_template(|t| t.fork())
}

/// [`fresh_ctx`] with explicit widening parameters.
///
/// The shared template registers the stdlib type bodies under the default
/// widening policy, so prepopulated bodies keep their
/// default-materialized shapes; `widening` governs the operations the
/// caller runs afterwards on the fork.
pub fn fresh_ctx_with_widening(widening: WideningParams) -> TypeCtx {
    with_template(|t| t.fork_with_widening(widening))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_ctx_resolves_stdlib_alias() {
        // `array:array/0` is a transparent type alias in the OTP stdlib
        // corpus. A bare `TypeCtx::new()` would not resolve it; the
        // template-backed `fresh_ctx()` should.
        let ctx = fresh_ctx();
        let module = erly_symbols::ModuleRef::Erlang("array".parse().unwrap());
        let r = erly_symbols::TypeRef::new(module, "array".parse().unwrap(), 0);
        assert!(
            ctx.resolve_user_type_body(&r, 0).is_some(),
            "stdlib transparent type `array:array/0` should resolve in a fresh_ctx"
        );
    }

    #[test]
    fn fresh_ctx_is_independent_per_call() {
        // Two forks share the template's interned types but their
        // user-type body tables diverge after fork: a `define_body` in
        // one fork must not appear in another.
        let a = fresh_ctx();
        let b = fresh_ctx();

        let module = erly_symbols::ModuleRef::Erlang("module_a".parse().unwrap());
        let r = erly_symbols::TypeRef::new(module, "only_in_a".parse().unwrap(), 0);
        let body = a.integer();
        a.define_body(&r, 0, body);

        assert_eq!(a.resolve_user_type_body(&r, 0), Some(body));
        assert_eq!(b.resolve_user_type_body(&r, 0), None);
    }

    #[test]
    fn fresh_ctx_with_widening_overrides() {
        let tight = WideningParams {
            set_size_limit: 8,
            tuple_arity_widen: 4,
            expand_depth: 8,
            expand_limit: 5_000,
            solver_iteration_limit: 5,
        };
        let ctx = fresh_ctx_with_widening(tight);
        assert_eq!(ctx.widening(), tight);
    }
}
