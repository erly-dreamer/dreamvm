//! Differential oracle (ADR 0008) for erly-disk-log.
//!
//! The probe drives `disk_log:chunk/2` over committed fixtures and
//! emits each entry's `term_to_binary/1` as a hex string. We round-
//! trip the parsed `Term` back through `erly_etf::encode_with_prefix`
//! and compare hex-for-hex. Two byte-identity guarantees underwrite
//! this:
//!
//! 1. erly-disk-log decoded the same payload bytes that OTP's
//!    `disk_log:chunk/2` did (via `erly_etf::decode_with_prefix`).
//! 2. erly-etf's encoder matches OTP's `term_to_binary/1` byte-for-
//!    byte for canonical shapes, validated by ADR 0008's etf oracle.
//!
//! A divergence here therefore signals either a disk_log framing bug
//! or an etf decode/encode asymmetry; both are in scope for this
//! oracle to catch.

use erly_storage::disk_log::{SegmentStatus, parse_index, parse_segment, parse_size};
use serde::Deserialize;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Deserialize)]
struct OracleFile {
    entry: Vec<OracleEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind")]
enum OracleEntry {
    #[serde(rename = "log")]
    Log {
        fixture: String,
        status: String,
        entry_count: u32,
        entries_hex: Vec<String>,
    },
    #[serde(rename = "idx")]
    Idx {
        fixture: String,
        version: u8,
        cur_file: u32,
        file_counters: Vec<u64>,
    },
    #[serde(rename = "siz")]
    Siz {
        fixture: String,
        version: u8,
        max_size: u64,
        max_files: u32,
    },
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/disk_log")
}

fn load_oracle() -> OracleFile {
    let path = fixtures_dir().join("disk_log_oracle.toml");
    let text = fs::read_to_string(&path).expect("oracle TOML readable");
    toml::from_str(&text).expect("oracle TOML parseable")
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{:02x}", byte));
    }
    out
}

fn status_to_str(s: SegmentStatus) -> &'static str {
    match s {
        SegmentStatus::Closed => "closed",
        SegmentStatus::Opened => "opened",
    }
}

#[test]
fn oracle_matches_every_fixture() {
    let oracle = load_oracle();
    assert!(!oracle.entry.is_empty(), "oracle TOML must contain entries");

    for entry in &oracle.entry {
        match entry {
            OracleEntry::Log {
                fixture,
                status,
                entry_count,
                entries_hex,
            } => {
                let path = fixtures_dir().join(fixture);
                let bytes =
                    fs::read(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
                let seg =
                    parse_segment(&bytes).unwrap_or_else(|e| panic!("parsing {fixture}: {e}"));
                assert_eq!(
                    status_to_str(seg.header().status),
                    status,
                    "{fixture}: status mismatch"
                );

                let mut our_hex: Vec<String> = seg
                    .entries()
                    .map(|res| {
                        let entry =
                            res.unwrap_or_else(|e| panic!("{fixture}: entry decode failed: {e}"));
                        hex(&erly_etf::encode_with_prefix(&entry.term))
                    })
                    .collect();
                our_hex.sort();

                let mut oracle_hex = entries_hex.clone();
                oracle_hex.sort();

                assert_eq!(
                    our_hex.len() as u32,
                    *entry_count,
                    "{fixture}: entry count mismatch"
                );
                assert_eq!(our_hex.len(), oracle_hex.len(), "{fixture}: count mismatch");
                for (i, (ours, theirs)) in our_hex.iter().zip(oracle_hex.iter()).enumerate() {
                    assert_eq!(
                        ours, theirs,
                        "{fixture}: entry {i} hex mismatch\n  ours:   {ours}\n  oracle: {theirs}"
                    );
                }
            }
            OracleEntry::Idx {
                fixture,
                version,
                cur_file,
                file_counters,
            } => {
                let path = fixtures_dir().join(fixture);
                let bytes =
                    fs::read(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
                let idx = parse_index(&bytes).unwrap_or_else(|e| panic!("parsing {fixture}: {e}"));
                assert_eq!(idx.version, *version, "{fixture}: idx version mismatch");
                assert_eq!(idx.cur_file, *cur_file, "{fixture}: cur_file mismatch");
                assert_eq!(
                    idx.file_counters, *file_counters,
                    "{fixture}: file_counters mismatch"
                );
            }
            OracleEntry::Siz {
                fixture,
                version,
                max_size,
                max_files,
            } => {
                let path = fixtures_dir().join(fixture);
                let bytes =
                    fs::read(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
                let siz = parse_size(&bytes).unwrap_or_else(|e| panic!("parsing {fixture}: {e}"));
                assert_eq!(siz.version, *version, "{fixture}: siz version mismatch");
                assert_eq!(siz.max_size, *max_size, "{fixture}: max_size mismatch");
                assert_eq!(siz.max_files, *max_files, "{fixture}: max_files mismatch");
            }
        }
    }
}
