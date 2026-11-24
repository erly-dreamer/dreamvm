//! Real-fixture corpus test.
//!
//! Parses each committed `.appup` and `.relup` source file from the consumer
//! crates, encodes the result via `erly_etf::encode_with_prefix`, and asserts
//! byte-for-byte equality against the ETF blobs committed in the existing
//! fixture files (produced by `cargo xtask gen-appup-fixtures` and
//! `cargo xtask gen-relup-fixtures`).
//!
//! This is the primary correctness gate per the scope doc: the foundation
//! crate must successfully parse what its three consumers' tests produce.

use erly_etf::consult::parse_term;
use erly_etf::encode_with_prefix;
use serde::Deserialize;

// ---------------------------------------------------------------------------
// Fixture file loading helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct FixtureFile {
    entry: Vec<FixtureEntry>,
}

#[derive(Debug, Deserialize)]
struct FixtureEntry {
    description: String,
    etf_hex: String,
}

fn hex_decode(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2), "odd hex string length");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect::<String>()
}

fn load_fixture_file(path: &str) -> Vec<FixtureEntry> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("reading fixture file {path}: {e}; run the appropriate `cargo xtask gen-*-fixtures` command"));
    let file: FixtureFile = toml::from_str(&text).expect("valid TOML in fixture file");
    file.entry
}

/// Workspace-relative path -> absolute path via CARGO_MANIFEST_DIR.
fn fixture_path(workspace_relative: &str) -> String {
    // crates/erly-erl-term is two levels below the workspace root.
    let manifest = env!("CARGO_MANIFEST_DIR");
    format!("{manifest}/../../{workspace_relative}")
}

/// Source path -> absolute path.
fn source_path(workspace_relative: &str) -> String {
    fixture_path(workspace_relative)
}

// ---------------------------------------------------------------------------
// .appup fixtures
// ---------------------------------------------------------------------------

const APPUP_FIXTURE_PATH: &str = "crates/erly-release/tests/fixtures/appup_fixtures.toml";
const APPUP_SOURCE_DIR: &str = "crates/xtask/oracles/appup/src";

/// Maps each appup fixture description to its source file name.
fn appup_source_filename(description: &str) -> String {
    format!("{description}.appup")
}

#[test]
fn appup_sources_parse_and_match_etf_fixtures() {
    let fixture_path_abs = fixture_path(APPUP_FIXTURE_PATH);
    let entries = load_fixture_file(&fixture_path_abs);
    assert!(!entries.is_empty(), "no appup fixture entries");

    let mut failures = 0usize;

    for entry in &entries {
        let src_file = source_path(&format!(
            "{}/{}",
            APPUP_SOURCE_DIR,
            appup_source_filename(&entry.description)
        ));

        let source = match std::fs::read(&src_file) {
            Ok(b) => b,
            Err(e) => {
                eprintln!(
                    "FAIL [{desc}]: cannot read source file {src_file}: {e}",
                    desc = entry.description
                );
                failures += 1;
                continue;
            }
        };

        // Parse: each .appup file has exactly one period-terminated term.
        let term = match parse_term(&source) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("FAIL [{desc}]: parse error: {e}", desc = entry.description);
                failures += 1;
                continue;
            }
        };

        let encoded = encode_with_prefix(&term);
        let expected = hex_decode(&entry.etf_hex);

        if encoded != expected {
            eprintln!(
                "FAIL [{desc}]: encoded bytes differ from oracle ETF\n  got:      {got}\n  expected: {exp}",
                desc = entry.description,
                got = hex_encode(&encoded),
                exp = entry.etf_hex,
            );
            failures += 1;
        }
    }

    assert_eq!(
        failures, 0,
        "{failures} appup fixture(s) failed (see output above)"
    );
}

// ---------------------------------------------------------------------------
// .relup fixtures
// ---------------------------------------------------------------------------

const RELUP_FIXTURE_PATH: &str = "crates/erly-release/tests/fixtures/relup_fixtures.toml";
const RELUP_SOURCE_DIR: &str = "crates/xtask/oracles/relup/src";

fn relup_source_filename(description: &str) -> String {
    format!("{description}.relup")
}

#[test]
fn relup_sources_parse_and_match_etf_fixtures() {
    let fixture_path_abs = fixture_path(RELUP_FIXTURE_PATH);
    let entries = load_fixture_file(&fixture_path_abs);
    assert!(!entries.is_empty(), "no relup fixture entries");

    let mut failures = 0usize;

    for entry in &entries {
        let src_file = source_path(&format!(
            "{}/{}",
            RELUP_SOURCE_DIR,
            relup_source_filename(&entry.description)
        ));

        let source = match std::fs::read(&src_file) {
            Ok(b) => b,
            Err(e) => {
                eprintln!(
                    "FAIL [{desc}]: cannot read source file {src_file}: {e}",
                    desc = entry.description
                );
                failures += 1;
                continue;
            }
        };

        let term = match parse_term(&source) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("FAIL [{desc}]: parse error: {e}", desc = entry.description);
                failures += 1;
                continue;
            }
        };

        let encoded = encode_with_prefix(&term);
        let expected = hex_decode(&entry.etf_hex);

        if encoded != expected {
            eprintln!(
                "FAIL [{desc}]: encoded bytes differ from oracle ETF\n  got:      {got}\n  expected: {exp}",
                desc = entry.description,
                got = hex_encode(&encoded),
                exp = entry.etf_hex,
            );
            failures += 1;
        }
    }

    assert_eq!(
        failures, 0,
        "{failures} relup fixture(s) failed (see output above)"
    );
}
