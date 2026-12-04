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
use serde::Deserialize;

// ---------------------------------------------------------------------------
// Oracle loading
// ---------------------------------------------------------------------------

/// The typed oracle schema. Deserialization itself enforces per-row
/// completeness: a missing field, an empty `[[entry]]` table, or a repeated
/// field fails the whole read instead of silently shrinking the corpus.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OracleDocument {
    entry: Vec<OracleEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OracleEntry {
    description: String,
    source: String,
    encoded_hex: String,
}

fn parse_oracle(text: &str) -> Vec<OracleEntry> {
    let doc: OracleDocument = toml::from_str(text).expect("oracle fixture parses as typed TOML");
    doc.entry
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
                    "FAIL [{}]: decode error: {e}\n  source: {:?}\n  oracle hex: {}",
                    entry.description, entry.source, entry.encoded_hex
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
