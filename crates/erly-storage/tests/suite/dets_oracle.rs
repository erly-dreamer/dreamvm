//! Differential oracle (ADR 0008) for erly-dets.
//!
//! The probe at `crates/xtask/oracles/dets/probe.erl` walks each
//! committed `.dets` fixture via OTP's `dets:foldl/3`, encodes each
//! object via `term_to_binary/1`, hex-encodes the bytes, sorts
//! lexicographically, and emits the result as
//! `dets_oracle.toml`. This test parses the same fixtures via
//! `erly_storage::dets::parse`, encodes each decoded object via
//! `erly_etf::encode_with_prefix`, and asserts the sorted hex
//! sequences match the oracle byte-for-byte. All 17 documented
//! header fields are asserted against the oracle on every fixture.

use erly_storage::dets::{ClosedStatus, HashMethod, TableType, parse};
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
    freelist_pos: u32,
    cookie: u32,
    closed_properly: u32,
    version: u32,
    m: u32,
    next: u32,
    min_no_slots: u32,
    max_no_slots: u32,
    hash_method: u32,
    n: u32,
    buddy_counters: String,
    md5: String,
    fl_base: u32,
    objects_hex: Vec<String>,
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dets")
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

fn hash_method_to_code(h: HashMethod) -> u32 {
    match h {
        HashMethod::Phash => 0,
        HashMethod::Phash2 => 1,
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
        // --- All 17 documented header fields ---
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
        assert_eq!(
            header.freelist_pos, entry.freelist_pos,
            "{}: freelist_pos mismatch",
            entry.fixture
        );
        assert_eq!(
            header.cookie, entry.cookie,
            "{}: cookie mismatch",
            entry.fixture
        );
        let closed_code = match header.closed_properly {
            ClosedStatus::ClosedProperly => 1u32,
            ClosedStatus::NotProperlyClosed => 0u32,
        };
        assert_eq!(
            closed_code, entry.closed_properly,
            "{}: closed_properly mismatch",
            entry.fixture
        );
        assert_eq!(
            header.version, entry.version,
            "{}: version mismatch",
            entry.fixture
        );
        assert_eq!(header.m, entry.m, "{}: m mismatch", entry.fixture);
        assert_eq!(header.next, entry.next, "{}: next mismatch", entry.fixture);
        assert_eq!(
            header.min_no_slots, entry.min_no_slots,
            "{}: min_no_slots mismatch",
            entry.fixture
        );
        assert_eq!(
            header.max_no_slots, entry.max_no_slots,
            "{}: max_no_slots mismatch",
            entry.fixture
        );
        assert_eq!(
            hash_method_to_code(header.hash_method),
            entry.hash_method,
            "{}: hash_method mismatch",
            entry.fixture
        );
        assert_eq!(header.n, entry.n, "{}: n mismatch", entry.fixture);
        // buddy_counters: encode each u32 as 4 big-endian bytes, then hex the whole block.
        let buddy_bytes: Vec<u8> = header
            .buddy_counters
            .iter()
            .flat_map(|v| v.to_be_bytes())
            .collect();
        assert_eq!(
            hex(&buddy_bytes),
            entry.buddy_counters,
            "{}: buddy_counters mismatch",
            entry.fixture
        );
        assert_eq!(
            hex(&header.md5),
            entry.md5,
            "{}: md5 mismatch",
            entry.fixture
        );
        assert_eq!(
            header.fl_base, entry.fl_base,
            "{}: fl_base mismatch",
            entry.fixture
        );

        let mut our_hex: Vec<String> = dets
            .objects()
            .map(|res| {
                let obj = res.unwrap_or_else(|e| {
                    panic!("{}: object decode failed: {e}", entry.fixture);
                });
                hex(&erly_etf::encode_with_prefix(obj.object()))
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
