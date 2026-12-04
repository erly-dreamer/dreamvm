// Differential oracle test for erly-etf.
//
// For each entry in `tests/fixtures/etf_oracle.toml`:
//   1. Decode the oracle's `encoded_hex` bytes with `decode_with_prefix`.
//   2. Re-encode the resulting `Term` with `encode_with_prefix`.
//   3. Assert that the re-encoded bytes match the oracle's bytes exactly.
//
// This is a "decode + re-encode == OTP" test. It proves that our decoder
// and encoder together agree with OTP's `term_to_binary/1` byte-for-byte
// for the curated input set.
//
// The oracle was generated against OTP 29 by the retired xtask selector
// `gen-etf-oracle`; its header says how to refresh it.
// See ADR 0008 for the oracle discipline. DO NOT hand-edit the oracle file.

use erly_etf::{decode_with_prefix, encode_with_prefix};

// ---------------------------------------------------------------------------
// Minimal inline TOML parser for the oracle file schema.
//
// Avoids adding a `toml` dev-dep to erly-etf. The oracle file format is
// simple enough for a hand-rolled parser:
//
//   [[entry]]
//   description  = "..."
//   source       = "..."
//   encoded_hex  = "..."
//
// We extract these three fields per block and return a Vec of OracleEntry.
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct OracleEntry {
    description: String,
    #[allow(dead_code)]
    source: String,
    encoded_hex: String,
}

fn parse_oracle(text: &str) -> Vec<OracleEntry> {
    fn flush(
        entries: &mut Vec<OracleEntry>,
        description: &mut Option<String>,
        source: &mut Option<String>,
        encoded_hex: &mut Option<String>,
    ) {
        match (description.take(), source.take(), encoded_hex.take()) {
            (Some(d), Some(s), Some(e)) => entries.push(OracleEntry {
                description: d,
                source: s,
                encoded_hex: e,
            }),
            // A partially-filled row would silently shrink the corpus;
            // the committed fixture must parse completely.
            (None, None, None) => {}
            _ => panic!("incomplete [[entry]] row in the ETF oracle"),
        }
    }

    let mut entries: Vec<OracleEntry> = Vec::new();
    let mut description: Option<String> = None;
    let mut source: Option<String> = None;
    let mut encoded_hex: Option<String> = None;

    for line in text.lines() {
        let line = line.trim();
        // Skip comment lines and blank lines.
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[[entry]]" {
            // Flush the previous entry; all fields must be present.
            flush(
                &mut entries,
                &mut description,
                &mut source,
                &mut encoded_hex,
            );
            continue;
        }
        if let Some(rest) = line.strip_prefix("description = ") {
            description = Some(toml_string_value(rest));
        } else if let Some(rest) = line.strip_prefix("source = ") {
            source = Some(toml_string_value(rest));
        } else if let Some(rest) = line.strip_prefix("encoded_hex = ") {
            encoded_hex = Some(toml_string_value(rest));
        }
    }
    // Flush the last entry.
    flush(
        &mut entries,
        &mut description,
        &mut source,
        &mut encoded_hex,
    );
    entries
}

/// Extract the bare string value from a TOML `"..."` literal, handling basic
/// escape sequences that appear in practice (`\\`, `\n`, `\t`, `\"`).
fn toml_string_value(s: &str) -> String {
    let s = s.trim();
    // Strip surrounding quotes.
    let inner = s
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s);
    // Unescape.
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn hex_decode(hex: &str) -> Vec<u8> {
    assert!(
        hex.len().is_multiple_of(2),
        "hex string has odd length: {hex:?}"
    );
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect::<String>()
}

// ---------------------------------------------------------------------------
// The actual test
// ---------------------------------------------------------------------------

const ORACLE_TOML: &str = include_str!("../fixtures/etf_oracle.toml");

#[test]
fn etf_oracle_roundtrip() {
    let entries = parse_oracle(ORACLE_TOML);
    assert!(
        !entries.is_empty(),
        "oracle TOML parsed to zero entries -- check fixture path"
    );

    let mut failures = 0usize;
    for entry in &entries {
        let oracle_bytes = hex_decode(&entry.encoded_hex);

        // Step 1: decode the oracle bytes.
        let term = match decode_with_prefix(&oracle_bytes) {
            Ok(t) => t,
            Err(e) => {
                eprintln!(
                    "FAIL [{}]: decode error: {e}\n  oracle hex: {}",
                    entry.description, entry.encoded_hex
                );
                failures += 1;
                continue;
            }
        };

        // Step 2: re-encode the decoded term.
        let reencoded = encode_with_prefix(&term);

        // Step 3: assert byte-for-byte equality with the oracle.
        if reencoded != oracle_bytes {
            eprintln!(
                "FAIL [{}]: re-encoded bytes differ from oracle\n  expected: {}\n  got:      {}",
                entry.description,
                entry.encoded_hex,
                hex_encode(&reencoded)
            );
            failures += 1;
        }
    }

    assert_eq!(
        failures, 0,
        "{failures} oracle entries failed (see output above)"
    );
}
