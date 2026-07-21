//! Tests for `erlang:is_integer/1`, `erlang:is_integer/3` (OTP 29),
//! `erlang:is_reference/1`, and `erlang:is_atom/1`.
//!
//! Coverage:
//! - Happy path: correct term type returns `true`.
//! - Negative path: wrong term type returns `false`.
//! - Resource handles remain reference-shaped, matching OTP NIF resources.
//! - Neither BIF raises.
//! - `is_integer/3` range-check: in-range, out-of-range, non-integer term,
//!   non-integer bounds (raises `badarg`).

mod mock_interner;

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_term::{ErasedResource, ResourceRef, Term};
use erly_symbols::Atom;
use mock_interner::{false_term, true_term};
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn float(v: f64) -> Term {
    Term::from(v)
}

/// Construct an atom term the same way the BIFs do (no interner needed).
fn atom_term(name: &str) -> Term {
    let a = Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom");
    Term::atom(a)
}

fn find_bif(function: &str, arity: u32) -> dreamvm_bif_erlang::BifEntry {
    *BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

fn call(function: &str, args: &[Term]) -> Term {
    match (find_bif(function, 1).func)(args) {
        dreamvm_error::NativeOutcome::Return(t) => t,
        dreamvm_error::NativeOutcome::Except(e) => panic!("unexpected raise: {e:?}"),
        dreamvm_error::NativeOutcome::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::NativeOutcome::Yielding(_) => {
            unreachable!("type-test BIFs do not yield CPU continuations")
        }
        dreamvm_error::NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
        dreamvm_error::NativeOutcome::AwaitMailbox(_) => {
            unreachable!("not an awaiting BIF -- AwaitMailbox is impossible here")
        }
    }
}

fn call3(function: &str, args: &[Term]) -> Term {
    match (find_bif(function, 3).func)(args) {
        dreamvm_error::NativeOutcome::Return(t) => t,
        dreamvm_error::NativeOutcome::Except(e) => panic!("unexpected raise: {e:?}"),
        dreamvm_error::NativeOutcome::Trap(_) => unreachable!("unexpected Trap"),
        dreamvm_error::NativeOutcome::Yielding(_) => unreachable!("unexpected Yielding"),
        dreamvm_error::NativeOutcome::ApplyFunCall { .. } => unreachable!("not an HO BIF"),
        dreamvm_error::NativeOutcome::AwaitMailbox(_) => unreachable!("not an awaiting BIF"),
    }
}

fn call3_err(function: &str, args: &[Term]) -> dreamvm_error::Exception {
    (find_bif(function, 3).func)(args)
        .into_sync_result()
        .unwrap_err()
}

// ---------------------------------------------------------------------------
// erlang:is_integer/1
// ---------------------------------------------------------------------------

#[test]
fn is_integer_of_integer_returns_true() {
    assert_eq!(call("is_integer", &[int(42)]), true_term());
}

#[test]
fn is_integer_of_zero_returns_true() {
    assert_eq!(call("is_integer", &[int(0)]), true_term());
}

#[test]
fn is_integer_of_negative_integer_returns_true() {
    assert_eq!(call("is_integer", &[int(-100)]), true_term());
}

#[test]
fn is_integer_of_float_returns_false() {
    assert_eq!(call("is_integer", &[float(1.0)]), false_term());
}

#[test]
fn is_integer_of_atom_returns_false() {
    let a = atom_term("hello");
    let result = call("is_integer", &[a]);
    assert_eq!(result, false_term());
}

#[test]
fn is_integer_of_nil_returns_false() {
    assert_eq!(call("is_integer", &[Term::nil()]), false_term());
}

#[test]
fn is_integer_never_raises() {
    // Guard BIFs must never raise; calling with any term must return Ok.
    let result = (find_bif("is_integer", 1).func)(&[float(3.5)]);
    assert!(
        result.into_sync_result().is_ok(),
        "is_integer/1 must not raise on non-integer arg"
    );
}

#[test]
fn is_integer_cost_is_1() {
    assert_eq!(find_bif("is_integer", 1).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:is_reference/1
// ---------------------------------------------------------------------------

struct LegacyResource(AtomicBool);

impl ErasedResource for LegacyResource {
    fn is_closed(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    fn force_close(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[test]
fn is_reference_accepts_legacy_resource_term() {
    let resource = ResourceRef::from_erased(
        Arc::new(LegacyResource(AtomicBool::new(false))),
        "tests::LegacyResource",
    );

    assert_eq!(
        call("is_reference", &[Term::resource(resource)]),
        true_term()
    );
}

// ---------------------------------------------------------------------------
// erlang:is_integer/3  (OTP 29.0)
// ---------------------------------------------------------------------------
//
// Contract (OTP source erlang.erl is_integer/3):
//   is_integer(Term, LB, UB) -> boolean()
//   Raises badarg if LB or UB is not an integer.
//   Returns false if Term is not an integer.
//   Returns true  iff LB =< Term =< UB.

#[test]
fn is_integer_3_term_in_range_returns_true() {
    // 15 in [0, 1024] -> true  (OTP docs example 1)
    assert_eq!(
        call3("is_integer", &[int(15), int(0), int(1024)]),
        true_term()
    );
}

#[test]
fn is_integer_3_term_below_lb_returns_false() {
    // -1 in [0, 1] -> false  (OTP docs example 2)
    assert_eq!(
        call3("is_integer", &[int(-1), int(0), int(1)]),
        false_term()
    );
}

#[test]
fn is_integer_3_term_above_ub_returns_false() {
    assert_eq!(call3("is_integer", &[int(5), int(0), int(4)]), false_term());
}

#[test]
fn is_integer_3_term_at_lb_boundary_returns_true() {
    assert_eq!(call3("is_integer", &[int(0), int(0), int(10)]), true_term());
}

#[test]
fn is_integer_3_term_at_ub_boundary_returns_true() {
    assert_eq!(
        call3("is_integer", &[int(10), int(0), int(10)]),
        true_term()
    );
}

#[test]
fn is_integer_3_non_integer_term_returns_false() {
    // float is not an integer -- returns false, does not raise
    assert_eq!(
        call3("is_integer", &[float(3.0), int(0), int(10)]),
        false_term()
    );
}

#[test]
fn is_integer_3_non_integer_lb_raises_badarg() {
    // LB is a float: raises badarg
    call3_err("is_integer", &[int(5), float(0.0), int(10)]);
}

#[test]
fn is_integer_3_non_integer_ub_raises_badarg() {
    // UB is a float: raises badarg
    call3_err("is_integer", &[int(5), int(0), float(10.0)]);
}

#[test]
fn is_integer_3_negative_range_in_range_returns_true() {
    assert_eq!(
        call3("is_integer", &[int(-5), int(-10), int(-1)]),
        true_term()
    );
}

#[test]
fn is_integer_3_cost_is_2() {
    assert_eq!(find_bif("is_integer", 3).cost_model.constant(), Some(2));
}

// ---------------------------------------------------------------------------
// erlang:is_atom/1
// ---------------------------------------------------------------------------

#[test]
fn is_atom_of_atom_returns_true() {
    let a = atom_term("ok");
    let result = call("is_atom", &[a]);
    assert_eq!(result, true_term());
}

#[test]
fn is_atom_of_integer_returns_false() {
    assert_eq!(call("is_atom", &[int(1)]), false_term());
}

#[test]
fn is_atom_of_float_returns_false() {
    assert_eq!(call("is_atom", &[float(0.0)]), false_term());
}

#[test]
fn is_atom_of_nil_returns_false() {
    assert_eq!(call("is_atom", &[Term::nil()]), false_term());
}

#[test]
fn is_atom_never_raises() {
    let result = (find_bif("is_atom", 1).func)(&[int(0)]);
    assert!(
        result.into_sync_result().is_ok(),
        "is_atom/1 must not raise on non-atom arg"
    );
}

#[test]
fn is_atom_cost_is_1() {
    assert_eq!(find_bif("is_atom", 1).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:is_record/2 and erlang:is_record/3
//
// The weak tuple-record tests. OTP 29's erl_eval calls these in guard
// position, which is what makes the registrations load-bearing for the
// interactive shell (the dreamvm erl restart-loop root cause). The
// native-record arm is always false: DREAM has no native records.
//
// OTP source: erts/emulator/beam/erl_bif_op.c is_record_2 / is_record_3.
// ---------------------------------------------------------------------------

fn tuple(elems: &[Term]) -> Term {
    Term::tuple(elems.to_vec())
}

fn call_n(function: &str, arity: u32, args: &[Term]) -> Term {
    match (find_bif(function, arity).func)(args) {
        dreamvm_error::NativeOutcome::Return(t) => t,
        other => unreachable!("non-Term NativeOutcome from {function}/{arity}: {other:?}"),
    }
}

fn call_n_err(function: &str, arity: u32, args: &[Term]) -> dreamvm_error::Exception {
    (find_bif(function, arity).func)(args)
        .into_sync_result()
        .unwrap_err()
}

#[test]
fn is_record_2_true_when_first_element_matches_tag() {
    let rec = tuple(&[atom_term("foo"), int(1), int(2)]);
    assert_eq!(
        call_n("is_record", 2, &[rec, atom_term("foo")]),
        true_term()
    );
}

#[test]
fn is_record_2_true_for_bare_tag_tuple() {
    let rec = tuple(&[atom_term("foo")]);
    assert_eq!(
        call_n("is_record", 2, &[rec, atom_term("foo")]),
        true_term()
    );
}

#[test]
fn is_record_2_false_on_tag_mismatch() {
    let rec = tuple(&[atom_term("bar"), int(1)]);
    assert_eq!(
        call_n("is_record", 2, &[rec, atom_term("foo")]),
        false_term()
    );
}

#[test]
fn is_record_2_false_on_empty_tuple() {
    assert_eq!(
        call_n("is_record", 2, &[tuple(&[]), atom_term("foo")]),
        false_term()
    );
}

#[test]
fn is_record_2_false_on_non_tuple() {
    assert_eq!(
        call_n("is_record", 2, &[atom_term("foo"), atom_term("foo")]),
        false_term()
    );
    assert_eq!(
        call_n("is_record", 2, &[int(42), atom_term("foo")]),
        false_term()
    );
}

#[test]
fn is_record_2_non_atom_tag_raises_badarg() {
    let rec = tuple(&[atom_term("foo"), int(1)]);
    let _exc = call_n_err("is_record", 2, &[rec, int(42)]);
}

#[test]
fn is_record_3_true_when_tag_and_size_match() {
    let rec = tuple(&[atom_term("foo"), int(1), int(2)]);
    assert_eq!(
        call_n("is_record", 3, &[rec, atom_term("foo"), int(3)]),
        true_term()
    );
}

#[test]
fn is_record_3_false_on_size_mismatch() {
    let rec = tuple(&[atom_term("foo"), int(1), int(2)]);
    assert_eq!(
        call_n("is_record", 3, &[rec, atom_term("foo"), int(2)]),
        false_term()
    );
}

#[test]
fn is_record_3_atom_third_arg_is_native_arm_and_false() {
    // OTP: an atom third argument selects the (Module, Name) native-record
    // test, which never raises even though the term is a plain tuple.
    let rec = tuple(&[atom_term("foo"), int(1)]);
    assert_eq!(
        call_n("is_record", 3, &[rec, atom_term("foo"), atom_term("mod")]),
        false_term()
    );
}

#[test]
fn is_record_3_negative_size_is_false_not_badarg() {
    let rec = tuple(&[atom_term("foo"), int(1)]);
    assert_eq!(
        call_n("is_record", 3, &[rec, atom_term("foo"), int(-1)]),
        false_term()
    );
}

#[test]
fn is_record_3_float_third_arg_raises_badarg() {
    let rec = tuple(&[atom_term("foo"), int(1)]);
    let _exc = call_n_err("is_record", 3, &[rec, atom_term("foo"), float(1.0)]);
}

#[test]
fn is_record_3_bignum_third_arg_raises_badarg() {
    use num_bigint::BigInt as NumBigInt;
    let rec = tuple(&[atom_term("foo"), int(1)]);
    let big = Term::bigint("99999999999999999999999999".parse::<NumBigInt>().unwrap());
    let _exc = call_n_err("is_record", 3, &[rec, atom_term("foo"), big]);
}

#[test]
fn is_record_3_non_atom_tag_raises_badarg_before_size_check() {
    let rec = tuple(&[atom_term("foo"), int(1)]);
    let _exc = call_n_err("is_record", 3, &[rec, int(42), int(2)]);
}
