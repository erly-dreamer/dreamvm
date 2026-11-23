#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

#[path = "common/micro_oracle_harness.rs"]
mod micro_oracle_harness;

use std::collections::BTreeMap;

use micro_oracle_harness::{
    DualExecOutcome, MicroCoreHarness, bucket_c_fixture_dir, parse_term_notation,
};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct BucketCManifest {
    otp_release: String,
    erts_version: String,
    modules: Vec<BucketCModuleEntry>,
}

#[derive(Debug, Deserialize)]
struct BucketCModuleEntry {
    module: String,
    beam_file: String,
    results: BTreeMap<String, String>,
}

#[test]
fn all_8_bucket_c_beam_fixtures_match_otp29_across_interp_and_cranelift_jit() {
    let dir = bucket_c_fixture_dir();
    let manifest_text = std::fs::read_to_string(dir.join("otp29_oracle_manifest.json"))
        .expect("read otp29_oracle_manifest.json");
    let manifest: BucketCManifest =
        serde_json::from_str(&manifest_text).expect("parse otp29_oracle_manifest.json");
    assert_eq!(manifest.otp_release, "29");
    assert_eq!(manifest.erts_version, "17.1.1");
    assert_eq!(manifest.modules.len(), 8);

    let mut harness = MicroCoreHarness::new();
    harness.load_shared_fixture("otp/proplists");
    harness.load_otp_stdlib_module("timer");

    for m in &manifest.modules {
        let bytes = std::fs::read(dir.join(&m.beam_file))
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", m.beam_file));
        harness.load_beam_bytes(&bytes, &m.module);
    }

    let mut total_cases = 0usize;
    let mut failures: Vec<String> = Vec::new();

    for m in &manifest.modules {
        for (fa, raw_expected) in &m.results {
            let (fun_name, arity_str) = fa
                .split_once('/')
                .unwrap_or_else(|| panic!("invalid F/A key {fa:?}"));
            assert_eq!(arity_str, "0", "Bucket-C manifest entries take 0 args");
            let clean_expected = raw_expected
                .split("=ERROR REPORT====")
                .next()
                .unwrap()
                .trim();
            let expected_term = parse_term_notation(clean_expected).unwrap_or_else(|e| {
                panic!(
                    "failed to parse Bucket-C expected value for {}:{} ({clean_expected:?}): {e}",
                    m.module, fa
                )
            });

            total_cases += 1;
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                harness.call_dual(&m.module, fun_name, &[], true)
            }));
            match res {
                Ok(DualExecOutcome::Value(got)) if got == expected_term => {}
                Ok(other) => {
                    failures.push(format!(
                        "{}:{}: expected Value({clean_expected}), got {other:?}",
                        m.module, fa
                    ));
                }
                Err(panic_payload) => {
                    let msg = panic_payload
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| panic_payload.downcast_ref::<&str>().copied())
                        .unwrap_or("unknown panic");
                    failures.push(format!("{}:{}: PANICKED: {msg}", m.module, fa));
                }
            }
        }
    }

    assert!(
        failures.is_empty(),
        "Bucket-C dual-engine oracle had {} / {} failures:\n{}",
        failures.len(),
        total_cases,
        failures.join("\n")
    );
    eprintln!(
        "bucket_c_dual_engine_oracle: {total_cases}/{total_cases} entries across 8 modules matched Interp == Cranelift JIT == OTP 29.0.5"
    );
}
