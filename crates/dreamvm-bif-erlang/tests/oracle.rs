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
//! # v0.2 scope
//!
//! - Integer-valued return entries: compared via `str::parse::<i64>`.
//! - Boolean atom return entries (`"true"` / `"false"`): compared via
//!   `mock_interner::true_term()` / `false_term()` (same path as BIF bodies).
//! - Exception entries: asserted as `Err(_)`.
//! - Atom-valued arg entries (e.g. `is_integer(foo)`): deferred until
//!   `parse_term_notation` supports atom notation.

mod mock_interner;

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::Term;
use dreamvm_test_harness::load_oracle;

// ---------------------------------------------------------------------------
// Extended oracle entry -- reads the `function` extra field.
// ---------------------------------------------------------------------------

/// An oracle entry extended with the `function` field that routes to the BIF.
///
/// The shared `OracleEntry` schema does not carry `function`; this local struct
/// reads it alongside the standard fields. TOML unknown fields are silently
/// ignored when deserialising into the shared struct, so the oracle file is
/// compatible with both.
///
/// `oracle_tag` is an optional marker for entries that cannot be dispatched
/// through `BifTable::dispatch`. Entries tagged `"pid_result"` or
/// `"process_bif"` are process-aware BIFs whose dispatch requires the
/// `ProcessBifTable`; they are documented here for coverage and verified in
/// the process-oracle test (`crates/dreamvm-process/tests/oracle.rs`).
#[derive(Debug, serde::Deserialize)]
struct BifOracleEntry {
    name: String,
    function: String,
    args: Vec<String>,
    expected_value: Option<String>,
    expected_exception: Option<String>,
    /// Optional tag that routes an entry to a non-standard dispatch path.
    ///
    /// `"pid_result"` and `"process_bif"` mark process-aware BIFs that live
    /// in `ProcessBifTable` and cannot be dispatched via `BifTable::dispatch`.
    #[serde(default)]
    oracle_tag: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct BifOracleFile {
    provenance: dreamvm_test_harness::OracleProvenance,
    entries: Vec<BifOracleEntry>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse an arg string into a Term using the full term-notation parser.
///
/// Supports integers, atoms, lists, and tuples per `parse_term_notation` (v0.2+).
/// Pid/Ref placeholders without bindings are rejected at parse time.
fn parse_arg(s: &str) -> Term {
    dreamvm_test_harness::parse_term_notation(s.trim())
        .unwrap_or_else(|e| panic!("oracle arg {:?} failed to parse: {e}", s))
}

/// Parse an expected-value string into a Term using the full term-notation parser.
///
/// Supports integers, atoms, lists, and tuples per `parse_term_notation` (v0.2+).
fn parse_expected(s: &str) -> Term {
    dreamvm_test_harness::parse_term_notation(s.trim())
        .unwrap_or_else(|e| panic!("oracle expected_value {:?} failed to parse: {e}", s))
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
        oracle.provenance.otp_version, "29.0.1",
        "oracle provenance otp_version mismatch"
    );

    let bif_table = BifTable::new();

    for entry in &oracle.entries {
        // Skip process-aware BIF entries: they live in ProcessBifTable, not
        // BifTable, and are dispatched with a &Pid + &mut ProcessTable context
        // that pure oracle dispatch cannot supply. These entries are documented
        // here for coverage; they are verified in
        // crates/dreamvm-process/tests/oracle.rs.
        if entry.oracle_tag.as_deref() == Some("pid_result")
            || entry.oracle_tag.as_deref() == Some("process_bif")
        {
            continue;
        }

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
        let result = bif_table.dispatch(bif_ref, &args);

        match (&result, &entry.expected_value, &entry.expected_exception) {
            // Normal return expected.
            (NativeOutcome::Return(got), Some(expected_str), None) => {
                let expected = parse_expected(expected_str);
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
            (NativeOutcome::Trap(_), _, _) => {
                unreachable!(
                    "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
                )
            }
            (NativeOutcome::ApplyFunCall { .. }, _, _) => unreachable!("not an HO BIF"),

            // Exception expected.
            (NativeOutcome::Except(_), None, Some(_class_str)) => {
                // The BIF raised an exception as expected. Class-level
                // assertion is deferred to v0.2 (requires atom-term comparison).
            }

            // Mismatch: expected Ok but got Err.
            (NativeOutcome::Except(e), Some(expected_str), None) => {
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
            (NativeOutcome::Return(t), None, Some(class_str)) => {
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

    let dispatched = oracle
        .entries
        .iter()
        .filter(|e| {
            e.oracle_tag.as_deref() != Some("pid_result")
                && e.oracle_tag.as_deref() != Some("process_bif")
        })
        .count();
    eprintln!(
        "bif_oracle_passes: {} entries dispatched via BifTable ({} total, {} process-bif skipped) against OTP {}",
        dispatched,
        oracle.entries.len(),
        oracle.entries.len() - dispatched,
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
    assert_eq!(oracle.provenance.otp_version, "29.0.1");
}
