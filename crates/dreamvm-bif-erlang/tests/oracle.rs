//! Differential oracle test for `dreamvm-bif-erlang`.
//!
//! Loads the committed oracle TOML from
//! `tests/oracles/bif_oracle.toml`, iterates each entry, calls the
//! corresponding BIF directly via `BifTable::dispatch`, and asserts DREAM's
//! output matches the OTP-verified expected value.
//!
//! # Design
//!
//! This test calls BIFs directly -- not through the full VM pipeline -- because
//! `dreamvm-bif-erlang` sits at layer 6 and the oracle answers a per-BIF
//! behavioural question that does not require the interpreter or loader.
//!
//! The TOML entries carry a `function` extension field (beyond the shared
//! `OracleEntry` schema) that routes each entry to the correct BIF. Arity is
//! inferred from `args.len()`.
//!
//! # v0.1 scope
//!
//! - Integer-valued return entries: compared via `str::parse::<i64>`.
//! - Boolean atom return entries (`"true"` / `"false"`): compared via a
//!   `MockInterner`-backed atom term.
//! - Exception entries: asserted as `Err(_)`.
//! - Atom-valued arg entries (e.g. `is_integer(foo)`): deferred to v0.2
//!   when `parse_term_notation` supports atom notation.

mod mock_interner;

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::AtomInterner;
use dreamvm_term::{Repr, Term};
use dreamvm_test_harness::load_oracle;
use mock_interner::MockInterner;

// ---------------------------------------------------------------------------
// Extended oracle entry -- reads the `function` extra field.
// ---------------------------------------------------------------------------

/// An oracle entry extended with the `function` field that routes to the BIF.
///
/// The shared `OracleEntry` schema does not carry `function`; this local struct
/// reads it alongside the standard fields. TOML unknown fields are silently
/// ignored when deserialising into the shared struct, so the oracle file is
/// compatible with both.
#[derive(Debug, serde::Deserialize)]
struct BifOracleEntry {
    name: String,
    function: String,
    args: Vec<String>,
    expected_value: Option<String>,
    expected_exception: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct BifOracleFile {
    provenance: dreamvm_test_harness::OracleProvenance,
    entries: Vec<BifOracleEntry>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse an arg string as an integer Term.
///
/// Only integer literals are supported at v0.1. The oracle TOML must not
/// include non-integer args until v0.2 extends parse_term_notation.
fn parse_arg(s: &str) -> Term {
    s.trim().parse::<i64>().map(Term::from).unwrap_or_else(|_| {
        panic!(
            "oracle arg {:?} is not a valid integer -- v0.1 supports integer args only",
            s
        )
    })
}

/// Parse an expected-value string into a Term.
///
/// Supports integer literals and the boolean atoms "true" / "false".
fn parse_expected(s: &str, interner: &MockInterner) -> Term {
    let s = s.trim();
    match s {
        "true" => Term(Repr::Atom(interner.intern("true"))),
        "false" => Term(Repr::Atom(interner.intern("false"))),
        other => other.parse::<i64>().map(Term::from).unwrap_or_else(|_| {
            panic!(
                "oracle expected_value {:?} is not a supported v0.1 term notation",
                s
            )
        }),
    }
}

// ---------------------------------------------------------------------------
// Main oracle test
// ---------------------------------------------------------------------------

/// Assert every entry in `bif_oracle.toml` holds against DREAM's BIF table.
///
/// Each entry is called via `BifTable::dispatch` with args parsed from the
/// oracle's integer notation. The test panics on the first mismatch with a
/// diff-shaped diagnostic.
#[test]
fn bif_oracle_passes() {
    // Load the extended oracle file.
    let oracle_path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracles/bif_oracle.toml");
    let toml_text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle file {oracle_path}: {e}"));
    let oracle: BifOracleFile = toml::from_str(&toml_text)
        .unwrap_or_else(|e| panic!("failed to parse oracle file {oracle_path}: {e}"));

    // Verify we loaded the right file (sanity check on provenance).
    assert_eq!(
        oracle.provenance.otp_version, "28.3",
        "oracle provenance otp_version mismatch"
    );

    let bif_table = BifTable::new();
    let interner = MockInterner::new();

    for entry in &oracle.entries {
        // Parse args.
        let args: Vec<Term> = entry.args.iter().map(|a| parse_arg(a)).collect();
        let arity = args.len() as u32;

        // Resolve the BIF.
        let bif_ref = bif_table
            .lookup("erlang", &entry.function, arity)
            .unwrap_or_else(|| {
                panic!(
                    "oracle entry {:?}: BIF erlang:{}/{} not in table",
                    entry.name, entry.function, arity
                )
            });

        // Dispatch.
        let result = bif_table.dispatch(bif_ref, &args, &interner);

        match (&result, &entry.expected_value, &entry.expected_exception) {
            // Normal return expected.
            (Ok(got), Some(expected_str), None) => {
                let expected = parse_expected(expected_str, &interner);
                assert_eq!(
                    *got,
                    expected,
                    "oracle entry {:?}: erlang:{}/{}({}) -- expected {:?}, got {:?}",
                    entry.name,
                    entry.function,
                    arity,
                    entry.args.join(", "),
                    expected_str,
                    got
                );
            }

            // Exception expected.
            (Err(_), None, Some(_class_str)) => {
                // The BIF raised an exception as expected. Class-level
                // assertion is deferred to v0.2 (requires atom-term comparison).
            }

            // Mismatch: expected Ok but got Err.
            (Err(e), Some(expected_str), None) => {
                panic!(
                    "oracle entry {:?}: erlang:{}/{}({}) -- expected value {:?} but got exception: {:?}",
                    entry.name,
                    entry.function,
                    arity,
                    entry.args.join(", "),
                    expected_str,
                    e
                );
            }

            // Mismatch: expected exception but got Ok.
            (Ok(t), None, Some(class_str)) => {
                panic!(
                    "oracle entry {:?}: erlang:{}/{}({}) -- expected exception {:?} but got Ok({:?})",
                    entry.name,
                    entry.function,
                    arity,
                    entry.args.join(", "),
                    class_str,
                    t
                );
            }

            // Malformed entry.
            _ => panic!(
                "oracle entry {:?}: malformed -- exactly one of expected_value or \
                 expected_exception must be set",
                entry.name
            ),
        }
    }

    eprintln!(
        "bif_oracle_passes: {} entries verified against OTP {}",
        oracle.entries.len(),
        oracle.provenance.otp_version
    );
}

/// Smoke test: oracle file loads and parses cleanly.
///
/// Separate from the main assertion test so that a TOML parse failure
/// produces a clear single-purpose failure rather than obscuring a BIF bug.
#[test]
fn bif_oracle_file_loads_cleanly() {
    let oracle_path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracles/bif_oracle.toml");
    let oracle = load_oracle(oracle_path)
        .unwrap_or_else(|e| panic!("load_oracle({oracle_path:?}) failed: {e}"));
    assert!(
        !oracle.entries.is_empty(),
        "oracle must contain at least one entry"
    );
    assert_eq!(oracle.provenance.otp_version, "28.3");
}
