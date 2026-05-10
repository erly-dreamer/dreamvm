//! Differential oracle (ADR 0008) for rizer-instrument.
//!
//! Compares rizer-instrument's parsed output against the OTP-driven
//! probe reduction at `tests/fixtures/instrument_oracle.toml`.
//! Counter / size values drift run-to-run for a fixed workload, so
//! the oracle compares structural shape (histogram dimensions,
//! origin / carrier counts, sorted atom sets, unscanned-size for
//! allocations) rather than absolute counter values.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use rizer_instrument::AllocationOrigin;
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
        origin_count: u32,
        unscanned_size: u64,
        block_types: Vec<String>,
    },
    #[serde(rename = "instrument_carriers")]
    Carriers {
        fixture: String,
        histogram_start: u64,
        histogram_width: u32,
        carrier_count: u32,
        allocator_types: Vec<String>,
        block_types: Vec<String>,
    },
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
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
                origin_count: o_origins,
                unscanned_size: o_unscanned,
                block_types: o_block_types,
            } => check_allocations(
                fixture,
                *o_start,
                *o_width,
                *o_origins,
                *o_unscanned,
                o_block_types,
            ),
            OracleEntry::Carriers {
                fixture,
                histogram_start: o_start,
                histogram_width: o_width,
                carrier_count: o_count,
                allocator_types: o_alloc_types,
                block_types: o_block_types,
            } => check_carriers(
                fixture,
                *o_start,
                *o_width,
                *o_count,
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
    o_origins: u32,
    o_unscanned: u64,
    o_block_types: &[String],
) {
    let bytes = fs::read(fixture_path(fixture)).expect("fixture readable");
    let allocs = rizer_instrument::parse_allocations_bytes(&bytes)
        .unwrap_or_else(|e| panic!("parsing {fixture}: {e}"));

    assert_eq!(
        allocs.histogram_start(),
        o_start,
        "{fixture}: histogram_start mismatch"
    );

    let our_width = first_histogram_width(&allocs);
    assert_eq!(
        our_width, o_width,
        "{fixture}: histogram_width mismatch (ours={our_width} oracle={o_width})"
    );

    assert_eq!(
        allocs.origins().len() as u32,
        o_origins,
        "{fixture}: origin_count mismatch"
    );

    assert_eq!(
        allocs.unscanned_size(),
        o_unscanned,
        "{fixture}: unscanned_size mismatch"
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

    // Sanity: every origin in the default-flag fixtures is the
    // Named (atom) variant.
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
    o_count: u32,
    o_alloc_types: &[String],
    o_block_types: &[String],
) {
    let bytes = fs::read(fixture_path(fixture)).expect("fixture readable");
    let carriers = rizer_instrument::parse_carriers_bytes(&bytes)
        .unwrap_or_else(|e| panic!("parsing {fixture}: {e}"));

    assert_eq!(
        carriers.histogram_start(),
        o_start,
        "{fixture}: histogram_start mismatch"
    );

    let our_width = carriers
        .carriers()
        .first()
        .map(|c| c.free_blocks.len() as u32)
        .unwrap_or(0);
    assert_eq!(
        our_width, o_width,
        "{fixture}: histogram_width mismatch (ours={our_width} oracle={o_width})"
    );

    assert_eq!(
        carriers.carriers().len() as u32,
        o_count,
        "{fixture}: carrier_count mismatch"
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

    // Sanity: every free_blocks tuple has the same width.
    for c in carriers.carriers() {
        assert_eq!(
            c.free_blocks.len() as u32,
            o_width,
            "{fixture}: carrier {:?} has free_blocks of unexpected width",
            c.allocator_type
        );
    }
}

fn first_histogram_width(allocs: &rizer_instrument::Allocations) -> u32 {
    for origin in allocs.origins() {
        if let Some(first) = origin.types.first() {
            return first.buckets.len() as u32;
        }
    }
    0
}
