#![cfg(feature = "runtime")]

use dreamvm_test::harness::{
    Harness, OracleEntry, OracleProvenance, assert_matches_oracle, init_tracing,
};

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
        "../../../dreamvm-bif-stdlib/tests/oracles/lists_oracle.toml"
    ))
    .expect("committed lists oracle must parse");
    assert_eq!(
        oracle.provenance.otp_version, "29.1.2",
        "lists oracle must retain the pinned OTP provenance"
    );

    let mut harness = Harness::new();
    for name in ["otp/erlang", "otp/erts_internal", "otp/lists", "otp/maps"] {
        harness
            .load_bytes(dreamvm_test_support::fixtures::fixture_bytes(name), name)
            .expect("otp baseline fixture must load");
    }
    harness
        .load_bytes(
            dreamvm_test_support::fixtures::fixture_bytes("lists_ho_oracle"),
            "lists_ho_oracle",
        )
        .expect("committed higher-order lists closure fixture must load");

    // The committed fixture is the closure authority for `ho_only` rows: each
    // export body must actually call the `lists` function its oracle row
    // declares, so stale function metadata cannot pass unnoticed.
    let fixture_source = include_str!("../../../dreamvm-test-support/sources/lists_ho_oracle.erl");
    let mut executed = 0usize;
    for entry in oracle.entries.iter().filter(|entry| entry.ho_only) {
        let export_header = format!("\n{}() ->", entry.oracle.name);
        let export_body = fixture_source
            .split_once(&export_header)
            .and_then(|(_, rest)| rest.split_once(".\n").or_else(|| rest.split_once('.')))
            .map(|(body, _)| body)
            .unwrap_or_else(|| {
                panic!(
                    "ho_only entry {:?} missing export clause in lists_ho_oracle.erl",
                    entry.oracle.name
                )
            });
        assert!(
            export_body.contains(&format!("lists:{}(", entry.function)),
            "ho_only entry {:?} declares lists:{} but its export clause in lists_ho_oracle.erl is {:?}",
            entry.oracle.name,
            entry.function,
            export_body.trim()
        );
        assert!(
            entry.oracle.args.is_empty(),
            "ho_only entry {:?} stores its arguments in the closure fixture",
            entry.oracle.name
        );
        let result = harness.run_scheduled("lists_ho_oracle", &entry.oracle.name, &[]);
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
