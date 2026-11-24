//! Differential oracle (ADR 0008) for erly-instrument.
//!
//! Compares erly-instrument's parsed output against the OTP-driven
//! probe reduction at `tests/fixtures/instrument_oracle.toml`.
//!
//! Counter / size *values* drift run-to-run (NIF lazy-load, allocator
//! carrier churn between captures), so the oracle:
//!
//! - pins `histogram_start` and `histogram_width` (caller-supplied
//!   to the BIF; deterministic),
//! - asserts every histogram tuple in the fixture has the same
//!   width as the rest (the probe raises on drift),
//! - lower-bounds `origin_count` / `carrier_count` rather than
//!   exact-pinning,
//! - flags `unscanned_seen` as a boolean rather than committing
//!   an absolute byte value,
//! - exact-matches the sorted set of block-type / allocator-type
//!   atoms (stable for a given OTP version).

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use erly_trace::instrument::AllocationOrigin;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct OracleFile {
    entry: Vec<OracleEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
enum OracleEntry {
    #[serde(rename = "instrument_allocations")]
    Allocations {
        fixture: String,
        histogram_start: u64,
        histogram_width: u32,
        origin_count_min: u32,
        unscanned_seen: bool,
        block_types: Vec<String>,
    },
    #[serde(rename = "instrument_carriers")]
    Carriers {
        fixture: String,
        histogram_start: u64,
        histogram_width: u32,
        carrier_count_min: u32,
        allocator_types: Vec<String>,
        block_types: Vec<String>,
    },
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/instrument")
}

fn load_oracle() -> OracleFile {
    let path = fixtures_dir().join("instrument_oracle.toml");
    let text = fs::read_to_string(&path).expect("oracle TOML readable");
    toml::from_str(&text).expect("oracle TOML parseable")
}

fn fixture_path(name: &str) -> PathBuf {
    fixtures_dir().join(name).join("instrument.etf")
}

#[test]
fn oracle_matches_every_fixture() {
    let oracle = load_oracle();
    assert!(!oracle.entry.is_empty(), "oracle must contain entries");

    for entry in &oracle.entry {
        match entry {
            OracleEntry::Allocations {
                fixture,
                histogram_start: o_start,
                histogram_width: o_width,
                origin_count_min: o_origins_min,
                unscanned_seen: o_unscanned_seen,
                block_types: o_block_types,
            } => check_allocations(
                fixture,
                *o_start,
                *o_width,
                *o_origins_min,
                *o_unscanned_seen,
                o_block_types,
            ),
            OracleEntry::Carriers {
                fixture,
                histogram_start: o_start,
                histogram_width: o_width,
                carrier_count_min: o_count_min,
                allocator_types: o_alloc_types,
                block_types: o_block_types,
            } => check_carriers(
                fixture,
                *o_start,
                *o_width,
                *o_count_min,
                o_alloc_types,
                o_block_types,
            ),
        }
    }
}

fn check_allocations(
    fixture: &str,
    o_start: u64,
    o_width: u32,
    o_origins_min: u32,
    o_unscanned_seen: bool,
    o_block_types: &[String],
) {
    let bytes = fs::read(fixture_path(fixture)).expect("fixture readable");
    let allocs = erly_trace::instrument::parse_allocations_bytes(&bytes)
        .unwrap_or_else(|e| panic!("parsing {fixture}: {e}"));

    assert_eq!(
        allocs.histogram_start(),
        o_start,
        "{fixture}: histogram_start mismatch"
    );

    // Assert every histogram tuple has the same width as the
    // oracle declares -- not just the first one we trip over.
    let mut histogram_count = 0;
    for origin in allocs.origins() {
        for t in &origin.types {
            assert_eq!(
                t.buckets.len() as u32,
                o_width,
                "{fixture}: origin {:?} block_type {} has buckets.len()={} (expected {o_width})",
                origin.origin,
                t.block_type.as_str(),
                t.buckets.len(),
            );
            histogram_count += 1;
        }
    }
    assert!(
        histogram_count > 0,
        "{fixture}: no histogram tuples observed"
    );

    assert!(
        allocs.origins().len() as u32 >= o_origins_min,
        "{fixture}: origin_count {} below oracle lower bound {o_origins_min}",
        allocs.origins().len(),
    );

    assert_eq!(
        allocs.unscanned_size() > 0,
        o_unscanned_seen,
        "{fixture}: unscanned_seen mismatch (raw={})",
        allocs.unscanned_size(),
    );

    let our_block_types: BTreeSet<String> = allocs
        .origins()
        .iter()
        .flat_map(|o| o.types.iter().map(|t| t.block_type.as_str().to_string()))
        .collect();
    let oracle_set: BTreeSet<String> = o_block_types.iter().cloned().collect();
    assert_eq!(
        our_block_types, oracle_set,
        "{fixture}: block_types mismatch"
    );

    // Default-flag fixtures only produce Named (atom) origins.
    for origin in allocs.origins() {
        assert!(
            matches!(origin.origin, AllocationOrigin::Named(_)),
            "{fixture}: expected Named origin under default flags, got {:?}",
            origin.origin
        );
    }
}

fn check_carriers(
    fixture: &str,
    o_start: u64,
    o_width: u32,
    o_count_min: u32,
    o_alloc_types: &[String],
    o_block_types: &[String],
) {
    let bytes = fs::read(fixture_path(fixture)).expect("fixture readable");
    let carriers = erly_trace::instrument::parse_carriers_bytes(&bytes)
        .unwrap_or_else(|e| panic!("parsing {fixture}: {e}"));

    assert_eq!(
        carriers.histogram_start(),
        o_start,
        "{fixture}: histogram_start mismatch"
    );

    // Assert every free_blocks tuple has the same width.
    for c in carriers.carriers() {
        assert_eq!(
            c.free_blocks.len() as u32,
            o_width,
            "{fixture}: carrier {:?} free_blocks.len()={} (expected {o_width})",
            c.allocator_type.as_str(),
            c.free_blocks.len(),
        );
    }

    assert!(
        carriers.carriers().len() as u32 >= o_count_min,
        "{fixture}: carrier_count {} below oracle lower bound {o_count_min}",
        carriers.carriers().len(),
    );

    let our_alloc_types: BTreeSet<String> = carriers
        .carriers()
        .iter()
        .map(|c| c.allocator_type.as_str().to_string())
        .collect();
    let oracle_alloc_set: BTreeSet<String> = o_alloc_types.iter().cloned().collect();
    assert_eq!(
        our_alloc_types, oracle_alloc_set,
        "{fixture}: allocator_types mismatch"
    );

    let our_block_types: BTreeSet<String> = carriers
        .carriers()
        .iter()
        .flat_map(|c| {
            c.allocations
                .iter()
                .map(|a| a.block_type.as_str().to_string())
        })
        .collect();
    let oracle_block_set: BTreeSet<String> = o_block_types.iter().cloned().collect();
    assert_eq!(
        our_block_types, oracle_block_set,
        "{fixture}: block_types mismatch"
    );
}
