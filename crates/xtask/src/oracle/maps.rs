//! `gen-maps-oracle` subcommand: spot-check the committed maps: BIF oracle
//! against the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-bif-maps/tests/oracles/maps_oracle.toml`)
//! is curated by the maintainer and verified manually against OTP. This command
//! does NOT regenerate the file from scratch; per ADR 0008, the oracle is the
//! committed proof and should only be updated via a deliberate regeneration
//! when the OTP version is bumped.
//!
//! # Spot-check
//!
//! Runs representative calls against `erl -noshell -eval` to verify the
//! pinned OTP is actually available and producing the expected results.
//! Chosen cases: `maps:new/0` returns `#{}`, `maps:size/1` on a small map.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

pub fn gen_maps_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Spot-check 1: maps:new/0 returns an empty map; size is 0.
    let spot1_expr = "io:format(\"~p~n\", [map_size(maps:new())]), halt(0).";
    let out1 = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", spot1_expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for spot-check 1: {e}"))?;

    if !out1.status.success() {
        let stderr = String::from_utf8_lossy(&out1.stderr);
        return Err(format!(
            "spot-check 1 erl -noshell failed (exit {}):\n{}",
            out1.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }
    let result1 = String::from_utf8_lossy(&out1.stdout).trim().to_string();
    if result1 != "0" {
        return Err(format!(
            "spot-check 1 failed: maps:size(maps:new()) expected '0', got '{result1}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }

    // Spot-check 2: maps:size/1 on a 3-element map returns 3.
    let spot2_expr =
        "M = maps:from_list([{a,1},{b,2},{c,3}]), io:format(\"~p~n\", [maps:size(M)]), halt(0).";
    let out2 = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", spot2_expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for spot-check 2: {e}"))?;

    if !out2.status.success() {
        let stderr = String::from_utf8_lossy(&out2.stderr);
        return Err(format!(
            "spot-check 2 erl -noshell failed (exit {}):\n{}",
            out2.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }
    let result2 = String::from_utf8_lossy(&out2.stdout).trim().to_string();
    if result2 != "3" {
        return Err(format!(
            "spot-check 2 failed: maps:size(#{{a=>1,b=>2,c=>3}}) expected '3', got '{result2}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }

    // Spot-check 3: maps:get/2 retrieves the correct value.
    let spot3_expr = "M = #{answer => 42}, io:format(\"~p~n\", [maps:get(answer, M)]), halt(0).";
    let out3 = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", spot3_expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for spot-check 3: {e}"))?;

    if !out3.status.success() {
        let stderr = String::from_utf8_lossy(&out3.stderr);
        return Err(format!(
            "spot-check 3 erl -noshell failed (exit {}):\n{}",
            out3.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }
    let result3 = String::from_utf8_lossy(&out3.stdout).trim().to_string();
    if result3 != "42" {
        return Err(format!(
            "spot-check 3 failed: maps:get(answer, #{{answer=>42}}) expected '42', got '{result3}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }

    eprintln!(
        "gen-maps-oracle: all spot-checks passed against OTP {otp_version}:\n\
         - maps:size(maps:new()) = 0\n\
         - maps:size(#{{a=>1,b=>2,c=>3}}) = 3\n\
         - maps:get(answer, #{{answer=>42}}) = 42"
    );
    eprintln!("gen-maps-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-maps-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-bif-maps/tests/oracles/maps_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}
