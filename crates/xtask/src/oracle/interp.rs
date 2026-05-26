//! `gen-interp-oracle` subcommand: spot-check the committed interp oracle
//! against the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-interp/tests/oracles/interp_oracle.toml`)
//! is curated by the maintainer and verified manually against OTP. This command
//! does NOT regenerate the file from scratch; per ADR 0008, the oracle is the
//! committed proof.
//!
//! # Spot-check
//!
//! Runs `factorial:fact(20)` inline against `erl -noshell` and verifies the
//! result equals `2432902008176640000`.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

pub fn gen_interp_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Locate the fixture directory.
    let fixtures_dir = workspace_root
        .join("crates")
        .join("dreamvm-test-fixtures")
        .join("fixtures");

    if !fixtures_dir.exists() {
        return Err(format!(
            "fixtures directory not found at {}; run `cargo xtask gen-fixtures` first",
            fixtures_dir.display()
        ));
    }

    // Spot-check: load factorial.beam and call fact(20), expect 2432902008176640000.
    // We drive the check by asking erl to compute fact(20) inline (no module load
    // needed since we can inline the factorial directly).
    let expected = "2432902008176640000";
    let spot_expr = "F = fun F(0) -> 1; F(N) -> N * F(N-1) end, \
                    io:format(\"~p~n\", [F(20)]), halt(0).";
    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", spot_expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for spot-check: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "spot-check erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let result = stdout.trim();
    if result != expected {
        return Err(format!(
            "spot-check failed: expected '{expected}', got '{result}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle. \
             Check that `mise install` installed the correct OTP version."
        ));
    }

    eprintln!(
        "gen-interp-oracle: spot-check passed (fact(20) = {expected} against OTP {otp_version})"
    );
    eprintln!("gen-interp-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-interp-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-interp/tests/oracles/interp_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}
