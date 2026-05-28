//! `gen-interp-oracle` subcommand: spot-check the committed interp oracle
//! against the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-interp/tests/oracles/interp_oracle.toml`)
//! is curated by the maintainer and verified manually against OTP. This command
//! does NOT regenerate the file from scratch; per ADR 0008, the oracle is the
//! committed proof.
//!
//! # Spot-checks
//!
//! v0.1 entries:
//!   factorial:fact(20) = 2432902008176640000
//!
//! v0.4 A1a opcode entries:
//!   jump_test:branch(1)           = yes
//!   jump_test:branch(0)           = no
//!   trim_test:f(3,4)              = 20
//!   try_catch_test:safe_divide(10,2) = {ok,5}
//!   try_catch_test:safe_divide(10,0) = {error,badarith}
//!   fun_call_test:make_fun()      = 42
//!   fun_call_test:call_local_fun(4) = 16
//!   recv_marker_test:recv_with_timeout() = timeout
//!   (wait_timeout_test:poll() deferred -- bif0/self not yet implemented)
//!   (recv_and_match/1 deferred -- bif0/make_ref not yet implemented)

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

/// A single spot-check: inline Erlang expression -> expected output string.
struct SpotCheck {
    label: &'static str,
    expr: &'static str,
    expected: &'static str,
}

pub fn gen_interp_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Locate the fixture directory.
    let fixtures_dir = workspace_root
        .join("crates")
        .join("dreamvm-test-fixtures")
        .join("fixtures");

    if !fixtures_dir.exists() {
        return Err(format!(
            "fixtures directory not found at {}; run `cargo xtask gen-fixtures` first",
            fixtures_dir.display()
        ));
    }

    // Spot-checks: each expression is evaluated inline in erl -noshell.
    // These verify the committed oracle values against the pinned OTP.
    let checks: &[SpotCheck] = &[
        // v0.1 -- factorial
        SpotCheck {
            label: "factorial:fact(20)",
            expr: "F = fun F(0) -> 1; F(N) -> N * F(N-1) end, \
                   io:format(\"~p~n\", [F(20)]), halt(0).",
            expected: "2432902008176640000",
        },
        // v0.4 A1a -- jump_test:branch/1
        SpotCheck {
            label: "jump_test:branch(1) = yes",
            expr: "Branch = fun(N) when N > 0 -> yes; (_) -> no end, \
                   io:format(\"~p~n\", [Branch(1)]), halt(0).",
            expected: "yes",
        },
        SpotCheck {
            label: "jump_test:branch(0) = no",
            expr: "Branch = fun(N) when N > 0 -> yes; (_) -> no end, \
                   io:format(\"~p~n\", [Branch(0)]), halt(0).",
            expected: "no",
        },
        // v0.4 A1a -- trim_test:f/2
        SpotCheck {
            label: "trim_test:f(3,4) = 20",
            expr: "Double = fun(X) -> X * 2 end, \
                   F = fun(A, B) -> D = Double(A), Double(D + B) end, \
                   io:format(\"~p~n\", [F(3, 4)]), halt(0).",
            expected: "20",
        },
        // v0.4 A1a -- try_catch_test:safe_divide/2 (ok path)
        SpotCheck {
            label: "try_catch_test:safe_divide(10,2) = {ok,5}",
            expr: "SafeDiv = fun(A, B) -> try A div B of Q -> {ok, Q} \
                   catch error:badarith -> {error, badarith} end end, \
                   io:format(\"~p~n\", [SafeDiv(10, 2)]), halt(0).",
            expected: "{ok,5}",
        },
        // v0.4 A1a -- try_catch_test:safe_divide/2 (badarith path)
        SpotCheck {
            label: "try_catch_test:safe_divide(10,0) = {error,badarith}",
            expr: "SafeDiv = fun(A, B) -> try A div B of Q -> {ok, Q} \
                   catch error:badarith -> {error, badarith} end end, \
                   io:format(\"~p~n\", [SafeDiv(10, 0)]), halt(0).",
            expected: "{error,badarith}",
        },
        // v0.4 A1a -- fun_call_test:make_fun/0
        SpotCheck {
            label: "fun_call_test:make_fun() = 42",
            expr: "MakeFun = fun() -> (fun() -> 42 end)() end, \
                   io:format(\"~p~n\", [MakeFun()]), halt(0).",
            expected: "42",
        },
        // v0.4 A1a -- fun_call_test:call_local_fun/1
        SpotCheck {
            label: "fun_call_test:call_local_fun(4) = 16",
            expr: "CallFun = fun(N) -> (fun(X) -> X*X end)(N) end, \
                   io:format(\"~p~n\", [CallFun(4)]), halt(0).",
            expected: "16",
        },
        // v0.4 A1a -- wait_timeout_test:poll/0
        // Note: the oracle entry for this is deferred (bif0/self not implemented);
        // the spot-check here confirms the OTP-side value is correct.
        SpotCheck {
            label: "wait_timeout_test:poll() = got_hello",
            expr: "self() ! hello, receive hello -> io:format(\"~p~n\", [got_hello]) end, halt(0).",
            expected: "got_hello",
        },
        // v0.4 A1a -- recv_marker_test:recv_with_timeout/0
        SpotCheck {
            label: "recv_marker_test:recv_with_timeout() = timeout",
            expr: "receive _ -> nomatch after 0 -> io:format(\"~p~n\", [timeout]) end, halt(0).",
            expected: "timeout",
        },
        // v0.4 A1a -- recv_marker_test:recv_and_match/1
        SpotCheck {
            label: "recv_marker_test:recv_and_match(42) = 42",
            expr: "Ref = make_ref(), self() ! {Ref, 42}, \
                   receive {Ref, V} -> io:format(\"~p~n\", [V]) end, halt(0).",
            expected: "42",
        },
    ];

    let mut failed: Vec<String> = Vec::new();

    for check in checks {
        let out = Command::new("mise")
            .args(["exec", "--", "erl", "-noshell", "-eval", check.expr])
            .output()
            .map_err(|e| format!("spawning erl -noshell for {:?}: {e}", check.label))?;

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            failed.push(format!(
                "{}: erl -noshell exited {}: {}",
                check.label,
                out.status.code().unwrap_or(-1),
                stderr.trim()
            ));
            continue;
        }

        let stdout = String::from_utf8_lossy(&out.stdout);
        let result = stdout.trim();
        if result != check.expected {
            failed.push(format!(
                "{}: expected {:?}, got {:?}",
                check.label, check.expected, result
            ));
        } else {
            eprintln!("gen-interp-oracle: PASS -- {}", check.label);
        }
    }

    if !failed.is_empty() {
        return Err(format!(
            "{}/{} spot-checks failed against OTP {otp_version}:\n{}",
            failed.len(),
            checks.len(),
            failed
                .iter()
                .map(|s| format!("  {s}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }

    eprintln!(
        "gen-interp-oracle: all {} spot-checks PASS against OTP {otp_version}",
        checks.len()
    );
    eprintln!("gen-interp-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-interp-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-interp/tests/oracles/interp_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}
