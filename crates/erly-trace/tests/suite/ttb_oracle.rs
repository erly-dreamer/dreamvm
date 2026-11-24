//! Differential oracle (ADR 0008 / 0010) for erly-ttb.
//!
//! The probe drives `ttb:format/1` against each fixture session
//! directory and records per-fixture counts. We open the same
//! directory with `erly_trace::ttb::open`, walk `read_merged`, and
//! compare node_count and event_count against the pinned oracle.
//!
//! The oracle currently pins structural counts only. Pinning the
//! full rendered event hex requires a bridge from erly-ttb's
//! `TraceEvent` type to the `{trace, ...}` / `{trace_ts, ...}`
//! tuple shape that `ttb:format/1` emits; building that mapping
//! across all `TraceEventKind` variants is non-trivial and is
//! deferred until a consumer surfaces wanting the dbg-tuple shape
//! directly (see the "hex-comparison oracle upgrade" deferred
//! entry in the scope doc).

use std::fs;
use std::path::PathBuf;

use erly_trace::ttb::{NodeTraceEvent, open};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct OracleFile {
    entry: Vec<OracleEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
enum OracleEntry {
    #[serde(rename = "session")]
    Session {
        fixture: String,
        node_count: u32,
        event_count: u32,
    },
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ttb")
}

fn load_oracle() -> OracleFile {
    let path = fixtures_dir().join("ttb_oracle.toml");
    let text = fs::read_to_string(&path).expect("oracle TOML readable");
    toml::from_str(&text).expect("oracle TOML parseable")
}

#[test]
fn oracle_matches_every_fixture() {
    let oracle = load_oracle();
    assert!(!oracle.entry.is_empty(), "oracle TOML must contain entries");

    for entry in &oracle.entry {
        let OracleEntry::Session {
            fixture,
            node_count,
            event_count,
        } = entry;
        let path = fixtures_dir().join(fixture);
        let session = open(&path).unwrap_or_else(|e| panic!("opening {fixture}: {e}"));
        assert_eq!(
            session.nodes().len() as u32,
            *node_count,
            "{fixture}: node count mismatch"
        );

        let merged: Vec<NodeTraceEvent> = session
            .read_merged()
            .unwrap_or_else(|e| panic!("{fixture}: read_merged: {e}"));
        assert_eq!(
            merged.len() as u32,
            *event_count,
            "{fixture}: event count mismatch (ours={} oracle={})",
            merged.len(),
            event_count
        );
    }
}
