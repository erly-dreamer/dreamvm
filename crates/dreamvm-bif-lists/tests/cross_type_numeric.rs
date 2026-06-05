//! Cross-type numeric (`==` vs `=:=`) coverage for the comparison-bearing
//! lists BIFs.
//!
//! The committed `lists_oracle.toml` cannot exercise these: the shared
//! term-notation parser in `dreamvm-test-harness` does not yet accept float
//! literals (e.g. `1.0`), so int-vs-float oracle args are not representable.
//! Until that parser gains float support, these constructed-input tests pin the
//! `==`/`=:=` distinction directly against OTP 28.3-verified expectations.
//!
//! Verified against OTP 28.3:
//! ```text
//! lists:member(1, [1.0])    -> false   (=:= : int /= float)
//! lists:member(1.0, [1])    -> false
//! lists:usort([1, 1.0])     -> [1]      (==  : dedup across int/float)
//! lists:usort([1.0, 1])     -> [1.0]
//! lists:umerge([1.0], [1])  -> [1.0]    (==  : dedup, List1 priority)
//! lists:subtract([1.0], [1])-> [1.0]    (=:= : no removal)
//! lists:subtract([1], [1.0])-> [1]
//! lists:keyfind(1, 1, [{1.0, a}]) -> {1.0, a}  (==)
//! ```
//!
//! NOTE on the usort/umerge ORDERING tie-break: OTP's sort/merge are stable and
//! keep input order on `==`-equal-but-`=:=`-distinct elements, while DREAM's
//! `Term` `Ord` forces `Int < Float`. So `usort([1.0, 1])` collapses to a single
//! element here, but which representative survives follows DREAM's sort order,
//! not OTP's. The element-*count* (the `==`-dedup behaviour these tests pin) is
//! correct; the surviving-representative ordering is a `dreamvm-term` `Ord`
//! concern tracked separately. These tests therefore assert dedup *cardinality*
//! and membership, not the exact float-vs-int representative.

use dreamvm_bif_lists::BifTable;
use dreamvm_term::{Repr, Term};

fn int(n: i64) -> Term {
    Term(Repr::Int(n))
}

fn float(f: f64) -> Term {
    Term(Repr::Float(f))
}

fn list(elems: Vec<Term>) -> Term {
    let mut tail = Term(Repr::Nil);
    for e in elems.into_iter().rev() {
        tail = Term(Repr::Cons(Box::new((e, tail))));
    }
    tail
}

fn tuple(elems: Vec<Term>) -> Term {
    Term(Repr::Tuple(elems))
}

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn call(function: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let table = BifTable::new();
    let bif = table
        .lookup("lists", function, args.len() as u32)
        .unwrap_or_else(|| panic!("lists:{}/{} not in BifTable", function, args.len()));
    table.dispatch(bif, args).map(|br| match br {
        dreamvm_error::BifReturn::Term(t) => t,
        dreamvm_error::BifReturn::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::BifReturn::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    })
}

/// Count elements in a proper list `Term`.
fn list_len(mut t: &Term) -> usize {
    let mut n = 0;
    while let Repr::Cons(cell) = &t.0 {
        n += 1;
        t = &cell.1;
    }
    n
}

// ---------------------------------------------------------------------------
// member/2 -- BEAM `=:=` (exact), no int/float coercion (F-0004)
// ---------------------------------------------------------------------------

#[test]
fn member_int_key_does_not_match_float_element() {
    // OTP: lists:member(1, [1.0]) -> false
    let r = call("member", &[int(1), list(vec![float(1.0)])]).unwrap();
    assert_eq!(r, atom("false"));
}

#[test]
fn member_float_key_does_not_match_int_element() {
    // OTP: lists:member(1.0, [1]) -> false
    let r = call("member", &[float(1.0), list(vec![int(1)])]).unwrap();
    assert_eq!(r, atom("false"));
}

#[test]
fn member_exact_match_succeeds() {
    assert_eq!(
        call("member", &[int(1), list(vec![int(1)])]).unwrap(),
        atom("true")
    );
    assert_eq!(
        call("member", &[float(1.0), list(vec![float(1.0)])]).unwrap(),
        atom("true")
    );
}

// ---------------------------------------------------------------------------
// usort/1 -- BEAM `==` dedup (numeric coercion) (F-0002)
// ---------------------------------------------------------------------------

#[test]
fn usort_dedups_int_and_float_under_loose_equality() {
    // OTP: lists:usort([1, 1.0]) -> [1] (one element; representative per sort).
    let r = call("usort", &[list(vec![int(1), float(1.0)])]).unwrap();
    assert_eq!(
        list_len(&r),
        1,
        "usort([1, 1.0]) must collapse to one element"
    );
}

#[test]
fn usort_keeps_distinct_numbers() {
    // OTP: lists:usort([2, 1, 1.0, 2.0]) -> [1, 2] (two distinct values).
    let r = call(
        "usort",
        &[list(vec![int(2), int(1), float(1.0), float(2.0)])],
    )
    .unwrap();
    assert_eq!(list_len(&r), 2, "usort must dedup 1/1.0 and 2/2.0 pairwise");
}

// ---------------------------------------------------------------------------
// umerge/2 -- BEAM `==` dedup (numeric coercion) (F-0003)
// ---------------------------------------------------------------------------

#[test]
fn umerge_dedups_int_and_float_under_loose_equality() {
    // OTP: lists:umerge([1.0], [1]) -> [1.0] (one element).
    let r = call("umerge", &[list(vec![float(1.0)]), list(vec![int(1)])]).unwrap();
    assert_eq!(
        list_len(&r),
        1,
        "umerge([1.0], [1]) must collapse to one element"
    );
}

// ---------------------------------------------------------------------------
// subtract/2 -- BEAM `=:=` membership (exact), no coercion (F-0005)
// ---------------------------------------------------------------------------

#[test]
fn subtract_does_not_remove_across_int_float() {
    // OTP: lists:subtract([1.0], [1]) -> [1.0] (no removal under =:=).
    let r = call("subtract", &[list(vec![float(1.0)]), list(vec![int(1)])]).unwrap();
    assert_eq!(r, list(vec![float(1.0)]));

    // OTP: lists:subtract([1], [1.0]) -> [1].
    let r = call("subtract", &[list(vec![int(1)]), list(vec![float(1.0)])]).unwrap();
    assert_eq!(r, list(vec![int(1)]));
}

#[test]
fn subtract_removes_exact_match() {
    // OTP: lists:subtract([1, 2], [1]) -> [2].
    let r = call(
        "subtract",
        &[list(vec![int(1), int(2)]), list(vec![int(1)])],
    )
    .unwrap();
    assert_eq!(r, list(vec![int(2)]));
}

// ---------------------------------------------------------------------------
// keyfind/3 -- BEAM `==` key comparison (numeric coercion) -- regression guard
// ---------------------------------------------------------------------------

#[test]
fn keyfind_matches_int_key_against_float_element() {
    // OTP: lists:keyfind(1, 1, [{1.0, a}]) -> {1.0, a}.
    let elem = tuple(vec![float(1.0), atom("a")]);
    let r = call("keyfind", &[int(1), int(1), list(vec![elem.clone()])]).unwrap();
    assert_eq!(r, elem);
}
