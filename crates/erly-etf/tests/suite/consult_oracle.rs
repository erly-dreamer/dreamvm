// Differential oracle test for the consult parser (`erly_etf::consult`).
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

use erly_etf::consult::parse_term;
use erly_etf::{decode_with_prefix, encode_with_prefix};
use serde::Deserialize;

// ---------------------------------------------------------------------------
// Oracle file loading
// ---------------------------------------------------------------------------

/// The typed oracle schema. Deserialization itself enforces per-row
/// completeness: a missing required field, an empty `[[entry]]` table, or a
/// repeated field fails the whole read instead of shrinking the corpus.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OracleDocument {
    entry: Vec<EntryRow>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryRow {
    description: String,
    source: String,
    outcome: String,
    encoded_hex: Option<String>,
    error_line: Option<u32>,
    error_col: Option<u32>,
    /// Which of `parse_term`'s failure paths OTP took. Recorded for the
    /// reader; asserted present on every `error` row below.
    otp_error: Option<String>,
    /// OTP's message text. Recorded for the reader; asserted present on
    /// every `error` row below (our own wording deliberately differs).
    reason: Option<String>,
}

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
    let doc: OracleDocument = toml::from_str(text).expect("oracle fixture parses as typed TOML");
    doc.entry
        .into_iter()
        .map(|row| {
            let expectation = match row.outcome.as_str() {
                "ok" => Expectation::Accepts {
                    encoded_hex: row.encoded_hex.unwrap_or_else(|| {
                        panic!("[{}] `ok` row missing `encoded_hex`", row.description)
                    }),
                },
                "error" => {
                    let _ = row.otp_error.unwrap_or_else(|| {
                        panic!("[{}] `error` row missing `otp_error`", row.description)
                    });
                    let _ = row.reason.unwrap_or_else(|| {
                        panic!("[{}] `error` row missing `reason`", row.description)
                    });
                    Expectation::Refuses {
                        line: row.error_line.unwrap_or_else(|| {
                            panic!("[{}] `error` row missing `error_line`", row.description)
                        }),
                        col: row.error_col.unwrap_or_else(|| {
                            panic!("[{}] `error` row missing `error_col`", row.description)
                        }),
                    }
                }
                other => panic!("[{}] oracle has unknown outcome {other:?}", row.description),
            };
            OracleEntry {
                description: row.description,
                source: row.source,
                expectation,
            }
        })
        .collect()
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

use erly_etf::Term;

/// Whether a map occurs anywhere in the term: structural comparison
/// applies whenever one does, at the top level or nested.
fn contains_map(term: &Term) -> bool {
    match term {
        Term::Map(_) => true,
        Term::Tuple(elements) => elements.iter().any(contains_map),
        Term::List { elements, tail } => elements.iter().any(contains_map) || contains_map(tail),
        _ => false,
    }
}

/// Compare two terms for equality, treating maps as order-insensitive
/// one-to-one pair matches: every left pair must match a distinct right
/// pair, so repeated left pairs cannot all borrow one right pair.
fn terms_equal_map_insensitive(a: &Term, b: &Term) -> bool {
    match (a, b) {
        (Term::Map(pa), Term::Map(pb)) => {
            if pa.len() != pb.len() {
                return false;
            }
            let mut matched = vec![false; pb.len()];
            'each_left: for (ka, va) in pa {
                for (index, (kb, vb)) in pb.iter().enumerate() {
                    if !matched[index] && terms_equal_map_insensitive(ka, kb) {
                        if !terms_equal_map_insensitive(va, vb) {
                            return false;
                        }
                        matched[index] = true;
                        continue 'each_left;
                    }
                }
                return false;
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

        // Step 2: for non-map entries, encode and compare bytes; for
        // map-valued parses the comparison is structural on the parsed
        // value, so the local codec's normalization cannot mask a parser
        // difference by decoding both sides through it. The choice reads
        // the parsed shape, not the source text: a source like `# {a =>
        // 1}` can spell a map without containing `#{`, and the map may
        // sit anywhere inside the term (OTP's encoder reorders map keys,
        // so any enclosing byte comparison would fail on order alone).
        if contains_map(&term) {
            let oracle_term = match decode_with_prefix(&oracle_bytes) {
                Ok(oracle) => oracle,
                Err(e) => {
                    eprintln!(
                        "FAIL [{}]: could not decode oracle bytes: {e}",
                        entry.description
                    );
                    failures += 1;
                    continue;
                }
            };
            if !terms_equal_map_insensitive(&term, &oracle_term) {
                eprintln!(
                    "FAIL [{}]: map structural mismatch\n  ours:   {term:?}\n  oracle: {oracle_term:?}",
                    entry.description
                );
                failures += 1;
            }
        } else {
            let encoded = encode_with_prefix(&term);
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

#[test]
fn map_insensitive_comparison_matches_pairs_one_to_one() {
    // Structural map equality consumes each right-hand pair at most once:
    // two copies of one left pair cannot both borrow a single right pair,
    // and reordered pairs still match one-to-one.
    use erly_symbols::Atom;

    let atom = |s: &str| Term::Atom(Atom::known(s));
    let one = || Term::SmallInteger(1);
    let two = || Term::SmallInteger(2);
    let map = |pairs: Vec<(Term, Term)>| Term::Map(pairs);

    let repeated = map(vec![(atom("a"), one()), (atom("a"), one())]);
    let distinct = map(vec![(atom("a"), one()), (atom("b"), two())]);
    let reordered = map(vec![(atom("b"), two()), (atom("a"), one())]);
    let both_repeated = map(vec![(atom("a"), one()), (atom("a"), one())]);

    assert!(
        !terms_equal_map_insensitive(&repeated, &distinct),
        "repeated left pairs must not reuse one right pair"
    );
    assert!(terms_equal_map_insensitive(&distinct, &reordered));
    assert!(terms_equal_map_insensitive(&repeated, &both_repeated));
}
