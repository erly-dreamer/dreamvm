//! End-to-end contract for the plain executable's advisory native-cost census.

use assert_cmd::Command;
use sha2::{Digest, Sha256};

fn sha256_json(value: &serde_json::Value) -> String {
    format!("{:x}", Sha256::digest(serde_json::to_vec(value).unwrap()))
}

fn census() -> serde_json::Value {
    let output = Command::cargo_bin("dreamvm")
        .expect("dreamvm binary builds")
        .args(["inspect", "native-costs", "--json"])
        .output()
        .expect("native-cost census runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("canonical JSON")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn plain_cli_emits_the_versioned_live_inventory() {
    let mut report = census();
    assert_eq!(report["schema_version"], 1);
    assert!(report["build"].is_null(), "the plain CLI is not generated");
    assert_eq!(
        report["semantic_hash_basis"],
        "dreamvm.native-costs.entry-semantics.v1"
    );
    assert!(
        report["entries"]
            .as_array()
            .is_some_and(|entries| !entries.is_empty())
    );
    for pole in ["stateless", "process", "env"] {
        assert!(
            report["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["pole"] == pole),
            "plain executable omitted the {pole} inventory"
        );
    }
    assert!(
        report["executable"]["sha256"]
            .as_str()
            .is_some_and(|hash| hash.len() == 64)
    );

    let entries = report["entries"].as_array_mut().unwrap();
    let mut semantic_entries = Vec::with_capacity(entries.len());
    for entry in entries {
        let expected = entry["fingerprint_sha256"].as_str().unwrap().to_owned();
        let object = entry.as_object_mut().unwrap();
        object.remove("fingerprint_basis");
        object.remove("fingerprint_sha256");
        assert_eq!(sha256_json(entry), expected);
        semantic_entries.push(entry.clone());
    }
    let expected_inventory = report["semantic_inventory_sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        sha256_json(&serde_json::Value::Array(semantic_entries)),
        expected_inventory,
        "the report alone must contain enough canonical data to recompute its semantic hash"
    );
}

#[test]
fn hidden_subject_runs_only_an_exact_eligible_stateless_entry() {
    let report = census();
    let eligible = report["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| {
            entry["module"] == "erts_internal"
                && entry["function"] == "mc_iterator"
                && entry["arity"] == 1
                && entry["disposition"] == "eligible-default-advisory"
        })
        .expect("the stock executable carries the safe default-cost canary");
    let identity = eligible["identity"].as_str().unwrap();
    let fingerprint = eligible["fingerprint_sha256"].as_str().unwrap();
    let args = dreamvm_term::Term::cons(
        dreamvm_term::Term::map_from_pairs(Vec::new()),
        dreamvm_term::Term::nil(),
    );
    let args_hex = hex(&dreamvm_etf::term_to_binary(&args).unwrap());

    let target = Command::cargo_bin("dreamvm")
        .unwrap()
        .args([
            "__native-cost-subject",
            "--identity",
            identity,
            "--fingerprint",
            fingerprint,
            "--args-etf-hex",
            &args_hex,
            "--iterations",
            "3",
            "--mode",
            "target",
        ])
        .output()
        .expect("target subject runs");
    assert!(
        target.status.success(),
        "{}",
        String::from_utf8_lossy(&target.stderr)
    );
    let target: serde_json::Value = serde_json::from_slice(&target.stdout).unwrap();
    assert_eq!(
        target["basis"],
        "dreamvm.native-costs.measurement-subject.v1"
    );
    assert_eq!(
        target["semantic_inventory_sha256"],
        report["semantic_inventory_sha256"]
    );
    assert_eq!(target["identity"], identity);
    assert_eq!(target["fingerprint_sha256"], fingerprint);
    assert_eq!(target["mode"], "target");
    assert_eq!(target["warmup_iterations"], 64);
    assert_eq!(target["iterations"], 3);

    let control = Command::cargo_bin("dreamvm")
        .unwrap()
        .args([
            "__native-cost-subject",
            "--identity",
            identity,
            "--fingerprint",
            fingerprint,
            "--args-etf-hex",
            &args_hex,
            "--iterations",
            "3",
            "--mode",
            "control",
        ])
        .output()
        .expect("control subject runs");
    assert!(
        control.status.success(),
        "{}",
        String::from_utf8_lossy(&control.stderr)
    );
    let control: serde_json::Value = serde_json::from_slice(&control.stdout).unwrap();
    assert_eq!(control["mode"], "control");
    assert_eq!(control["args_etf_sha256"], target["args_etf_sha256"]);
    assert_ne!(
        control["outcome_etf_sha256"], target["outcome_etf_sha256"],
        "the raw-Term no-op control must remain distinct from the target shim"
    );

    let mut stale = fingerprint.to_owned();
    stale.replace_range(..1, if stale.starts_with('0') { "1" } else { "0" });
    let rejected = Command::cargo_bin("dreamvm")
        .unwrap()
        .args([
            "__native-cost-subject",
            "--identity",
            identity,
            "--fingerprint",
            &stale,
            "--args-etf-hex",
            &args_hex,
            "--iterations",
            "1",
            "--mode",
            "target",
        ])
        .output()
        .expect("stale subject is rejected");
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("fingerprint is stale"));

    let explicit = report["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| {
            entry["pole"] == "stateless" && entry["disposition"] == "source-explicit-authoritative"
        })
        .unwrap();
    let rejected = Command::cargo_bin("dreamvm")
        .unwrap()
        .args([
            "__native-cost-subject",
            "--identity",
            explicit["identity"].as_str().unwrap(),
            "--fingerprint",
            explicit["fingerprint_sha256"].as_str().unwrap(),
            "--args-etf-hex",
            &args_hex,
            "--iterations",
            "1",
            "--mode",
            "target",
        ])
        .output()
        .expect("explicit entry is rejected");
    assert!(!rejected.status.success());
    assert!(
        String::from_utf8_lossy(&rejected.stderr).contains("only normal stateless DREAM defaults")
    );
}
