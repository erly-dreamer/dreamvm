//! `gen-application-oracle` subcommand: spot-check the committed
//! dreamvm-application env oracle against the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file
//! (`crates/dreamvm-application/tests/oracles/application_env_oracle.toml`) is
//! curated by the maintainer and verified manually against the pinned OTP.
//! This command does NOT regenerate the file; per ADR 0008 it confirms the
//! committed OTP-captured shapes still hold against the pinned OTP. The
//! consuming test drives the real `ApplicationController` Rust API.
//!
//! # Spot-checks (each corresponds to an entry in the oracle TOML)
//!
//! A single `erl` run loads an app and exercises the env/key accessors:
//! get_env/2 present / stored-undefined / absent, get_env/3 default vs value,
//! set_env round-trip, and the get_key-vs-get_env distinction.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

pub fn gen_application_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // One probe loads the same `.app` keys the oracle's setup uses and asserts
    // every accessor shape in a single `=` chain; any mismatch fails the run.
    let probe = "application:load({application, myapp, \
                   [{description,\"My App\"}, {vsn,\"1.2.3\"}, \
                    {applications,[kernel,stdlib]}, \
                    {env,[{k1,v1},{k2,undefined}]}]}), \
                 {ok, v1}        = application:get_env(myapp, k1), \
                 {ok, undefined} = application:get_env(myapp, k2), \
                 undefined       = application:get_env(myapp, absent), \
                 fallback        = application:get_env(myapp, absent, fallback), \
                 v1              = application:get_env(myapp, k1, fallback), \
                 ok              = application:set_env(myapp, k3, hello), \
                 {ok, hello}     = application:get_env(myapp, k3), \
                 {ok, \"1.2.3\"}   = application:get_key(myapp, vsn), \
                 {ok, \"My App\"}  = application:get_key(myapp, description), \
                 {ok, [kernel,stdlib]} = application:get_key(myapp, applications), \
                 undefined       = application:get_env(myapp, vsn), \
                 undefined       = application:get_key(myapp, nonsense), \
                 io:format(\"ok~n\"), halt(0).";
    run_probe(probe, "ok", &otp_version)?;

    eprintln!(
        "gen-application-oracle: spot-checks passed against OTP {otp_version}:\n\
         - get_env/2 present -> {{ok, Val}}; stored-undefined -> {{ok, undefined}}; absent -> undefined\n\
         - get_env/3 absent -> default; present -> value\n\
         - set_env/3 then get_env/2 round-trips\n\
         - get_key(vsn|description|applications) -> {{ok, _}}; get_env(vsn) -> undefined (get_key vs get_env)\n\
         - get_key(unknown) -> undefined"
    );
    eprintln!("gen-application-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-application-oracle: to regenerate after an OTP bump, update \
         crates/dreamvm-application/tests/oracles/application_env_oracle.toml \
         manually and bump the provenance block. See ADR 0008."
    );
    Ok(())
}

fn run_probe(expr: &str, expected: &str, otp_version: &str) -> Result<(), String> {
    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for application oracle probe: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "application oracle probe erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let result = stdout.trim();
    if result != expected {
        return Err(format!(
            "application oracle probe failed: expected '{expected}', got '{result}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }

    Ok(())
}
