//! Contract tests for the strict release-prerequisite check.

use std::process::Command;

#[test]
fn missing_release_tools_fail_instead_of_skipping() {
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("check-preflight-prerequisites")
        .env("PATH", "/dream/preflight/definitely-missing")
        .output()
        .expect("run xtask prerequisite check");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("release prerequisites are not satisfied"),
        "{stderr}"
    );
    assert!(stderr.contains("cargo-nextest is required"), "{stderr}");
    assert!(stderr.contains("mise is required"), "{stderr}");
    assert!(stderr.contains("pinned Elixir rebar3"), "{stderr}");
    assert!(stderr.contains("Preflight does not skip"), "{stderr}");
}

#[test]
fn missing_fixture_packages_fail_with_the_seed_command() {
    let empty_hex_home = tempfile::tempdir().expect("create empty Hex home");
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("check-preflight-prerequisites")
        .env("HEX_HOME", empty_hex_home.path())
        .output()
        .expect("run xtask prerequisite check");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("missing packages required by committed fixture locks"),
        "{stderr}"
    );
    assert!(stderr.contains("plug 1.20.3"), "{stderr}");
    assert!(stderr.contains("telemetry 1.4.1"), "{stderr}");
    assert!(
        stderr.contains("mise exec -- bash scripts/seed-hex-fixtures.sh"),
        "{stderr}"
    );
}
