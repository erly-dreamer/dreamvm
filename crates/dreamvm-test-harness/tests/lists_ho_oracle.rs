#![cfg(feature = "runtime")]

//! Exact scheduled replay for every higher-order entry in `lists_oracle.toml`.
//!
//! The layer-6 direct runner cannot invoke a real BEAM closure, so it keeps
//! skipping `ho_only` entries. This workspace-level replay loads the committed
//! closure fixture compiled with the pinned OTP, enters each export through the
//! scheduler, and compares the complete return or exception through the shared
//! oracle assertion.

use dreamvm_test_harness::{OracleEntry, OracleProvenance, assert_matches_oracle, init_tracing};

#[derive(Debug, serde::Deserialize)]
struct ListsOracleFile {
    provenance: OracleProvenance,
    entries: Vec<ListsOracleEntry>,
}

#[derive(Debug, serde::Deserialize)]
struct ListsOracleEntry {
    function: String,
    #[serde(default)]
    ho_only: bool,
    #[serde(flatten)]
    oracle: OracleEntry,
}

#[test]
fn every_ho_only_entry_matches_the_pinned_otp_oracle() {
    init_tracing();

    let oracle: ListsOracleFile = toml::from_str(include_str!(
        "../../dreamvm-bif-lists/tests/oracles/lists_oracle.toml"
    ))
    .expect("committed lists oracle must parse");
    assert_eq!(
        oracle.provenance.otp_version, "29.0.5",
        "lists oracle must retain the pinned OTP provenance"
    );

    let mut harness = dreamvm_test_harness::Harness::new();
    harness
        .load_fixture("lists_ho_oracle")
        .expect("committed higher-order lists closure fixture must load");

    let mut executed = 0usize;
    for entry in oracle.entries.iter().filter(|entry| entry.ho_only) {
        assert!(
            !entry.function.is_empty(),
            "ho_only entry {:?} must retain its lists function name",
            entry.oracle.name
        );
        assert!(
            entry.oracle.args.is_empty(),
            "ho_only entry {:?} stores its arguments in the closure fixture",
            entry.oracle.name
        );
        let result = harness.run_scheduled("lists_ho_oracle", &entry.oracle.name, &[]);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_matches_oracle(&result, &entry.oracle);
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_matches_oracle(result, &entry.oracle);
        executed += 1;
    }

    assert_eq!(
        executed, 10,
        "the pinned lists oracle must execute every current ho_only entry"
    );

    eprintln!(
        "lists higher-order oracle: {executed} entries executed through real closures against OTP {}",
        oracle.provenance.otp_version
    );
}
