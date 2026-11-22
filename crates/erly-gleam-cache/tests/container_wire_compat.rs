//! Wire-compatibility of the containers `Names` models with `BTreeMap`.
//!
//! `gleam_core::type_::printer::Names` (which only reaches the `.cache` wire
//! via `Warning::Todo.names`) stores its maps in `imbl::HashMap` and
//! `bimap::BiMap`. `erly-gleam-cache` models both with std `BTreeMap` to stay
//! on std + serde at runtime. That modeling is correct as long as the three
//! containers cross-decode identically under `bitcode`'s serde bridge:
//! `bitcode` encodes any map via `serialize_map` and decodes it via
//! `deserialize_map` regardless of entry order.
//!
//! This test locks that cross-decode compatibility in permanently so it stays
//! verified across `bitcode` / `imbl` / `bimap` bumps. If it ever fails,
//! `Names` must switch to the matching container.

use std::collections::BTreeMap;

/// Collect a map-like container's entries as a sorted `Vec`, so order
/// differences across containers do not count as inequality.
fn sorted_pairs<K, V>(pairs: impl IntoIterator<Item = (K, V)>) -> Vec<(String, String)>
where
    K: ToString,
    V: ToString,
{
    let mut out: Vec<(String, String)> = pairs
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    out.sort();
    out
}

#[test]
fn imbl_hashmap_and_btreemap_round_trip_across_each_other() {
    let expect: BTreeMap<String, (String, u32)> = [("x", ("y", 7u32)), ("a", ("b", 9u32))]
        .into_iter()
        .map(|(k, v)| (k.to_string(), (v.0.to_string(), v.1)))
        .collect();
    let expected_pairs = sorted_pairs(expect.iter().map(|(k, v)| (k.clone(), format!("{v:?}"))));

    // gleam writes imbl::HashMap; erly reads BTreeMap.
    let im: imbl::HashMap<String, (String, u32)> =
        expect.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let im_bytes = bitcode::serialize(&im).unwrap();
    let decoded_from_im: BTreeMap<String, (String, u32)> = bitcode::deserialize(&im_bytes).unwrap();
    let got = sorted_pairs(
        decoded_from_im
            .iter()
            .map(|(k, v)| (k.clone(), format!("{v:?}"))),
    );
    assert_eq!(
        got, expected_pairs,
        "imbl::HashMap bytes must decode into BTreeMap"
    );

    // erly writes BTreeMap; gleam reads imbl::HashMap.
    let bt_bytes = bitcode::serialize(&expect).unwrap();
    let decoded_from_bt: imbl::HashMap<String, (String, u32)> =
        bitcode::deserialize(&bt_bytes).unwrap();
    let got = sorted_pairs(
        decoded_from_bt
            .iter()
            .map(|(k, v)| (k.clone(), format!("{v:?}"))),
    );
    assert_eq!(
        got, expected_pairs,
        "BTreeMap bytes must decode into imbl::HashMap"
    );
}

#[test]
fn bimap_and_btreemap_round_trip_across_each_other() {
    let expect: BTreeMap<(String, String), String> = [
        (("m".to_string(), "n".to_string()), "o".to_string()),
        (("p".to_string(), "q".to_string()), "r".to_string()),
    ]
    .into_iter()
    .collect();
    let expected_pairs = sorted_pairs(expect.iter().map(|(k, v)| (format!("{k:?}"), v.clone())));

    // gleam writes bimap::BiMap; erly reads BTreeMap.
    let mut bi: bimap::BiMap<(String, String), String> = bimap::BiMap::new();
    for (k, v) in &expect {
        bi.insert(k.clone(), v.clone());
    }
    let bi_bytes = bitcode::serialize(&bi).unwrap();
    let decoded_from_bi: BTreeMap<(String, String), String> =
        bitcode::deserialize(&bi_bytes).unwrap();
    let got = sorted_pairs(
        decoded_from_bi
            .iter()
            .map(|(k, v)| (format!("{k:?}"), v.clone())),
    );
    assert_eq!(
        got, expected_pairs,
        "bimap::BiMap bytes must decode into BTreeMap"
    );

    // erly writes BTreeMap; gleam reads bimap::BiMap.
    let bt_bytes = bitcode::serialize(&expect).unwrap();
    let decoded_from_bt: bimap::BiMap<(String, String), String> =
        bitcode::deserialize(&bt_bytes).unwrap();
    let got = sorted_pairs(
        decoded_from_bt
            .iter()
            .map(|(k, v)| (format!("{k:?}"), v.clone())),
    );
    assert_eq!(
        got, expected_pairs,
        "BTreeMap bytes must decode into bimap::BiMap"
    );
}
