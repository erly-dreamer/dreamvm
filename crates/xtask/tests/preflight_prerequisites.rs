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
