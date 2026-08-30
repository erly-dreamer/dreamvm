//! Cross-type numeric (`==` vs `=:=`) coverage for the comparison-bearing
//! lists BIFs.
//!
//! These constructed-input tests pin the `==`/`=:=` distinction directly,
//! verified against live OTP 29.0.5:
//! ```text
//! lists:member(1, [1.0])    -> false   (=:= : int /= float)
//! lists:member(1.0, [1])    -> false
//! lists:sort([1.0, 1])      -> [1.0, 1]  (stable: keeps input order on ==-ties)
//! lists:usort([1, 1.0])     -> [1]      (==  : dedup, keeps input-order rep)
//! lists:usort([1.0, 1])     -> [1.0]
//! lists:merge([1.0], [1])   -> [1.0, 1] (stable: List1 first on ==-tie)
//! lists:umerge([1.0], [1])  -> [1.0]    (==  : dedup, List1 priority)
//! lists:subtract([1.0], [1])-> [1.0]    (=:= : no removal)
//! lists:subtract([1], [1.0])-> [1]
//! lists:keyfind(1, 1, [{1.0, a}]) -> {1.0, a}  (==)
//! lists:keysort(1, [{1.0,a},{1,b}]) -> [{1.0,a},{1,b}]  (stable on ==-keys)
//! lists:min([1.0, 1])      -> 1.0     (strict `<` keeps first on arithmetic tie)
//! lists:max([1, 1.0])      -> 1       (strict `>` keeps first on arithmetic tie)
//! ```
//!
//! The surviving representative on `==`-equal-but-`=:=`-distinct elements
//! (e.g. `1` vs `1.0`) follows OTP's stable sort/merge: input order is kept.
//! `sort.rs` achieves this with a stable sort under the BEAM `==` ordering
//! (`cmp_equiv`), so these tests pin the exact representative, not just the
//! dedup cardinality.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_lists::BifTable;
use dreamvm_term::{ReprView, Term};

fn int(n: i64) -> Term {
    Term::int(n)
}

fn float(f: f64) -> Term {
    Term::float(f)
}

fn list(elems: Vec<Term>) -> Term {
    let mut tail = Term::nil();
    for e in elems.into_iter().rev() {
        tail = Term::cons(e, tail);
    }
    tail
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::tuple(elems)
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
        dreamvm_error::NativeOutcome::Return(t) => t,
        dreamvm_error::NativeOutcome::Except(_) => {
            unreachable!("Except is surfaced via the outer Err, not this arm")
        }
        dreamvm_error::NativeOutcome::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::NativeOutcome::Yielding(_) => {
            unreachable!("list BIF does not yield CPU continuations")
        }
        dreamvm_error::NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        dreamvm_error::NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    })
}

/// Count elements in a proper list `Term`.
fn list_len(mut t: &Term) -> usize {
    let mut n = 0;
    while let ReprView::Cons(_cell_h, cell_t) = t.view() {
        n += 1;
        t = cell_t;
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
// min/1, max/1 -- arithmetic order with the first representative on a tie
// ---------------------------------------------------------------------------

#[test]
fn min_and_max_keep_first_numeric_representative() {
    for function in ["min", "max"] {
        assert_eq!(
            call(function, &[list(vec![int(1), float(1.0)])]).unwrap(),
            int(1),
            "lists:{function}([1, 1.0]) must retain the first integer"
        );
        assert_eq!(
            call(function, &[list(vec![float(1.0), int(1)])]).unwrap(),
            float(1.0),
            "lists:{function}([1.0, 1]) must retain the first float"
        );
    }
}

// ---------------------------------------------------------------------------
// usort/1 -- BEAM `==` dedup (numeric coercion) (F-0002)
// ---------------------------------------------------------------------------

#[test]
fn usort_dedups_int_and_float_under_loose_equality() {
    // OTP: lists:usort([1, 1.0]) -> [1] (input-order representative survives).
    let r = call("usort", &[list(vec![int(1), float(1.0)])]).unwrap();
    assert_eq!(r, list(vec![int(1)]), "usort([1, 1.0]) -> [1]");

    // OTP: lists:usort([1.0, 1]) -> [1.0] (the other input order).
    let r = call("usort", &[list(vec![float(1.0), int(1)])]).unwrap();
    assert_eq!(r, list(vec![float(1.0)]), "usort([1.0, 1]) -> [1.0]");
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

#[test]
fn sort_keeps_input_order_on_loose_equal_numbers() {
    // OTP: lists:sort([1.0, 1]) -> [1.0, 1]; lists:sort([1, 1.0]) -> [1, 1.0].
    // The Int < Float Ord tie-break must NOT reorder ==-equal elements.
    let r = call("sort", &[list(vec![float(1.0), int(1)])]).unwrap();
    assert_eq!(
        r,
        list(vec![float(1.0), int(1)]),
        "sort([1.0, 1]) -> [1.0, 1]"
    );

    let r = call("sort", &[list(vec![int(1), float(1.0)])]).unwrap();
    assert_eq!(
        r,
        list(vec![int(1), float(1.0)]),
        "sort([1, 1.0]) -> [1, 1.0]"
    );

    // OTP: lists:sort([2, 1.0, 1, 2.0]) -> [1.0, 1, 2, 2.0].
    let r = call(
        "sort",
        &[list(vec![int(2), float(1.0), int(1), float(2.0)])],
    )
    .unwrap();
    assert_eq!(
        r,
        list(vec![float(1.0), int(1), int(2), float(2.0)]),
        "sort([2, 1.0, 1, 2.0]) -> [1.0, 1, 2, 2.0]"
    );
}

/// Sorting orders UNEQUAL cross-type numbers by arithmetic value, not by the
/// exact order's integer-before-float type segregation.
///
/// Every case above pairs numerically EQUAL numbers, which the exact and the
/// arithmetic order happen to agree on. That agreement is what let a defect
/// hide: `cmp_equiv` fell back to `Term::cmp` (the exact order) whenever the
/// two were not `==`-equal, so `lists:sort([2, 1.5])` answered `[2, 1.5]`.
///
/// Pinned OTP 29.0.5:
/// ```text
/// lists:sort([2, 1.5])                 -> [1.5, 2]
/// lists:usort([2, 1.5, 1, 1.0])        -> [1, 1.5, 2]
/// lists:keysort(1, [{2,a},{1.5,b}])    -> [{1.5,b},{2,a}]
/// ```
#[test]
fn sort_orders_unequal_cross_type_numbers_by_value() {
    let r = call("sort", &[list(vec![int(2), float(1.5)])]).unwrap();
    assert_eq!(
        r,
        list(vec![float(1.5), int(2)]),
        "sort([2, 1.5]) -> [1.5, 2]: arithmetic value, not integer-before-float"
    );

    let r = call(
        "usort",
        &[list(vec![int(2), float(1.5), int(1), float(1.0)])],
    )
    .unwrap();
    assert_eq!(
        r,
        list(vec![int(1), float(1.5), int(2)]),
        "usort([2, 1.5, 1, 1.0]) -> [1, 1.5, 2]"
    );

    let a = tuple(vec![int(2), atom("a")]);
    let b = tuple(vec![float(1.5), atom("b")]);
    let r = call("keysort", &[int(1), list(vec![a.clone(), b.clone()])]).unwrap();
    assert_eq!(
        r,
        list(vec![b, a]),
        "keysort(1, [{{2,a}},{{1.5,b}}]) -> [{{1.5,b}},{{2,a}}]"
    );
}

#[test]
fn keysort_keeps_input_order_on_loose_equal_keys() {
    // OTP: lists:keysort(1, [{1.0,a},{1,b}]) -> [{1.0,a},{1,b}].
    let a = tuple(vec![float(1.0), atom("a")]);
    let b = tuple(vec![int(1), atom("b")]);
    let r = call("keysort", &[int(1), list(vec![a.clone(), b.clone()])]).unwrap();
    assert_eq!(
        r,
        list(vec![a, b]),
        "keysort must be stable on ==-equal keys"
    );
}

// ---------------------------------------------------------------------------
// umerge/2 -- BEAM `==` dedup (numeric coercion) (F-0003)
// ---------------------------------------------------------------------------

#[test]
fn umerge_dedups_int_and_float_under_loose_equality() {
    // OTP: lists:umerge([1.0], [1]) -> [1.0] (List1 representative survives).
    let r = call("umerge", &[list(vec![float(1.0)]), list(vec![int(1)])]).unwrap();
    assert_eq!(r, list(vec![float(1.0)]), "umerge([1.0], [1]) -> [1.0]");

    // OTP: lists:umerge([1], [1.0]) -> [1].
    let r = call("umerge", &[list(vec![int(1)]), list(vec![float(1.0)])]).unwrap();
    assert_eq!(r, list(vec![int(1)]), "umerge([1], [1.0]) -> [1]");
}

#[test]
fn merge_keeps_list1_first_on_loose_equal() {
    // OTP: lists:merge([1.0], [1]) -> [1.0, 1] (List1 element first on ==-tie).
    let r = call("merge", &[list(vec![float(1.0)]), list(vec![int(1)])]).unwrap();
    assert_eq!(
        r,
        list(vec![float(1.0), int(1)]),
        "merge([1.0], [1]) -> [1.0, 1]"
    );

    // OTP: lists:merge([1], [1.0]) -> [1, 1.0].
    let r = call("merge", &[list(vec![int(1)]), list(vec![float(1.0)])]).unwrap();
    assert_eq!(
        r,
        list(vec![int(1), float(1.0)]),
        "merge([1], [1.0]) -> [1, 1.0]"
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
