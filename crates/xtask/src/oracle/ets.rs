//! `gen-ets-oracle` subcommand: spot-check the committed ETS oracle against
//! the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-ets/tests/oracles/ets_oracle.toml`) is
//! curated by the maintainer and verified manually against OTP 28.3. This
//! command does NOT regenerate the file from scratch; per ADR 0008, the oracle
//! is the committed proof and should only be updated via a deliberate
//! regeneration when the OTP version is bumped.
//!
//! # Spot-checks
//!
//! Runs representative ETS operations against `erl -noshell -eval` to verify:
//! 1. `ets:new/2` creates a table and `ets:member/2` returns `false` on a
//!    fresh table.
//! 2. `ets:insert/2` + `ets:lookup/2` roundtrip for a `set` table.
//! 3. `ets:first/1` on an `ordered_set` returns the smallest key.
//!
//! These correspond to the oracle entries in `ets_oracle.toml`.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

pub fn gen_ets_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Spot-check 1: member/2 returns false on a fresh table.
    let spot1 = "T = ets:new(t,[set,public]), false = ets:member(T, 1), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(1, spot1, "ok", &otp_version)?;

    // Spot-check 2: insert + lookup roundtrip.
    let spot2 = "T = ets:new(t,[set,public]), \
                  ets:insert(T, {42, hello}), \
                  [{42,hello}] = ets:lookup(T, 42), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(2, spot2, "ok", &otp_version)?;

    // Spot-check 3: ordered_set first/1 returns smallest key.
    let spot3 = "T = ets:new(t,[ordered_set,public]), \
                  ets:insert(T, {3,c}), ets:insert(T, {1,a}), ets:insert(T, {2,b}), \
                  1 = ets:first(T), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(3, spot3, "ok", &otp_version)?;

    // Spot-check 4: bag allows multiple entries per key.
    let spot4 = "T = ets:new(t,[bag,public]), \
                  ets:insert(T, {1,a}), ets:insert(T, {1,b}), \
                  2 = length(ets:lookup(T, 1)), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(4, spot4, "ok", &otp_version)?;

    // Spot-check 5: select with guard filter.
    let spot5 = "T = ets:new(t,[set,public]), \
                  lists:foreach(fun(I) -> ets:insert(T, {I, I*10}) end, lists:seq(1,5)), \
                  MS = [{{'$1','_'},[{'>','$1',3}],['$_']}], \
                  2 = length(ets:select(T, MS)), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(5, spot5, "ok", &otp_version)?;

    eprintln!(
        "gen-ets-oracle: all spot-checks passed against OTP {otp_version}:\n\
         - member/2 returns false on fresh table\n\
         - insert/lookup roundtrip\n\
         - ordered_set first/1 returns smallest key\n\
         - bag allows multiple entries per key\n\
         - select/2 with guard filter"
    );
    eprintln!("gen-ets-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-ets-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-ets/tests/oracles/ets_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}

fn run_spot_check(n: u32, expr: &str, expected: &str, otp_version: &str) -> Result<(), String> {
    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for spot-check {n}: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "spot-check {n} erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let result = stdout.trim();
    if result != expected {
        return Err(format!(
            "spot-check {n} failed: expected '{expected}', got '{result}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle. \
             Check that `mise install` installed the correct OTP version."
        ));
    }

    eprintln!("gen-ets-oracle: spot-check {n} passed against OTP {otp_version}");
    Ok(())
}
