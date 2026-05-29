//! `gen-bif-oracle` subcommand: a pre-flight probe (NOT a regenerator) for the
//! committed BIF oracle.
//!
//! # Honest scope
//!
//! Despite the `gen-` name, this command does NOT regenerate
//! `crates/dreamvm-bif-erlang/tests/oracles/bif_oracle.toml` from OTP. It runs
//! a single representative probe (`20 + 22 = 42`) against the pinned `erl` to
//! confirm the BEAM toolchain is present and answering as expected. The oracle
//! values themselves are captured by hand: each entry's comment block records
//! the exact `erl` expression it was verified against, and the differential
//! test (`tests/oracle.rs`) re-checks every value against DREAM on each run.
//!
//! This is a deliberate choice, not an oversight. The oracle entries assert
//! against DREAM's `Term` values (atoms, tuples, bignums) whose textual
//! round-trip a from-scratch generator would have to reconstruct exactly, and
//! the hand-captured values with their per-entry OTP citations are the
//! committed proof per ADR 0008. A future real regenerator would drive `erl`
//! per entry and rewrite the TOML; until then the entries are maintained by
//! hand and this probe guards the toolchain assumption. The `gen-` prefix is
//! kept for command-name consistency with the other oracle subcommands.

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

    eprintln!("gen-bif-oracle: pre-flight probe passed (20 + 22 = 42 against OTP {otp_version})");
    eprintln!(
        "gen-bif-oracle: this is a toolchain probe, not a regenerator -- the oracle \
         entries are hand-captured (each carries its own OTP citation) and the \
         differential test re-checks every value against DREAM. To update after an \
         OTP bump, edit crates/dreamvm-bif-erlang/tests/oracles/bif_oracle.toml by \
         hand and bump the provenance block. See ADR 0008."
    );
    Ok(())
}
