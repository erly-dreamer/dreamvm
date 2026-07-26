//! End-to-end contract for the executable-specific Rustler compatibility report.

use assert_cmd::Command;

fn report() -> serde_json::Value {
    let output = Command::cargo_bin("dreamvm")
        .expect("dreamvm binary builds")
        .args(["inspect", "rustler-compatibility", "--json"])
        .output()
        .expect("Rustler compatibility report runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("versioned JSON")
}

#[test]
fn plain_cli_reports_the_fixed_profile_without_claiming_manifest_coverage() {
    let report = report();
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["profile"], "rustler-0.37.4-high-level-source-shim");
    assert!(report["build"].is_null());
    assert_eq!(
        report["ledger_authority"],
        "docs/rust-interop/18-rustler-shim-roadmap.md"
    );
    assert_eq!(
        report["crates"].as_array().map(Vec::len),
        Some(0),
        "the stock CLI links no application Rustler crate"
    );
    assert!(
        report["executable"]["sha256"]
            .as_str()
            .is_some_and(|hash| hash.len() == 64)
    );
    for section in ["supported", "caveats", "permanent_declines"] {
        assert!(
            report[section]
                .as_array()
                .is_some_and(|entries| !entries.is_empty()),
            "{section} must remain an explicit ledger"
        );
    }
    assert!(
        report["coverage_gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| gap["kind"] == "build-provenance-unavailable")
    );
    assert!(
        report["coverage_gaps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| gap["kind"] == "static-inventory-only")
    );
}

#[test]
fn human_report_leads_with_subject_and_limits() {
    Command::cargo_bin("dreamvm")
        .unwrap()
        .args(["inspect", "rustler-compatibility"])
        .assert()
        .success()
        .stdout(predicates::str::contains("Rustler compatibility inventory"))
        .stdout(predicates::str::contains(
            "Profile: rustler-0.37.4-high-level-source-shim",
        ))
        .stdout(predicates::str::contains("Permanent declines:"))
        .stdout(predicates::str::contains("- raw-c-nif-abi"))
        .stdout(predicates::str::contains("Coverage gaps:"))
        .stdout(predicates::str::contains(
            "- build-provenance-unavailable [native manifest entries]",
        ));
}
