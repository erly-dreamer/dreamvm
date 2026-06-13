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

    // -------------------------------------------------------------------------
    // Higher-order BIF spot-checks.
    //
    // These verify the OTP-canonical results for the HO BIFs documented in
    // lists_oracle.toml. The oracle TOML carries these as `ho_only = true`
    // entries (skipped by the BifTable oracle test -- HO BIFs route through
    // HoBifTable, not BifTable, and require a real closure + interpreter).
    // The spot-checks here confirm the committed expected values are correct
    // against the pinned OTP. See ADR 0008.
    // -------------------------------------------------------------------------

    // lists:map/2 -- apply fun element-wise, return new list.
    expect_erl(
        "ho_map_doubles_list",
        "io:format(\"~p~n\", [lists:map(fun(X) -> X*2 end, [1,2,3])]), halt(0).",
        "[2,4,6]",
        &otp_version,
    )?;
    expect_erl(
        "ho_map_empty",
        "io:format(\"~p~n\", [lists:map(fun(X) -> X*2 end, [])]), halt(0).",
        "[]",
        &otp_version,
    )?;

    // lists:foreach/2 -- side-effectful iteration, returns ok.
    expect_erl(
        "ho_foreach_returns_ok",
        "io:format(\"~p~n\", [lists:foreach(fun(X) -> X end, [1,2])]), halt(0).",
        "ok",
        &otp_version,
    )?;
    expect_erl(
        "ho_foreach_empty_returns_ok",
        "io:format(\"~p~n\", [lists:foreach(fun(X) -> X end, [])]), halt(0).",
        "ok",
        &otp_version,
    )?;

    // lists:foldl/3 -- left-fold accumulating sum.
    expect_erl(
        "ho_foldl_sum",
        "io:format(\"~p~n\", [lists:foldl(fun(X, A) -> X+A end, 0, [1,2,3])]), halt(0).",
        "6",
        &otp_version,
    )?;
    expect_erl(
        "ho_foldl_empty",
        "io:format(\"~p~n\", [lists:foldl(fun(X, A) -> X+A end, 0, [])]), halt(0).",
        "0",
        &otp_version,
    )?;

    // lists:filter/2 -- keep elements where fun returns true.
    expect_erl(
        "ho_filter_gt2",
        "io:format(\"~p~n\", [lists:filter(fun(X) -> X > 2 end, [1,2,3,4])]), halt(0).",
        "[3,4]",
        &otp_version,
    )?;
    expect_erl(
        "ho_filter_none_pass",
        "io:format(\"~p~n\", [lists:filter(fun(X) -> X > 10 end, [1,2,3])]), halt(0).",
        "[]",
        &otp_version,
    )?;

    // lists:sort/2 -- sort with ordering comparator.
    expect_erl(
        "ho_sort2_ascending",
        "io:format(\"~p~n\", [lists:sort(fun(A,B) -> A =< B end, [3,1,2])]), halt(0).",
        "[1,2,3]",
        &otp_version,
    )?;
    expect_erl(
        "ho_sort2_descending",
        "io:format(\"~p~n\", [lists:sort(fun(A,B) -> A >= B end, [1,2,3])]), halt(0).",
        "[3,2,1]",
        &otp_version,
    )?;

    // #54 yieldable native HO BIFs -- spot-check the remaining fun-driven
    // forms against live OTP (the full differential vectors live in
    // crates/dreamvm/tests/ho_bif_oracle.rs).
    expect_erl(
        "ho_usort2_dedup",
        "io:format(\"~p~n\", [lists:usort(fun(A,B) -> A =< B end, [3,1,2,1,3])]), halt(0).",
        "[1,2,3]",
        &otp_version,
    )?;
    expect_erl(
        "ho_merge3_disjoint",
        "io:format(\"~p~n\", [lists:merge(fun(A,B) -> A =< B end, [1,3,5], [2,4,6])]), halt(0).",
        "[1,2,3,4,5,6]",
        &otp_version,
    )?;
    expect_erl(
        "ho_umerge3_dedup",
        "io:format(\"~p~n\", [lists:umerge(fun(A,B) -> A =< B end, [1,2,3], [2,3,4])]), halt(0).",
        "[1,2,3,4]",
        &otp_version,
    )?;
    expect_erl(
        "ho_filtermap2_mixed",
        "io:format(\"~p~n\", [lists:filtermap(fun(X) when X rem 2 =:= 0 -> {true, X*10}; (_) -> false end, [1,2,3,4,5])]), halt(0).",
        "[20,40]",
        &otp_version,
    )?;
    expect_erl(
        "ho_zipwith3_pairs",
        "io:format(\"~p~n\", [lists:zipwith(fun(X,Y) -> X+Y end, [1,2,3], [10,20,30])]), halt(0).",
        "[11,22,33]",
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
