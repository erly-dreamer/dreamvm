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

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::{
    CallResult, OracleEntry, assert_matches_oracle, gen_oracle_input, load_oracle,
};
use erly_etf::Term;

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
    /// When `Some(reason)`, this entry pins a KNOWN DREAM-vs-OTP divergence.
    /// Per ADR 0008 the oracle still carries OTP's CORRECT value (never
    /// DREAM's wrong output). Instead of asserting DREAM matches, the test
    /// asserts DREAM does NOT match -- proving the divergence is still present
    /// -- and prints the routing note. This is an xfail tripwire: once the bug
    /// is fixed and DREAM matches OTP, this entry FAILS here, forcing whoever
    /// fixed it to drop the flag so the entry becomes a normal match. `reason`
    /// names the fix destination (e.g. H1). Defaults to `None`.
    #[serde(default)]
    known_divergence: Option<String>,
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
        return integer(i);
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

/// Assert a KNOWN DREAM-vs-OTP divergence is still present (the xfail path).
///
/// The oracle entry carries OTP's correct `expected_value` (ADR 0008: the
/// oracle never encodes DREAM's wrong output). DREAM is known to differ, so we
/// assert it does NOT produce the OTP value. If DREAM ever starts matching --
/// i.e. the bug was fixed -- this panics, which is the intended tripwire:
/// whoever fixed it must remove the `known_divergence` flag so the entry
/// becomes a normal match. Only value entries carry known divergences today.
fn assert_known_divergence(entry: &InterpOracleEntry, call_result: &CallResult, reason: &str) {
    let expected_str = entry
        .expected_value
        .as_deref()
        .expect("a known_divergence entry must carry an expected_value (OTP's correct value)");
    let expected = dreamvm_test_harness::parse_term_notation(expected_str)
        .unwrap_or_else(|e| panic!("oracle expected_value {expected_str:?} failed to parse: {e}"));
    let got = match &call_result.result {
        Ok(t) => portable(t.clone()),
        Err(e) => panic!(
            "known-divergence entry {:?}: expected DREAM to return a value (it diverges in the \
             VALUE, not by raising), but it errored: {e}",
            entry.name
        ),
    };
    assert_ne!(
        got, expected,
        "known-divergence entry {:?} now MATCHES OTP ({expected:?}). The divergence was fixed \
         ({reason}); drop `known_divergence` from this oracle entry so it asserts a normal match.",
        entry.name
    );
    eprintln!(
        "interp_oracle: KNOWN DIVERGENCE {:?}: DREAM={:?} vs OTP={:?} -- {reason}",
        entry.name, got, expected
    );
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
        oracle.provenance.otp_version, "29.0.5",
        "oracle provenance otp_version mismatch"
    );

    assert!(
        !oracle.entries.is_empty(),
        "interp_oracle.toml has no entries"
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
        // Some fixtures call into OTP stdlib modules not in the harness baseline
        // (otp/lists and otp/maps). Load extras before the fixture so CallExt
        // dispatch resolves them at call time without a code-path lookup.
        if gen_oracle_input::interp_fixture_requires_otp_json(fixture_name) {
            harness
                .load_fixture("otp/json")
                .expect("otp/json.beam must load for the json fixtures");
        }
        if fixture_name == "bitstring_badarg" {
            harness
                .load_fixture("otp/binary")
                .expect("OTP binary wrappers load for bitstring validation");
        }
        if fixture_name == "base64_differential" {
            harness
                .load_fixture("otp/base64")
                .expect("otp/base64.beam must load for the base64_differential fixture");
        }
        // uri_string is pure Erlang (RFC 3986); load it + its pure-Erlang deps
        // (the BIF-backed callees -- erlang/lists/maps/inet -- resolve natively;
        // the inet address parsers are dreamvm-bif-inet BIFs).
        if fixture_name == "uri_string_differential" {
            for dep in [
                "otp/binary",
                "otp/unicode_util",
                "otp/unicode",
                "otp/sets",
                "otp/string",
                "otp/proplists",
                "otp/uri_string",
            ] {
                harness
                    .load_fixture(dep)
                    .unwrap_or_else(|e| panic!("{dep}.beam must load for uri_string: {e}"));
            }
        }
        harness
            .load_fixture(fixture_name)
            .unwrap_or_else(|e| panic!("load_fixture({fixture_name:?}) failed: {e}"));

        for entry in entries {
            let args: Vec<Term> = entry.args.iter().map(|a| parse_arg(a)).collect();
            // Scheduled entries (self-send / receive) require the multi-process
            // scheduler so the mailbox is live. Plain call_function drops sends
            // because there is no process table; the receive always times out.
            let call_result: CallResult = if entry.scheduled {
                harness.run_scheduled_etf(fixture_name, &entry.function, &args)
            } else {
                harness.call(fixture_name, &entry.function, &args)
            };
            if let Err(dreamvm::VmError::CallError(error)) = &call_result.result
                && let dreamvm_interp::InterpError::OwnedUncaughtException(exception) =
                    error.as_ref()
                && entry.expected_value.is_some()
            {
                eprintln!(
                    "oracle {} raised {:?} with {:?}",
                    entry.name,
                    portable(exception.reason().clone()),
                    portable(exception.stacktrace().clone())
                );
            }
            let oracle_entry = to_oracle_entry(entry);
            match &entry.known_divergence {
                None => {
                    assert_matches_oracle(call_result, &oracle_entry);
                }
                Some(reason) => assert_known_divergence(entry, &call_result, reason),
            }
            total_verified += 1;
        }
    }

    assert_eq!(
        total_verified,
        oracle.entries.len(),
        "every interp_oracle.toml entry must be verified"
    );

    eprintln!(
        "interp_oracle_passes: {total_verified} entries verified against OTP {}",
        oracle.provenance.otp_version
    );
}

fn fixture_function_instructions<'a>(
    module: &'a dreamvm_ir::DreamModule,
    name: &str,
    arity: u32,
) -> (&'a dreamvm_ir::FunctionIr, &'a [dreamvm_ir::Instruction]) {
    let function = module
        .functions
        .iter()
        .find(|function| {
            function.arity == arity
                && module
                    .atom(function.name)
                    .is_some_and(|atom| atom.as_str() == name)
        })
        .unwrap_or_else(|| panic!("guards.beam must contain {name}/{arity}"));
    let start = *module
        .label_offsets
        .get(&function.entry)
        .expect("fixture function entry must resolve to an instruction offset");
    let end = module
        .functions
        .iter()
        .filter_map(|function| module.label_offsets.get(&function.entry).copied())
        .filter(|offset| *offset > start)
        .min()
        .unwrap_or(module.instructions.len());
    (function, &module.instructions[start..end])
}

/// Pin the generated guard fixture's actual opcode and local call edge before
/// using it as the boolean-guard workload.
#[test]
fn guards_fixture_ir_reaches_boolean_guard() {
    let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("guards"))
        .expect("the committed guards.beam must parse");
    let module = dreamvm_ir::lower(&parsed, &dreamvm_bif_erlang::BifTable::new())
        .expect("the committed guards.beam must lower");
    let (guard, guard_instructions) = fixture_function_instructions(&module, "boolean_guard", 1);
    assert!(
        guard_instructions.iter().any(|instruction| matches!(
            instruction,
            dreamvm_ir::Instruction::IsBoolean {
                src: dreamvm_ir::Operand::Register(dreamvm_ir::Register::X(0)),
                ..
            }
        )),
        "boolean_guard/1 must test its runtime argument with IsBoolean"
    );

    let (_, loop_instructions) =
        fixture_function_instructions(&module, "boolean_guard_repeat_loop", 4);
    assert!(
        loop_instructions
            .iter()
            .any(|instruction| match instruction {
                dreamvm_ir::Instruction::Call { label, .. }
                | dreamvm_ir::Instruction::CallOnly { label, .. } => *label == guard.entry,
                dreamvm_ir::Instruction::IsBoolean { .. } => true,
                _ => false,
            }),
        "boolean_guard_repeat_loop/4 must call boolean_guard/1 or inline IsBoolean"
    );
}

/// Pin the selected match-spec And/Or evaluator's error and arity boundaries
/// through the real fixture and owning VM Harness. The fixture checks the
/// complete result list before returning `ok`.
#[test]
fn f52_match_spec_boolean_semantic_controls() {
    use dreamvm_test_harness::{Harness, parse_term_notation};

    let mut harness = Harness::new();
    harness
        .load_fixture("otp/ets")
        .expect("OTP ETS wrapper fixture must load");
    harness
        .load_fixture("f52_match_spec_and_or")
        .expect("F52 match-spec consumer fixture must load");
    harness
        .run_scheduled_etf("f52_match_spec_and_or", "semantic_controls", &[])
        .expect_value(parse_term_notation("ok").expect("ok atom parses"));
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
    assert_eq!(oracle.provenance.otp_version, "29.0.5");
}
