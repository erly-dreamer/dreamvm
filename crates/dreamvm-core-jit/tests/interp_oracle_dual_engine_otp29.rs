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

fn parse_arg(s: &str) -> Term {
    let s = s.trim();
    if let Ok(i) = s.parse::<i64>() {
        return integer_term(i);
    }
    parse_term_notation(s).unwrap_or_else(|e| panic!("failed to parse arg {s:?}: {e}"))
}

fn fixture_requires_otp_json(fixture: &str) -> bool {
    matches!(
        fixture,
        "json_decode_unicode" | "json_differential" | "json_encode2_decode3"
    )
}

#[test]
fn interp_oracle_429_entries_dual_engine_interp_and_cranelift_jit_otp29() {
    let oracle_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-interp/tests/oracles/interp_oracle.toml");
    let toml_text = std::fs::read_to_string(&oracle_path).expect("read interp_oracle.toml");
    let oracle: InterpOracleFile = toml::from_str(&toml_text).expect("parse interp_oracle.toml");

    assert_eq!(oracle.provenance.otp_version, "29.0.5");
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
        let setup_res = std::panic::catch_unwind(|| {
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
        });

        let mut harness = match setup_res {
            Ok(h) => h,
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("load panic");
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
            let args: Vec<Term> = entry.args.iter().map(|a| parse_arg(a)).collect();
            let call_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                harness.call_dual(fixture_name, &entry.function, &args, entry.scheduled)
            }));

            let outcome = match call_res {
                Ok(o) => o,
                Err(payload) => {
                    let msg = payload
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| payload.downcast_ref::<&str>().copied())
                        .unwrap_or("exec panic");
                    failures.push(format!(
                        "[{} / {}:{} (sched={})] PANIC: {msg}",
                        entry.name, fixture_name, entry.function, entry.scheduled
                    ));
                    continue;
                }
            };

            if let Some(div_reason) = &entry.known_divergence {
                let exp_str = entry.expected_value.as_deref().unwrap();
                let exp_term = parse_term_notation(exp_str).unwrap();
                match outcome {
                    DualExecOutcome::Value(got) if got != exp_term => {
                        xfail_verified += 1;
                    }
                    DualExecOutcome::Value(got) => {
                        failures.push(format!(
                            "[{} / {}:{}] KNOWN_DIVERGENCE tripwire: now matches OTP ({got:?}) — drop known_divergence ({div_reason})",
                            entry.name, fixture_name, entry.function
                        ));
                    }
                    other => {
                        failures.push(format!(
                            "[{} / {}:{}] KNOWN_DIVERGENCE unexpected non-value: {other:?}",
                            entry.name, fixture_name, entry.function
                        ));
                    }
                }
                continue;
            }

            match (&entry.expected_value, &entry.expected_exception) {
                (Some(exp_str), None) => {
                    let expected = parse_term_notation(exp_str).unwrap_or_else(|e| {
                        panic!("bad expected_value {exp_str:?} on {}: {e}", entry.name)
                    });
                    match outcome {
                        DualExecOutcome::Value(got) if got == expected => {
                            passed += 1;
                        }
                        other => {
                            failures.push(format!(
                                "[{} / {}:{} (sched={})] expected Value({exp_str}), got {other:?}",
                                entry.name, fixture_name, entry.function, entry.scheduled
                            ));
                        }
                    }
                }
                (None, Some(exp_class)) => match outcome {
                    DualExecOutcome::Exception { class, reason } => {
                        if class != *exp_class {
                            failures.push(format!(
                                "[{} / {}:{} (sched={})] expected class {exp_class:?}, got {class:?} (reason={reason:?})",
                                entry.name, fixture_name, entry.function, entry.scheduled
                            ));
                            continue;
                        }
                        if let Some(rsn_str) = &entry.expected_reason {
                            let exp_rsn = parse_term_notation(rsn_str).unwrap_or_else(|e| {
                                panic!("bad expected_reason {rsn_str:?} on {}: {e}", entry.name)
                            });
                            if reason != exp_rsn {
                                failures.push(format!(
                                    "[{} / {}:{} (sched={})] expected reason {rsn_str} ({exp_rsn:?}), got {reason:?}",
                                    entry.name, fixture_name, entry.function, entry.scheduled
                                ));
                                continue;
                            }
                        }
                        passed += 1;
                    }
                    other => {
                        failures.push(format!(
                            "[{} / {}:{} (sched={})] expected Exception({exp_class}), got {other:?}",
                            entry.name, fixture_name, entry.function, entry.scheduled
                        ));
                    }
                },
                _ => panic!("malformed oracle entry {}", entry.name),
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
