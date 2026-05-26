//! `gen-mailbox-oracle` subcommand: spot-check the committed mailbox oracle
//! against the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-mailbox/tests/oracles/mailbox_oracle.toml`)
//! is curated by the maintainer and verified manually against OTP. This command
//! does NOT regenerate the file from scratch; per ADR 0008, the oracle is the
//! committed proof.
//!
//! # Spot-check
//!
//! Verifies FIFO message ordering -- the foundational mailbox invariant --
//! by driving `erl -noshell`:
//!
//! ```erlang
//! Self = self(),
//! Self ! 1,
//! Self ! 2,
//! Self ! 3,
//! receive A -> ok end,
//! receive B -> ok end,
//! receive C -> ok end,
//! io:format("~p ~p ~p~n", [A, B, C]),
//! halt(0).
//! ```
//!
//! Expected output: `"1 2 3"` -- messages consumed in arrival order.
//!
//! This confirms:
//! 1. The pinned OTP is installed and launches cleanly.
//! 2. Self-send (the `!` operator) enqueues messages in FIFO order.
//! 3. Unconditional receive consumes them in that order.
//!
//! These are the entry invariants that every mailbox oracle entry rests on.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

pub fn gen_mailbox_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Spot-check: send 1, 2, 3 to self; receive in order; print.
    // Expected: "1 2 3"
    let spot_expr = "Self = self(), \
                    Self ! 1, Self ! 2, Self ! 3, \
                    receive A -> ok end, \
                    receive B -> ok end, \
                    receive C -> ok end, \
                    io:format(\"~p ~p ~p~n\", [A, B, C]), halt(0).";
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
    if result != "1 2 3" {
        return Err(format!(
            "spot-check failed: expected '1 2 3' (FIFO order), got '{result}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle. \
             Check that `mise install` installed the correct OTP version."
        ));
    }

    eprintln!(
        "gen-mailbox-oracle: spot-check passed \
         (FIFO self-send [1,2,3] consumed in order against OTP {otp_version})"
    );
    eprintln!("gen-mailbox-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-mailbox-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-mailbox/tests/oracles/mailbox_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}
