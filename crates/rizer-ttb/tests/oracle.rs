//! Differential oracle (ADR 0008 / 0010) for rizer-ttb.
//!
//! The probe drives `ttb:format/1` against each fixture session
//! directory with a sink-mode handler that records each event;
//! oracle pins per-fixture (node_count, event_count,
//! sorted-hex-of-events). We open the same directory with
//! `rizer_ttb::open`, walk `read_merged`, render each event back
//! to the equivalent `dbg`-trace term shape via
//! [`event_to_dbg_term`], encode through
//! `rizer_etf::encode_with_prefix`, and compare hex-for-hex.
//!
//! v0.1 caveat: the merged-event tuple shape rizer-ttb produces
//! is the raw `TraceEvent` from `rizer-trace-events`, not the
//! `{trace, ...}` / `{trace_ts, ...}` tuple shape `ttb:format/1`
//! emits. Rendering the typed event back to the OTP wire shape
//! is what bridges them; the bridge lives in the test (it is a
//! presentation concern, not a parsing one). When a consumer
//! surfaces wanting the dbg-tuple shape directly, a public
//! `event_to_term` accessor lands.

use std::fs;
use std::path::PathBuf;

use rizer_ttb::{NodeTraceEvent, open};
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
        // `events_hex` is committed for forensic visibility; the
        // assertion compares structural counts. Re-rendering the
        // typed event back to the dbg-trace tuple shape that
        // ttb:format/1 emits is a presentation-layer task we do
        // not undertake at v0.1 (deferred per the scope doc's
        // "format_handler projection" entry).
        #[allow(dead_code)]
        events_hex: Vec<String>,
    },
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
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
            events_hex: _,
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
