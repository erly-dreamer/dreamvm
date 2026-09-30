//! Regression guard for the single-process `Vm::call` cross-module closure bug
//! (filed by the ssh-kexinit lane).
//!
//! `Vm::call` runs a function body through `dreamvm_interp::call_function`, the
//! synchronous single-function entry. Before the fix that entry left
//! `process.module_table` unset, so a body that performs a CROSS-MODULE closure
//! apply -- e.g. `lists:foldl(fun(X, A) -> ... end, 0, L)` where the closure is
//! defined in the *caller's* module -- could not resolve the caller module to
//! run the closure and raised `undef`. The scheduler entry (`run_scheduled`)
//! seeds the table from every loaded module, so the same code worked there.
//!
//! `foldl_closure_env_test.beam` (compiled against the mise-pinned OTP per ADR
//! 0008) exercises both shapes:
//!   - `foldl_captures_one(2, [1,2,3])` -> a 2-arity caller-module closure with
//!     env_len 1 applied by `lists:foldl/3`; OTP returns `12`.
//!   - `foldl_captures_map/0` -> the `erl_features` shape (closure folds atoms
//!     against a captured map); OTP returns `{6, [c, b, a]}`.
//!
//! Same-module closure apply (no cross-module hop) is covered by the existing
//! dispatch tests and stays green; this file pins the cross-module path that the
//! bare `Vm::call` entry regressed.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom"))
}

fn harness() -> Harness {
    let mut h = Harness::new();
    h.load_fixture("foldl_closure_env_test")
        .expect("foldl_closure_env_test.beam must load");
    h
}

/// `Vm::call` of a function that applies a caller-module closure through
/// `lists:foldl/3` must compute the OTP result, not raise `undef`.
///
/// Pre-fix: `call_function` left `process.module_table` empty, so resolving the
/// caller-module closure from inside `lists:foldl` failed -> `undef`.
#[test]
fn call_applies_cross_module_closure_with_env() {
    let h = harness();
    let result = h.call(
        "foldl_closure_env_test",
        "foldl_captures_one",
        &[integer(2_i64), list_1_2_3()],
    );
    let term = result.result.map(portable).unwrap_or_else(|e| {
        panic!(
            "Vm::call of foldl_captures_one raised {e:?}; OTP folds the \
             caller-module closure through lists:foldl/3 and returns 12"
        )
    });
    assert_eq!(
        term,
        integer(12_i64),
        "foldl_captures_one(2, [1,2,3]): DREAM {term:?} vs OTP 12"
    );
}

/// The `erl_features`-shaped closure (folds atoms against a captured map) must
/// also resolve through `Vm::call`. OTP returns `{6, [c, b, a]}`.
#[test]
fn call_applies_cross_module_closure_capturing_a_map() {
    let h = harness();
    let result = h.call("foldl_closure_env_test", "foldl_captures_map", &[]);
    let term = result.result.map(portable).unwrap_or_else(|e| {
        panic!("Vm::call of foldl_captures_map raised {e:?}; OTP returns {{6, [c, b, a]}}")
    });
    let Term::Tuple(elems) = &term else {
        panic!("expected a 2-tuple, got {:?}", &term);
    };
    assert_eq!(elems.len(), 2, "foldl_captures_map result is a 2-tuple");
    assert_eq!(elems[0], integer(6_i64), "sum element: DREAM vs OTP 6");
    let found = [atom("c"), atom("b"), atom("a")]
        .into_iter()
        .rev()
        .fold(Term::Nil, |acc, t| cons(t, acc));
    assert_eq!(
        elems[1], found,
        "found-list element: DREAM vs OTP [c, b, a]"
    );
}

/// Build `[1, 2, 3]`.
fn list_1_2_3() -> Term {
    [1_i64, 2, 3]
        .into_iter()
        .rev()
        .fold(Term::Nil, |acc, n| cons(integer(n), acc))
}
