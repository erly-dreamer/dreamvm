//! Real BEAM differential battery for advanced `maps:*` behavior.
//!
//! The committed `maps_advanced_diff.beam` fixture exercises OTP's `maps`
//! module and returns tagged results. Each assertion uses the value produced
//! by the same fixture on the pinned OTP.

use std::sync::Arc;

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::beam_ops::{BeamExecResult, execute_beam_mfa};
use dreamvm_core_heap::etf_wire::{EtfEncodeOpts, VmIdentity, encode_etf_v131};
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use dreamvm_test_harness::parse_term_notation;
use erly_etf::Term;

const OTP_EXPECTED: &[(&str, &str)] = &[
    ("merge_compound_large", "true"),
    ("flat_merge_physical_order", "true"),
    ("constructor_nested_hybrid", "true"),
    ("from_list_reverse_duplicates", "true"),
    ("g2_even_odd", "[{0, [2, 4, 6]}, {1, [1, 3, 5, 7]}]"),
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
    ("merge_with_big_small_k5", "{50, 500}"),
    ("intersect_with_big_small_k5", "{50, 500}"),
    ("intersect_with_small_big_k5", "{500, 50}"),
    ("with_none", "[]"),
];

fn run_battery() -> Vec<(String, Term)> {
    let _ = dreamvm_bif_maps::core_bif_link_anchor()
        + dreamvm_bif_lists::core_bif_link_anchor()
        + dreamvm_bif_erlang::core_bif_link_anchor();

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    for baseline in ["otp/erlang", "otp/lists", "otp/maps", "otp/ets"] {
        let bytes = dreamvm_test_fixtures::fixture_bytes(baseline);
        cs.register_module(
            load_beam_module(bytes, &atoms)
                .unwrap_or_else(|e| panic!("{baseline}.beam must load: {e:?}")),
        );
    }
    let fixture_bytes = dreamvm_test_fixtures::fixture_bytes("maps_advanced_diff");
    cs.register_module(
        load_beam_module(fixture_bytes, &atoms).expect("maps_advanced_diff fixture must load"),
    );

    let cs = Arc::new(cs);
    let exec = execute_beam_mfa(&cs, &atoms, "maps_advanced_diff", "run", &[], 200_000, 0)
        .expect("maps_advanced_diff:run/0 exported");
    let BeamExecResult::Ok { actor, value } = exec else {
        panic!("maps_advanced_diff:run/0 failed: {exec:?}");
    };

    let nodes = NodeIdentityTable::new();
    let local_id = VmIdentity::new(&atoms, "nonode@nohost", 0);
    let etf_bytes = actor
        .exec
        .heap
        .with_turn_read(value, |read, _| {
            encode_etf_v131(
                read,
                value,
                &atoms,
                &nodes,
                &local_id,
                EtfEncodeOpts::default(),
            )
            .expect("encode run/0 result to ETF")
        })
        .expect("turn read");
    let result = erly_etf::decode_with_prefix(&etf_bytes).expect("decode ETF");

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

#[test]
fn maps_advanced_diff_matches_otp_29() {
    let battery = run_battery();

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

    assert_single_group(lookup("g2_order_preserved"), "[5, 3, 1, 4, 2]");
    assert_single_group(lookup("g3_order_preserved"), "[10, 6, 2, 8, 4]");
}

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
