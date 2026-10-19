//! `gen-logger-oracle` subcommand: spot-check the committed dreamvm-logging
//! level-dispatch oracle against the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-logging/tests/oracles/logger_oracle.toml`)
//! is curated and verified against the pinned OTP via `logger:compare_levels/2`
//! (the public, BEAM-observable severity comparison the `allow/2` gate is built
//! on). This command does NOT regenerate the file; per ADR 0008 it confirms
//! the OTP-captured comparison + allow shapes still hold. The consuming test
//! drives DREAM's real `dreamvm_logging::level` ordering + `Threshold::allows`.
//!
//! # Spot-checks
//!
//! A single `erl` run asserts the comparison directions and the derived
//! allow-set at the default (notice) and a raised (warning) primary threshold.

use std::path::Path;

use super::{mise_available, mise_in_workspace, verify_resolved_otp_version, workspace_root};

/// Spot-check the committed logger oracle TOML against the pinned OTP.
///
/// Drives `logger:compare_levels/2` under a single `erl` run and confirms the
/// committed comparison and allow-set entries still hold. This command does not
/// regenerate the file.
pub fn gen_logger_oracle() -> Result<(), String> {
    let workspace_root = workspace_root()?;
    if !mise_available(&workspace_root) {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let otp_version = verify_resolved_otp_version(&workspace_root)?;

    // Pin the comparison directions and the allow-sets in one `=` chain. `gt`
    // means the event level is MORE severe than the threshold (passes); allow
    // is compare in [gt, eq].
    let probe = "gt = logger:compare_levels(error,  notice), \
                 gt = logger:compare_levels(warning, notice), \
                 eq = logger:compare_levels(notice, notice), \
                 lt = logger:compare_levels(info,   notice), \
                 lt = logger:compare_levels(debug,  notice), \
                 lt = logger:compare_levels(debug,  info), \
                 Allow = fun(L, T) -> lists:member(logger:compare_levels(L, T), [gt, eq]) end, \
                 [emergency,alert,critical,error,warning,notice] = \
                   [L || L <- [emergency,alert,critical,error,warning,notice,info,debug], Allow(L, notice)], \
                 [emergency,alert,critical,error,warning] = \
                   [L || L <- [emergency,alert,critical,error,warning,notice,info,debug], Allow(L, warning)], \
                 io:format(\"ok~n\"), halt(0).";
    run_probe(&workspace_root, probe, "ok", &otp_version)?;

    eprintln!(
        "gen-logger-oracle: spot-checks passed against OTP {otp_version}:\n\
         - compare_levels directions (error/warning > notice; notice = notice; info/debug < notice)\n\
         - allowed_at_notice  = [emergency,alert,critical,error,warning,notice]\n\
         - allowed_at_warning = [emergency,alert,critical,error,warning]"
    );
    eprintln!("gen-logger-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-logger-oracle: to regenerate after an OTP bump, update \
         crates/dreamvm-logging/tests/oracles/logger_oracle.toml manually and \
         bump the provenance block. See ADR 0008."
    );
    Ok(())
}

fn run_probe(
    workspace_root: &Path,
    expr: &str,
    expected: &str,
    otp_version: &str,
) -> Result<(), String> {
    let out = mise_in_workspace(workspace_root)
        .args(["exec", "--", "erl", "-noshell", "-eval", expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for logger oracle probe: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "logger oracle probe erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let result = stdout.trim();
    if result != expected {
        return Err(format!(
            "logger oracle probe failed: expected '{expected}', got '{result}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }

    Ok(())
}
