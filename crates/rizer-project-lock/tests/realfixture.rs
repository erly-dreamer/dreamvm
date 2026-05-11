//! Real-fixture tests for rizer-project-lock.
//!
//! Four committed lock files from real open-source projects; each parses
//! to a `Lockfile` with the expected package count and a spot-check of
//! one entry's name, source, and checksum.

use rizer_project_lock::{PackageSource, parse_mix_lock, parse_rebar_lock};

// ---------------------------------------------------------------------------
// rebar3 fixtures
// ---------------------------------------------------------------------------

#[test]
fn rebar3_empty_fixture() {
    let bytes = include_bytes!("fixtures/rebar3_empty_rebar.lock");
    let lf = parse_rebar_lock(bytes).expect("rebar3_empty_rebar.lock should parse");
    assert!(
        lf.packages.is_empty(),
        "expected 0 packages, got {}",
        lf.packages.len()
    );
    // format_version is None for the bare-list form.
    assert_eq!(lf.format_version, None);
}

#[test]
fn observer_cli_rebar_fixture() {
    let bytes = include_bytes!("fixtures/observer_cli_rebar.lock");
    let lf = parse_rebar_lock(bytes).expect("observer_cli_rebar.lock should parse");

    // observer_cli has one hex dep: recon.
    assert_eq!(lf.packages.len(), 1, "expected 1 package");
    assert_eq!(lf.format_version.as_deref(), Some("1.2.0"));

    let recon = &lf.packages[0];
    assert_eq!(recon.name, "recon");
    assert_eq!(recon.level, Some(0));

    match &recon.source {
        PackageSource::Hex {
            package, version, ..
        } => {
            assert_eq!(package, "recon");
            assert_eq!(version, "2.5.6");
        }
        other => panic!("expected Hex source, got {other:?}"),
    }

    // checksums are None at v0.1 (second-term parsing deferred).
    assert!(recon.checksum_outer.is_none());
}

// ---------------------------------------------------------------------------
// mix.lock fixtures
// ---------------------------------------------------------------------------

#[test]
fn uniq_mix_fixture() {
    let bytes = include_bytes!("fixtures/uniq_mix.lock");
    let lf = parse_mix_lock(bytes).expect("uniq_mix.lock should parse");

    // uniq mix.lock has 14 hex entries (as of the committed fixture).
    assert!(
        lf.packages.len() >= 10,
        "expected at least 10 packages, got {}",
        lf.packages.len()
    );
    assert_eq!(lf.format_version, None);

    // Spot-check: "telemetry" is present as a hex entry with rebar3 build tool.
    let telemetry = lf
        .packages
        .iter()
        .find(|p| p.name == "telemetry")
        .expect("telemetry should be present in uniq_mix.lock");

    match &telemetry.source {
        PackageSource::Hex {
            package,
            version,
            build_tools,
            repo,
        } => {
            assert_eq!(package, "telemetry");
            assert_eq!(version, "1.3.0");
            assert_eq!(build_tools, &["rebar3"]);
            assert_eq!(repo.as_deref(), Some("hexpm"));
        }
        other => panic!("expected Hex source for telemetry, got {other:?}"),
    }
    // Checksums must be populated from the mix.lock hex entry.
    assert!(
        telemetry.checksum_outer.is_some(),
        "outer checksum should be present"
    );
    assert!(
        telemetry.checksum_inner.is_some(),
        "inner checksum should be present"
    );
}

#[test]
fn postgrex_mix_fixture() {
    let bytes = include_bytes!("fixtures/postgrex_mix.lock");
    let lf = parse_mix_lock(bytes).expect("postgrex_mix.lock should parse");

    // postgrex mix.lock has a git entry (db_connection) plus hex entries.
    assert!(
        lf.packages.len() >= 5,
        "expected at least 5 packages, got {}",
        lf.packages.len()
    );

    // Spot-check: "db_connection" is a git entry.
    let db_conn = lf
        .packages
        .iter()
        .find(|p| p.name == "db_connection")
        .expect("db_connection should be present in postgrex_mix.lock");

    match &db_conn.source {
        PackageSource::Git {
            url,
            reference,
            sub_dir,
        } => {
            assert!(
                url.contains("db_connection"),
                "url should reference db_connection, got {url:?}"
            );
            assert!(!reference.is_empty(), "reference must not be empty");
            assert!(sub_dir.is_none());
        }
        other => panic!("expected Git source for db_connection, got {other:?}"),
    }

    // Spot-check: "decimal" is a hex entry.
    let decimal = lf
        .packages
        .iter()
        .find(|p| p.name == "decimal")
        .expect("decimal should be present in postgrex_mix.lock");

    match &decimal.source {
        PackageSource::Hex {
            package, version, ..
        } => {
            assert_eq!(package, "decimal");
            assert!(!version.is_empty());
        }
        other => panic!("expected Hex for decimal, got {other:?}"),
    }
    assert!(decimal.checksum_outer.is_some());
}
