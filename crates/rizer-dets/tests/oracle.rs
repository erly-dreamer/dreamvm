//! Differential oracle (ADR 0008) for rizer-dets.
//!
//! The probe at `crates/xtask/oracles/dets/probe.erl` walks each
//! committed `.dets` fixture via OTP's `dets:foldl/3`, encodes each
//! object via `term_to_binary/1`, hex-encodes the bytes, sorts
//! lexicographically, and emits the result as
//! `dets_oracle.toml`. This test parses the same fixtures via
//! `rizer_dets::parse`, encodes each decoded object via
//! `rizer_etf::encode_with_prefix`, and asserts the sorted hex
//! sequences match the oracle byte-for-byte. Header metadata
//! (table_type, keypos, no_objects, no_keys) is asserted against
//! the oracle on every fixture.

use rizer_dets::{TableType, parse};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Deserialize)]
struct OracleFile {
    entry: Vec<OracleEntry>,
}

#[derive(Debug, Deserialize)]
struct OracleEntry {
    fixture: String,
    table_type: String,
    keypos: u32,
    no_objects: u32,
    no_keys: u32,
    objects_hex: Vec<String>,
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn load_oracle() -> OracleFile {
    let path = fixtures_dir().join("dets_oracle.toml");
    let text = fs::read_to_string(&path).expect("oracle TOML readable");
    toml::from_str(&text).expect("oracle TOML parseable")
}

fn type_to_str(t: TableType) -> &'static str {
    match t {
        TableType::Set => "set",
        TableType::Bag => "bag",
        TableType::DuplicateBag => "duplicate_bag",
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{:02x}", byte));
    }
    out
}

#[test]
fn oracle_matches_every_fixture() {
    let oracle = load_oracle();
    assert!(
        !oracle.entry.is_empty(),
        "oracle TOML must contain at least one entry"
    );

    // Index by fixture name to surface entries in source order.
    let mut by_name: BTreeMap<&str, &OracleEntry> = BTreeMap::new();
    for e in &oracle.entry {
        by_name.insert(e.fixture.as_str(), e);
    }
    assert_eq!(
        by_name.len(),
        oracle.entry.len(),
        "oracle TOML must not contain duplicate fixture names"
    );

    for entry in &oracle.entry {
        let path = fixtures_dir().join(&entry.fixture);
        let bytes = fs::read(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
        let dets = parse(&bytes).unwrap_or_else(|e| panic!("parsing {}: {e}", entry.fixture));

        let header = dets.header();
        assert_eq!(
            type_to_str(header.table_type),
            entry.table_type,
            "{}: table_type mismatch",
            entry.fixture
        );
        assert_eq!(
            header.keypos, entry.keypos,
            "{}: keypos mismatch",
            entry.fixture
        );
        assert_eq!(
            header.no_objects, entry.no_objects,
            "{}: no_objects mismatch",
            entry.fixture
        );
        assert_eq!(
            header.no_keys, entry.no_keys,
            "{}: no_keys mismatch",
            entry.fixture
        );

        let mut our_hex: Vec<String> = dets
            .objects()
            .map(|res| {
                let obj = res.unwrap_or_else(|e| {
                    panic!("{}: object decode failed: {e}", entry.fixture);
                });
                hex(&rizer_etf::encode_with_prefix(&obj.object))
            })
            .collect();
        our_hex.sort();

        let mut oracle_hex = entry.objects_hex.clone();
        oracle_hex.sort();

        assert_eq!(
            our_hex.len(),
            oracle_hex.len(),
            "{}: object count mismatch (ours={} oracle={})",
            entry.fixture,
            our_hex.len(),
            oracle_hex.len()
        );
        for (i, (ours, theirs)) in our_hex.iter().zip(oracle_hex.iter()).enumerate() {
            assert_eq!(
                ours, theirs,
                "{}: object {} hex mismatch\n  ours:   {ours}\n  oracle: {theirs}",
                entry.fixture, i
            );
        }
    }
}
