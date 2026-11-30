#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

#[path = "common/micro_oracle_harness.rs"]
mod micro_oracle_harness;

use std::collections::BTreeMap;
use std::path::Path;

use erly_etf::Term;
use micro_oracle_harness::{DualExecOutcome, MicroCoreHarness, integer_term, parse_term_notation};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct InterpOracleFile {
    provenance: InterpOracleProvenance,
    entries: Vec<InterpOracleEntry>,
}

#[derive(Debug, Deserialize)]
struct InterpOracleProvenance {
    otp_version: String,
}

#[derive(Debug, Deserialize)]
struct InterpOracleEntry {
    name: String,
    fixture: String,
    function: String,
    args: Vec<String>,
    expected_value: Option<String>,
    expected_exception: Option<String>,
    #[serde(default)]
    expected_reason: Option<String>,
    #[serde(default)]
    scheduled: bool,
    #[serde(default)]
    known_divergence: Option<String>,
}

fn parse_arg(s: &str) -> Result<Term, String> {
    let s = s.trim();
    if let Ok(i) = s.parse::<i64>() {
        return Ok(integer_term(i));
    }
    parse_term_notation(s).map_err(|e| format!("bad arg {s:?}: {e}"))
}

/// What a row expects, parsed from its notation strings.
enum Expected {
    Value(Term),
    /// An exception's class and reason. Stacktraces are not part of the stored oracle.
    Exception {
        class: String,
        reason: Term,
    },
}

fn parse_expected(entry: &InterpOracleEntry) -> Result<Expected, String> {
    match (
        &entry.expected_value,
        &entry.expected_exception,
        &entry.expected_reason,
    ) {
        (Some(value), None, None) => parse_term_notation(value)
            .map(Expected::Value)
            .map_err(|e| format!("bad expected_value {value:?}: {e}")),
        (None, Some(class), Some(reason)) => parse_term_notation(reason)
            .map(|reason| Expected::Exception {
                class: class.clone(),
                reason,
            })
            .map_err(|e| format!("bad expected_reason {reason:?}: {e}")),
        _ => Err(
            "a row needs either expected_value, or expected_exception with expected_reason"
                .to_string(),
        ),
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("non-string panic")
}

fn fixture_requires_otp_json(fixture: &str) -> bool {
    matches!(
        fixture,
        "json_decode_unicode" | "json_differential" | "json_encode2_decode3"
    )
}

/// A fresh harness with `fixture_name` and the OTP modules it calls loaded.
fn fixture_harness(fixture_name: &str) -> MicroCoreHarness {
    let mut harness = MicroCoreHarness::new();
    if fixture_requires_otp_json(fixture_name) {
        harness.load_shared_fixture("otp/json");
    }
    if fixture_name == "bitstring_badarg" {
        harness.load_shared_fixture("otp/binary");
    }
    if fixture_name == "base64_differential" {
        harness.load_shared_fixture("otp/base64");
    }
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
            harness.load_shared_fixture(dep);
        }
    }
    harness.load_shared_fixture(fixture_name);
    harness
}

#[test]
fn interp_oracle_429_entries_dual_engine_interp_and_cranelift_jit_otp29() {
    let oracle_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracles/interp_oracle.toml");
    let toml_text = std::fs::read_to_string(&oracle_path).expect("read interp_oracle.toml");
    let oracle: InterpOracleFile = toml::from_str(&toml_text).expect("parse interp_oracle.toml");

    assert_eq!(oracle.provenance.otp_version, "29.1.2");
    assert_eq!(oracle.entries.len(), 429);

    let mut by_fixture: BTreeMap<String, Vec<&InterpOracleEntry>> = BTreeMap::new();
    for entry in &oracle.entries {
        by_fixture
            .entry(entry.fixture.clone())
            .or_default()
            .push(entry);
    }

    let mut passed = 0usize;
    let mut xfail_verified = 0usize;
    let mut failures: Vec<String> = Vec::new();

    for (fixture_name, entries) in &by_fixture {
        let mut harness = match std::panic::catch_unwind(|| fixture_harness(fixture_name)) {
            Ok(h) => h,
            Err(payload) => {
                let msg = panic_message(payload.as_ref());
                for entry in entries {
                    failures.push(format!(
                        "[{} / {}:{}] LOAD FAILED: {msg}",
                        entry.name, fixture_name, entry.function
                    ));
                }
                continue;
            }
        };

        for entry in entries {
            let row = format!(
                "[{} / {}:{} (sched={})]",
                entry.name, fixture_name, entry.function, entry.scheduled
            );
            let parsed = entry
                .args
                .iter()
                .map(|a| parse_arg(a))
                .collect::<Result<Vec<Term>, String>>()
                .and_then(|args| Ok((args, parse_expected(entry)?)));
            let (args, expected) = match parsed {
                Ok(parsed) => parsed,
                Err(e) => {
                    failures.push(format!("{row} MALFORMED ROW: {e}"));
                    continue;
                }
            };
            let call_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                harness.call_dual(fixture_name, &entry.function, &args, entry.scheduled)
            }));

            let outcome = match call_res {
                Ok(o) => o,
                Err(payload) => {
                    failures.push(format!("{row} PANIC: {}", panic_message(payload.as_ref())));
                    // The panic may have left the harness mid-call; later rows get a fresh one.
                    harness = fixture_harness(fixture_name);
                    continue;
                }
            };

            if let Some(div_reason) = &entry.known_divergence {
                let Expected::Value(exp_term) = &expected else {
                    failures.push(format!("{row} KNOWN_DIVERGENCE on a non-value row"));
                    continue;
                };
                match outcome {
                    DualExecOutcome::Value(got) if got != *exp_term => {
                        xfail_verified += 1;
                    }
                    DualExecOutcome::Value(got) => {
                        failures.push(format!(
                            "{row} KNOWN_DIVERGENCE tripwire: now matches OTP ({got:?}) — drop known_divergence ({div_reason})"
                        ));
                    }
                    other => {
                        failures.push(format!(
                            "{row} KNOWN_DIVERGENCE unexpected non-value: {other:?}"
                        ));
                    }
                }
                continue;
            }

            match (expected, outcome) {
                (Expected::Value(exp), DualExecOutcome::Value(got)) if got == exp => passed += 1,
                (
                    Expected::Exception {
                        class: exp_class,
                        reason: exp_reason,
                    },
                    DualExecOutcome::Exception { class, reason },
                ) if class == exp_class && reason == exp_reason => passed += 1,
                (Expected::Value(exp), other) => {
                    failures.push(format!("{row} expected Value({exp:?}), got {other:?}"));
                }
                (Expected::Exception { class, reason }, other) => {
                    failures.push(format!(
                        "{row} expected Exception({class}, {reason:?}), got {other:?}"
                    ));
                }
            }
        }
    }

    eprintln!(
        "interp_oracle_dual_engine_otp29: passed={passed}, xfail={xfail_verified}, failed={} (total=429)",
        failures.len()
    );
    assert!(
        failures.is_empty(),
        "interp_oracle_dual_engine_otp29 had {} / 429 failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
