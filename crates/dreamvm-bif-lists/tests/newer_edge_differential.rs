//! Differential battery for the newer / edge-case-heavy `lists:*` native BIFs.
//!
//! Complements `tests/oracle.rs` (the generated TOML sweep) with hand-curated
//! edge cases targeting the corners the basic map/filter/foldl coverage misses:
//! `seq/2,3` step-0 / negative / backward ranges, `keysort/2` stability and the
//! OTP `[] | [_]` short-circuit, `sort/1` / `usort/1` / `merge/2` / `umerge/2`
//! numeric-`==` tie stability, `zip`/`zip3` unequal-length `function_clause`,
//! and `nth`/`nthtail` out-of-range error shapes.
//!
//! Every expected value below is the LITERAL output of OTP 29.0.5 (the
//! `mise.toml`-pinned reference), captured via `escript` running
//! `lists:F(Args)` and transcribed here. If DREAM diverges, fix DREAM, not the
//! expectation (ADR 0008). These drive `BifTable::dispatch` directly -- the
//! native non-HO surface -- so no interpreter / closure is needed.
//!
//! The fun-comparator surface (`sort/2`, `usort/2`, `keysort` stability under a
//! custom fun, `merge/3`, `umerge/3`, `zipwith/*`) routes through `HoBifTable`
//! and is exercised by the `higher_order` unit tests + the interp-driven
//! receive-park fixtures; it cannot be dispatched from this layer-6 test.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_lists::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Tiny term builders + an OTP-faithful term printer for readable assertions.
// ---------------------------------------------------------------------------

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("ascii atom"))
}

fn int(n: i64) -> Term {
    Term::int(n)
}

fn list(items: Vec<Term>) -> Term {
    let mut tail = Term::nil();
    for item in items.into_iter().rev() {
        tail = Term::cons(item, tail);
    }
    tail
}

fn tuple(items: Vec<Term>) -> Term {
    Term::tuple(items)
}

/// Render a `Term` the way OTP's shell would (close enough for the literals in
/// this battery: integers, floats, atoms, proper/improper lists, tuples). Used
/// only to make assertion failure messages legible -- equality is on `Term`.
fn show(t: &Term) -> String {
    match t.view() {
        ReprView::Int(n) => n.to_string(),
        ReprView::Float(f) => format!("{f:?}"),
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        ReprView::Nil => "[]".to_string(),
        ReprView::Cons(_, _) => {
            let mut out = String::from("[");
            let mut cur = t.clone();
            let mut first = true;
            loop {
                match cur.view() {
                    ReprView::Cons(h, tl) => {
                        if !first {
                            out.push(',');
                        }
                        first = false;
                        out.push_str(&show(h));
                        cur = tl.clone();
                    }
                    ReprView::Nil => break,
                    _ => {
                        out.push('|');
                        out.push_str(&show(&cur));
                        break;
                    }
                }
            }
            out.push(']');
            out
        }
        ReprView::Tuple(parts) => {
            let inner: Vec<String> = parts.iter().map(show).collect();
            format!("{{{}}}", inner.join(","))
        }
        other => format!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Dispatch harness: call lists:F/arity through the native BifTable.
// ---------------------------------------------------------------------------

fn call(func: &str, args: &[Term]) -> Result<Term, Exception> {
    let table = BifTable::new();
    let bif = table
        .lookup("lists", func, args.len() as u32)
        .unwrap_or_else(|| panic!("lists:{func}/{} not registered", args.len()));
    match table.dispatch(bif, args) {
        Ok(NativeOutcome::Return(t)) => Ok(t),
        Ok(other) => panic!("lists:{func} returned non-Term NativeOutcome: {other:?}"),
        Err(e) => Err(e),
    }
}

/// Assert `lists:func(args)` yields the OTP-pinned `expected` term.
fn assert_value(func: &str, args: Vec<Term>, expected: Term) {
    match call(func, &args) {
        Ok(got) => assert_eq!(
            got,
            expected,
            "lists:{func}: got {}, OTP says {}",
            show(&got),
            show(&expected)
        ),
        Err(e) => panic!(
            "lists:{func}: expected {}, got exception {e:?}",
            show(&expected)
        ),
    }
}

/// Assert `lists:func(args)` raises an exception whose reason atom is `reason`.
fn assert_error(func: &str, args: Vec<Term>, reason: &str) {
    match call(func, &args) {
        Ok(got) => panic!(
            "lists:{func}: expected error:{reason}, got value {}",
            show(&got)
        ),
        Err(e) => {
            let got_reason = exception_reason(&e);
            assert_eq!(
                got_reason, reason,
                "lists:{func}: expected error:{reason}, got error:{got_reason}"
            );
        }
    }
}

/// Extract the top-level reason atom from an `Exception`, mirroring how OTP's
/// `catch error:Reason` would bind `Reason`. For tagged reasons like
/// `{case_clause, V}` the tuple's first atom is returned.
fn exception_reason(e: &Exception) -> String {
    match e.value.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        ReprView::Tuple(parts) if !parts.is_empty() => match parts[0].view() {
            ReprView::Atom(a) => a.atom().as_str().to_string(),
            other => format!("{other:?}"),
        },
        other => format!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// keysort/2 -- the OTP `[] | [_]` short-circuit + stability.
//
// OTP source: lib/stdlib/src/lists.erl:1517. `keysort(I, L)` matches
// `case L of [] -> L; [_] -> L; [X,Y|T] -> ... end`. The `[]` and `[_]`
// clauses return L verbatim WITHOUT any `element/2` call, so a 0/1-element
// list never validates its element shape. Only `[X,Y|T]` (2+ elements)
// invokes `element(I, _)`, which is where a non-tuple element or an
// out-of-range key raises badarg.
// ---------------------------------------------------------------------------

#[test]
fn keysort_single_element_returns_verbatim_no_validation() {
    // keysort(2, [{1}])      -> [{1}]      (out-of-range key, NOT touched)
    assert_value(
        "keysort",
        vec![int(2), list(vec![tuple(vec![int(1)])])],
        list(vec![tuple(vec![int(1)])]),
    );
    // keysort(5, [{1,a}])    -> [{1,a}]    (out-of-range key, NOT touched)
    assert_value(
        "keysort",
        vec![int(5), list(vec![tuple(vec![int(1), atom("a")])])],
        list(vec![tuple(vec![int(1), atom("a")])]),
    );
    // keysort(1, [notuple])  -> [notuple]  (non-tuple element, NOT touched)
    assert_value(
        "keysort",
        vec![int(1), list(vec![atom("notuple")])],
        list(vec![atom("notuple")]),
    );
}

#[test]
fn keysort_empty_list_returns_empty() {
    // keysort(2, []) -> []   (even an out-of-range key on the empty list).
    assert_value("keysort", vec![int(2), Term::nil()], Term::nil());
}

#[test]
fn keysort_two_plus_elements_validates_shape() {
    // keysort(2, [{1},{2}]) -> badarg  ([X,Y|T] clause calls element(2,{1})).
    assert_error(
        "keysort",
        vec![int(2), list(vec![tuple(vec![int(1)]), tuple(vec![int(2)])])],
        "badarg",
    );
    // keysort(1, [{1,a}, notuple]) -> badarg (element(1, notuple) fails).
    assert_error(
        "keysort",
        vec![
            int(1),
            list(vec![tuple(vec![int(1), atom("a")]), atom("notuple")]),
        ],
        "badarg",
    );
}

#[test]
fn keysort_is_stable_on_equal_keys() {
    // keysort(1, [{1,a},{1,b},{1,c},{0,z}]) -> [{0,z},{1,a},{1,b},{1,c}]
    // Equal keys keep input order (a before b before c).
    let input = list(vec![
        tuple(vec![int(1), atom("a")]),
        tuple(vec![int(1), atom("b")]),
        tuple(vec![int(1), atom("c")]),
        tuple(vec![int(0), atom("z")]),
    ]);
    let expected = list(vec![
        tuple(vec![int(0), atom("z")]),
        tuple(vec![int(1), atom("a")]),
        tuple(vec![int(1), atom("b")]),
        tuple(vec![int(1), atom("c")]),
    ]);
    assert_value("keysort", vec![int(1), input], expected);
}

#[test]
fn keysort_bad_index_is_function_clause() {
    // is_integer(I), I > 0 head guard: 0, -1, and a non-integer all miss.
    assert_error(
        "keysort",
        vec![int(0), list(vec![tuple(vec![int(1), atom("a")])])],
        "function_clause",
    );
    assert_error(
        "keysort",
        vec![int(-1), list(vec![tuple(vec![int(1), atom("a")])])],
        "function_clause",
    );
    assert_error(
        "keysort",
        vec![atom("a"), list(vec![tuple(vec![int(1), atom("a")])])],
        "function_clause",
    );
}

#[test]
fn keysort_non_list_is_case_clause() {
    // keysort(1, foo) -> {case_clause, foo}.
    assert_error("keysort", vec![int(1), atom("foo")], "case_clause");
}

// ---------------------------------------------------------------------------
// seq/2 -- the single guarded clause `First-1 =< Last`.
// ---------------------------------------------------------------------------

#[test]
fn seq_2_edge_cases() {
    // seq(1, 0) -> []    (First-1 =< Last holds: 0 =< 0).
    assert_value("seq", vec![int(1), int(0)], Term::nil());
    // seq(2, 0) -> function_clause  (1 =< 0 fails the only clause).
    assert_error("seq", vec![int(2), int(0)], "function_clause");
    // seq(5, 3) -> function_clause.
    assert_error("seq", vec![int(5), int(3)], "function_clause");
    // seq(-3, -1) -> [-3,-2,-1].
    assert_value(
        "seq",
        vec![int(-3), int(-1)],
        list(vec![int(-3), int(-2), int(-1)]),
    );
    // seq(a, 5) -> function_clause.
    assert_error("seq", vec![atom("a"), int(5)], "function_clause");
}

// ---------------------------------------------------------------------------
// seq/3 -- step 0 special-case, negative step, backward ranges.
// OTP source: lib/stdlib/src/lists.erl:1532.
// ---------------------------------------------------------------------------

#[test]
fn seq_3_step_zero() {
    // seq(0, 0, 0) -> [0]  (From == To special-cases Inc == 0).
    assert_value("seq", vec![int(0), int(0), int(0)], list(vec![int(0)]));
    // seq(5, 5, 0) -> [5].
    assert_value("seq", vec![int(5), int(5), int(0)], list(vec![int(5)]));
    // seq(1, 5, 0) -> badarg  (Inc == 0 with From /= To).
    assert_error("seq", vec![int(1), int(5), int(0)], "badarg");
}

#[test]
fn seq_3_negative_and_backward() {
    // seq(1, 0, -1) -> [1, 0].
    assert_value(
        "seq",
        vec![int(1), int(0), int(-1)],
        list(vec![int(1), int(0)]),
    );
    // seq(0, 0, -1) -> [0].
    assert_value("seq", vec![int(0), int(0), int(-1)], list(vec![int(0)]));
    // seq(10, 1, -3) -> [10, 7, 4, 1].
    assert_value(
        "seq",
        vec![int(10), int(1), int(-3)],
        list(vec![int(10), int(7), int(4), int(1)]),
    );
    // seq(-5, -1, 2) -> [-5, -3, -1].
    assert_value(
        "seq",
        vec![int(-5), int(-1), int(2)],
        list(vec![int(-5), int(-3), int(-1)]),
    );
}

#[test]
fn seq_3_empty_and_singleton_forward() {
    // seq(1, 0, 2) -> []   (forward step, First > Last but First-Inc =< Last).
    assert_value("seq", vec![int(1), int(0), int(2)], Term::nil());
    // seq(1, 1, 2) -> [1].
    assert_value("seq", vec![int(1), int(1), int(2)], list(vec![int(1)]));
    // seq(1, 10, 3) -> [1, 4, 7, 10].
    assert_value(
        "seq",
        vec![int(1), int(10), int(3)],
        list(vec![int(1), int(4), int(7), int(10)]),
    );
}

// ---------------------------------------------------------------------------
// sort/1, usort/1, merge/2, umerge/2 -- numeric `==` tie stability.
// OTP's sort/merge are stable; equal-under-`==` (e.g. 1 vs 1.0) keep input
// order, and usort/umerge keep the FIRST of an equal run.
// ---------------------------------------------------------------------------

#[test]
fn sort_1_keeps_input_order_on_numeric_ties() {
    // sort([1.0, 1]) -> [1.0, 1]; sort([1, 1.0]) -> [1, 1.0].
    assert_value(
        "sort",
        vec![list(vec![Term::from(1.0_f64), int(1)])],
        list(vec![Term::from(1.0_f64), int(1)]),
    );
    assert_value(
        "sort",
        vec![list(vec![int(1), Term::from(1.0_f64)])],
        list(vec![int(1), Term::from(1.0_f64)]),
    );
    // sort([2, 1.0, 1, 2.0]) -> [1.0, 1, 2, 2.0].
    assert_value(
        "sort",
        vec![list(vec![
            int(2),
            Term::from(1.0_f64),
            int(1),
            Term::from(2.0_f64),
        ])],
        list(vec![
            Term::from(1.0_f64),
            int(1),
            int(2),
            Term::from(2.0_f64),
        ]),
    );
}

#[test]
fn usort_1_keeps_first_of_numeric_tie() {
    // usort([1.0, 1]) -> [1.0]; usort([1, 1.0]) -> [1].
    assert_value(
        "usort",
        vec![list(vec![Term::from(1.0_f64), int(1)])],
        list(vec![Term::from(1.0_f64)]),
    );
    assert_value(
        "usort",
        vec![list(vec![int(1), Term::from(1.0_f64)])],
        list(vec![int(1)]),
    );
    // usort([2, 1.0, 1, 2.0]) -> [1.0, 2].
    assert_value(
        "usort",
        vec![list(vec![
            int(2),
            Term::from(1.0_f64),
            int(1),
            Term::from(2.0_f64),
        ])],
        list(vec![Term::from(1.0_f64), int(2)]),
    );
}

#[test]
fn merge_2_prefers_list1_on_tie() {
    // merge([1.0], [1]) -> [1.0, 1]  (List1 element first on a tie).
    assert_value(
        "merge",
        vec![list(vec![Term::from(1.0_f64)]), list(vec![int(1)])],
        list(vec![Term::from(1.0_f64), int(1)]),
    );
    // merge([1,2,2,3], [2,2,4]) -> [1,2,2,2,2,3,4].
    assert_value(
        "merge",
        vec![
            list(vec![int(1), int(2), int(2), int(3)]),
            list(vec![int(2), int(2), int(4)]),
        ],
        list(vec![int(1), int(2), int(2), int(2), int(2), int(3), int(4)]),
    );
}

#[test]
fn umerge_2_dedups_and_keeps_first() {
    // umerge([1.0], [1]) -> [1.0].
    assert_value(
        "umerge",
        vec![list(vec![Term::from(1.0_f64)]), list(vec![int(1)])],
        list(vec![Term::from(1.0_f64)]),
    );
    // umerge([1,2,3], [2,3,4]) -> [1,2,3,4].
    assert_value(
        "umerge",
        vec![
            list(vec![int(1), int(2), int(3)]),
            list(vec![int(2), int(3), int(4)]),
        ],
        list(vec![int(1), int(2), int(3), int(4)]),
    );
}

// ---------------------------------------------------------------------------
// zip/2, zip3/3 -- the OTP 26+ default `fail` mode is function_clause on
// unequal lengths (NOT badarg). The {pad,_}/trim variants (zip/3, zip3/4)
// run OTP's loaded lists.beam and are not in the native registry.
// ---------------------------------------------------------------------------

#[test]
fn zip_2_unequal_length_is_function_clause() {
    // zip([1,2,3], [a,b]) -> function_clause.
    assert_error(
        "zip",
        vec![
            list(vec![int(1), int(2), int(3)]),
            list(vec![atom("a"), atom("b")]),
        ],
        "function_clause",
    );
}

#[test]
fn zip_2_equal_length_pairs() {
    // zip([1,2], [a,b]) -> [{1,a},{2,b}].
    assert_value(
        "zip",
        vec![list(vec![int(1), int(2)]), list(vec![atom("a"), atom("b")])],
        list(vec![
            tuple(vec![int(1), atom("a")]),
            tuple(vec![int(2), atom("b")]),
        ]),
    );
}

#[test]
fn zip3_3_unequal_length_is_function_clause() {
    // zip3([1,2], [a], [x,y]) -> function_clause.
    assert_error(
        "zip3",
        vec![
            list(vec![int(1), int(2)]),
            list(vec![atom("a")]),
            list(vec![atom("x"), atom("y")]),
        ],
        "function_clause",
    );
}

#[test]
fn unzip_non_pair_element_is_function_clause() {
    // unzip([{1,a},{2}]) -> function_clause (the {2} is not a 2-tuple).
    assert_error(
        "unzip",
        vec![list(vec![
            tuple(vec![int(1), atom("a")]),
            tuple(vec![int(2)]),
        ])],
        "function_clause",
    );
}

// ---------------------------------------------------------------------------
// nth/2, nthtail/2 -- out-of-range / bad-index error shapes (all
// function_clause -- there is no badarg clause in OTP's pure-Erlang source).
// ---------------------------------------------------------------------------

#[test]
fn nth_out_of_range_and_bad_index_is_function_clause() {
    // nth(5, [a]) -> function_clause (ran off the end).
    assert_error(
        "nth",
        vec![int(5), list(vec![atom("a")])],
        "function_clause",
    );
    // nth(0, [a]) -> function_clause (N < 1 fails the head guard).
    assert_error(
        "nth",
        vec![int(0), list(vec![atom("a")])],
        "function_clause",
    );
    // nth(2, foo) -> function_clause (non-list).
    assert_error("nth", vec![int(2), atom("foo")], "function_clause");
}

#[test]
fn nthtail_edges_and_out_of_range() {
    // nthtail(0, []) -> [].
    assert_value("nthtail", vec![int(0), Term::nil()], Term::nil());
    // nthtail(2, [a,b]) -> [].
    assert_value(
        "nthtail",
        vec![int(2), list(vec![atom("a"), atom("b")])],
        Term::nil(),
    );
    // nthtail(3, [a,b]) -> function_clause (N > length).
    assert_error(
        "nthtail",
        vec![int(3), list(vec![atom("a"), atom("b")])],
        "function_clause",
    );
    // nthtail(-1, [a,b]) -> function_clause (N < 0).
    assert_error(
        "nthtail",
        vec![int(-1), list(vec![atom("a"), atom("b")])],
        "function_clause",
    );
}

// ---------------------------------------------------------------------------
// flatten/1,2 -- deep flatten + improper-tail function_clause.
// ---------------------------------------------------------------------------

#[test]
fn flatten_deep_and_improper() {
    // flatten([1,[2,[3,[4]]],5]) -> [1,2,3,4,5].
    assert_value(
        "flatten",
        vec![list(vec![
            int(1),
            list(vec![int(2), list(vec![int(3), list(vec![int(4)])])]),
            int(5),
        ])],
        list(vec![int(1), int(2), int(3), int(4), int(5)]),
    );
    // flatten([a|b]) -> function_clause (improper tail).
    assert_error(
        "flatten",
        vec![Term::cons(atom("a"), atom("b"))],
        "function_clause",
    );
}

// ---------------------------------------------------------------------------
// keydelete/3, keyreplace/4, keystore/4, keytake/3 -- invalid-N guard failure.
//
// OTP source: lib/stdlib/src/lists.erl.
// These are pure-Erlang functions with head guards `when is_integer(N), N > 0`
// (and for keyreplace/keystore also `is_tuple(New)`). When the guard fails,
// no clause matches -> error:function_clause, NOT badarg.
//
// keydelete:  `keydelete(K, N, L) when is_integer(N), N > 0`   OTP line 1393.
// keyreplace: `keyreplace(K, N, L, New) when is_integer(N), N > 0, is_tuple(New)`
//             OTP line 1423.
// keystore:   `keystore(K, N, L, New) when is_integer(N), N > 0, is_tuple(New)`
//             OTP line 1487.
// keytake:    `keytake(Key, N, L) when is_integer(N), N > 0`   OTP line ~1476.
//
// Contrast with keyfind/3, keysearch/3, keymember/3: those are C BIFs that
// raise badarg on invalid N. Only the pure-Erlang key-mutation functions raise
// function_clause.
//
// Verified against OTP 29.0.5:
//   lists:keydelete(a, 0, [{a,1}])               -> error:function_clause
//   lists:keyreplace(a, 0, [{a,1}], {new})        -> error:function_clause
//   lists:keyreplace(a, 1, [{a,1}], not_a_tuple)  -> error:function_clause
//   lists:keystore(a, 0, [{a,1}], {new})          -> error:function_clause
//   lists:keystore(a, 1, [{a,1}], not_a_tuple)    -> error:function_clause
//   lists:keytake(a, 0, [{a,1}])                  -> error:function_clause
// ---------------------------------------------------------------------------

#[test]
fn keydelete_invalid_n_is_function_clause() {
    // N = 0 fails the `N > 0` guard.
    assert_error(
        "keydelete",
        vec![
            atom("a"),
            int(0),
            list(vec![tuple(vec![atom("a"), int(1)])]),
        ],
        "function_clause",
    );
    // N = -1 fails the `N > 0` guard.
    assert_error(
        "keydelete",
        vec![
            atom("a"),
            int(-1),
            list(vec![tuple(vec![atom("a"), int(1)])]),
        ],
        "function_clause",
    );
    // N is an atom -- fails `is_integer(N)`.
    assert_error(
        "keydelete",
        vec![
            atom("a"),
            atom("bad"),
            list(vec![tuple(vec![atom("a"), int(1)])]),
        ],
        "function_clause",
    );
}

#[test]
fn keyreplace_invalid_n_is_function_clause() {
    let l = list(vec![tuple(vec![atom("a"), int(1)])]);
    let new = tuple(vec![atom("a"), int(99)]);
    // N = 0 fails the `N > 0` guard.
    assert_error(
        "keyreplace",
        vec![atom("a"), int(0), l.clone(), new.clone()],
        "function_clause",
    );
    // N = -1.
    assert_error(
        "keyreplace",
        vec![atom("a"), int(-1), l.clone(), new.clone()],
        "function_clause",
    );
}

#[test]
fn keyreplace_non_tuple_new_is_function_clause() {
    // `keyreplace(K, N, L, New) when ... is_tuple(New)`: if New is not a tuple,
    // the head guard fails -> function_clause (not badarg).
    // Verified OTP 29.0.5: lists:keyreplace(a, 1, [{a,1}], not_a_tuple)
    //   -> error:function_clause.
    let l = list(vec![tuple(vec![atom("a"), int(1)])]);
    assert_error(
        "keyreplace",
        vec![atom("a"), int(1), l, atom("not_a_tuple")],
        "function_clause",
    );
}

#[test]
fn keystore_invalid_n_is_function_clause() {
    let l = list(vec![tuple(vec![atom("a"), int(1)])]);
    let new = tuple(vec![atom("z"), int(99)]);
    // N = 0.
    assert_error(
        "keystore",
        vec![atom("z"), int(0), l.clone(), new.clone()],
        "function_clause",
    );
    // N = -1.
    assert_error(
        "keystore",
        vec![atom("z"), int(-1), l.clone(), new.clone()],
        "function_clause",
    );
}

#[test]
fn keystore_non_tuple_new_is_function_clause() {
    // `keystore(K, N, L, New) when ... is_tuple(New)`: non-tuple New ->
    // function_clause, NOT badarg.
    // Verified OTP 29.0.5: lists:keystore(a, 1, [{a,1}], not_a_tuple)
    //   -> error:function_clause.
    let l = list(vec![tuple(vec![atom("a"), int(1)])]);
    assert_error(
        "keystore",
        vec![atom("a"), int(1), l, atom("not_a_tuple")],
        "function_clause",
    );
}

#[test]
fn keytake_invalid_n_is_function_clause() {
    let l = list(vec![tuple(vec![atom("a"), int(1)])]);
    // N = 0.
    assert_error(
        "keytake",
        vec![atom("a"), int(0), l.clone()],
        "function_clause",
    );
    // N = -1.
    assert_error(
        "keytake",
        vec![atom("a"), int(-1), l.clone()],
        "function_clause",
    );
    // N is an atom.
    assert_error(
        "keytake",
        vec![atom("a"), atom("bad"), l.clone()],
        "function_clause",
    );
}

#[test]
fn key_mutation_bifs_non_list_is_function_clause() {
    // All pure-Erlang key-mutation BIFs raise function_clause (not badarg) when
    // the list argument is not a proper list: their inner recursive helpers
    // (keydelete3/3, keyreplace3/4, keystore2/4, keytake/4) hit no matching
    // clause on a non-cons, non-nil tail, producing function_clause.
    // Verified OTP 29.0.5: all four raise error:function_clause.
    //
    // Contrast with keyfind/keysearch/keymember (C BIFs) which raise badarg.
    let not_list = atom("not_a_list");

    assert_error(
        "keydelete",
        vec![atom("a"), int(1), not_list.clone()],
        "function_clause",
    );
    assert_error(
        "keyreplace",
        vec![
            atom("a"),
            int(1),
            not_list.clone(),
            tuple(vec![atom("a"), int(99)]),
        ],
        "function_clause",
    );
    assert_error(
        "keystore",
        vec![
            atom("a"),
            int(1),
            not_list.clone(),
            tuple(vec![atom("a"), int(99)]),
        ],
        "function_clause",
    );
    assert_error(
        "keytake",
        vec![atom("a"), int(1), not_list.clone()],
        "function_clause",
    );
}
