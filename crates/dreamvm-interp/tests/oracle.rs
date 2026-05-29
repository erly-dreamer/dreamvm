//! Differential oracle test for `dreamvm-interp`.
//!
//! Loads the committed oracle TOML from
//! `tests/oracles/interp_oracle.toml`, iterates each entry, runs the
//! corresponding fixture via `dreamvm_test_harness::Harness`, and asserts
//! DREAM's output matches the OTP-verified expected value.
//!
//! # Design
//!
//! Each entry in the oracle TOML carries `fixture` and `function` extension
//! fields (beyond the shared `OracleEntry` schema, silently ignored when
//! loading via `load_oracle`). A local extended deserialiser reads those
//! fields to route each entry to the right fixture and function.
//!
//! The test groups entries by fixture, loads each fixture once, then runs
//! all entries for that fixture. This keeps fixture-load overhead O(fixtures)
//! rather than O(entries).
//!
//! # v0.4 scope
//!
//! - Integer-valued return entries: compared via `assert_matches_oracle`.
//! - Atom-valued return entries (e.g. `yes`, `no`, `timeout`, `badfun_caught`):
//!   compared via `assert_matches_oracle` (uses `parse_term_notation`).
//! - Tuple-valued return entries (e.g. `{ok, 5}`, `{error, badarith}`):
//!   compared via `assert_matches_oracle`.
//! - Exception entries: asserted via `assert_matches_oracle` (exception path).
//! - Integer args only: `parse_arg` parses integer literals. Entries with
//!   atom/list args are not yet supported in the interp oracle driver.
//! - Scheduled entries (opt-in via `scheduled = true`): driven via
//!   `Harness::run_scheduled` instead of `Harness::call`. Required for
//!   functions that use `self() ! Msg` / `receive` (e.g. `wait_timeout`,
//!   `recv_marker:recv_and_match`). Omitting the field defaults to `false`.

use dreamvm_term::Term;
use dreamvm_test_harness::{CallResult, OracleEntry, assert_matches_oracle, load_oracle};

// ---------------------------------------------------------------------------
// Extended oracle entry -- reads fixture and function extra fields.
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct InterpOracleEntry {
    name: String,
    fixture: String,
    function: String,
    args: Vec<String>,
    expected_value: Option<String>,
    expected_exception: Option<String>,
    /// Expected exception reason term in term-notation; asserted against the
    /// raised exception's reason when present. Only meaningful alongside
    /// `expected_exception`. Defaults to `None` so entries that only pin the
    /// class parse unchanged.
    #[serde(default)]
    expected_reason: Option<String>,
    /// When `true`, drive this entry via `Harness::run_scheduled` instead of
    /// `Harness::call`. Required for functions that send messages to self and
    /// then receive them (e.g. `wait_timeout:poll/0`,
    /// `recv_marker_test:recv_and_match/1`). Defaults to `false` if absent.
    #[serde(default)]
    scheduled: bool,
}

#[derive(Debug, serde::Deserialize)]
struct InterpOracleFile {
    provenance: dreamvm_test_harness::OracleProvenance,
    entries: Vec<InterpOracleEntry>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Parse an arg string into a Term.
///
/// Integer literals take the fast path; any other notation (atoms, tuples,
/// lists, binaries) is parsed via the shared `parse_term_notation`. This lets
/// binary-matching fixtures pass `<<...>>` arguments.
fn parse_arg(s: &str) -> Term {
    let s = s.trim();
    if let Ok(i) = s.parse::<i64>() {
        return Term::from(i);
    }
    dreamvm_test_harness::parse_term_notation(s)
        .unwrap_or_else(|e| panic!("oracle arg {s:?} failed to parse as a term: {e}"))
}

/// Convert an `InterpOracleEntry` to the shared `OracleEntry` schema for
/// use with `assert_matches_oracle`.
fn to_oracle_entry(e: &InterpOracleEntry) -> OracleEntry {
    OracleEntry {
        name: e.name.clone(),
        args: e.args.clone(),
        expected_value: e.expected_value.clone(),
        expected_exception: e.expected_exception.clone(),
        expected_reason: e.expected_reason.clone(),
    }
}

// ---------------------------------------------------------------------------
// Main oracle test
// ---------------------------------------------------------------------------

/// Assert every entry in `interp_oracle.toml` holds against DREAM's interpreter.
///
/// Loads each fixture once (grouped by the `fixture` field), runs the
/// function named in each entry, and asserts the result against the oracle.
#[test]
fn interp_oracle_passes() {
    use dreamvm_test_harness::Harness;
    use std::collections::HashMap;

    // Read and parse the extended oracle file.
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/interp_oracle.toml"
    );
    let toml_text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle file {oracle_path}: {e}"));
    let oracle: InterpOracleFile = toml::from_str(&toml_text)
        .unwrap_or_else(|e| panic!("failed to parse oracle file {oracle_path}: {e}"));

    assert_eq!(
        oracle.provenance.otp_version, "28.3",
        "oracle provenance otp_version mismatch"
    );

    // Group entries by fixture name so we load each fixture only once.
    let mut by_fixture: HashMap<String, Vec<&InterpOracleEntry>> = HashMap::new();
    for entry in &oracle.entries {
        by_fixture
            .entry(entry.fixture.clone())
            .or_default()
            .push(entry);
    }

    let mut total_verified: usize = 0;

    // Sort fixture names for deterministic test output.
    let mut fixture_names: Vec<String> = by_fixture.keys().cloned().collect();
    fixture_names.sort();

    for fixture_name in &fixture_names {
        let entries = &by_fixture[fixture_name];

        let mut harness = Harness::new();
        harness
            .load_fixture(fixture_name)
            .unwrap_or_else(|e| panic!("load_fixture({fixture_name:?}) failed: {e}"));

        for entry in entries {
            let args: Vec<Term> = entry.args.iter().map(|a| parse_arg(a)).collect();
            // Scheduled entries (self-send / receive) require the multi-process
            // scheduler so the mailbox is live. Plain call_function drops sends
            // because there is no process table; the receive always times out.
            let call_result: CallResult = if entry.scheduled {
                harness.run_scheduled(fixture_name, &entry.function, &args)
            } else {
                harness.call(fixture_name, &entry.function, &args)
            };
            let oracle_entry = to_oracle_entry(entry);
            assert_matches_oracle(&call_result, &oracle_entry);
            total_verified += 1;
        }
    }

    eprintln!(
        "interp_oracle_passes: {total_verified} entries verified against OTP {}",
        oracle.provenance.otp_version
    );
}

/// Smoke test: oracle file loads and parses cleanly via the shared schema.
///
/// Verifies that the extended fields (`fixture`, `function`) are silently
/// ignored by `load_oracle` (the shared `OracleEntry` schema).
#[test]
fn interp_oracle_file_loads_cleanly() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/interp_oracle.toml"
    );
    let oracle = load_oracle(oracle_path)
        .unwrap_or_else(|e| panic!("load_oracle({oracle_path:?}) failed: {e}"));
    assert!(
        !oracle.entries.is_empty(),
        "oracle must contain at least one entry"
    );
    assert_eq!(oracle.provenance.otp_version, "28.3");
}
