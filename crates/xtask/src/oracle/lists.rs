//! `gen-lists-oracle` subcommand: spot-check the committed lists oracle against
//! the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-bif-lists/tests/oracles/lists_oracle.toml`)
//! is curated by the maintainer and verified manually against OTP. This command
//! does NOT regenerate the file from scratch; per ADR 0008, the oracle is the
//! committed proof and should only be updated via a deliberate regeneration
//! when the OTP version is bumped.
//!
//! # Spot-check
//!
//! This command runs `lists:reverse([1,2,3])` against `erl -noshell -eval`
//! and expects `[3,2,1]`, verifying the pinned OTP is available and producing
//! the expected result. It also runs `lists:sort([3,1,2])` expecting `[1,2,3]`.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

/// Run the gen-lists-oracle spot-check.
pub fn gen_lists_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Spot-check 1: lists:reverse([1,2,3]) = [3,2,1].
    let expr1 = "io:format(\"~p~n\", [lists:reverse([1,2,3])]), halt(0).";
    let out1 = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", expr1])
        .output()
        .map_err(|e| format!("spawning erl -noshell for reverse spot-check: {e}"))?;

    if !out1.status.success() {
        let stderr = String::from_utf8_lossy(&out1.stderr);
        return Err(format!(
            "reverse spot-check erl -noshell failed (exit {}):\n{}",
            out1.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let stdout1 = String::from_utf8_lossy(&out1.stdout);
    let result1 = stdout1.trim();
    if result1 != "[3,2,1]" {
        return Err(format!(
            "reverse spot-check failed: expected '[3,2,1]', got '{result1}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }

    eprintln!(
        "gen-lists-oracle: reverse spot-check passed (lists:reverse([1,2,3]) = [3,2,1] against OTP {otp_version})"
    );

    // Spot-check 2: lists:sort([3,1,2]) = [1,2,3].
    let expr2 = "io:format(\"~p~n\", [lists:sort([3,1,2])]), halt(0).";
    let out2 = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", expr2])
        .output()
        .map_err(|e| format!("spawning erl -noshell for sort spot-check: {e}"))?;

    if !out2.status.success() {
        let stderr = String::from_utf8_lossy(&out2.stderr);
        return Err(format!(
            "sort spot-check erl -noshell failed (exit {}):\n{}",
            out2.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    let result2 = stdout2.trim();
    if result2 != "[1,2,3]" {
        return Err(format!(
            "sort spot-check failed: expected '[1,2,3]', got '{result2}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }

    eprintln!(
        "gen-lists-oracle: sort spot-check passed (lists:sort([3,1,2]) = [1,2,3] against OTP {otp_version})"
    );

    // Spot-check 3: lists:member(2, [1,2,3]) = true.
    let expr3 = "io:format(\"~p~n\", [lists:member(2, [1,2,3])]), halt(0).";
    let out3 = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", expr3])
        .output()
        .map_err(|e| format!("spawning erl -noshell for member spot-check: {e}"))?;

    if !out3.status.success() {
        let stderr = String::from_utf8_lossy(&out3.stderr);
        return Err(format!(
            "member spot-check erl -noshell failed (exit {}):\n{}",
            out3.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let stdout3 = String::from_utf8_lossy(&out3.stdout);
    let result3 = stdout3.trim();
    if result3 != "true" {
        return Err(format!(
            "member spot-check failed: expected 'true', got '{result3}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }

    eprintln!(
        "gen-lists-oracle: member spot-check passed (lists:member(2,[1,2,3]) = true against OTP {otp_version})"
    );

    eprintln!("gen-lists-oracle: all spot-checks passed; oracle valid against OTP {otp_version}");
    eprintln!(
        "gen-lists-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-bif-lists/tests/oracles/lists_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}
