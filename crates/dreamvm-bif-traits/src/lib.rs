//! `dreamvm-bif-traits` -- traits the `#[bif]` macro generates against.
//!
//! Decouples macro-generated wrapper code from any specific runtime
//! crate so `dreamvm-bif-erlang` (layer 6) can host BIFs decorated
//! with `#[bif]` without depending on `dreamvm-interp` (layer 7).
//! `dreamvm-interp::ProcessImpl<P>` impls these traits; the macro's
//! emitted wrapper takes `&mut Proc: BifProcess` and a policy
//! parameter `P: SchedulingPolicy`.
//!
//! Scope doc: `docs/crates/dreamvm-bif-traits.md`.

use dreamvm_error::Exception;
use dreamvm_term::Term;

/// Hooks the `#[bif]`-generated wrapper invokes on the per-process
/// state to record exceptions and account for reductions.
pub trait BifProcess {
    /// Record the exception raised by the BIF body. The dispatch
    /// loop checks `is_non_value(result)` after each BIF call and
    /// consumes this exception.
    fn set_exception(&mut self, exc: Exception);

    /// Decrement the reduction counter by the post-scaling cost
    /// computed by the wrapper.
    fn charge_reductions(&mut self, cost: u32);

    /// Invoke a fun term with the given args, returning its result or
    /// the exception it raised.
    ///
    /// Lets higher-order BIFs (`lists:map/2`, `maps:fold/3`, ETS match-spec
    /// body funs) dispatch user-supplied fun values without depending on
    /// the interpreter crate (layer 6 -> layer 7 via this trait).
    ///
    /// `fun_term` must be a fun value -- a `Term` whose `Repr` is one of
    /// the fun-shaped variants (export-fun, lambda, etc.). Calling with a
    /// non-fun value raises `error:badarg` per BEAM `erlang:apply/2`
    /// semantics (OTP source: `erts/emulator/beam/bif.c` `apply_2`).
    ///
    /// At v0.4 P3 the implementation is a stub that always returns an
    /// `Exception` with reason `apply_fun_not_yet_implemented`; A1's
    /// opcode-coverage chunk lands `make_fun3` / `call_fun` / `call_fun2`
    /// and replaces the stub with a real call into the dispatcher.
    fn apply_fun(&mut self, fun_term: &Term, args: &[Term]) -> Result<Term, Exception>;
}

/// Per-pool monomorphization knobs the `#[bif]`-generated wrapper
/// const-folds against. Mirrors the same-named trait in
/// `dreamvm-interp`; v0.2 uses both via blanket impl so existing
/// code compiles unchanged.
pub trait SchedulingPolicy: Send + Sync + 'static {
    /// Cost multiplier numerator (pool-scaled per BIF cost).
    const COST_MULTIPLIER_NUMERATOR: u32;
    /// Cost multiplier denominator (0 means treat as free BIF via checked_div).
    const COST_MULTIPLIER_DENOMINATOR: u32;
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // MockProcess: minimal BifProcess impl for trait-contract testing.
    //
    // Records the fun_term and args from the last apply_fun call so the
    // test can assert the method was reached with the correct values.
    // -----------------------------------------------------------------------

    struct MockProcess {
        apply_fun_called: bool,
        last_fun_term: Option<Term>,
        last_args: Vec<Term>,
        exception: Option<Exception>,
    }

    impl MockProcess {
        fn new() -> Self {
            Self {
                apply_fun_called: false,
                last_fun_term: None,
                last_args: Vec::new(),
                exception: None,
            }
        }
    }

    impl BifProcess for MockProcess {
        fn set_exception(&mut self, exc: Exception) {
            self.exception = Some(exc);
        }

        fn charge_reductions(&mut self, _cost: u32) {}

        fn apply_fun(&mut self, fun_term: &Term, args: &[Term]) -> Result<Term, Exception> {
            self.apply_fun_called = true;
            self.last_fun_term = Some(fun_term.clone());
            self.last_args = args.to_vec();
            // Mock returns the first arg as the result, or Nil if empty.
            Ok(args
                .first()
                .cloned()
                .unwrap_or(Term(dreamvm_term::Repr::Nil)))
        }
    }

    /// Trait-contract test: verify apply_fun is dispatched through the trait
    /// surface and the mock receives the exact fun_term and args passed in.
    ///
    /// Does not test the interpreter implementation; that lives in
    /// dreamvm-interp. This test confirms the trait surface is callable and
    /// the method receives the arguments intact.
    #[test]
    fn apply_fun_trait_surface_dispatches_to_impl() {
        let mut mock = MockProcess::new();
        let fun_term = Term(dreamvm_term::Repr::Int(1));
        let arg = Term(dreamvm_term::Repr::Int(2));
        let result = mock.apply_fun(&fun_term, std::slice::from_ref(&arg));
        assert!(
            mock.apply_fun_called,
            "apply_fun must be called through the BifProcess trait"
        );
        assert_eq!(
            mock.last_fun_term.as_ref(),
            Some(&fun_term),
            "fun_term must be passed through unchanged"
        );
        assert_eq!(
            mock.last_args,
            vec![arg.clone()],
            "args must be passed through unchanged"
        );
        assert_eq!(
            result.unwrap(),
            arg,
            "mock returns first arg; result must match"
        );
    }
}
