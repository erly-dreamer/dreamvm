//! Differential oracle test for erly-io-lib (ADR 0008).
//!
//! For each entry in `tests/fixtures/io_lib_oracle.toml`:
//!   1. Decode `args_etf_hex` into the exact `Term` values OTP rendered.
//!   2. For "format": split the decoded list into the argument slice and run
//!      `erly_etf::io_lib::format_with_node_channels(format, &args, ...)`.
//!      For "format_chardata": run `erly_etf::io_lib::format_chardata` and compare
//!      its flattened chardata term.
//!      For "write": run `erly_etf::io_lib::write_with_node_channels(&term, ...)`.
//!   3. Assert the UTF-8 bytes of text output, or the ETF encoding of flattened
//!      chardata output, equals the committed `output_hex` byte-for-byte.
//!
//! The oracle was generated against real OTP by the retired xtask selector
//! `gen-io-lib-oracle`; its header says how to refresh it. DO NOT hand-edit
//! the fixture. The committed fixture makes the test toolchain-free at run
//! time.
//!
//! This module is gated behind the crate's `io-lib` feature: the default
//! features are `std` alone, so a standalone default build does not compile
//! it (`cargo test -p erly-etf --features io-lib` runs it; a workspace build
//! usually unifies the feature on).

use erly_etf::{Term, decode_with_prefix};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct Oracle {
    entry: Vec<OracleEntry>,
}

#[derive(Debug, Deserialize)]
struct OracleEntry {
    description: String,
    kind: String,
    format: String,
    output_hex: String,
    args_etf_hex: String,
}

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "odd-length hex: {hex:?}");
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid hex"))
        .collect()
}

/// Lossless mismatch rendering: two distinct non-UTF-8 byte sequences
/// must stay distinguishable in the diagnostic.
fn bytes_to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

fn decode_term(hex: &str) -> Term {
    let bytes = hex_to_bytes(hex);
    decode_with_prefix(&bytes).expect("oracle args decode as ETF")
}

/// Flatten a `Term::List` (proper) into its element vector.
fn list_to_args(mut term: Term) -> Vec<Term> {
    match &mut term {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } => {
            assert!(
                matches!(tail.as_ref(), Term::Nil),
                "format args list must be proper"
            );
            std::mem::take(elements)
        }
        other => panic!("format args must decode to a list, got {other:?}"),
    }
}

#[test]
fn io_lib_differential_oracle() {
    let text = include_str!("../fixtures/io_lib_oracle.toml");
    let oracle: Oracle = toml::from_str(text).expect("oracle fixture parses");
    assert!(!oracle.entry.is_empty(), "oracle fixture is empty");

    let mut failures = Vec::new();
    for e in &oracle.entry {
        let want = hex_to_bytes(&e.output_hex);
        let decoded = decode_term(&e.args_etf_hex);

        let got: Vec<u8> = match e.kind.as_str() {
            "format" => {
                let args = list_to_args(decoded);
                match erly_etf::io_lib::format_with_node_channels(&e.format, &args, |node| {
                    assert_eq!(node, "nonode@nohost");
                    Some(0)
                }) {
                    Ok(s) => s.into_bytes(),
                    Err(err) => {
                        failures.push(format!(
                            "{:?}: erly_etf::io_lib::format errored: {err}",
                            e.description
                        ));
                        continue;
                    }
                }
            }
            "format_chardata" => {
                let args = list_to_args(decoded);
                match erly_etf::io_lib::format_chardata(&e.format, &args) {
                    Ok(term) => erly_etf::encode_with_prefix(&term),
                    Err(err) => {
                        failures.push(format!(
                            "{:?}: erly_etf::io_lib::format_chardata errored: {err}",
                            e.description
                        ));
                        continue;
                    }
                }
            }
            "write" => erly_etf::io_lib::write_with_node_channels(&decoded, |node| {
                assert_eq!(node, "nonode@nohost");
                Some(0)
            })
            .expect("oracle identity nodes have an exact runtime channel")
            .into_bytes(),
            other => panic!("unknown oracle kind {other:?} for {:?}", e.description),
        };

        if got != want {
            failures.push(format!(
                "{:?}: mismatch\n  format = {:?}\n  want   = {}\n  got    = {}",
                e.description,
                e.format,
                bytes_to_hex(&want),
                bytes_to_hex(&got),
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "{} oracle mismatch(es):\n{}",
        failures.len(),
        failures.join("\n")
    );
}
