//! Differential battery for advanced `maps:*` functions vs OTP 29.0.1.
//!
//! This is an end-to-end fixture test: it loads the OTP `maps.beam` (preloaded
//! by the harness) plus the `maps_advanced_diff` fixture and runs
//! `maps_advanced_diff:run/0`, which exercises the advanced maps surface and
//! returns a proplist of `{Tag, Result}` pairs. Each tag's result is compared
//! against the value OTP 29.0.1 produces for the identical expression (captured
//! by driving the same `run/0` through `mise exec erlang -- escript`).
//!
//! Why a fixture and not unit tests: `groups_from_list/2,3`, `intersect/2`,
//! `filter/2`, `filtermap/2`, `map/2`, `fold/3`, `foreach/2`, `with/2`, and
//! `without/2` are NOT native DREAM BIFs -- they run through the OTP `maps.beam`
//! user-module body via the `erts_internal:map_next/3` iterator protocol. The
//! only way to differential-test them is to execute the real bytecode. The
//! native surface (`intersect_with/3`, `merge_with/3`, `update_with/3,4`,
//! `keys`/`values`/`to_list`, `iterator/2`) is driven through the same path so
//! the whole advanced surface is pinned in one battery.
//!
//! ## What the fixture normalises
//!
//! Map-valued results are normalised in the fixture with
//! `lists:sort(maps:to_list(M))` so the comparison is independent of DREAM's
//! (always-sorted) vs OTP's (hash-order, for >32-key maps) internal iteration
//! order -- a difference OTP explicitly leaves unspecified.
//!
//! The `groups_from_list` per-group element ordering is the EXCEPTION: it is
//! specified (insertion order preserved) and asserted directly (unsorted) via
//! the `g2_order_preserved` probe. The `kv_zip_*` probes assert the specified
//! contract that `keys`/`values`/`to_list` agree with each other on order.

use dreamvm_term::{ReprView, Term};
use dreamvm_test_harness::{Harness, parse_term_notation};

/// The expected `{Tag, ExpectedTermNotation}` pairs, captured from OTP 29.0.1
/// by driving `maps_advanced_diff:run/0` through the pinned escript.
///
/// Each `ExpectedTermNotation` is parsed via `parse_term_notation`, so the
/// strings are in DREAM's term notation (which matches OTP `~w` output for the
/// shapes used here). The one map-valued expectation (`g2_order_preserved`)
/// has no notation form and is checked separately in the test body.
const OTP_EXPECTED: &[(&str, &str)] = &[
    ("g2_even_odd", "[{0, [2, 4, 6]}, {1, [1, 3, 5, 7]}]"),
    // g2_order_preserved handled separately (map literal, no notation form).
    ("g3_squares", "[{0, [4, 16]}, {1, [1, 9, 25]}]"),
    ("from_keys", "[{a, 0}, {b, 0}, {c, 0}]"),
    ("intersect", "[{2, 200}, {3, 300}]"),
    ("intersect_with", "[{2, {20, 200}}, {3, {30, 300}}]"),
    (
        "merge_with",
        "[{1, 10}, {2, {20, 200}}, {3, {30, 300}}, {4, 400}]",
    ),
    ("update_with_3", "[{1, 10}, {2, 21}, {3, 30}]"),
    (
        "update_with_4_absent",
        "[{1, 10}, {2, 20}, {3, 30}, {9, 99}]",
    ),
    ("filter", "[{2, 20}, {3, 30}]"),
    ("filtermap", "[{2, 40}, {3, 60}]"),
    ("map", "[{1, 11}, {2, 21}, {3, 31}]"),
    ("fold_keys", "[1, 2, 3]"),
    ("foreach", "ok"),
    ("with", "[{1, 10}, {3, 30}]"),
    ("without", "[{1, 10}, {3, 30}]"),
    ("take", "{20, [{1, 10}, {3, 30}]}"),
    ("kv_zip_small", "true"),
    ("kv_zip_large", "true"),
    ("iter_ordered_small", "true"),
    ("iter_ordered_large", "true"),
    ("iter_reversed_small", "true"),
    ("get_badkey", "{badkey, 99}"),
    ("get_badmap", "{badmap, notamap}"),
    ("update_with_3_badkey", "{badkey, 99}"),
    // Combiner arg-order under asymmetric map sizes: V1 from Map1, V2 from
    // Map2, regardless of which map is larger / iterated.
    ("merge_with_big_small_k5", "{50, 500}"),
    ("intersect_with_big_small_k5", "{50, 500}"),
    ("intersect_with_small_big_k5", "{500, 50}"),
    // g3_order_preserved handled separately (map literal, no notation form).
    ("with_none", "[]"),
];

/// Drive `maps_advanced_diff:run/0` and decode its `{Tag, Result}` proplist
/// into a `Vec<(String, Term)>` keyed by the tag atom name.
fn run_battery() -> Vec<(String, Term)> {
    let mut harness = Harness::new();
    harness
        .load_fixture("maps_advanced_diff")
        .expect("maps_advanced_diff fixture must load");

    let result = harness.call("maps_advanced_diff", "run", &[]).expect_ok();

    let mut out = Vec::new();
    let mut cur = result;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                let ReprView::Tuple(pair) = head.view() else {
                    panic!("run/0 list element must be a {{Tag, Result}} tuple, got {head:?}");
                };
                assert_eq!(pair.len(), 2, "each entry must be a 2-tuple, got {head:?}");
                let ReprView::Atom(tag) = pair[0].view() else {
                    panic!("entry tag must be an atom, got {:?}", pair[0]);
                };
                out.push((tag.atom().as_str().to_string(), pair[1].clone()));
                cur = tail.clone();
            }
            other => panic!("run/0 must return a proper list, got {other:?}"),
        }
    }
    out
}

/// Every advanced-maps probe matches OTP 29.0.1's output for the identical
/// expression. A mismatch is a real BEAM-compat divergence.
#[test]
fn maps_advanced_diff_matches_otp_29() {
    let battery = run_battery();

    // Sanity: the fixture must produce exactly the probes we pin. Two extra
    // probes -- g2_order_preserved and g3_order_preserved -- are map literals
    // checked below (no term-notation form), hence +2.
    assert_eq!(
        battery.len(),
        OTP_EXPECTED.len() + 2,
        "probe count drift: fixture returned {} entries, harness pins {}",
        battery.len(),
        OTP_EXPECTED.len() + 2,
    );

    let lookup = |tag: &str| -> &Term {
        battery
            .iter()
            .find(|(t, _)| t == tag)
            .map(|(_, v)| v)
            .unwrap_or_else(|| panic!("probe {tag:?} missing from run/0 output"))
    };

    for (tag, expected_str) in OTP_EXPECTED {
        let got = lookup(tag);
        let expected = parse_term_notation(expected_str).unwrap_or_else(|e| {
            panic!("probe {tag:?}: cannot parse expected {expected_str:?}: {e}")
        });
        assert_eq!(
            *got, expected,
            "probe {tag:?}: DREAM diverged from OTP 29.0.1\n  expected: {expected_str}\n  got:      {got:?}",
        );
    }

    // groups_from_list preserves element order WITHIN each group (the
    // specified, load-bearing contract). Both probes group [5,3,1,4,2] under a
    // single key `k`; the group's list must be in input order, NOT sorted.
    //   g2 (groups_from_list/2): `#{k => [5,3,1,4,2]}`.
    //   g3 (groups_from_list/3, value-fun X*2): `#{k => [10,6,2,8,4]}`.
    assert_single_group(lookup("g2_order_preserved"), "[5, 3, 1, 4, 2]");
    assert_single_group(lookup("g3_order_preserved"), "[10, 6, 2, 8, 4]");
}

/// Assert a `groups_from_list` result is a single-key map `#{k => List}` whose
/// group list (in DREAM order) equals `expected_list` (in OTP order) -- i.e.
/// the per-group element order is preserved, not sorted.
fn assert_single_group(groups: &Term, expected_list: &str) {
    let ReprView::Map(pairs) = groups.view() else {
        panic!("groups_from_list result must be a map, got {groups:?}");
    };
    assert_eq!(pairs.len(), 1, "single group expected, got {groups:?}");
    let (key, group_list) = &pairs[0];
    assert_eq!(
        *key,
        Term::atom(erly_symbols::Atom::from_utf8(b"k").unwrap()),
        "group key must be the atom `k`",
    );
    let expected = parse_term_notation(expected_list).unwrap();
    assert_eq!(
        *group_list, expected,
        "groups_from_list must preserve element insertion order within a group \
         (OTP contract): expected {expected_list}, got {group_list:?}",
    );
}
