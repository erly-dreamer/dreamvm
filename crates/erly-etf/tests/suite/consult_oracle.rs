// Differential oracle test for erly-erl-term.
//
// The oracle carries both directions of the parser's contract, distinguished
// by each entry's `outcome` field:
//
//   outcome = "ok"     OTP's erl_parse:parse_term/1 accepted the source.
//                      1. Parse the `source` text with `parse_term`.
//                      2. Encode the result with `erly_etf::encode_with_prefix`.
//                      3. Assert the bytes match the oracle's `encoded_hex`.
//                         Map entries compare structurally instead (decode both
//                         sides), since ETF map key order is non-deterministic.
//
//   outcome = "error"  OTP refused the source. Assert `parse_term` refuses it
//                      too, at the line and column OTP reported.
//
// The second direction is the one this crate has actually been caught failing:
// `{a,}` and `<<1,>>` both parsed for a while, which is the inverse of the
// project's fail-loud posture. Those cases could only be pinned by hand-written
// unit tests until the oracle learned to carry rejections, and hand-written
// expectations do not track OTP drift.
//
// The rejection corpus is deliberately limited to sources where OTP and erly
// blame the same character. Each entry records `otp_error` -- which of
// `parse_term/1`'s three failure paths OTP took (`syntax`, `bad_term`, `scan`)
// -- because that is most of what decides whether the two conventions agree.
// The field was declared per entry in the generator's inputs and checked
// against OTP at generation, so an entry that changed path under a new OTP
// failed regeneration rather than quietly invalidating the assertion below.
// The shapes kept out of the corpus are pinned in `consult_unit_errors.rs`.
//
// The oracle was generated against OTP 29 by the retired xtask selector
// `gen-erl-term-oracle`; its header says how to refresh it.
// See ADR 0008 for the oracle discipline. DO NOT hand-edit the oracle file.

use std::collections::HashMap;

use erly_etf::consult::parse_term;
use erly_etf::{decode_with_prefix, encode_with_prefix};

// ---------------------------------------------------------------------------
// Oracle file loading
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum Expectation {
    /// OTP accepted; the bytes it produced.
    Accepts { encoded_hex: String },
    /// OTP refused, at this position. The `reason` text is recorded in the
    /// fixture for the reader but not asserted: our diagnostics are our own
    /// wording, and pinning OTP's would make an OTP message reword a test
    /// failure here.
    Refuses { line: u32, col: u32 },
}

#[derive(Debug)]
struct OracleEntry {
    description: String,
    source: String,
    expectation: Expectation,
}

fn parse_oracle(text: &str) -> Vec<OracleEntry> {
    let mut entries: Vec<OracleEntry> = Vec::new();
    let mut current: Option<HashMap<String, String>> = None;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[[entry]]" {
            if let Some(fields) = current.take() {
                entries.push(fields_to_entry(fields));
            }
            current = Some(HashMap::new());
            continue;
        }
        if let Some(ref mut fields) = current
            && let Some((key, rest)) = line.split_once(" = ")
        {
            fields.insert(key.trim().to_string(), toml_string_value(rest));
        }
    }
    if let Some(fields) = current {
        entries.push(fields_to_entry(fields));
    }
    entries
}

fn fields_to_entry(fields: HashMap<String, String>) -> OracleEntry {
    let get = |key: &str| {
        fields
            .get(key)
            .cloned()
            .unwrap_or_else(|| panic!("oracle entry missing `{key}`: {fields:?}"))
    };
    let number = |key: &str| {
        get(key)
            .parse::<u32>()
            .unwrap_or_else(|e| panic!("oracle `{key}` is not a number: {e}"))
    };
    let description = get("description");
    let expectation = match get("outcome").as_str() {
        "ok" => Expectation::Accepts {
            encoded_hex: get("encoded_hex"),
        },
        "error" => Expectation::Refuses {
            line: number("error_line"),
            col: number("error_col"),
        },
        other => panic!("[{description}] oracle has unknown outcome {other:?}"),
    };
    OracleEntry {
        description,
        source: get("source"),
        expectation,
    }
}

fn toml_string_value(s: &str) -> String {
    let s = s.trim();

    // TOML multi-line literal string: '''...''' (triple single-quotes each side).
    // Used by serde_toml for strings containing single-quotes.
    if s.starts_with("'''") && s.ends_with("'''") && s.len() >= 6 {
        return s[3..s.len() - 3].to_string();
    }
    // TOML literal string: '...' -- no escape processing.
    if s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2 {
        return s[1..s.len() - 1].to_string();
    }

    // TOML basic (double-quoted) string: "..." -- unescape escape sequences.
    let inner = s
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s);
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
// Map-aware structural equality helpers
// ---------------------------------------------------------------------------

/// Returns true if the entry's source contains a map literal.
/// These entries use structural equality rather than byte equality because
/// OTP's ETF encoder may emit map keys in a different order than ours.
fn is_map_entry(source: &str) -> bool {
    source.contains("#{")
}

use erly_etf::Term;

/// Compare two terms for equality, treating maps as order-insensitive sets.
fn terms_equal_map_insensitive(a: &Term, b: &Term) -> bool {
    match (a, b) {
        (Term::Map(pa), Term::Map(pb)) => {
            if pa.len() != pb.len() {
                return false;
            }
            // Check every key in `pa` exists in `pb` with equal value.
            for (ka, va) in pa {
                match pb
                    .iter()
                    .find(|(kb, _)| terms_equal_map_insensitive(ka, kb))
                {
                    Some((_, vb)) => {
                        if !terms_equal_map_insensitive(va, vb) {
                            return false;
                        }
                    }
                    None => return false,
                }
            }
            true
        }
        (Term::Tuple(ea), Term::Tuple(eb)) => {
            ea.len() == eb.len()
                && ea
                    .iter()
                    .zip(eb.iter())
                    .all(|(a, b)| terms_equal_map_insensitive(a, b))
        }
        (
            Term::List {
                elements: ea,
                tail: ta,
            },
            Term::List {
                elements: eb,
                tail: tb,
            },
        ) => {
            ea.len() == eb.len()
                && ea
                    .iter()
                    .zip(eb.iter())
                    .all(|(a, b)| terms_equal_map_insensitive(a, b))
                && terms_equal_map_insensitive(ta.as_ref(), tb.as_ref())
        }
        _ => a == b,
    }
}

// ---------------------------------------------------------------------------
// The actual test
// ---------------------------------------------------------------------------

const ORACLE_TOML: &str = include_str!("../fixtures/erl_term_oracle.toml");

fn oracle() -> Vec<OracleEntry> {
    let entries = parse_oracle(ORACLE_TOML);
    assert!(
        !entries.is_empty(),
        "oracle TOML parsed to zero entries -- check fixture path"
    );
    entries
}

#[test]
fn erl_term_oracle() {
    let entries = oracle();
    let mut failures = 0usize;
    let mut accepted = 0usize;

    for entry in &entries {
        let Expectation::Accepts { encoded_hex } = &entry.expectation else {
            continue;
        };
        accepted += 1;
        let oracle_bytes = hex_decode(encoded_hex);

        // Step 1: parse our source text.
        let source_with_dot = format!("{}.", entry.source);
        let term = match parse_term(source_with_dot.as_bytes()) {
            Ok(t) => t,
            Err(e) => {
                eprintln!(
                    "FAIL [{}]: parse error: {e}\n  source: {:?}",
                    entry.description, entry.source
                );
                failures += 1;
                continue;
            }
        };

        // Step 2: encode the term.
        let encoded = encode_with_prefix(&term);

        if is_map_entry(&entry.source) {
            // Structural equality with map-key-order insensitivity.
            let our_decoded = decode_with_prefix(&encoded);
            let oracle_decoded = decode_with_prefix(&oracle_bytes);
            match (our_decoded, oracle_decoded) {
                (Ok(our), Ok(oracle)) if terms_equal_map_insensitive(&our, &oracle) => {
                    // Structurally equal (with map-order insensitivity).
                }
                (Ok(our), Ok(oracle)) => {
                    eprintln!(
                        "FAIL [{}]: map structural mismatch\n  ours:   {our:?}\n  oracle: {oracle:?}",
                        entry.description
                    );
                    failures += 1;
                }
                (Err(e), _) => {
                    eprintln!(
                        "FAIL [{}]: could not decode our map encoding: {e}",
                        entry.description
                    );
                    failures += 1;
                }
                (_, Err(e)) => {
                    eprintln!(
                        "FAIL [{}]: could not decode oracle bytes: {e}",
                        entry.description
                    );
                    failures += 1;
                }
            }
        } else {
            // Byte-for-byte equality.
            if encoded != oracle_bytes {
                eprintln!(
                    "FAIL [{}]: encoded bytes differ from oracle\n  source:   {:?}\n  expected: {}\n  got:      {}",
                    entry.description,
                    entry.source,
                    encoded_hex,
                    hex_encode(&encoded)
                );
                failures += 1;
            }
        }
    }

    assert!(accepted > 0, "oracle carries no accepted entries");
    assert_eq!(
        failures, 0,
        "{failures} oracle entries failed (see output above)"
    );
}

/// Every source OTP refuses, `parse_term` must refuse -- and point at the
/// same place.
///
/// Accepting input OTP rejects is the failure mode this crate has actually
/// had (`{a,}`, `<<1,>>`), and the position half catches the other shape:
/// an error that fires at a hardcoded location instead of where the input
/// went wrong, which on a multi-line `sys.config` sends the reader to the
/// top of the file.
#[test]
fn erl_term_oracle_rejections() {
    let entries = oracle();
    let mut failures = 0usize;
    let mut rejected = 0usize;

    for entry in &entries {
        let Expectation::Refuses { line, col } = entry.expectation else {
            continue;
        };
        rejected += 1;

        let source_with_dot = format!("{}.", entry.source);
        match parse_term(source_with_dot.as_bytes()) {
            Ok(term) => {
                eprintln!(
                    "FAIL [{}]: we accepted a source OTP rejects\n  source: {:?}\n  parsed: {term:?}",
                    entry.description, entry.source
                );
                failures += 1;
            }
            Err(e) if (e.line, e.col) != (line, col) => {
                eprintln!(
                    "FAIL [{}]: rejected at {}:{}, OTP rejects at {line}:{col}\n  \
                     source: {:?}\n  error:  {e}",
                    entry.description, e.line, e.col, entry.source,
                );
                failures += 1;
            }
            Err(_) => {}
        }
    }

    assert!(
        rejected > 0,
        "oracle carries no rejection entries -- the negative corpus went missing"
    );
    assert_eq!(
        failures, 0,
        "{failures} rejection entries failed (see output above)"
    );
}
