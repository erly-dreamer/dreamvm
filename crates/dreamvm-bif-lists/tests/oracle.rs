//! Differential oracle test for `dreamvm-bif-lists`.
//!
//! Loads the committed oracle TOML from `tests/oracles/lists_oracle.toml`,
//! iterates each entry, calls the corresponding BIF directly via
//! `BifTable::dispatch`, and asserts DREAM's output matches the OTP-verified
//! expected value.
//!
//! # Design
//!
//! This test calls BIFs directly -- not through the full VM pipeline -- because
//! `dreamvm-bif-lists` sits at layer 6 and the oracle answers a per-BIF
//! behavioural question that does not require the interpreter or loader.
//!
//! The TOML entries carry a `function` extension field (beyond the shared
//! `OracleEntry` schema) that routes each entry to the correct BIF. Arity is
//! inferred from `args.len()`.
//!
//! # Higher-order BIF entries (`ho_only = true`)
//!
//! The oracle TOML also contains entries for higher-order `lists:*` BIFs
//! (`map/2`, `foreach/2`, `foldl/3`, `filter/2`, `sort/2`, etc.) that are
//! marked `ho_only = true`. These entries document OTP-verified expected
//! values but are skipped by this test. They cannot be dispatched here because:
//!
//! 1. HO BIFs route through `HoBifTable::dispatch::<P>`, not `BifTable`.
//! 2. Calling them requires a `P: BifProcess` whose `apply_fun` invokes a real
//!    `FunClosure` backed by loaded bytecode from the interpreter.
//! 3. Adding that dependency chain would create a layer-7 -> layer-6 dev-dep
//!    cycle (dreamvm-interp depends on dreamvm-bif-lists; not the reverse).
//!
//! The HO expected values are confirmed correct against pinned OTP by the
//! `gen-lists-oracle` xtask spot-checks. End-to-end dispatch is covered by
//! the scheduler G1 behaviour tests (e.g., `lists:all/2` via
//! `supervisor:check_startspec`). The residual C.2 item is a lists-owned
//! differential oracle that drives each HO BIF through a real closure.

use dreamvm_bif_lists::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::Term;
use dreamvm_test_harness::{load_oracle, parse_term_notation};

// ---------------------------------------------------------------------------
// Extended oracle entry -- reads the `function` extra field.
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct ListsOracleEntry {
    name: String,
    function: String,
    args: Vec<String>,
    expected_value: Option<String>,
    expected_exception: Option<String>,
    /// Optional exception reason atom (e.g. `badarg`, `function_clause`),
    /// asserted against the raised `Exception::value` when set. Mirrors the
    /// shared `OracleEntry::expected_reason` field. Older entries omit it and
    /// only pin the exception class.
    #[serde(default)]
    expected_reason: Option<String>,
    /// When `true`, this entry is for a higher-order BIF that routes through
    /// `HoBifTable`, not `BifTable`. The oracle test skips these entries; the
    /// expected values are verified by `cargo xtask gen-lists-oracle` spot-checks
    /// against the pinned OTP. See the module-level doc for the rationale.
    #[serde(default)]
    ho_only: bool,
}

#[derive(Debug, serde::Deserialize)]
struct ListsOracleFile {
    provenance: dreamvm_test_harness::OracleProvenance,
    entries: Vec<ListsOracleEntry>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse an arg string into a Term using the full term-notation parser.
fn parse_arg(s: &str) -> Term {
    parse_term_notation(s.trim())
        .unwrap_or_else(|e| panic!("oracle arg {:?} failed to parse: {e}", s))
}

/// Parse an expected-value string into a Term.
fn parse_expected(s: &str) -> Term {
    parse_term_notation(s.trim())
        .unwrap_or_else(|e| panic!("oracle expected_value {:?} failed to parse: {e}", s))
}

// ---------------------------------------------------------------------------
// Main oracle test
// ---------------------------------------------------------------------------

/// Assert every entry in `lists_oracle.toml` holds against DREAM's BIF table.
#[test]
fn lists_oracle_passes() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/lists_oracle.toml"
    );
    let toml_text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle file {oracle_path}: {e}"));
    let oracle: ListsOracleFile = toml::from_str(&toml_text)
        .unwrap_or_else(|e| panic!("failed to parse oracle file {oracle_path}: {e}"));

    assert_eq!(
        oracle.provenance.otp_version, "29.0.1",
        "oracle provenance otp_version mismatch"
    );

    let bif_table = BifTable::new();
    let mut ho_skipped = 0usize;

    for entry in &oracle.entries {
        // Higher-order BIF entries route through HoBifTable, not BifTable.
        // They require a real interpreter + closure; skip in this test.
        // Expected values are verified by `gen-lists-oracle` xtask spot-checks.
        if entry.ho_only {
            ho_skipped += 1;
            continue;
        }

        let args: Vec<Term> = entry.args.iter().map(|a| parse_arg(a)).collect();
        let arity = args.len() as u32;

        let bif_ref = bif_table
            .lookup("lists", &entry.function, arity)
            .unwrap_or_else(|| {
                panic!(
                    "oracle entry {:?}: BIF lists:{}/{} not in table",
                    entry.name, entry.function, arity
                )
            });

        let result = bif_table.dispatch(bif_ref, &args);

        match (&result, &entry.expected_value, &entry.expected_exception) {
            // Normal return expected.
            (Ok(NativeOutcome::Return(got)), Some(expected_str), None) => {
                let expected = parse_expected(expected_str);
                assert_eq!(
                    *got,
                    expected,
                    "oracle entry {:?}: lists:{}/{}({}) -- expected {:?}, got {:?}",
                    entry.name,
                    entry.function,
                    arity,
                    entry.args.join(", "),
                    expected_str,
                    got
                );
            }
            (Ok(NativeOutcome::Trap(_)), _, _) => {
                unreachable!(
                    "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
                )
            }
            (Ok(NativeOutcome::ApplyFunCall { .. }), _, _) => unreachable!("not an HO BIF"),

            // Exception expected.
            (Err(exc), None, Some(class_str)) => {
                assert_eq!(
                    exc.class.as_str(),
                    class_str.as_str(),
                    "oracle entry {:?}: lists:{}/{}({}) -- expected exception class {:?}, got {:?}",
                    entry.name,
                    entry.function,
                    arity,
                    entry.args.join(", "),
                    class_str,
                    exc.class.as_str(),
                );
                if let Some(reason_str) = &entry.expected_reason {
                    let expected_reason = parse_expected(reason_str);
                    assert_eq!(
                        exc.value,
                        expected_reason,
                        "oracle entry {:?}: lists:{}/{}({}) -- expected exception reason {:?}, got {:?}",
                        entry.name,
                        entry.function,
                        arity,
                        entry.args.join(", "),
                        reason_str,
                        exc.value,
                    );
                }
            }

            // Mismatch: expected Ok but got Err.
            (Err(e), Some(expected_str), None) => {
                panic!(
                    "oracle entry {:?}: lists:{}/{}({}) -- expected value {:?} but got exception: {:?}",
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
                    "oracle entry {:?}: lists:{}/{}({}) -- expected exception {:?} but got Ok({:?})",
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
        "lists_oracle_passes: {} entries dispatched via BifTable, {} ho_only skipped, against OTP {}",
        oracle.entries.len() - ho_skipped,
        ho_skipped,
        oracle.provenance.otp_version
    );
}

/// Smoke test: oracle file loads and parses cleanly.
#[test]
fn lists_oracle_file_loads_cleanly() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/lists_oracle.toml"
    );
    let oracle = load_oracle(oracle_path)
        .unwrap_or_else(|e| panic!("load_oracle({oracle_path:?}) failed: {e}"));
    assert!(
        !oracle.entries.is_empty(),
        "oracle must contain at least one entry"
    );
    assert_eq!(oracle.provenance.otp_version, "29.0.1");
}
