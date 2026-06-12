//! Constructed-input tests for `Exception` pre-built constructors.
//!
//! Each test asserts the (class, value) shape of a constructor, verifying
//! that DREAM's pre-built exceptions match the OTP-canonical expanded values
//! produced by `expand_error_value` in `beam_common.c:742-778`.
//!
//! The `MockInterner` supplies deterministic `AtomIndex` values for tests
//! that need atom terms. It does not implement the full atom-table contract;
//! it is test infrastructure only.

use dreamvm_error::{AtomInterner, Class, Exception};
use dreamvm_term::{AtomIndex, Repr, Term};
use erly_symbols::Atom;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};

// ---------------------------------------------------------------------------
// MockInterner
// ---------------------------------------------------------------------------

/// Deterministic atom interner for tests.
///
/// Assigns sequential indices starting at 1; the zero index is reserved.
/// Two calls with the same name return equal `AtomIndex` values.
///
/// Uses `RefCell<HashMap>` and `AtomicU32` for interior mutability so that
/// it implements `AtomInterner` with `&self` (matching `AtomTable`'s contract).
struct MockInterner {
    table: RefCell<HashMap<String, u32>>,
    next: AtomicU32,
}

impl MockInterner {
    fn new() -> Self {
        Self {
            table: RefCell::new(HashMap::new()),
            next: AtomicU32::new(1),
        }
    }
}

impl AtomInterner for MockInterner {
    fn intern(&self, name: &str) -> AtomIndex {
        let mut table = self.table.borrow_mut();
        let index = table
            .entry(name.to_string())
            .or_insert_with(|| self.next.fetch_add(1, Ordering::Relaxed));
        let atom: Atom = name.parse().expect("valid atom");
        AtomIndex::pack(atom, *index, 0)
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(interner: &MockInterner, name: &str) -> Term {
    Term(Repr::Atom(interner.intern(name)))
}

fn tuple2(a: Term, b: Term) -> Term {
    Term(Repr::Tuple(Box::new(vec![a, b])))
}

fn tuple3(a: Term, b: Term, c: Term) -> Term {
    Term(Repr::Tuple(Box::new(vec![a, b, c])))
}

// ---------------------------------------------------------------------------
// badarg
// ---------------------------------------------------------------------------

#[test]
fn badarg_is_error_class() {
    let i = MockInterner::new();
    let ex = Exception::badarg(&i);
    assert_eq!(ex.class, Class::Error);
}

#[test]
fn badarg_value_is_atom_badarg() {
    let i = MockInterner::new();
    let ex = Exception::badarg(&i);
    let expected = atom_term(&MockInterner::new(), "badarg");
    assert_eq!(ex.value, expected);
}

#[test]
fn badarg_has_savetrace_and_log_flags() {
    let i = MockInterner::new();
    let ex = Exception::badarg(&i);
    assert!(ex.flags.is_savetrace(), "badarg must have SAVETRACE flag");
    assert!(ex.flags.is_log(), "badarg must have LOG flag");
}

#[test]
fn badarg_reason_code_index_is_3() {
    let i = MockInterner::new();
    let ex = Exception::badarg(&i);
    // OTP EXC_BADARG is at index 3 (error_atom[3] = am_badarg).
    assert_eq!(ex.flags.reason_code_index(), 3);
}

// ---------------------------------------------------------------------------
// badarith
// ---------------------------------------------------------------------------

#[test]
fn badarith_is_error_class() {
    let i = MockInterner::new();
    let ex = Exception::badarith(&i);
    assert_eq!(ex.class, Class::Error);
}

#[test]
fn badarith_value_is_atom_badarith() {
    let i = MockInterner::new();
    let ex = Exception::badarith(&i);
    let expected = atom_term(&MockInterner::new(), "badarith");
    assert_eq!(ex.value, expected);
}

#[test]
fn badarith_reason_code_index_is_4() {
    let i = MockInterner::new();
    let ex = Exception::badarith(&i);
    assert_eq!(ex.flags.reason_code_index(), 4);
}

// ---------------------------------------------------------------------------
// function_clause
// ---------------------------------------------------------------------------

#[test]
fn function_clause_is_error_class_with_atom_value() {
    let i = MockInterner::new();
    let ex = Exception::function_clause(&i);
    assert_eq!(ex.class, Class::Error);
    let expected = atom_term(&MockInterner::new(), "function_clause");
    assert_eq!(ex.value, expected);
}

#[test]
fn function_clause_reason_code_index_is_6() {
    let i = MockInterner::new();
    let ex = Exception::function_clause(&i);
    assert_eq!(ex.flags.reason_code_index(), 6);
}

// ---------------------------------------------------------------------------
// if_clause
// ---------------------------------------------------------------------------

#[test]
fn if_clause_is_error_class_with_atom_value() {
    let i = MockInterner::new();
    let ex = Exception::if_clause(&i);
    assert_eq!(ex.class, Class::Error);
    let expected = atom_term(&MockInterner::new(), "if_clause");
    assert_eq!(ex.value, expected);
}

#[test]
fn if_clause_reason_code_index_is_8() {
    let i = MockInterner::new();
    let ex = Exception::if_clause(&i);
    assert_eq!(ex.flags.reason_code_index(), 8);
}

// ---------------------------------------------------------------------------
// undef
// ---------------------------------------------------------------------------

#[test]
fn undef_is_error_class_with_atom_undef() {
    let i = MockInterner::new();
    let ex = Exception::undef(&i);
    assert_eq!(ex.class, Class::Error);
    let expected = atom_term(&MockInterner::new(), "undef");
    assert_eq!(ex.value, expected);
}

#[test]
fn undef_reason_code_index_is_9() {
    let i = MockInterner::new();
    let ex = Exception::undef(&i);
    assert_eq!(ex.flags.reason_code_index(), 9);
}

// ---------------------------------------------------------------------------
// badmatch
// ---------------------------------------------------------------------------

#[test]
fn badmatch_is_error_class() {
    let i = MockInterner::new();
    let ex = Exception::badmatch(&i, Term::from(42i64));
    assert_eq!(ex.class, Class::Error);
}

#[test]
fn badmatch_value_is_tuple_badmatch_v() {
    let i = MockInterner::new();
    let v = Term::from(42i64);
    let ex = Exception::badmatch(&i, v.clone());
    let j = MockInterner::new();
    let expected = tuple2(atom_term(&j, "badmatch"), v);
    assert_eq!(ex.value, expected);
}

#[test]
fn badmatch_reason_code_index_is_5() {
    let i = MockInterner::new();
    let ex = Exception::badmatch(&i, Term::from(1i64));
    assert_eq!(ex.flags.reason_code_index(), 5);
}

// ---------------------------------------------------------------------------
// case_clause
// ---------------------------------------------------------------------------

#[test]
fn case_clause_value_is_tuple_case_clause_v() {
    let i = MockInterner::new();
    let v = Term::from(99i64);
    let ex = Exception::case_clause(&i, v.clone());
    assert_eq!(ex.class, Class::Error);
    let j = MockInterner::new();
    let expected = tuple2(atom_term(&j, "case_clause"), v);
    assert_eq!(ex.value, expected);
}

#[test]
fn case_clause_reason_code_index_is_7() {
    let i = MockInterner::new();
    let ex = Exception::case_clause(&i, Term::from(0i64));
    assert_eq!(ex.flags.reason_code_index(), 7);
}

// ---------------------------------------------------------------------------
// badfun
// ---------------------------------------------------------------------------

#[test]
fn badfun_value_is_tuple_badfun_v() {
    let i = MockInterner::new();
    let v = Term::from(7i64);
    let ex = Exception::badfun(&i, v.clone());
    assert_eq!(ex.class, Class::Error);
    let j = MockInterner::new();
    let expected = tuple2(atom_term(&j, "badfun"), v);
    assert_eq!(ex.value, expected);
}

#[test]
fn badfun_reason_code_index_is_10() {
    let i = MockInterner::new();
    let ex = Exception::badfun(&i, Term::from(0i64));
    assert_eq!(ex.flags.reason_code_index(), 10);
}

// ---------------------------------------------------------------------------
// badarity
// ---------------------------------------------------------------------------

#[test]
fn badarity_value_is_tuple_badarity_inner() {
    let i = MockInterner::new();
    let fun = Term::from(1i64);
    let args = Term(Repr::Nil);
    let ex = Exception::badarity(&i, fun.clone(), args.clone());
    assert_eq!(ex.class, Class::Error);
    // Expected: {badarity, {Fun, Args}}
    let j = MockInterner::new();
    let inner = tuple2(fun, args);
    let expected = tuple2(atom_term(&j, "badarity"), inner);
    assert_eq!(ex.value, expected);
}

#[test]
fn badarity_reason_code_index_is_11() {
    let i = MockInterner::new();
    let ex = Exception::badarity(&i, Term::from(0i64), Term(Repr::Nil));
    assert_eq!(ex.flags.reason_code_index(), 11);
}

// ---------------------------------------------------------------------------
// nocatch
// ---------------------------------------------------------------------------

#[test]
fn nocatch_is_error_class() {
    let i = MockInterner::new();
    let ex = Exception::nocatch(&i, Term::from(42i64));
    assert_eq!(ex.class, Class::Error);
}

#[test]
fn nocatch_value_is_tuple_nocatch_v() {
    let i = MockInterner::new();
    let v = Term::from(42i64);
    let ex = Exception::nocatch(&i, v.clone());
    let j = MockInterner::new();
    let expected = tuple2(atom_term(&j, "nocatch"), v);
    assert_eq!(ex.value, expected);
}

// ---------------------------------------------------------------------------
// Generic error / exit / throw
// ---------------------------------------------------------------------------

#[test]
fn generic_error_class_and_value() {
    let reason = Term::from(42i64);
    let ex = Exception::error(reason.clone());
    assert_eq!(ex.class, Class::Error);
    assert_eq!(ex.value, reason);
}

#[test]
fn generic_error_has_savetrace_and_log() {
    let ex = Exception::error(Term::from(0i64));
    assert!(ex.flags.is_savetrace());
    assert!(ex.flags.is_log());
}

#[test]
fn generic_exit_class_and_value() {
    let reason = Term::from(0i64);
    let ex = Exception::exit(reason.clone());
    assert_eq!(ex.class, Class::Exit);
    assert_eq!(ex.value, reason);
}

#[test]
fn generic_exit_has_savetrace_no_log() {
    let ex = Exception::exit(Term::from(0i64));
    assert!(ex.flags.is_savetrace(), "exit must have SAVETRACE");
    assert!(!ex.flags.is_log(), "exit must NOT have LOG flag");
}

#[test]
fn generic_throw_class_and_value() {
    let value = Term::from(99i64);
    let ex = Exception::throw(value.clone());
    assert_eq!(ex.class, Class::Throw);
    assert_eq!(ex.value, value);
}

#[test]
fn generic_throw_has_savetrace_and_thrown() {
    let ex = Exception::throw(Term::from(0i64));
    assert!(ex.flags.is_savetrace(), "throw must have SAVETRACE");
    assert!(ex.flags.is_thrown(), "throw must have THROWN flag");
}

// ---------------------------------------------------------------------------
// to_beam_tuple
// ---------------------------------------------------------------------------

#[test]
fn to_beam_tuple_shape_is_class_reason_nil() {
    let i = MockInterner::new();
    let ex = Exception::badarg(&i);
    let tuple = ex.to_beam_tuple(&i);
    // Expected: {error, badarg, []}
    let j = MockInterner::new();
    let expected = tuple3(
        atom_term(&j, "error"),
        atom_term(&j, "badarg"),
        Term(Repr::Nil),
    );
    assert_eq!(tuple, expected);
}

#[test]
fn to_beam_tuple_exit_class() {
    let i = MockInterner::new();
    let ex = Exception::exit(Term::from(42i64));
    let tuple = ex.to_beam_tuple(&i);
    let j = MockInterner::new();
    let expected = tuple3(atom_term(&j, "exit"), Term::from(42i64), Term(Repr::Nil));
    assert_eq!(tuple, expected);
}

#[test]
fn to_beam_tuple_throw_class() {
    let i = MockInterner::new();
    let ex = Exception::throw(Term::from(7i64));
    let tuple = ex.to_beam_tuple(&i);
    let j = MockInterner::new();
    let expected = tuple3(atom_term(&j, "throw"), Term::from(7i64), Term(Repr::Nil));
    assert_eq!(tuple, expected);
}

// ---------------------------------------------------------------------------
// Interner-free tuple-reason constructors carry their OTP reason-code index.
//
// OTP encodes these in `freason` via the indexed exception table and expands
// the visible reason through `expand_error_value`
// (`erts/emulator/beam/beam_common.c:759-768`). `badkey` and `try_clause` are
// both in OTP's `{atom, value}` expansion set and have dedicated indices in
// `error.h`; the prior implementation hand-rolled their flags and dropped the
// index, leaving them indistinguishable from a generic `EXC_ERROR` in the
// process-local layout. The sibling tuple-reason constructors all carry their
// index, so these two were the lone gap.
// ---------------------------------------------------------------------------

/// `try_clause_no_interner` carries OTP's `EXC_TRY_CLAUSE` index 16.
///
/// OTP: `error.h:162` (`EXC_TRY_CLAUSE = (16 << EXC_OFFSET) | EXC_ERROR`);
/// `beam_common.c:382` table slot 16 = `am_try_clause`.
#[test]
fn try_clause_reason_code_index_is_16() {
    let ex = Exception::try_clause_no_interner(Term::from(7i64));
    assert_eq!(ex.class, Class::Error);
    assert_eq!(ex.flags.reason_code_index(), 16);
    assert!(ex.flags.is_savetrace());
    assert!(ex.flags.is_log());
}

/// `badkey_no_interner` carries OTP's `EXC_BADKEY` index 19.
///
/// OTP: `error.h:168` (`EXC_BADKEY = (19 << EXC_OFFSET) | EXC_ERROR`);
/// `beam_common.c:382` table slot 19 = `am_badkey`.
#[test]
fn badkey_reason_code_index_is_19() {
    let ex = Exception::badkey_no_interner(Term::from(1i64));
    assert_eq!(ex.class, Class::Error);
    assert_eq!(ex.flags.reason_code_index(), 19);
    assert!(ex.flags.is_savetrace());
    assert!(ex.flags.is_log());
}
