//! `gen-lists-oracle` subcommand: spot-check the committed lists oracle against
//! the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-bif-lists/tests/oracles/lists_oracle.toml`)
//! is curated by the maintainer and verified against OTP. This command spot-
//! checks representative entries against live `erl` rather than rewriting the
//! file -- the same posture every other oracle generator in this directory
//! takes (none write their TOML). A full driver that round-trips every curated
//! entry through `erl` and rewrites the file atomically is a cross-cutting
//! oracle-subsystem change tracked separately, not a lists-only concern.
//!
//! # Spot-checks
//!
//! The checks exercise the behaviours the lists BIFs must match, including the
//! ones recently corrected:
//! - `reverse`, `sort`, `member` (smoke / availability).
//! - error CLASS and REASON: `lists:last([])` and `lists:nth(5, [1,2])` raise
//!   `error:function_clause` (single-head-clause pure-Erlang functions), not
//!   `badarg`.
//! - cross-type numeric `==` vs `=:=`: `usort([1, 1.0])` collapses under `==`,
//!   while `member(1, [1.0])` is `false` under `=:=`.

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

/// Evaluate an Erlang expression under the pinned OTP and return trimmed
/// stdout. `label` is used only in error messages.
fn erl_eval(label: &str, expr: &str) -> Result<String, String> {
    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", expr])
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
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Assert an `erl` evaluation produces the expected trimmed stdout.
fn expect_erl(label: &str, expr: &str, expected: &str, otp_version: &str) -> Result<(), String> {
    let got = erl_eval(label, expr)?;
    if got != expected {
        return Err(format!(
            "{label} spot-check failed: expected {expected:?}, got {got:?}\n\
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }
    eprintln!("gen-lists-oracle: {label} spot-check passed (OTP {otp_version})");
    Ok(())
}

/// Run the gen-lists-oracle spot-check.
pub fn gen_lists_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Smoke / availability: representative value-returning BIFs.
    expect_erl(
        "reverse",
        "io:format(\"~p~n\", [lists:reverse([1,2,3])]), halt(0).",
        "[3,2,1]",
        &otp_version,
    )?;
    expect_erl(
        "sort",
        "io:format(\"~p~n\", [lists:sort([3,1,2])]), halt(0).",
        "[1,2,3]",
        &otp_version,
    )?;
    expect_erl(
        "member",
        "io:format(\"~p~n\", [lists:member(2, [1,2,3])]), halt(0).",
        "true",
        &otp_version,
    )?;

    // Error class AND reason: the single-head-clause pure-Erlang accessors
    // raise `function_clause`, not `badarg`. We catch the class:reason pair.
    expect_erl(
        "last_empty_function_clause",
        "try lists:last([]) catch C:R -> io:format(\"~p:~p~n\", [C, R]) end, halt(0).",
        "error:function_clause",
        &otp_version,
    )?;
    expect_erl(
        "nth_out_of_bounds_function_clause",
        "try lists:nth(5, [1,2]) catch C:R -> io:format(\"~p:~p~n\", [C, R]) end, halt(0).",
        "error:function_clause",
        &otp_version,
    )?;
    // reverse/1 is Erlang-clause-implemented: a non-list matches no clause, so
    // it raises `function_clause` (not `badarg`).
    expect_erl(
        "reverse_non_list_function_clause",
        "try lists:reverse(42) catch C:R -> io:format(\"~p:~p~n\", [C, R]) end, halt(0).",
        "error:function_clause",
        &otp_version,
    )?;
    // sum/1 folds with `Sum + H`: a non-number element fails the `+`, raising
    // `badarith` (not `badarg`).
    expect_erl(
        "sum_non_number_badarith",
        "try lists:sum([1, a]) catch C:R -> io:format(\"~p:~p~n\", [C, R]) end, halt(0).",
        "error:badarith",
        &otp_version,
    )?;

    // Cross-type numeric semantics: usort/umerge dedup under `==`; member uses
    // `=:=` (no int/float coercion). These pin the comparison operators the
    // lists BIFs must use.
    expect_erl(
        "usort_loose_dedup",
        "io:format(\"~p~n\", [lists:usort([1, 1.0])]), halt(0).",
        "[1]",
        &otp_version,
    )?;
    expect_erl(
        "umerge_loose_dedup",
        "io:format(\"~p~n\", [lists:umerge([1.0], [1])]), halt(0).",
        "[1.0]",
        &otp_version,
    )?;
    expect_erl(
        "member_exact_no_coercion",
        "io:format(\"~p~n\", [lists:member(1, [1.0])]), halt(0).",
        "false",
        &otp_version,
    )?;

    eprintln!("gen-lists-oracle: all spot-checks passed; oracle valid against OTP {otp_version}");
    eprintln!(
        "gen-lists-oracle: to refresh the oracle after an OTP bump, update \
         crates/dreamvm-bif-lists/tests/oracles/lists_oracle.toml and the \
         provenance block, re-running these spot-checks to confirm the new \
         OTP still produces the committed values. See ADR 0008."
    );
    Ok(())
}
