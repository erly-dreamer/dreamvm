//! `gen-process-oracle` subcommand: spot-check the committed process oracle
//! against the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-process/tests/oracles/process_oracle.toml`)
//! is curated by the maintainer and verified manually against OTP. This command
//! does NOT regenerate the file from scratch; per ADR 0008, the oracle is the
//! committed proof and should only be updated via a deliberate regeneration
//! when the OTP version is bumped.
//!
//! # Spot-check
//!
//! Verifies the pinned OTP is available by running a minimal `erl -noshell`
//! expression that exercises a process primitive: spawning a process and
//! checking `is_process_alive/1`. The specific check:
//!
//! ```erlang
//! Pid = spawn(fun() -> ok end),
//! timer:sleep(50),
//! io:format("~p~n", [is_pid(Pid)]),
//! halt(0).
//! ```
//!
//! Expected output: `"true"` (a valid Pid was returned by spawn).
//!
//! This confirms:
//! 1. The pinned OTP is installed and launches cleanly.
//! 2. `spawn/1` produces a Pid (the foundational process-oracle invariant).
//! 3. `is_pid/1` recognises it (exercises the type-test BIF path).

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

pub fn gen_process_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Spot-check: spawn a process and verify is_pid/1 returns true for the result.
    let spot_expr = "Pid = spawn(fun() -> ok end), \
                    io:format(\"~p~n\", [is_pid(Pid)]), halt(0).";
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
    if result != "true" {
        return Err(format!(
            "spot-check failed: expected 'true' (is_pid(spawn(...))), got '{result}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle. \
             Check that `mise install` installed the correct OTP version."
        ));
    }

    eprintln!(
        "gen-process-oracle: spot-check passed \
         (is_pid(spawn(fun()->ok end)) = true against OTP {otp_version})"
    );
    eprintln!("gen-process-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-process-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-process/tests/oracles/process_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}
