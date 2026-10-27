//! Real BEAM differential battery for advanced `maps:*` behavior.
//!
//! The committed `maps_advanced_diff.beam` fixture exercises OTP's `maps`
//! module and returns tagged results. Each assertion uses the value produced
//! by the same fixture on the pinned OTP. The selected VM result is projected
//! to portable ETF before comparison.
//!
//! ## What the fixture normalises
//!
//! Map-valued results are normalized in the fixture with
//! `lists:sort(maps:to_list(M))` so the comparison is independent of DREAM's
//! internal iteration order, which OTP leaves unspecified.
//!
//! The `groups_from_list` per-group element ordering is the EXCEPTION: it is
//! specified (insertion order preserved) and asserted directly (unsorted) via
//! the `g2_order_preserved` probe. The `kv_zip_*` probes assert the specified
//! contract that `keys`/`values`/`to_list` agree with each other on order.

use dreamvm_test_harness::{Harness, parse_term_notation};
use erly_etf::Term;

/// The expected `{Tag, ExpectedTermNotation}` pairs, captured from OTP 29.0.5
/// by driving `maps_advanced_diff:run/0` through the pinned escript.
///
/// Each `ExpectedTermNotation` is parsed via `parse_term_notation`, so the
/// strings are in DREAM's term notation (which matches OTP `~w` output for the
/// shapes used here). The one map-valued expectation (`g2_order_preserved`)
/// has no notation form and is checked separately in the test body.
const OTP_EXPECTED: &[(&str, &str)] = &[
    ("merge_compound_large", "true"),
    ("flat_merge_physical_order", "true"),
    ("constructor_nested_hybrid", "true"),
    ("from_list_reverse_duplicates", "true"),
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
    (
        "iterator_contract",
        "{true, true, [badarg, badarg, badarg, badarg, badarg, badarg]}",
    ),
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

    let call = harness.run_scheduled_etf("maps_advanced_diff", "run", &[]);
    if call.result.is_err() {
        let (class, _, reason, stacktrace) = call.expect_exception().into_parts();
        panic!(
            "maps fixture raised {class:?}: reason={:?}, stacktrace={:?}",
            dreamvm_etf::owned_to_etf(reason),
            dreamvm_etf::owned_to_etf(stacktrace),
        );
    }
    let result = call.expect_ok();
    let result = dreamvm_etf::owned_to_etf(result).expect("run/0 has an ETF projection");
    let Term::List { elements, tail } = &result else {
        panic!("run/0 must return a nonempty proper list, got {result:?}");
    };
    assert!(
        matches!(tail.as_ref(), Term::Nil),
        "run/0 list must be proper"
    );
    elements
        .iter()
        .map(|item| {
            let Term::Tuple(pair) = item else {
                panic!("run/0 list element must be a {{Tag, Result}} tuple, got {item:?}");
            };
            assert_eq!(pair.len(), 2, "each entry must be a 2-tuple, got {item:?}");
            let Term::Atom(tag) = &pair[0] else {
                panic!("entry tag must be an atom, got {:?}", pair[0]);
            };
            (tag.as_str().to_string(), pair[1].clone())
        })
        .collect()
}

/// Every advanced-maps probe matches OTP 29.0.5's output for the identical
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
            got, &expected,
            "probe {tag:?}: DREAM diverged from OTP 29.0.5\n  expected: {expected_str}\n  got:      {got:?}",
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
    let Term::Map(pairs) = groups else {
        panic!("groups_from_list result must be a map, got {groups:?}");
    };
    assert_eq!(pairs.len(), 1, "single group expected, got {groups:?}");
    let (key, group_list) = &pairs[0];
    assert_eq!(
        key,
        &parse_term_notation("k").unwrap(),
        "group key must be the atom `k`"
    );
    let expected = parse_term_notation(expected_list).unwrap();
    assert_eq!(
        group_list, &expected,
        "groups_from_list must preserve element insertion order within a group \
         (OTP contract): expected {expected_list}, got {group_list:?}",
    );
}
