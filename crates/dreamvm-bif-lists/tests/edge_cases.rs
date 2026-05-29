//! Edge-case behaviour for `append/1` (improper inner lists) and `seq/2,3`
//! (i64 overflow), verified against OTP 28.3.
//!
//! These use constructed inputs (improper lists / extreme integers) that the
//! term-notation oracle cannot easily express, and pin DREAM to OTP-observed
//! results.

use dreamvm_bif_lists::BifTable;
use dreamvm_error::Class;
use dreamvm_term::{Repr, Term};

fn int(n: i64) -> Term {
    Term(Repr::Int(n))
}

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn nil() -> Term {
    Term(Repr::Nil)
}

fn cons(head: Term, tail: Term) -> Term {
    Term(Repr::Cons(Box::new((head, tail))))
}

fn list(elems: Vec<Term>) -> Term {
    let mut tail = nil();
    for e in elems.into_iter().rev() {
        tail = cons(e, tail);
    }
    tail
}

fn call(function: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let table = BifTable::new();
    let bif = table
        .lookup("lists", function, args.len() as u32)
        .unwrap_or_else(|| panic!("lists:{}/{} not in BifTable", function, args.len()));
    table.dispatch(bif, args)
}

// ---------------------------------------------------------------------------
// append/1 -- tolerate improper inner lists (F-0015), per OTP lists.erl:251
// ---------------------------------------------------------------------------

#[test]
fn append_single_improper_inner_returned_as_is() {
    // OTP: lists:append([[1|2]]) -> [1|2]  (append([E]) -> E).
    let improper = cons(int(1), int(2));
    let r = call("append", &[list(vec![improper.clone()])]).unwrap();
    assert_eq!(r, improper);
}

#[test]
fn append_single_non_list_element_returned_as_is() {
    // OTP: lists:append([5]) -> 5 and lists:append([abc]) -> abc.
    assert_eq!(call("append", &[list(vec![int(5)])]).unwrap(), int(5));
    assert_eq!(
        call("append", &[list(vec![atom("abc")])]).unwrap(),
        atom("abc")
    );
}

#[test]
fn append_trailing_improper_inner_flows_through() {
    // OTP: lists:append([[1, 2], [3|4]]) -> [1, 2, 3|4].
    let tail = cons(int(3), int(4));
    let r = call("append", &[list(vec![list(vec![int(1), int(2)]), tail])]).unwrap();
    let expected = cons(int(1), cons(int(2), cons(int(3), int(4))));
    assert_eq!(r, expected);
}

#[test]
fn append_non_last_improper_inner_raises_badarg() {
    // OTP: lists:append([[1|2], [3]]) -> error:badarg
    // (the `[1|2] ++ [3]` step rejects an improper left operand).
    let improper = cons(int(1), int(2));
    let err = call("append", &[list(vec![improper, list(vec![int(3)])])]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("badarg"));
}

#[test]
fn append_non_list_outer_raises_function_clause() {
    // OTP: lists:append(foo) -> error:function_clause.
    let err = call("append", &[atom("foo")]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("function_clause"));
}

#[test]
fn append_empty_outer_returns_empty() {
    // OTP: lists:append([]) -> [].
    assert_eq!(call("append", &[nil()]).unwrap(), nil());
}

// ---------------------------------------------------------------------------
// seq/2,3 -- i64 overflow raises badarg, never a wrapped value (F-0013)
// ---------------------------------------------------------------------------

#[test]
fn seq_2_count_overflow_raises_badarg() {
    // (Last - First + 1) overflows i64. OTP uses bignums and would build a
    // (system_limit-sized) list; DREAM raises badarg as the correctness bound.
    let err = call("seq", &[int(i64::MIN), int(i64::MAX)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("badarg"));
}

#[test]
fn seq_3_count_overflow_raises_badarg() {
    // (Last - First + Inc) overflows i64.
    let err = call("seq", &[int(i64::MIN), int(i64::MAX), int(1)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("badarg"));
}

#[test]
fn seq_3_normal_small_range_unaffected() {
    // Regression guard: ordinary ranges still work.
    // OTP: lists:seq(1, 5, 2) -> [1, 3, 5].
    let r = call("seq", &[int(1), int(5), int(2)]).unwrap();
    assert_eq!(r, list(vec![int(1), int(3), int(5)]));
}
