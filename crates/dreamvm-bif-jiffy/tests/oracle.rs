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
//! jiffy is not OTP-bundled, so the oracle TOML is hand-curated (correctness
//! verified by inspection against serde_json behaviour). The hand-curated
//! entries are cross-checked against a real jiffy NIF by the
//! `cargo xtask gen-jiffy-oracle` spot-check (see the scope doc and oracle TOML
//! header). This file asserts DREAM's BIF output matches every committed entry.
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

use std::str::FromStr;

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
    /// Expected exception reason in jiffy reason-notation (see
    /// `parse_expected_reason`). Asserted against `Exception::value` when set.
    /// Optional: entries that only pin the class omit it. Defaults to `None`.
    #[serde(default)]
    expected_reason: Option<String>,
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
            Term(Repr::Binary(Box::new(s.as_bytes().to_vec())))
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
        return Term(Repr::Binary(Box::new(rest.as_bytes().to_vec())));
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
    if let Some(rest) = s.strip_prefix("binary_bytes:") {
        // Non-UTF-8 binary: decimal byte values separated by '.'.
        let bytes: Vec<u8> = rest
            .split('.')
            .map(|b| {
                b.trim()
                    .parse()
                    .unwrap_or_else(|_| panic!("invalid byte in binary_bytes: {s}"))
            })
            .collect();
        return Term(Repr::Binary(Box::new(bytes)));
    }
    if let Some(rest) = s.strip_prefix("tuple_ints:") {
        let ints: Vec<Term> = rest
            .split(',')
            .map(|t| {
                Term::from(
                    t.trim()
                        .parse::<i64>()
                        .unwrap_or_else(|_| panic!("invalid int in tuple_ints: {s}")),
                )
            })
            .collect();
        return Term(Repr::Tuple(Box::new(ints)));
    }
    if let Some(rest) = s.strip_prefix("bigint:") {
        let big = num_bigint::BigInt::from_str(rest)
            .unwrap_or_else(|_| panic!("invalid bigint arg: {s}"));
        return Term::bigint(big);
    }
    if s == "improper_list" {
        // [1 | 2]: a single cons whose tail is a non-list term.
        return Term(Repr::Cons(Box::new((Term::from(1i64), Term::from(2i64)))));
    }
    if let Some(rest) = s.strip_prefix("map_int_key:") {
        // Format: "K=V" with an integer key (invalid JSON object key).
        let (k, v) = rest
            .split_once('=')
            .unwrap_or_else(|| panic!("invalid map_int_key notation: {s}"));
        let key: i64 = k
            .parse()
            .unwrap_or_else(|_| panic!("invalid key in map_int_key: {s}"));
        let val: i64 = v
            .parse()
            .unwrap_or_else(|_| panic!("invalid val in map_int_key: {s}"));
        return Term::map_from_pairs(vec![(Term::from(key), Term::from(val))]);
    }
    if s == "map_empty" {
        return Term::map_from_pairs(vec![]);
    }
    if let Some(rest) = s.strip_prefix("map_bin_kv:") {
        // Format: "KEY=INTVAL"
        let (key_str, val_str) = rest
            .split_once('=')
            .unwrap_or_else(|| panic!("invalid map_bin_kv notation: {s}"));
        let val: i64 = val_str
            .parse()
            .unwrap_or_else(|_| panic!("invalid int val in map_bin_kv: {s}"));
        let key = Term(Repr::Binary(Box::new(key_str.as_bytes().to_vec())));
        return Term::map_from_pairs(vec![(key, Term::from(val))]);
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
// Expected-reason parsing (F-0008: the harness now compares the reason term).
// ---------------------------------------------------------------------------

/// How to check the raised exception's reason term against an oracle entry.
enum ExpectedReason {
    /// The reason must equal this exact term.
    Exact(Term),
    /// The reason must be a 2-tuple `{Integer, invalid_json}`. The position
    /// integer is serde_json's column and is not byte-identical to jiffy, so
    /// only the shape and the reason atom are pinned.
    InvalidJsonShape,
}

/// Parse a jiffy reason-notation string into an [`ExpectedReason`].
///
/// jiffy's wrapper raises `error(Reason)` with the inner NIF detail. The
/// supported notations cover the reason shapes DREAM produces:
///
/// - `"atom:NAME"` -> the atom `NAME` (e.g. `invalid_argument`).
/// - `"tuple_atom_binary:ATOM=TEXT"` -> `{ATOM, <<"TEXT">>}`
///   (e.g. `{invalid_string, <<255,254>>}` is expressed via raw bytes below).
/// - `"tuple_atom_binbytes:ATOM=B1.B2..."` -> `{ATOM, <<B1,B2,...>>}` with
///   decimal byte values (for non-UTF-8 binaries that have no text form).
/// - `"tuple_atom_int:ATOM=N"` -> `{ATOM, N}`.
/// - `"tuple_atom_tuple_ints:ATOM=N1,N2,..."` -> `{ATOM, {N1, N2, ...}}`.
/// - `"invalid_json_shape"` -> the `{Position, invalid_json}` shape check.
fn parse_expected_reason(s: &str) -> ExpectedReason {
    let s = s.trim();
    if s == "invalid_json_shape" {
        return ExpectedReason::InvalidJsonShape;
    }
    if let Some(name) = s.strip_prefix("atom:") {
        return ExpectedReason::Exact(make_atom(name));
    }
    if let Some(rest) = s.strip_prefix("tuple_atom_binary:") {
        let (atom_name, text) = rest
            .split_once('=')
            .unwrap_or_else(|| panic!("invalid tuple_atom_binary reason: {s}"));
        let detail = Term(Repr::Binary(Box::new(text.as_bytes().to_vec())));
        return ExpectedReason::Exact(Term(Repr::Tuple(Box::new(vec![
            make_atom(atom_name),
            detail,
        ]))));
    }
    if let Some(rest) = s.strip_prefix("tuple_atom_binbytes:") {
        let (atom_name, bytes_str) = rest
            .split_once('=')
            .unwrap_or_else(|| panic!("invalid tuple_atom_binbytes reason: {s}"));
        let bytes: Vec<u8> = bytes_str
            .split('.')
            .map(|b| {
                b.trim()
                    .parse()
                    .unwrap_or_else(|_| panic!("invalid byte in tuple_atom_binbytes: {s}"))
            })
            .collect();
        let detail = Term(Repr::Binary(Box::new(bytes)));
        return ExpectedReason::Exact(Term(Repr::Tuple(Box::new(vec![
            make_atom(atom_name),
            detail,
        ]))));
    }
    if let Some(rest) = s.strip_prefix("tuple_atom_int:") {
        let (atom_name, int_str) = rest
            .split_once('=')
            .unwrap_or_else(|| panic!("invalid tuple_atom_int reason: {s}"));
        let n: i64 = int_str
            .parse()
            .unwrap_or_else(|_| panic!("invalid int in tuple_atom_int: {s}"));
        return ExpectedReason::Exact(Term(Repr::Tuple(Box::new(vec![
            make_atom(atom_name),
            Term::from(n),
        ]))));
    }
    if let Some(rest) = s.strip_prefix("tuple_atom_bigint:") {
        let (atom_name, big_str) = rest
            .split_once('=')
            .unwrap_or_else(|| panic!("invalid tuple_atom_bigint reason: {s}"));
        let big = num_bigint::BigInt::from_str(big_str)
            .unwrap_or_else(|_| panic!("invalid bigint in tuple_atom_bigint: {s}"));
        return ExpectedReason::Exact(Term(Repr::Tuple(Box::new(vec![
            make_atom(atom_name),
            Term::bigint(big),
        ]))));
    }
    if let Some(rest) = s.strip_prefix("tuple_atom_tuple_ints:") {
        let (atom_name, ints_str) = rest
            .split_once('=')
            .unwrap_or_else(|| panic!("invalid tuple_atom_tuple_ints reason: {s}"));
        let ints: Vec<Term> = ints_str
            .split(',')
            .map(|t| {
                Term::from(
                    t.trim()
                        .parse::<i64>()
                        .unwrap_or_else(|_| panic!("invalid int in tuple_atom_tuple_ints: {s}")),
                )
            })
            .collect();
        let inner = Term(Repr::Tuple(Box::new(ints)));
        return ExpectedReason::Exact(Term(Repr::Tuple(Box::new(vec![
            make_atom(atom_name),
            inner,
        ]))));
    }
    panic!("unsupported expected_reason notation {s:?} in jiffy oracle");
}

/// Assert the raised exception is `error`-class and its reason matches.
fn assert_reason(name: &str, reason: &Term, expected: &ExpectedReason) {
    match expected {
        ExpectedReason::Exact(want) => {
            assert_eq!(
                reason, want,
                "oracle entry {name:?}: expected exception reason {want:?}, got {reason:?}"
            );
        }
        ExpectedReason::InvalidJsonShape => match &reason.0 {
            Repr::Tuple(elems)
                if elems.len() == 2
                    && matches!(elems[0].0, Repr::Int(_))
                    && elems[1] == make_atom("invalid_json") => {}
            other => panic!(
                "oracle entry {name:?}: expected {{Position, invalid_json}} reason, got {other:?}"
            ),
        },
    }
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
                return ExpectedOutcome::Term(Term(Repr::Binary(Box::new(
                    rest.as_bytes().to_vec(),
                ))));
            }
            if let Some(rest) = s.strip_prefix("binary_bytes:") {
                // Non-ASCII / non-printable binary: decimal byte values separated by '.'.
                let bytes: Vec<u8> = rest
                    .split('.')
                    .map(|b| {
                        b.trim().parse().unwrap_or_else(|_| {
                            panic!("invalid byte in binary_bytes expected: {s}")
                        })
                    })
                    .collect();
                return ExpectedOutcome::Term(Term(Repr::Binary(Box::new(bytes))));
            }
            if let Some(rest) = s.strip_prefix("float:") {
                let v: f64 = rest
                    .parse()
                    .unwrap_or_else(|_| panic!("invalid float expected: {s}"));
                return ExpectedOutcome::Term(Term::from(v));
            }
            if s == "map_empty" {
                return ExpectedOutcome::Term(Term::map_from_pairs(vec![]));
            }
            if let Some(rest) = s.strip_prefix("map_bin_kv:") {
                let (key_str, val_str) = rest
                    .split_once('=')
                    .unwrap_or_else(|| panic!("invalid map_bin_kv expected: {s}"));
                let val: i64 = val_str
                    .parse()
                    .unwrap_or_else(|_| panic!("invalid int val in map_bin_kv expected: {s}"));
                let key = Term(Repr::Binary(Box::new(key_str.as_bytes().to_vec())));
                return ExpectedOutcome::Term(Term::map_from_pairs(vec![(key, Term::from(val))]));
            }
            match s {
                "true" => ExpectedOutcome::Term(make_atom("true")),
                "false" => ExpectedOutcome::Term(make_atom("false")),
                "null" => ExpectedOutcome::Term(make_atom("null")),
                "[]" => ExpectedOutcome::Term(Term(Repr::Nil)),
                other => {
                    if let Ok(n) = other.parse::<i64>() {
                        ExpectedOutcome::Term(Term::from(n))
                    } else if let Ok(big) = num_bigint::BigInt::from_str(other) {
                        // Out-of-i64-range integer literal -> BigInt expected term.
                        ExpectedOutcome::Term(Term::bigint(big))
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
                            Repr::Binary(b) => (**b).clone(),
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
            (Err(exc), None, Some(class_str)) => {
                // F-0008: actually check the exception class (jiffy errors are
                // always class `error`), and -- when the entry sets it -- the
                // reason term. The pre-fix harness discarded both, approving any
                // error unconditionally.
                assert_eq!(
                    exc.class.as_str(),
                    class_str.as_str(),
                    "oracle entry {:?}: jiffy:{}/{} -- expected exception class {:?}, got {:?}",
                    entry.name,
                    entry.function,
                    entry.args[0],
                    class_str,
                    exc.class.as_str(),
                );
                if let Some(reason_str) = &entry.expected_reason {
                    let expected = parse_expected_reason(reason_str);
                    assert_reason(&entry.name, &exc.value, &expected);
                }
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
