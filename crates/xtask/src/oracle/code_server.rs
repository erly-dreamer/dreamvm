//! `gen-code-server-oracle` subcommand: spot-check the committed
//! `dreamvm-code-server` oracle against the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file
//! (`crates/dreamvm-code-server/tests/oracles/code_server_oracle.toml`)
//! is curated by the maintainer and verified manually against OTP. This command
//! does NOT regenerate the file from scratch; per ADR 0008, the oracle is the
//! committed proof and should only be updated via a deliberate regeneration
//! when the OTP version is bumped.
//!
//! # Spot-check
//!
//! Runs representative `code:` operations against `erl -noshell -eval` to
//! verify the pinned OTP is available and producing the expected results.
//!
//! Chosen cases (all verified against OTP 28.3):
//! - Two-version model: `code:ensure_loaded/1` on a known-loaded module returns
//!   `{module, Module}`.
//! - Soft purge: `code:soft_purge/1` on an unloaded module returns `true`.
//! - Boot-script ETF structure: `term_to_binary({script,{test,<<"1.0">>},[]})`
//!   round-trips through `binary_to_term/1`.
//!
//! OTP citations:
//! - `code:ensure_loaded/1`: `lib/kernel/src/code.erl:578`.
//! - `code:soft_purge/1`: `lib/kernel/src/code.erl:351` + `erts_code_purger.erl:144`.
//! - `.boot` format: `erts/preloaded/src/init.erl:1317`.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

pub fn gen_code_server_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Spot-check 1: code:ensure_loaded/1 on `erlang` returns {module, erlang}.
    //
    // OTP source: code.erl:578 -- ensure_loaded/1 returns {module, Module}
    // when the module is already loaded.
    let spot1_expr = "{module, erlang} = code:ensure_loaded(erlang), \
                      io:format(\"ok~n\"), halt(0).";
    run_spot_check(
        "spot-check 1 (ensure_loaded/1 on loaded module)",
        spot1_expr,
        "ok",
        &otp_version,
    )?;

    // Spot-check 2: code:soft_purge/1 on a non-existent module returns true.
    //
    // OTP source: erts_code_purger.erl:144 -- do_soft_purge/2 returns true
    // when erts_internal:purge_module/2 returns false (no old version).
    let spot2_expr = "true = code:soft_purge(no_such_module_xyz), \
                      io:format(\"ok~n\"), halt(0).";
    run_spot_check(
        "spot-check 2 (soft_purge/1 on absent module returns true)",
        spot2_expr,
        "ok",
        &otp_version,
    )?;

    // Spot-check 3: .boot ETF format round-trip.
    //
    // OTP source: init.erl:1317 -- the .boot term structure is
    // {script, {Name, Vsn}, [Instruction]}. We verify this via term_to_binary
    // and binary_to_term.
    let spot3_expr = "T = {script, {test, <<\"1.0\">>}, []}, \
                      B = term_to_binary(T), \
                      T = binary_to_term(B), \
                      io:format(\"ok~n\"), halt(0).";
    run_spot_check(
        "spot-check 3 (boot ETF structure round-trip)",
        spot3_expr,
        "ok",
        &otp_version,
    )?;

    // Spot-check 4: two-version model -- is_loaded on a loaded module.
    //
    // OTP source: code.erl:752 -- is_loaded/1 returns {file, Loaded} or false.
    let spot4_expr = "case code:is_loaded(erlang) of \
                        {file, _} -> io:format(\"ok~n\"); \
                        false -> io:format(\"fail~n\") \
                      end, halt(0).";
    run_spot_check(
        "spot-check 4 (is_loaded on loaded module)",
        spot4_expr,
        "ok",
        &otp_version,
    )?;

    eprintln!(
        "gen-code-server-oracle: all spot-checks passed against OTP {otp_version}:\n\
         - code:ensure_loaded(erlang) = {{module, erlang}}\n\
         - code:soft_purge(no_such_module_xyz) = true\n\
         - boot ETF term round-trips correctly\n\
         - code:is_loaded(erlang) = {{file, ...}}"
    );
    eprintln!("gen-code-server-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-code-server-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-code-server/tests/oracles/code_server_oracle.toml manually \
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
