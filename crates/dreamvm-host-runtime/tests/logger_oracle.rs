//! Differential oracle for `dreamvm_host_runtime::logging` severity behavior.
//!
//! Loads the committed oracle TOML (`tests/oracles/logger_oracle.toml`,
//! captured against the mise-pinned OTP 29.1.2 via `logger:compare_levels/2`)
//! and drives DREAM's `dreamvm_host_runtime::logging::level` severity ordering and
//! `Threshold::allows` gate, asserting they match the OTP shapes.
//!
//! # Why the level API, not (only) a .beam fixture
//!
//! The level severity ordering and the `allow/2` gate decide which `:logger`
//! events render. OTP exposes
//! the ordering publicly as `logger:compare_levels/2`, which is the canonical
//! reference. tests/logger_dispatch.rs already covers the end-to-end `.beam`
//! path (a fixture calling logger:info/2 / logger:error/2 with the gate
//! applied, events reaching the ring buffer); this oracle pins the ordering +
//! gate against OTP so a severity-map or comparison-direction regression is
//! caught directly.

#![cfg(feature = "logging")]

use dreamvm_host_runtime::logging::level::{Level, Threshold};

#[derive(Debug, serde::Deserialize)]
struct LoggerOracleEntry {
    name: String,
    kind: String,
    level: String,
    threshold: String,
    /// For `compare`: "lt" | "eq" | "gt". For `allow`: "true" | "false".
    expected: String,
}

#[derive(Debug, serde::Deserialize)]
struct LoggerOracleProvenance {
    otp_version: String,
    #[allow(dead_code)]
    generated_at: String,
    #[allow(dead_code)]
    xtask_command: String,
}

#[derive(Debug, serde::Deserialize)]
struct LoggerOracleFile {
    provenance: LoggerOracleProvenance,
    entries: Vec<LoggerOracleEntry>,
}

/// Parse a level name to DREAM's `Level`.
fn level(name: &str) -> Level {
    Level::from_atom_name(name).unwrap_or_else(|| panic!("unknown level {name:?}"))
}

/// Parse a threshold name to DREAM's `Threshold`.
fn threshold(name: &str) -> Threshold {
    Threshold::from_atom_name(name).unwrap_or_else(|| panic!("unknown threshold {name:?}"))
}

/// DREAM's equivalent of OTP `logger:compare_levels(A, B)`: `gt` when A is more
/// severe than B (lower severity int), `lt` when less severe, `eq` when equal.
/// Built from the same `severity_int` the `allow/2` gate uses, so this asserts
/// the ordering the gate relies on matches OTP.
fn compare_levels(a: Level, b: Level) -> &'static str {
    use std::cmp::Ordering;
    match a.severity_int().cmp(&b.severity_int()) {
        Ordering::Less => "gt", // lower int = more severe = gt
        Ordering::Equal => "eq",
        Ordering::Greater => "lt", // higher int = less severe = lt
    }
}

#[test]
fn logger_oracle_passes() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/logger_oracle.toml"
    );
    let text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("read oracle {oracle_path}: {e}"));
    let oracle: LoggerOracleFile =
        toml::from_str(&text).unwrap_or_else(|e| panic!("parse oracle {oracle_path}: {e}"));

    assert_eq!(
        oracle.provenance.otp_version, "29.1.2",
        "oracle provenance otp_version mismatch"
    );

    assert!(
        !oracle.entries.is_empty(),
        "logger_oracle.toml has no entries"
    );

    let mut dispatched = 0usize;
    for entry in &oracle.entries {
        match entry.kind.as_str() {
            "compare" => {
                // For compare entries the `threshold` field names the level B.
                let got = compare_levels(level(&entry.level), level(&entry.threshold));
                assert_eq!(
                    got, entry.expected,
                    "logger oracle compare mismatch on {:?}: DREAM compare({},{})={got}, OTP={}",
                    entry.name, entry.level, entry.threshold, entry.expected
                );
            }
            "allow" => {
                let got = threshold(&entry.threshold).allows(level(&entry.level));
                let want = match entry.expected.as_str() {
                    "true" => true,
                    "false" => false,
                    other => panic!(
                        "oracle entry {:?} has allow expectation {other:?}, not true or false",
                        entry.name
                    ),
                };
                assert_eq!(
                    got, want,
                    "logger oracle allow mismatch on {:?}: DREAM allows({} at {})={got}, OTP={}",
                    entry.name, entry.level, entry.threshold, entry.expected
                );
            }
            other => panic!("oracle entry {:?} has unknown kind {other:?}", entry.name),
        }
        dispatched += 1;
    }

    assert_eq!(
        dispatched,
        oracle.entries.len(),
        "every logger_oracle.toml entry must be verified"
    );

    eprintln!(
        "logger_oracle_passes: {} entries verified against OTP {}",
        oracle.entries.len(),
        oracle.provenance.otp_version
    );
}
