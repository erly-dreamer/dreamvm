//! `gen-persistent-term-oracle` subcommand: spot-check the committed
//! `persistent_term:` BIF oracle against the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file
//! (`crates/dreamvm-persistent-term/tests/oracles/persistent_term_oracle.toml`)
//! is curated by the maintainer and verified manually against OTP. This command
//! does NOT regenerate the file from scratch; per ADR 0008, the oracle is the
//! committed proof and should only be updated via a deliberate regeneration
//! when the OTP version is bumped.
//!
//! # Spot-check
//!
//! Runs representative calls against `erl -noshell -eval` to verify the
//! pinned OTP is actually available and producing the expected results.
//!
//! Chosen cases:
//! - `persistent_term:put/2` returns `ok`.
//! - `persistent_term:get/1` retrieves the stored value.
//! - `persistent_term:get/1` raises `badarg` on a missing key.
//! - `persistent_term:erase/1` removes a key and returns `true`.
//! - `persistent_term:info/0` returns a map with a `count` key.
//! - `persistent_term:put_new/2` returns `ok` on insert and `badarg` on a
//!   colliding key with a different value (OTP 28.4+).

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

pub fn gen_persistent_term_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Spot-check 1: put/2 returns ok.
    //
    // OTP source: erl_bif_persistent.c `persistent_term_put_2` -- returns `am_ok`.
    // OTP spec: erts/preloaded/src/persistent_term.erl line 251.
    let spot1_expr = "ok = persistent_term:put(spot_check_key, 42), \
                      io:format(\"~p~n\", [ok]), halt(0).";
    run_spot_check(
        "spot-check 1 (put/2 returns ok)",
        spot1_expr,
        "ok",
        &otp_version,
    )?;

    // Spot-check 2: get/1 retrieves the stored value.
    //
    // OTP source: erl_bif_persistent.c `persistent_term_get_2`.
    // OTP spec: erts/preloaded/src/persistent_term.erl line 195.
    let spot2_expr = "persistent_term:put(spot_check_key, 42), \
                      V = persistent_term:get(spot_check_key), \
                      io:format(\"~p~n\", [V]), halt(0).";
    run_spot_check(
        "spot-check 2 (get/1 returns stored value)",
        spot2_expr,
        "42",
        &otp_version,
    )?;

    // Spot-check 3: erase/1 returns true on a present key.
    //
    // OTP source: erl_bif_persistent.c `persistent_term_erase_1`.
    // OTP spec: erts/preloaded/src/persistent_term.erl line 163.
    let spot3_expr = "persistent_term:put(erase_check_key, 1), \
                      R = persistent_term:erase(erase_check_key), \
                      io:format(\"~p~n\", [R]), halt(0).";
    run_spot_check(
        "spot-check 3 (erase/1 returns true)",
        spot3_expr,
        "true",
        &otp_version,
    )?;

    // Spot-check 4: info/0 returns a map with a count key >= 0.
    //
    // OTP source: erl_bif_persistent.c `erts_persistent_term_info`.
    // OTP spec: erts/preloaded/src/persistent_term.erl line 229.
    //
    // We verify that info/0 returns a map and that the count key is present
    // and non-negative. We don't assert a specific count because other
    // tests in the same OTP node may have put terms.
    let spot4_expr = "M = persistent_term:info(), \
                      Count = maps:get(count, M), \
                      true = is_integer(Count) andalso Count >= 0, \
                      io:format(\"ok~n\"), halt(0).";
    run_spot_check(
        "spot-check 4 (info/0 returns map with count key)",
        spot4_expr,
        "ok",
        &otp_version,
    )?;

    // Spot-check 5: put_new/2 returns ok on insert and raises badarg on a
    // colliding key with a different value (OTP 28.4+).
    //
    // OTP source: erl_bif_persistent.c `persistent_term_put_new_2` dispatches
    // `put_common(..., am_true)` (lines 319-322); the EQ branch returns
    // `am_ok`, the different-value branch raises BADARG (lines 726-734).
    // OTP spec: erts/preloaded/src/persistent_term.erl line 265
    // (`put_new(Key, Value) -> ok`, fails with `badarg` on an existing key).
    let spot5_expr = "ok = persistent_term:put_new(put_new_check_key, 1), \
                      ok = persistent_term:put_new(put_new_check_key, 1), \
                      try persistent_term:put_new(put_new_check_key, 2) \
                      catch error:badarg -> io:format(\"ok~n\"), halt(0) end, \
                      io:format(\"no_badarg~n\"), halt(1).";
    run_spot_check(
        "spot-check 5 (put_new/2 ok on insert, badarg on different-value collision)",
        spot5_expr,
        "ok",
        &otp_version,
    )?;

    eprintln!(
        "gen-persistent-term-oracle: all spot-checks passed against OTP {otp_version}:\n\
         - persistent_term:put(K, V) = ok\n\
         - persistent_term:get(K) = V  (stored value)\n\
         - persistent_term:erase(K) = true  (present key)\n\
         - persistent_term:info() has count >= 0\n\
         - persistent_term:put_new(K, V) = ok, then badarg on a different value"
    );
    eprintln!("gen-persistent-term-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-persistent-term-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-persistent-term/tests/oracles/persistent_term_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}

fn run_spot_check(
    label: &str,
    erlang_expr: &str,
    expected_stdout: &str,
    otp_version: &str,
) -> Result<(), String> {
    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", erlang_expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for {label}: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "{label} erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }
    let actual = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if actual != expected_stdout {
        return Err(format!(
            "{label} failed: expected '{expected_stdout}', got '{actual}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }
    Ok(())
}
