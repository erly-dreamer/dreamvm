//! Differential oracle test for `dreamvm-bif-erlang`.
//!
//! Loads the committed oracle TOML from
//! `tests/oracles/bif_oracle.toml`, iterates each entry, runs the
//! corresponding BIF through the selected scheduler, and asserts DREAM's
//! output matches the OTP-verified expected value.
//!
//! The scheduler supplies exact resident argument, continuation, and return
//! ownership. Expected values and exception classes retain pinned OTP
//! provenance in the oracle file.

use dreamvm_bif_erlang::BifTable;
use dreamvm_test_harness::load_oracle;
use erly_etf::Term;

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
/// Each entry is run with portable arguments parsed from the
/// oracle notation. The test panics on the first mismatch with a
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
        oracle.provenance.otp_version, "29.0.5",
        "oracle provenance otp_version mismatch"
    );

    let bif_table = BifTable::new();
    let mut harness = dreamvm_test_harness::Harness::new();
    harness
        .load_fixture("fun_call_test")
        .expect("load real apply wrapper");

    let mut dispatched = 0usize;
    let mut skipped_process_bif = 0usize;

    for entry in &oracle.entries {
        // Skip process-aware BIF entries: they live in ProcessBifTable, not
        // BifTable, and are dispatched with a &Pid + &mut ProcessTable context
        // that pure oracle dispatch cannot supply. These entries are documented
        // here for coverage; they are verified in
        // crates/dreamvm-process/tests/oracle.rs.
        match entry.oracle_tag.as_deref() {
            Some("pid_result" | "process_bif") => {
                skipped_process_bif += 1;
                continue;
            }
            Some(other) => panic!(
                "oracle entry {:?}: unknown oracle_tag {other:?}",
                entry.name
            ),
            None => {}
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

        // The selected scheduler owns continuations and their complete roots.
        let _ = bif_ref;
        let result = harness.call(
            "fun_call_test",
            "apply_local",
            &[
                Term::Export(erly_etf::Export {
                    module: "erlang".parse().expect("module atom"),
                    function: entry.function.parse().expect("function atom"),
                    arity: u8::try_from(arity).expect("oracle arity fits export"),
                }),
                Term::List {
                    elements: args,
                    tail: Box::new(Term::Nil),
                },
            ],
        );
        match (&entry.expected_value, &entry.expected_exception) {
            (Some(expected), None) => result.expect_value(parse_expected(expected)),
            (None, Some(class)) => {
                let exception = result.expect_exception();
                let expected_class = match class.as_str() {
                    "error" => dreamvm_error::Class::Error,
                    "exit" => dreamvm_error::Class::Exit,
                    "throw" => dreamvm_error::Class::Throw,
                    other => panic!("unknown oracle exception class: {other}"),
                };
                assert_eq!(
                    exception.class(),
                    expected_class,
                    "oracle entry {:?}",
                    entry.name
                );
            }
            _ => panic!("oracle entry {:?}: expected value or exception", entry.name),
        }
        dispatched += 1;
    }

    assert!(dispatched > 0, "no bif_oracle.toml entries were dispatched");
    assert_eq!(
        skipped_process_bif, 14,
        "expected exactly the 14 documented process-BIF carve-out entries in bif_oracle.toml"
    );
    assert_eq!(
        dispatched + skipped_process_bif,
        oracle.entries.len(),
        "every bif_oracle.toml entry must be dispatched or accounted for in the process-BIF carve-out"
    );

    eprintln!(
        "bif_oracle_passes: {} entries dispatched via BifTable ({} total, {} process-bif skipped) against OTP {}",
        dispatched,
        oracle.entries.len(),
        skipped_process_bif,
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
    assert_eq!(oracle.provenance.otp_version, "29.0.5");
}
