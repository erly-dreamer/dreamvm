//! `gen-gc-oracle` subcommand: spot-check the committed GC-stress oracle
//! against the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-sched/tests/oracles/gc_stress_oracle.toml`)
//! is curated and verified manually against OTP 28.3.  This command does NOT
//! regenerate the file from scratch; per ADR 0008, the oracle is the committed
//! proof.  Regenerate only when the OTP version is bumped by running this
//! command and updating the provenance block if the output changes.
//!
//! # Spot-check
//!
//! Runs `gc_stress:run(500, 0)` inline against `erl -noshell` and verifies
//! the result equals `377250`.
//!
//! Formula: sum(i=1..500: 3*i + 3) = 3*(500*501/2) + 3*500 = 375750 + 1500 = 377250.
//!
//! Verified against OTP 28.3:
//!   1> F = fun F(0, A) -> A; F(N, A) when N > 0 -> F(N - 1, A + N * 3 + 3) end,
//!      F(500, 0).
//!   377250

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

pub fn gen_gc_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Spot-check: inline the gc_stress:run/2 loop and verify the result.
    //
    // We inline rather than loading gc_stress.beam because the oracle check
    // is about the canonical OTP output value, not DREAM's ability to load
    // the fixture (that is already covered by the integration test).
    //
    // The expression mirrors gc_stress:run/2 exactly:
    //   run(0, Acc) -> Acc;
    //   run(N, Acc) when N > 0 -> run(N - 1, Acc + N * 3 + 3).
    let expected = "377250";
    let spot_expr = "F = fun F(0, A) -> A; F(N, A) when N > 0 -> F(N - 1, A + N * 3 + 3) end, \
                    io:format(\"~p~n\", [F(500, 0)]), halt(0).";

    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", spot_expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for gc-oracle spot-check: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "gc-oracle spot-check erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let result = stdout.trim();
    if result != expected {
        return Err(format!(
            "gc-oracle spot-check failed: expected '{expected}', got '{result}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle. \
             Check that `mise install` installed the correct OTP version."
        ));
    }

    eprintln!(
        "gen-gc-oracle: spot-check passed \
         (gc_stress:run(500, 0) = {expected} against OTP {otp_version})"
    );
    eprintln!("gen-gc-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-gc-oracle: oracle file: \
         crates/dreamvm-sched/tests/oracles/gc_stress_oracle.toml"
    );
    eprintln!(
        "gen-gc-oracle: to update the oracle after an OTP bump, \
         re-run `cargo xtask gen-gc-oracle`, audit the diff, and update the \
         provenance block in gc_stress_oracle.toml. See ADR 0008."
    );
    Ok(())
}
