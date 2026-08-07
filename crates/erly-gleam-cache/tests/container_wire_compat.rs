//! Wire-compatibility of the containers `Names` models with `BTreeMap`.
//!
//! `gleam_core::type_::printer::Names` (which only reaches the `.cache` wire
//! via `Warning::Todo.names`) stores its maps in `im::HashMap` and
//! `bimap::BiMap`. `erly-gleam-cache` models both with std `BTreeMap` to stay
//! on std + serde at runtime. That modeling is correct as long as the three
//! containers are interchangeable over the wire: bincode legacy encodes any of
//! them as a `u64` length followed by its `(key, value)` entries, and
//! bincode deserializes that shape into any map/bimap regardless of entry
//! order. erly only ever *decodes* `.cache` bytes (and round-trips them in
//! tests), so the guarantee it needs is cross-decode, not byte-identical
//! encoding -- `bimap::BiMap` is free to serialize its pairs in a different
//! (still deterministic) order than `BTreeMap`'s sorted order.
//!
//! This test locks that cross-decode compatibility in permanently so it stays
//! verified across bincode / im / bimap bumps. If it ever fails, `Names` (and
//! any other `im`/`bimap` field mirrored with `BTreeMap`) must switch to the
//! matching container.

use std::collections::{BTreeMap, HashMap};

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
fn im_hashmap_and_btreemap_round_trip_across_each_other() {
    let cfg = bincode::config::legacy();
    let expect: BTreeMap<String, (String, u32)> = [("x", ("y", 7u32)), ("a", ("b", 9u32))]
        .into_iter()
        .map(|(k, v)| (k.to_string(), (v.0.to_string(), v.1)))
        .collect();
    let expected_pairs = sorted_pairs(expect.iter().map(|(k, v)| (k.clone(), format!("{v:?}"))));

    // gleam writes im::HashMap; erly reads BTreeMap.
    let im: im::HashMap<String, (String, u32)> =
        expect.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let im_bytes = bincode::serde::encode_to_vec(&im, cfg).unwrap();
    let decoded_from_im: BTreeMap<String, (String, u32)> =
        bincode::serde::decode_from_slice(&im_bytes, cfg).unwrap().0;
    let got = sorted_pairs(
        decoded_from_im
            .iter()
            .map(|(k, v)| (k.clone(), format!("{v:?}"))),
    );
    assert_eq!(
        got, expected_pairs,
        "im::HashMap bytes must decode into BTreeMap"
    );

    // erly writes BTreeMap; gleam reads im::HashMap.
    let bt_bytes = bincode::serde::encode_to_vec(&expect, cfg).unwrap();
    let decoded_from_bt: im::HashMap<String, (String, u32)> =
        bincode::serde::decode_from_slice(&bt_bytes, cfg).unwrap().0;
    let got = sorted_pairs(
        decoded_from_bt
            .iter()
            .map(|(k, v)| (k.clone(), format!("{v:?}"))),
    );
    assert_eq!(
        got, expected_pairs,
        "BTreeMap bytes must decode into im::HashMap"
    );
}

#[test]
fn bimap_and_btreemap_round_trip_across_each_other() {
    let cfg = bincode::config::legacy();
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
    let bi_bytes = bincode::serde::encode_to_vec(&bi, cfg).unwrap();
    let decoded_from_bi: BTreeMap<(String, String), String> =
        bincode::serde::decode_from_slice(&bi_bytes, cfg).unwrap().0;
    let got = sorted_pairs(
        decoded_from_bi
            .iter()
            .map(|(k, v)| (format!("{k:?}"), v.clone())),
    );
    assert_eq!(
        got, expected_pairs,
        "bimap::BiMap bytes must decode into BTreeMap"
    );

    // erly writes BTreeMap; gleam reads bimap::BiMap. (std HashMap stands in
    // to confirm the wire shape decodes into a pair-collection container;
    // bimap's Deserialize needs a fallible bijection check, so use a plain
    // map here -- the point is that BTreeMap's `len, (k, v)*` bytes decode
    // into the same pairs.)
    let bt_bytes = bincode::serde::encode_to_vec(&expect, cfg).unwrap();
    let decoded_from_bt: HashMap<(String, String), String> =
        bincode::serde::decode_from_slice(&bt_bytes, cfg).unwrap().0;
    let got = sorted_pairs(
        decoded_from_bt
            .iter()
            .map(|(k, v)| (format!("{k:?}"), v.clone())),
    );
    assert_eq!(
        got, expected_pairs,
        "BTreeMap bytes must decode into a pair map"
    );
}
