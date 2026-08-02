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
fn hidden_subject_observes_exact_stateless_constants_without_changing_policy() {
    let report = census();
    let encode_hex = report["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| {
            entry["module"] == "binary"
                && entry["function"] == "encode_hex"
                && entry["arity"] == 1
                && entry["pole"] == "stateless"
        })
        .expect("the stock executable carries binary:encode_hex/1");
    assert_eq!(
        encode_hex["disposition"], "source-explicit-authoritative",
        "offline observation must not weaken the source policy"
    );
    assert_eq!(encode_hex["evaluated_shape"], "constant");
    assert!(encode_hex["capability"].is_null());

    let args = dreamvm_term::Term::cons(
        dreamvm_term::Term::binary(vec![0xab, 0xcd]),
        dreamvm_term::Term::nil(),
    );
    let args_hex = hex(&dreamvm_etf::term_to_binary(&args).unwrap());
    let target = Command::cargo_bin("dreamvm")
        .unwrap()
        .args([
            "__native-cost-subject",
            "--identity",
            encode_hex["identity"].as_str().unwrap(),
            "--fingerprint",
            encode_hex["fingerprint_sha256"].as_str().unwrap(),
            "--args-etf-hex",
            &args_hex,
            "--iterations",
            "2",
            "--mode",
            "target",
        ])
        .output()
        .expect("source-explicit constant subject runs");
    assert!(
        target.status.success(),
        "{}",
        String::from_utf8_lossy(&target.stderr)
    );
    let target: serde_json::Value = serde_json::from_slice(&target.stdout).unwrap();
    let expected = dreamvm_etf::term_to_binary(&dreamvm_term::Term::binary(b"ABCD".to_vec()))
        .expect("expected result encodes");
    assert_eq!(
        target["outcome_etf_sha256"],
        format!("{:x}", Sha256::digest(expected))
    );

    let mc_iterator = report["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| {
            entry["module"] == "erts_internal"
                && entry["function"] == "mc_iterator"
                && entry["arity"] == 1
        })
        .expect("the stock executable carries the map-comprehension entry");
    assert_eq!(
        mc_iterator["disposition"], "body-continuation-intercept-report-only",
        "continuation-owned map iteration must not become a measurement subject"
    );
    assert!(
        !report["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["disposition"] == "eligible-default-advisory"),
        "the production executable intentionally carries no advisory measurement rows"
    );

    let identity = mc_iterator["identity"].as_str().unwrap();
    let fingerprint = mc_iterator["fingerprint_sha256"].as_str().unwrap();
    let args = dreamvm_term::Term::cons(
        dreamvm_term::Term::map_from_pairs(Vec::new()),
        dreamvm_term::Term::nil(),
    );
    let args_hex = hex(&dreamvm_etf::term_to_binary(&args).unwrap());

    let rejected = Command::cargo_bin("dreamvm")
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
            "1",
            "--mode",
            "target",
        ])
        .output()
        .expect("continuation-owned subject is rejected");
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains(
        "only capability-free normal stateless DREAM constants with descriptor-owned charging are observable"
    ));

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

    let control = Command::cargo_bin("dreamvm")
        .unwrap()
        .args([
            "__native-cost-subject",
            "--identity",
            encode_hex["identity"].as_str().unwrap(),
            "--fingerprint",
            encode_hex["fingerprint_sha256"].as_str().unwrap(),
            "--args-etf-hex",
            &args_hex,
            "--iterations",
            "2",
            "--mode",
            "control",
        ])
        .output()
        .expect("equal-arity control runs");
    assert!(
        control.status.success(),
        "{}",
        String::from_utf8_lossy(&control.stderr)
    );
    let control: serde_json::Value = serde_json::from_slice(&control.stdout).unwrap();
    let expected = dreamvm_etf::term_to_binary(&dreamvm_term::Term::nil()).unwrap();
    assert_eq!(
        control["outcome_etf_sha256"],
        format!("{:x}", Sha256::digest(expected))
    );
}
