//! Error-class differential tests for `lists:*` BIFs, captured against the
//! mise-pinned OTP 29.0.5 reference.
//!
//! Several `lists` functions are pure-Erlang in OTP (head-clause guards, no
//! `badarg` fall-through clause), so a shape/guard failure raises
//! `function_clause` -- NOT `badarg`. A few raise `case_clause(Value)` from an
//! inner `case`. DREAM previously collapsed all of these onto `badarg`, which
//! is observable: user code that does `try ... catch error:function_clause`
//! would silently fail to catch DREAM's `badarg`. These tests pin the exact
//! class (and reason term, for `case_clause`).
//!
//! Each expectation is verified empirically:
//!   $ mise exec -- escript probe.escript
//! against OTP 29.0.5 (see the per-case OTP source citation).

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_lists::BifTable;
use dreamvm_error::{Class, Exception};
use dreamvm_term::Term;

fn int(n: i64) -> Term {
    Term::int(n)
}
fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}
fn nil() -> Term {
    Term::nil()
}
fn cons(h: Term, t: Term) -> Term {
    Term::cons(h, t)
}
fn list(elems: Vec<Term>) -> Term {
    let mut tail = nil();
    for e in elems.into_iter().rev() {
        tail = cons(e, tail);
    }
    tail
}
fn tup(elems: Vec<Term>) -> Term {
    Term::tuple(elems)
}

fn call(f: &str, args: &[Term]) -> Result<Term, Exception> {
    let table = BifTable::new();
    let bif = table
        .lookup("lists", f, args.len() as u32)
        .unwrap_or_else(|| panic!("lists:{}/{} not in BifTable", f, args.len()));
    table.dispatch(bif, args).map(|br| match br {
        dreamvm_error::NativeOutcome::Return(t) => t,
        _ => panic!("unexpected non-term BIF return"),
    })
}

/// Run the BIF and unwrap the raised exception, failing the test if it returned
/// a value instead.
fn expect_exc(f: &str, args: &[Term]) -> Exception {
    match call(f, args) {
        Ok(t) => panic!("lists:{f}: expected an exception, got Ok({t:?})"),
        Err(e) => e,
    }
}

/// Assert the call raises `error:function_clause`.
fn assert_function_clause(f: &str, args: &[Term]) {
    let err = expect_exc(f, args);
    assert_eq!(
        err.class,
        Class::Error,
        "lists:{f}: expected error class, got {:?}",
        err.class
    );
    assert_eq!(
        err.value,
        atom("function_clause"),
        "lists:{f}: expected reason function_clause, got {:?}",
        err.value
    );
}

// ---------------------------------------------------------------------------
// seq/2 -- OTP lib/stdlib/src/lists.erl:478
//   seq(First, Last) when is_integer(First), is_integer(Last), First-1 =< Last
// is the ONLY clause -- no badarg fall-through. A non-integer arg or a
// First-1 > Last range falls through to function_clause.
//   seq(5, 3)   -> function_clause   (4 =< 3 is false)
//   seq(2, 0)   -> function_clause   (1 =< 0 is false)
//   seq(a, 5)   -> function_clause   (guard fails)
//   seq(1, 0)   -> []                (0 =< 0, seq_loop(0,...) -> [])
// ---------------------------------------------------------------------------

#[test]
fn seq_2_backward_range_is_function_clause() {
    assert_function_clause("seq", &[int(5), int(3)]);
    assert_function_clause("seq", &[int(2), int(0)]);
}

#[test]
fn seq_2_non_integer_is_function_clause() {
    assert_function_clause("seq", &[atom("a"), int(5)]);
    assert_function_clause("seq", &[int(1), atom("b")]);
}

#[test]
fn seq_2_first_equals_last_plus_one_is_empty() {
    // OTP: seq(1, 0) -> [] (the only "backward" input that is NOT an error).
    assert_eq!(call("seq", &[int(1), int(0)]).unwrap(), nil());
}

// seq/3 stays badarg: OTP has an explicit
//   seq(First, Last, Inc) -> error(badarg, ...)
// fall-through clause, so bad range / Inc=0-mismatch / non-integer all raise
// badarg. (Regression guard -- DREAM already matched here.)
#[test]
fn seq_3_bad_inc_stays_badarg() {
    let err = expect_exc("seq", &[int(1), int(5), int(0)]);
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("badarg"));
}

// ---------------------------------------------------------------------------
// nthtail/2 -- OTP lib/stdlib/src/lists.erl:349
//   nthtail(0, []) -> []; nthtail(0, [_|_]=L) -> L; nthtail(1, [_|T]) -> T;
//   nthtail(N, [_|_]=L) when is_integer(N), N > 1 -> nthtail_1(N, L).
// No badarg clause. N<0, N>length, non-integer N, non-list, improper tail all
// fall through to function_clause.
//   nthtail(5, [a,b])  -> function_clause
//   nthtail(-1, [a,b]) -> function_clause
//   nthtail(a, [1,2])  -> function_clause
//   nthtail(1, foo)    -> function_clause
// ---------------------------------------------------------------------------

#[test]
fn nthtail_out_of_range_is_function_clause() {
    assert_function_clause("nthtail", &[int(5), list(vec![atom("a"), atom("b")])]);
}

#[test]
fn nthtail_negative_is_function_clause() {
    assert_function_clause("nthtail", &[int(-1), list(vec![atom("a"), atom("b")])]);
}

#[test]
fn nthtail_non_integer_is_function_clause() {
    assert_function_clause("nthtail", &[atom("a"), list(vec![int(1), int(2)])]);
}

#[test]
fn nthtail_non_list_is_function_clause() {
    assert_function_clause("nthtail", &[int(1), atom("foo")]);
}

#[test]
fn nthtail_exact_length_returns_nil() {
    // Regression guard: nthtail(2, [a,b]) -> [].
    assert_eq!(
        call("nthtail", &[int(2), list(vec![atom("a"), atom("b")])]).unwrap(),
        nil()
    );
}

// ---------------------------------------------------------------------------
// flatten/1, flatten/2 -- OTP lib/stdlib/src/lists.erl:1302/1320
//   flatten(List) when is_list(List) -> do_flatten(List, []).
//   do_flatten reaches a non-list, non-[] tail -> no clause -> function_clause.
//   flatten([1,[2|3]]) -> function_clause   (the inner 3 has no clause)
//   flatten([a|b])     -> function_clause
//   flatten(foo)       -> function_clause   (is_list guard fails)
//   flatten/2: flatten(List, Tail) when is_list(List), is_list(Tail).
//   flatten(1, [2])    -> function_clause
// ---------------------------------------------------------------------------

#[test]
fn flatten_1_improper_inner_is_function_clause() {
    assert_function_clause("flatten", &[list(vec![int(1), cons(int(2), int(3))])]);
}

#[test]
fn flatten_1_improper_top_is_function_clause() {
    assert_function_clause("flatten", &[cons(atom("a"), atom("b"))]);
}

#[test]
fn flatten_1_non_list_is_function_clause() {
    assert_function_clause("flatten", &[atom("foo")]);
}

#[test]
fn flatten_2_non_list_arg_is_function_clause() {
    assert_function_clause("flatten", &[int(1), list(vec![int(2)])]);
    assert_function_clause("flatten", &[list(vec![int(1)]), atom("x")]);
}

#[test]
fn flatten_2_preserves_improper_cons_tail() {
    // OTP 29's is_list/1 guard is shallow: a cons passes even when its final
    // tail is not []. flatten/2 must attach the flattened prefix without
    // traversing or repairing that tail.
    let improper_tail = cons(int(3), atom("tail"));
    let got = call(
        "flatten",
        &[list(vec![int(1), list(vec![int(2)])]), improper_tail],
    )
    .unwrap();
    assert_eq!(got, cons(int(1), cons(int(2), cons(int(3), atom("tail")))));

    assert_eq!(
        call("flatten", &[nil(), cons(int(3), atom("tail"))]).unwrap(),
        cons(int(3), atom("tail")),
        "an empty flattened prefix returns the exact improper tail"
    );
}

#[test]
fn flatten_1_deep_still_works() {
    // Regression guard: flatten([1,[2,[3,[4]]],5]) -> [1,2,3,4,5].
    let deep = list(vec![
        int(1),
        list(vec![int(2), list(vec![int(3), list(vec![int(4)])])]),
        int(5),
    ]);
    assert_eq!(
        call("flatten", &[deep]).unwrap(),
        list(vec![int(1), int(2), int(3), int(4), int(5)])
    );
}

// ---------------------------------------------------------------------------
// duplicate/2 -- OTP lib/stdlib/src/lists.erl:591
//   duplicate(N, X) when is_integer(N), N >= 0 -> ...
// No badarg clause. N<0 or non-integer -> function_clause.
//   duplicate(-1, x) -> function_clause
//   duplicate(a, x)  -> function_clause
// ---------------------------------------------------------------------------

#[test]
fn duplicate_negative_is_function_clause() {
    assert_function_clause("duplicate", &[int(-1), atom("x")]);
}

#[test]
fn duplicate_non_integer_is_function_clause() {
    assert_function_clause("duplicate", &[atom("a"), atom("x")]);
}

/// A non-negative bignum PASSES `is_integer(N), N >= 0`, so reporting
/// `function_clause` would claim a guard failed that did not. OTP enters the
/// loop and exhausts memory; the BEAM error for "cannot allocate" is
/// `system_limit`, the same bound `seq/2,3` applies to an unbuildable count.
#[test]
fn duplicate_non_negative_bignum_is_system_limit() {
    let n = Term::bigint(
        "1180591620717411303424"
            .parse::<num_bigint::BigInt>()
            .unwrap(),
    );
    let err = expect_exc("duplicate", &[n, atom("x")]);
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("system_limit"));
}

/// A NEGATIVE bignum fails the same guard a negative small does.
#[test]
fn duplicate_negative_bignum_is_function_clause() {
    let n = Term::bigint(
        "-1180591620717411303424"
            .parse::<num_bigint::BigInt>()
            .unwrap(),
    );
    assert_function_clause("duplicate", &[n, atom("x")]);
}

#[test]
fn duplicate_zero_returns_nil() {
    // Regression guard: duplicate(0, x) -> [].
    assert_eq!(call("duplicate", &[int(0), atom("x")]).unwrap(), nil());
}

// ---------------------------------------------------------------------------
// sort/1, usort/1 -- OTP lib/stdlib/src/lists.erl:1084/2075
// Pure-Erlang clauses, no badarg fall-through; improper/non-list -> the inner
// split recursion pattern-fails -> function_clause.
//   sort([3,1|2])  -> function_clause
//   sort(foo)      -> function_clause
//   usort([3,1|2]) -> function_clause
// ---------------------------------------------------------------------------

#[test]
fn sort_1_improper_is_function_clause() {
    assert_function_clause("sort", &[cons(int(3), cons(int(1), int(2)))]);
}

#[test]
fn sort_1_non_list_is_function_clause() {
    assert_function_clause("sort", &[atom("foo")]);
}

#[test]
fn usort_1_improper_is_function_clause() {
    assert_function_clause("usort", &[cons(int(3), cons(int(1), int(2)))]);
}

#[test]
fn usort_1_non_list_is_function_clause() {
    assert_function_clause("usort", &[atom("foo")]);
}

// ---------------------------------------------------------------------------
// merge/2, umerge/2 -- OTP lib/stdlib/src/lists.erl:1238/2243
//   merge([_|_]=T1, [H2|T2]) -> ...; merge([_|_]=L1, []) -> ...;
//   merge([], [_|_]=L2) -> ...; merge([], []) -> [].
// Improper/non-list args match none -> function_clause.
// ---------------------------------------------------------------------------

#[test]
fn merge_2_improper_is_function_clause() {
    assert_function_clause("merge", &[cons(int(1), int(2)), list(vec![int(3)])]);
}

#[test]
fn umerge_2_improper_is_function_clause() {
    assert_function_clause("umerge", &[cons(int(1), int(2)), list(vec![int(3)])]);
}

// ---------------------------------------------------------------------------
// keysort/2 -- OTP lib/stdlib/src/lists.erl:1517
//   keysort(I, L) when is_integer(I), I > 0 -> case L of ... end.
// Bad I (non-integer, =< 0) -> guard fails -> function_clause.
// Valid I but L improper/non-list -> the inner `case L of [] | [_] | [X,Y|T]`
// matches none -> case_clause(L).
//   keysort(0, [{1,a}])         -> function_clause
//   keysort(a, [{1,a}])         -> function_clause
//   keysort(1, foo)             -> {case_clause, foo}
//   keysort(1, [{1,a}|{2,b}])   -> {case_clause, [{1,a}|{2,b}]}
// ---------------------------------------------------------------------------

#[test]
fn keysort_2_bad_index_is_function_clause() {
    assert_function_clause(
        "keysort",
        &[int(0), list(vec![tup(vec![int(1), atom("a")])])],
    );
    assert_function_clause(
        "keysort",
        &[atom("a"), list(vec![tup(vec![int(1), atom("a")])])],
    );
}

#[test]
fn keysort_2_non_list_is_case_clause() {
    // OTP: keysort(1, foo) -> error:{case_clause, foo}.
    let err = expect_exc("keysort", &[int(1), atom("foo")]);
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, tup(vec![atom("case_clause"), atom("foo")]));
}

#[test]
fn keysort_2_improper_is_case_clause() {
    // OTP: keysort(1, [{1,a}|{2,b}]) -> error:{case_clause, [{1,a}|{2,b}]}.
    let improper = cons(tup(vec![int(1), atom("a")]), tup(vec![int(2), atom("b")]));
    let err = expect_exc("keysort", &[int(1), improper.clone()]);
    assert_eq!(err.class, Class::Error);
    assert_eq!(
        err.value,
        tup(vec![atom("case_clause"), improper]),
        "keysort improper: expected case_clause with the improper list value"
    );
}

#[test]
fn keysort_2_non_tuple_element_is_badarg() {
    // Regression guard: a proper list whose element is not a tuple raises
    // badarg in OTP (element/2 on a non-tuple inside keysort). DREAM matches.
    let err = expect_exc(
        "keysort",
        &[
            int(1),
            list(vec![tup(vec![int(1), atom("a")]), atom("notuple")]),
        ],
    );
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("badarg"));
}

// ---------------------------------------------------------------------------
// delete/2 -- OTP lib/stdlib/src/lists.erl:726
//   delete(Item, [Item|Rest]) -> Rest;
//   delete(Item, [H|Rest]) -> [H|delete(Item, Rest)];
//   delete(_, []) -> [].
// A matching head returns its tail without inspecting it. An improper tail
// reached while searching matches no clause and raises function_clause.
// ---------------------------------------------------------------------------

#[test]
fn delete_2_matching_head_returns_an_improper_tail() {
    assert_eq!(
        call("delete", &[atom("a"), cons(atom("a"), atom("tail"))]).unwrap(),
        atom("tail")
    );
}

#[test]
fn delete_2_non_list_or_unmatched_improper_tail_is_function_clause() {
    assert_function_clause("delete", &[atom("a"), atom("not_a_list")]);
    assert_function_clause("delete", &[atom("a"), cons(atom("x"), atom("tail"))]);
}

// ---------------------------------------------------------------------------
// prefix/2 -- OTP lib/stdlib/src/lists.erl:383
//   prefix([X|PreTail], [X|Tail]) -> prefix(PreTail, Tail);
//   prefix([], List) when is_list(List) -> true;
//   prefix([_|_], List) when is_list(List) -> false.
// No badarg clause. A non-list argument -- or an improper tail reached while
// the heads still match -- matches no clause and raises function_clause.
// `is_list/1` is shallow, so an improper *second* argument under an empty
// first argument is legitimately `true`.
//   prefix(foo, [1,2])     -> function_clause
//   prefix([], foo)        -> function_clause
//   prefix([1], foo)       -> function_clause
//   prefix([1|2], [1,2,3]) -> function_clause
//   prefix([], [1|2])      -> true
// ---------------------------------------------------------------------------

#[test]
fn prefix_2_non_list_first_arg_is_function_clause() {
    assert_function_clause("prefix", &[atom("foo"), list(vec![int(1), int(2)])]);
}

#[test]
fn prefix_2_non_list_second_arg_is_function_clause() {
    assert_function_clause("prefix", &[nil(), atom("foo")]);
    assert_function_clause("prefix", &[list(vec![int(1)]), atom("foo")]);
}

#[test]
fn prefix_2_improper_first_arg_is_function_clause() {
    // Heads match through the first element, then the improper tail 2 matches
    // no clause of the recursive call.
    assert_function_clause(
        "prefix",
        &[cons(int(1), int(2)), list(vec![int(1), int(2), int(3)])],
    );
}

#[test]
fn prefix_2_empty_against_improper_is_true() {
    // Regression guard: is_list/1 is shallow, so prefix([], [1|2]) -> true.
    assert_eq!(
        call("prefix", &[nil(), cons(int(1), int(2))]).unwrap(),
        atom("true")
    );
}

// ---------------------------------------------------------------------------
// concat/1 -- OTP lib/stdlib/src/lists.erl:1280
//   concat(List) -> flatmap(fun thing_to_list/1, List).
//   thing_to_list(X) when is_integer(X) -> integer_to_list(X);
// `is_integer/1` holds for bignums, so a boxed integer takes the same
// `integer_to_list/1` clause a small one does. Probed on OTP 29.0.5:
//   lists:concat([1 bsl 62])  -> "4611686018427387904"
// ---------------------------------------------------------------------------

#[test]
fn concat_outer_and_element_failures_keep_distinct_otp_reasons() {
    // The outer concat/1 clause and thing_to_list/1 both fail by clause.
    assert_function_clause("concat", &[atom("not_a_list")]);
    assert_function_clause("concat", &[cons(atom("a"), atom("bad_outer_tail"))]);
    assert_function_clause("concat", &[list(vec![tup(vec![])])]);

    // An improper string passes thing_to_list/1's shallow list guard, then
    // flatmap's append operation raises badarg.
    let err = expect_exc("concat", &[list(vec![cons(int(1), int(2))])]);
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("badarg"));
}

/// Charlist codepoints as an `i64` vector, for readable assertions.
fn charlist_bytes(t: &Term) -> Vec<i64> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            dreamvm_term::ReprView::Nil => return out,
            dreamvm_term::ReprView::Cons(h, tail) => {
                match h.view() {
                    dreamvm_term::ReprView::Int(n) => out.push(n),
                    other => panic!("non-integer charlist element: {other:?}"),
                }
                let next = tail.clone();
                cur = next;
            }
            other => panic!("improper charlist: {other:?}"),
        }
    }
}

/// A non-ASCII atom contributes one codepoint per CHARACTER, not per UTF-8 byte.
///
/// `thing_to_list(X) when is_atom(X) -> atom_to_list(X)`, and `atom_to_list/1`
/// yields codepoints. Measured on the pinned OTP 29.0.5:
/// `lists:concat(['ätöm'])` is `[228,116,246,109]` — four elements. Iterating
/// the name's UTF-8 bytes gave `[195,164,116,195,182,109]`, six elements, so
/// the result had the wrong length as well as the wrong contents.
///
/// Found by PropEr through `lists_property_test_SUITE:concat_case`, shrunk to
/// `lists:concat([-2.0, -2, 'ätöm'])`.
#[test]
fn concat_renders_a_non_ascii_atom_as_codepoints_not_utf8_bytes() {
    let got = call("concat", &[list(vec![atom("ätöm")])]).expect("concat accepts an atom");
    assert_eq!(charlist_bytes(&got), vec![228, 116, 246, 109]);

    // Beyond Latin-1 too: a codepoint that is three UTF-8 bytes stays one
    // element.
    let got = call("concat", &[list(vec![atom("原")])]).expect("concat accepts an atom");
    assert_eq!(charlist_bytes(&got), vec![21407]);
}

#[test]
fn concat_positive_bignum_renders_as_decimal() {
    let n = Term::bigint("4611686018427387904".parse::<num_bigint::BigInt>().unwrap());
    let got = call("concat", &[list(vec![n])]).expect("concat accepts a bignum");
    let expected: Vec<i64> = "4611686018427387904".bytes().map(i64::from).collect();
    assert_eq!(charlist_bytes(&got), expected);
}

#[test]
fn concat_negative_bignum_renders_with_sign() {
    let n = Term::bigint(
        "-4611686018427387904"
            .parse::<num_bigint::BigInt>()
            .unwrap(),
    );
    let got = call("concat", &[list(vec![n])]).expect("concat accepts a bignum");
    let expected: Vec<i64> = "-4611686018427387904".bytes().map(i64::from).collect();
    assert_eq!(charlist_bytes(&got), expected);
}

#[test]
fn concat_bignum_mixes_with_atoms_and_smalls() {
    let n = Term::bigint("4611686018427387904".parse::<num_bigint::BigInt>().unwrap());
    let got = call("concat", &[list(vec![atom("a"), n, int(7)])]).expect("concat accepts a bignum");
    let expected: Vec<i64> = "a46116860184273879047".bytes().map(i64::from).collect();
    assert_eq!(charlist_bytes(&got), expected);
}
