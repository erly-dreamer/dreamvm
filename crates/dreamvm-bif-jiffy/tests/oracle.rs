//! Differential oracle test for `dreamvm-bif-jiffy`.
//!
//! Loads the committed oracle TOML from
//! `tests/oracles/jiffy_oracle.toml`, iterates each entry, calls the
//! corresponding BIF directly via `bif_encode_inner` / `bif_decode_inner`, and
//! asserts DREAM's output matches the hand-curated expected value.
//!
//! # Design
//!
//! This test calls BIFs directly -- not through the full VM pipeline -- because
//! `dreamvm-bif-jiffy` sits at layer 6 and the oracle answers a per-BIF
//! behavioural question that does not require the interpreter or loader.
//!
//! # Oracle provenance
//!
//! jiffy is not OTP-bundled. The xtask gen-oracle pattern for jiffy is deferred
//! to a follow-up sub-chunk (see the scope doc and oracle TOML header). This
//! file tests the hand-curated entries whose correctness can be verified by
//! inspection against serde_json behaviour.
//!
//! # Arg encoding
//!
//! The jiffy oracle uses a simple arg notation:
//!
//! - A decimal integer literal (`"42"`, `"-7"`) decodes to `Term::Int`.
//! - One of the special atom strings (`"true"`, `"false"`, `"null"`) decodes to
//!   the corresponding atom `Term`.
//! - `"[]"` decodes to `Term::Nil`.
//! - `"integer_arg:N"` decodes to `Term::Int(N)` passed as the BIF argument
//!   (used in decode entries where the input is NOT a JSON binary, to test
//!   the badarg path for non-binary arguments).
//!
//! For encode entries the arg is the Erlang term to encode.
//! For decode entries the arg is the JSON binary bytes to decode (as a string
//! that represents the JSON text, with `"` escaped in TOML where needed).

use dreamvm_bif_jiffy::{bif_decode_inner, bif_encode_inner};
use dreamvm_term::{Repr, Term};

// ---------------------------------------------------------------------------
// Extended oracle entry -- reads the `function` extra field.
// ---------------------------------------------------------------------------

/// An oracle entry extended with the `function` field that routes to the BIF.
#[derive(Debug, serde::Deserialize)]
struct JiffyOracleEntry {
    name: String,
    function: String,
    args: Vec<String>,
    expected_value: Option<String>,
    expected_exception: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct JiffyOracleFile {
    #[allow(dead_code)]
    provenance: dreamvm_test_harness::OracleProvenance,
    entries: Vec<JiffyOracleEntry>,
}

// ---------------------------------------------------------------------------
// Argument parsing
// ---------------------------------------------------------------------------

/// Parse an oracle arg string into the Erlang `Term` to pass to the BIF.
///
/// For encode entries: the arg is an Erlang term notation.
/// For decode entries: the arg is passed as a binary (the raw JSON bytes).
///
/// The oracle routes encoding vs. decoding via `function`, so both cases go
/// through this function. For decode tests the arg represents the JSON input
/// bytes (decoded as UTF-8). For encode tests the arg is the Erlang term.
///
/// Special prefixes:
/// - `"integer_arg:N"` -- produce `Term::Int(N)` (used in badarg decode tests).
/// - `"float:F"` -- produce `Term::Float(F)` (encode) or JSON bytes (decode).
/// - `"atom:NAME"` -- produce atom `NAME` (encode only).
/// - `"binary:TEXT"` -- produce `Binary(TEXT)` (encode) or JSON bytes (decode).
fn parse_arg_for_function(function: &str, s: &str) -> Term {
    let s = s.trim();

    // Special prefix for non-binary args in decode tests.
    if let Some(rest) = s.strip_prefix("integer_arg:") {
        let n: i64 = rest
            .parse()
            .unwrap_or_else(|_| panic!("invalid integer_arg: {s}"));
        return Term::from(n);
    }

    match function {
        "encode" => parse_encode_arg(s),
        "decode" => {
            // Decode arg is the raw JSON text; wrap as Binary.
            Term(Repr::Binary(s.as_bytes().to_vec()))
        }
        other => panic!("unknown function in oracle entry: {other}"),
    }
}

/// Parse an arg for `encode` entries -- the Erlang term to be encoded.
///
/// Supported notations:
/// - Integer literal -> `Term::Int`.
/// - `"true"`, `"false"`, `"null"`, `"[]"` -> corresponding terms.
/// - `"float:F"` -> `Term::Float(F)`.
/// - `"atom:NAME"` -> atom term.
/// - `"binary:TEXT"` -> `Binary(TEXT.as_bytes())`.
/// - `"map_empty"` -> empty `Repr::Map`.
/// - `"map_bin_kv:KEY=INTVAL"` -> single-pair map with `Binary(KEY)` and `Int(INTVAL)`.
fn parse_encode_arg(s: &str) -> Term {
    if let Some(rest) = s.strip_prefix("float:") {
        let v: f64 = rest
            .parse()
            .unwrap_or_else(|_| panic!("invalid float arg: {s}"));
        return Term::from(v);
    }
    if let Some(rest) = s.strip_prefix("atom:") {
        return make_atom(rest);
    }
    if let Some(rest) = s.strip_prefix("binary:") {
        return Term(Repr::Binary(rest.as_bytes().to_vec()));
    }
    if let Some(rest) = s.strip_prefix("list_of_int:") {
        // Format: "[N1,N2,...]" -- parse comma-separated integers inside brackets.
        let inner = rest.trim_start_matches('[').trim_end_matches(']');
        let ints: Vec<i64> = inner
            .split(',')
            .map(|t| {
                t.trim()
                    .parse()
                    .unwrap_or_else(|_| panic!("invalid int in list_of_int: {s}"))
            })
            .collect();
        let terms: Vec<Term> = ints.into_iter().map(Term::from).collect();
        return terms.into_iter().rev().fold(Term(Repr::Nil), |tail, head| {
            Term(Repr::Cons(Box::new((head, tail))))
        });
    }
    if s == "map_empty" {
        return Term(Repr::Map(vec![]));
    }
    if let Some(rest) = s.strip_prefix("map_bin_kv:") {
        // Format: "KEY=INTVAL"
        let (key_str, val_str) = rest
            .split_once('=')
            .unwrap_or_else(|| panic!("invalid map_bin_kv notation: {s}"));
        let val: i64 = val_str
            .parse()
            .unwrap_or_else(|_| panic!("invalid int val in map_bin_kv: {s}"));
        let key = Term(Repr::Binary(key_str.as_bytes().to_vec()));
        return Term(Repr::Map(vec![(key, Term::from(val))]));
    }
    match s {
        "true" => make_atom("true"),
        "false" => make_atom("false"),
        "null" => make_atom("null"),
        "[]" => Term(Repr::Nil),
        other => {
            // Try integer.
            if let Ok(n) = other.parse::<i64>() {
                return Term::from(n);
            }
            panic!("unsupported encode arg notation {:?} in oracle", s)
        }
    }
}

fn make_atom(s: &str) -> Term {
    let a: erly_symbols::Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

// ---------------------------------------------------------------------------
// Expected-value parsing
// ---------------------------------------------------------------------------

/// Parse an expected-value string for a jiffy oracle entry.
///
/// Supported notations:
/// - Integer literal -> `Term::Int`.
/// - `"true"`, `"false"`, `"null"` -> corresponding atom.
/// - `"[]"` -> `Term::Nil`.
/// - Any other string -> used as raw JSON; the oracle test compares the
///   binary output by comparing the JSON bytes.
///
/// For encode entries the expected_value is the JSON text the binary should
/// contain. For decode entries the expected_value is the Erlang term notation.
fn parse_expected_for_function(function: &str, s: &str) -> ExpectedOutcome {
    let s = s.trim();
    match function {
        "encode" => {
            // Expected is the JSON text inside the output Binary.
            ExpectedOutcome::JsonBytes(s.as_bytes().to_vec())
        }
        "decode" => {
            // Expected is an Erlang term.
            if let Some(rest) = s.strip_prefix("binary:") {
                return ExpectedOutcome::Term(Term(Repr::Binary(rest.as_bytes().to_vec())));
            }
            if let Some(rest) = s.strip_prefix("float:") {
                let v: f64 = rest
                    .parse()
                    .unwrap_or_else(|_| panic!("invalid float expected: {s}"));
                return ExpectedOutcome::Term(Term::from(v));
            }
            if s == "map_empty" {
                return ExpectedOutcome::Term(Term(Repr::Map(vec![])));
            }
            if let Some(rest) = s.strip_prefix("map_bin_kv:") {
                let (key_str, val_str) = rest
                    .split_once('=')
                    .unwrap_or_else(|| panic!("invalid map_bin_kv expected: {s}"));
                let val: i64 = val_str
                    .parse()
                    .unwrap_or_else(|_| panic!("invalid int val in map_bin_kv expected: {s}"));
                let key = Term(Repr::Binary(key_str.as_bytes().to_vec()));
                return ExpectedOutcome::Term(Term(Repr::Map(vec![(key, Term::from(val))])));
            }
            match s {
                "true" => ExpectedOutcome::Term(make_atom("true")),
                "false" => ExpectedOutcome::Term(make_atom("false")),
                "null" => ExpectedOutcome::Term(make_atom("null")),
                "[]" => ExpectedOutcome::Term(Term(Repr::Nil)),
                other => {
                    if let Ok(n) = other.parse::<i64>() {
                        ExpectedOutcome::Term(Term::from(n))
                    } else {
                        panic!(
                            "unsupported decode expected_value notation {:?} in oracle",
                            s
                        )
                    }
                }
            }
        }
        other => panic!("unknown function in oracle entry: {other}"),
    }
}

enum ExpectedOutcome {
    /// The BIF returns a Binary whose bytes equal these JSON bytes.
    JsonBytes(Vec<u8>),
    /// The BIF returns this Erlang term.
    Term(Term),
}

// ---------------------------------------------------------------------------
// Main oracle test
// ---------------------------------------------------------------------------

/// Assert every entry in `jiffy_oracle.toml` holds against DREAM's BIF output.
#[test]
fn jiffy_oracle_passes() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/jiffy_oracle.toml"
    );
    let toml_text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle file {oracle_path}: {e}"));
    let oracle: JiffyOracleFile = toml::from_str(&toml_text)
        .unwrap_or_else(|e| panic!("failed to parse oracle file {oracle_path}: {e}"));

    let mut passed = 0usize;

    for entry in &oracle.entries {
        assert_eq!(
            entry.args.len(),
            1,
            "oracle entry {:?}: jiffy BIFs take exactly 1 argument",
            entry.name
        );

        let arg = parse_arg_for_function(&entry.function, &entry.args[0]);

        let result = match entry.function.as_str() {
            "encode" => bif_encode_inner(arg),
            "decode" => bif_decode_inner(arg),
            other => panic!(
                "oracle entry {:?}: unknown function {:?}",
                entry.name, other
            ),
        };

        match (&result, &entry.expected_value, &entry.expected_exception) {
            // Normal return expected.
            (Ok(got), Some(expected_str), None) => {
                let outcome = parse_expected_for_function(&entry.function, expected_str);
                match outcome {
                    ExpectedOutcome::JsonBytes(expected_bytes) => {
                        let got_bytes = match &got.0 {
                            Repr::Binary(b) => b.clone(),
                            other => panic!(
                                "oracle entry {:?}: expected Binary output, got {:?}",
                                entry.name, other
                            ),
                        };
                        assert_eq!(
                            got_bytes,
                            expected_bytes,
                            "oracle entry {:?}: jiffy:{}/{} -- expected JSON {:?}, got {:?}",
                            entry.name,
                            entry.function,
                            entry.args[0],
                            String::from_utf8_lossy(&expected_bytes),
                            String::from_utf8_lossy(&got_bytes),
                        );
                    }
                    ExpectedOutcome::Term(expected_term) => {
                        assert_eq!(
                            *got, expected_term,
                            "oracle entry {:?}: jiffy:{}/{} -- expected {:?}, got {:?}",
                            entry.name, entry.function, entry.args[0], expected_term, got,
                        );
                    }
                }
            }

            // Exception expected.
            (Err(_), None, Some(_class_str)) => {
                // BIF raised an exception as expected.
            }

            // Mismatch: expected Ok but got Err.
            (Err(e), Some(expected_str), None) => {
                panic!(
                    "oracle entry {:?}: jiffy:{}/{} -- expected value {:?} but got exception: {:?}",
                    entry.name, entry.function, entry.args[0], expected_str, e
                );
            }

            // Mismatch: expected exception but got Ok.
            (Ok(t), None, Some(class_str)) => {
                panic!(
                    "oracle entry {:?}: jiffy:{}/{} -- expected exception {:?} but got Ok({:?})",
                    entry.name, entry.function, entry.args[0], class_str, t
                );
            }

            // Malformed entry.
            _ => panic!(
                "oracle entry {:?}: malformed -- exactly one of expected_value or \
                 expected_exception must be set",
                entry.name
            ),
        }

        passed += 1;
    }

    eprintln!(
        "jiffy_oracle_passes: {} entries verified (jiffy oracle is hand-curated; \
         see scope doc for xtask gen-jiffy-oracle deferral rationale)",
        passed
    );
}

/// Smoke test: oracle file loads and parses cleanly.
#[test]
fn jiffy_oracle_file_loads_cleanly() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/jiffy_oracle.toml"
    );
    let toml_text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle {oracle_path}: {e}"));
    let oracle: JiffyOracleFile = toml::from_str(&toml_text)
        .unwrap_or_else(|e| panic!("failed to parse oracle {oracle_path}: {e}"));
    assert!(
        !oracle.entries.is_empty(),
        "oracle must contain at least one entry"
    );
}
