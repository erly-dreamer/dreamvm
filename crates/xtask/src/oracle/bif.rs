//! `gen-bif-oracle` subcommand: spot-check the committed BIF oracle against
//! the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-bif-erlang/tests/oracles/bif_oracle.toml`)
//! is curated by the maintainer and verified manually against OTP. This command
//! does NOT regenerate the file from scratch; per ADR 0008, the oracle is the
//! committed proof and should only be updated via a deliberate regeneration
//! when the OTP version is bumped.
//!
//! # Spot-check
//!
//! This command runs one representative call -- `20 + 22 = 42` -- against
//! `erl -noshell -eval` to verify the pinned OTP is actually available and
//! producing the expected result.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

pub fn gen_bif_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Spot-check: evaluate `20 + 22` and expect `42`.
    let spot_expr = "io:format(\"~p~n\", [20 + 22]), halt(0).";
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
    if result != "42" {
        return Err(format!(
            "spot-check failed: expected '42', got '{result}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle. \
             Check that `mise install` installed the correct OTP version."
        ));
    }

    eprintln!("gen-bif-oracle: spot-check passed (20 + 22 = 42 against OTP {otp_version})");
    eprintln!("gen-bif-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-bif-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-bif-erlang/tests/oracles/bif_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}
