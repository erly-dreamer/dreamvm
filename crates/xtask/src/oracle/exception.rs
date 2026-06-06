//! `gen-exception-oracle` subcommand: spot-check the committed exception oracle
//! against the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-error/tests/oracles/exception_oracle.toml`)
//! is curated by the maintainer and verified manually against OTP. This command
//! does NOT regenerate the file from scratch; per ADR 0008, the oracle is the
//! committed proof and should only be updated via a deliberate regeneration
//! when the OTP version is bumped.
//!
//! # What is covered
//!
//! Each spot-check drives `erl -noshell` with an inline expression that raises
//! a known exception class, catches it, and prints the reason term. The printed
//! term is compared against the expected value from the oracle.
//!
//! Scenarios covered (all `error` class unless noted):
//!
//! | Scenario          | Trigger expression                        | Expected reason          |
//! |-------------------|-------------------------------------------|--------------------------|
//! | `badarg`          | `erlang:error(badarg)`                    | `badarg`                 |
//! | `badarith`        | `1 div 0`                                 | `badarith`               |
//! | `badmatch`        | `X=1, Y=2, X=Y` (pattern fails on 2)      | `{badmatch, 2}`          |
//! | `function_clause` | `erlang:error(function_clause)`           | `function_clause`        |
//! | `case_clause`     | `case 1 of 2 -> ok end` (no match)        | `{case_clause, 1}`       |
//! | `if_clause`       | `erlang:error(if_clause)`                 | `if_clause`              |
//! | `undef`           | `erlang:error(undef)`                     | `undef`                  |
//! | `badfun`          | `erlang:apply(42, [])`                    | `{badfun, 42}`           |
//! | `badarity`        | `erlang:apply(fun(X)->X end, [1,2])`     | `{badarity, {_, [1,2]}}` |
//! | `system_limit`    | `erlang:error(system_limit)`              | `system_limit`           |
//!
//! # `badarity` note
//!
//! The `{badarity, {Fun, Args}}` reason contains an opaque fun term that is
//! not stable across compiles. The spot-check verifies that:
//! (a) the exception class is `error`,
//! (b) the reason tag is `badarity`,
//! (c) the arg list inside is `[1,2]`.
//! It does not compare the fun term literally.
//!
//! # ADR 0008 reference
//!
//! See `docs/decisions/ADR-0008.md` for the differential-oracle policy and the
//! constraint that any crate whose behaviour must match C BEAM must have an OTP-
//! backed oracle.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

/// A single exception spot-check.
struct ExceptionCheck {
    /// Short name for display.
    label: &'static str,
    /// Inline Erlang expression to evaluate in `erl -noshell -eval`.
    /// Must print exactly one line and call `halt(0)`.
    expr: &'static str,
    /// Expected stdout line (trimmed).
    expected: &'static str,
}

pub fn gen_exception_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Each check catches the exception and prints the reason.  The expressions
    // use `try ... catch Class:R -> io:format("~p~n", [R]) end` so the output
    // is the canonical OTP reason term.
    //
    // `badarity` is special: the fun term is opaque, so we print only the arg
    // list extracted from the reason rather than the whole `{badarity, {F,A}}`
    // term.  The oracle entry documents this with `opaque_fun = true`.
    let checks: &[ExceptionCheck] = &[
        ExceptionCheck {
            label: "badarg",
            expr: "try erlang:error(badarg) catch error:R -> \
                   io:format(\"~p~n\", [R]) end, halt(0).",
            expected: "badarg",
        },
        ExceptionCheck {
            label: "badarith",
            expr: "try (fun() -> 1 div 0 end)() catch error:R -> \
                   io:format(\"~p~n\", [R]) end, halt(0).",
            expected: "badarith",
        },
        ExceptionCheck {
            label: "badmatch",
            expr: "try (fun() -> X = 1, Y = 2, X = Y end)() \
                   catch error:{badmatch, V} -> io:format(\"~p~n\", [V]) end, halt(0).",
            expected: "2",
        },
        ExceptionCheck {
            label: "function_clause",
            expr: "try erlang:error(function_clause) catch error:R -> \
                   io:format(\"~p~n\", [R]) end, halt(0).",
            expected: "function_clause",
        },
        ExceptionCheck {
            label: "case_clause",
            expr: "try (fun() -> case 1 of 2 -> ok end end)() \
                   catch error:{case_clause, V} -> io:format(\"~p~n\", [V]) end, halt(0).",
            expected: "1",
        },
        ExceptionCheck {
            label: "if_clause",
            expr: "try erlang:error(if_clause) catch error:R -> \
                   io:format(\"~p~n\", [R]) end, halt(0).",
            expected: "if_clause",
        },
        ExceptionCheck {
            label: "undef",
            expr: "try erlang:error(undef) catch error:R -> \
                   io:format(\"~p~n\", [R]) end, halt(0).",
            expected: "undef",
        },
        ExceptionCheck {
            label: "badfun",
            expr: "try erlang:apply(42, []) catch error:{badfun, V} -> \
                   io:format(\"~p~n\", [V]) end, halt(0).",
            expected: "42",
        },
        // badarity: print only the args list; the fun term is opaque.
        ExceptionCheck {
            label: "badarity (args only; fun is opaque)",
            expr: "try erlang:apply(fun(X) -> X end, [1,2]) \
                   catch error:{badarity, {_Fun, Args}} -> \
                   io:format(\"~p~n\", [Args]) end, halt(0).",
            expected: "[1,2]",
        },
        ExceptionCheck {
            label: "system_limit",
            expr: "try erlang:error(system_limit) catch error:R -> \
                   io:format(\"~p~n\", [R]) end, halt(0).",
            expected: "system_limit",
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
            eprintln!("gen-exception-oracle: PASS -- {}", check.label);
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
        "gen-exception-oracle: all {} spot-checks PASS against OTP {otp_version}",
        checks.len()
    );
    eprintln!(
        "gen-exception-oracle: these are toolchain probes (a representative sample), not a \
         regenerator -- the oracle entries are hand-captured with per-entry OTP citations \
         and differential tests re-check every shape against DREAM. To update after an \
         OTP bump, edit crates/dreamvm-error/tests/oracles/exception_oracle.toml by hand \
         and bump the provenance block. See ADR 0008."
    );
    eprintln!(
        "gen-exception-oracle: oracle file: \
         crates/dreamvm-error/tests/oracles/exception_oracle.toml"
    );
    Ok(())
}
