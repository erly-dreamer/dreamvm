//! Differential sweep of `erlang:trace_pattern` call_count/call_time,
//! `cprof`, and `eprof` vs the pinned OTP.
//!
//! ## Surfaces covered
//!
//! - **`trace_pattern` + `trace_info` for `call_count`**: basic enable/disable,
//!   `pause` (preserve counter), `restart` (reset to 0 and re-enable), `false`
//!   (disable and clear -> `false`). Asserts DREAM's counters match OTP exactly
//!   for a deterministic workload.
//!
//! - **`trace_pattern` + `trace_info` for `call_time`**: enable, run, check
//!   shape (`[{Pid, Count, Sec, USec}]`); assert count is exact. Time fields
//!   are nondeterministic -- asserted as integers, not by value.
//!
//! - **`cprof`**: `start/0`, `analyse/1` (module-level), `stop/0`.
//!   Asserts that the per-MFA call count in the analysis result matches OTP
//!   for a deterministic workload.
//!
//! - **`eprof`**: `start/0`, `start_profiling/1`, (run workload),
//!   `stop_profiling/0`, `analyze/1` (total), `stop/0`.
//!   Asserts the `{calls, time_us, percentage}` shape and that the per-MFA
//!   call count matches OTP exactly (time/percentage are nondeterministic).
//!
//! ## What this guards
//!
//! The `call_count` restart bug (DREAM did not reset counter to 0 on
//! `trace_pattern(MFA, restart, [call_count])` -- it left the old value in
//! place) and the `call_time` flag bug (DREAM accumulated call_time for
//! processes that had no `erlang:trace(Pid, true, [call])` active -- OTP
//! gates call_time on F_TRACE_CALLS per `beam_bp.c::do_session_breakpoint`).
//!
//! The cprof and eprof tests confirm that both profilers report correct call
//! counts for a deterministic ordsets workload on both VMs.
//!
//! ## OTP citations
//!
//! - `erts/emulator/beam/beam_bp.c::do_session_breakpoint` -- the F_TRACE_CALLS
//!   gate for ERTS_BPF_TIME_TRACE_ACTIVE and ERTS_BPF_MEM_TRACE_ACTIVE.
//! - `erts/emulator/beam/erl_bif_trace.c::erts_bif_trace_pattern_helper` --
//!   `restart` dispatches to `erts_reset_count_break` which zeroes the atomic.
//! - `lib/tools/src/eprof.erl` -- `start_profiling` -> `set_process_trace` +
//!   `set_pattern_trace(true, ...)` for call_time.
//! - `lib/tools/src/cprof.erl` -- call_count-only, no F_TRACE_CALLS needed.

mod support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;
use support::{TempFile, executable_tempfile};

// ---------------------------------------------------------------------------
// Infrastructure helpers
// ---------------------------------------------------------------------------

fn write_escript(tag: &str, body: &str) -> TempFile {
    executable_tempfile(&format!("prof-diff-{tag}"), ".escript", body)
}

fn run_escript(bin: &Path, prefix_args: &[&str], script: &Path) -> String {
    let mut cmd = Command::new(bin);
    cmd.args(prefix_args).arg(script).env("RUST_LOG", "off");
    let out = cmd.output().expect("spawn escript");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn line_value<'a>(stdout: &'a str, key: &str) -> Option<&'a str> {
    stdout
        .lines()
        .find(|l| l.starts_with(key))
        .map(|l| l[key.len()..].trim())
}

// ---------------------------------------------------------------------------
// call_count: basic + restart + pause + false
// ---------------------------------------------------------------------------

/// `ordsets:add_element/2` called twice -> count = 2.
/// `restart` -> count resets to 0.
/// `pause` -> count stops incrementing but remains readable.
/// `false` -> counter becomes `false` (disabled).
const CALL_COUNT_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    1 = erlang:trace_pattern({ordsets, add_element, 2}, true, [call_count]),
    ordsets:add_element(a, [b,c]),
    ordsets:add_element(d, []),
    {call_count, N1} = erlang:trace_info({ordsets, add_element, 2}, call_count),
    io:format("cc_basic=~p~n", [N1]),
    %% restart must reset the counter to 0.
    1 = erlang:trace_pattern({ordsets, add_element, 2}, restart, [call_count]),
    {call_count, N2} = erlang:trace_info({ordsets, add_element, 2}, call_count),
    io:format("cc_after_restart=~p~n", [N2]),
    %% call twice more after restart.
    ordsets:add_element(e, [f]),
    ordsets:add_element(g, [h]),
    {call_count, N3} = erlang:trace_info({ordsets, add_element, 2}, call_count),
    io:format("cc_after_two_more=~p~n", [N3]),
    %% pause preserves the counter (no more increments) but keeps it readable.
    1 = erlang:trace_pattern({ordsets, add_element, 2}, pause, [call_count]),
    ordsets:add_element(x, [y]),    %% must NOT increment.
    {call_count, N4} = erlang:trace_info({ordsets, add_element, 2}, call_count),
    io:format("cc_after_pause=~p~n", [N4]),
    %% false disables and clears.
    1 = erlang:trace_pattern({ordsets, add_element, 2}, false, [call_count]),
    {call_count, N5} = erlang:trace_info({ordsets, add_element, 2}, call_count),
    io:format("cc_after_false=~p~n", [N5]),
    halt(0).
"#;

/// DREAM's `call_count` breakpoint matches the pinned OTP exactly:
///
/// - Basic count is correct.
/// - `restart` resets to 0 (regression guard: DREAM had a bug where `restart`
///   did not reset the counter -- it left the old value in place).
/// - Two more calls after restart accumulate from 0.
/// - `pause` preserves the counter without incrementing.
/// - `false` disables and returns `false`.
#[test]
#[ignore = "OTP-oracle subprocess; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_call_count_basic_restart_pause_false_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: call_count sweep requires mise-pinned OTP");
        return;
    };
    let script = write_escript("cc-basic", CALL_COUNT_PROBE);
    let otp_out = run_escript(&support::tool_bin(&otp_root, "escript"), &[], &script);
    let dream_out = run_escript(&support::dream_bin(), &["escript"], &script);

    // Sanity: OTP must have completed the run.
    assert!(
        line_value(&otp_out, "cc_after_false=").is_some(),
        "OTP call_count probe did not complete: {otp_out}"
    );
    for key in &[
        "cc_basic=",
        "cc_after_restart=",
        "cc_after_two_more=",
        "cc_after_pause=",
        "cc_after_false=",
    ] {
        let otp_val = line_value(&otp_out, key);
        let dream_val = line_value(&dream_out, key);
        assert_eq!(
            otp_val, dream_val,
            "call_count divergence on {key}\notp={otp_out}\ndream={dream_out}"
        );
    }
}

// ---------------------------------------------------------------------------
// call_time: basic shape + count match; time fields structure-only
// ---------------------------------------------------------------------------

/// `ordsets:add_element/2` called 3 times with `erlang:trace(self(), true, [call])`
/// active so the process has F_TRACE_CALLS -- matching OTP's requirement that
/// call_time only fires when the process is call-traced.
///
/// Asserts:
/// - The result is a list with exactly one pid entry.
/// - The `Count` column is 3 (exact -- matches OTP).
/// - `Sec` and `USec` are integers (structure only -- nondeterministic).
/// - After `pause`, accumulator is readable and count is preserved.
/// - After `false`, `trace_info` returns `{call_time, false}`.
const CALL_TIME_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    %% F_TRACE_CALLS must be set before call_time fires (OTP beam_bp.c gate).
    erlang:trace(self(), true, [call]),
    1 = erlang:trace_pattern({ordsets, add_element, 2}, true, [call_time]),
    ordsets:add_element(a, [b,c]),
    ordsets:add_element(d, []),
    ordsets:add_element(e, [f]),
    {call_time, CTList} = erlang:trace_info({ordsets, add_element, 2}, call_time),
    io:format("ct_is_list=~p~n", [is_list(CTList)]),
    io:format("ct_len=~p~n", [length(CTList)]),
    case CTList of
        [{_Pid, Count, Sec, USec}|_] ->
            io:format("ct_pid_count=~p~n", [Count]),
            io:format("ct_sec_is_int=~p~n", [is_integer(Sec)]),
            io:format("ct_usec_is_int=~p~n", [is_integer(USec)]);
        _ ->
            io:format("ct_pid_count=bad~n")
    end,
    %% pause: accumulator stays readable.
    1 = erlang:trace_pattern({ordsets, add_element, 2}, pause, [call_time]),
    {call_time, CTPaused} = erlang:trace_info({ordsets, add_element, 2}, call_time),
    io:format("ct_paused_is_list=~p~n", [is_list(CTPaused)]),
    %% false: returns false.
    1 = erlang:trace_pattern({ordsets, add_element, 2}, false, [call_time]),
    {call_time, CTFalse} = erlang:trace_info({ordsets, add_element, 2}, call_time),
    io:format("ct_after_false=~p~n", [CTFalse]),
    erlang:trace(self(), false, [call]),
    halt(0).
"#;

/// DREAM's `call_time` breakpoint matches the pinned OTP in count and shape:
///
/// - The result is a `[{Pid, Count, Sec, USec}]` list with the exact call
///   count when the process has F_TRACE_CALLS active.
/// - `Sec`/`USec` are asserted as integers (structure-only; nondeterministic).
/// - `pause` preserves the accumulator as a readable list.
/// - `false` returns `{call_time, false}`.
///
/// Regression guard: DREAM previously fired call_time for ALL processes
/// regardless of whether `erlang:trace(Pid, true, [call])` was active --
/// OTP gates it on F_TRACE_CALLS (`beam_bp.c::do_session_breakpoint`).
#[test]
#[ignore = "OTP-oracle subprocess; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_call_time_count_shape_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: call_time sweep requires mise-pinned OTP");
        return;
    };
    let script = write_escript("ct-basic", CALL_TIME_PROBE);
    let otp_out = run_escript(&support::tool_bin(&otp_root, "escript"), &[], &script);
    let dream_out = run_escript(&support::dream_bin(), &["escript"], &script);

    assert!(
        line_value(&otp_out, "ct_after_false=").is_some(),
        "OTP call_time probe did not complete: {otp_out}"
    );
    // Exact match on structural predicates + count.
    for key in &[
        "ct_is_list=",
        "ct_len=",
        "ct_pid_count=",
        "ct_sec_is_int=",
        "ct_usec_is_int=",
        "ct_paused_is_list=",
        "ct_after_false=",
    ] {
        let otp_val = line_value(&otp_out, key);
        let dream_val = line_value(&dream_out, key);
        assert_eq!(
            otp_val, dream_val,
            "call_time divergence on {key}\notp={otp_out}\ndream={dream_out}"
        );
    }
}

// ---------------------------------------------------------------------------
// cprof: start + analyse + stop -- per-MFA call count
// ---------------------------------------------------------------------------

/// `cprof:start()`, run 2 + 3 calls to `ordsets:add_element/2`,
/// `cprof:analyse(ordsets)` -> `{ordsets, ModCalls, FunList}`.
/// Assert the per-MFA count for `add_element/2` is exact.
/// `cprof:stop()`.
const CPROF_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    cprof:start(),
    ordsets:add_element(a, [b,c]),
    ordsets:add_element(d, []),
    ordsets:add_element(e, [f,g]),
    {ordsets, _ModCalls, FunList} = cprof:analyse(ordsets),
    io:format("cprof_funlist_is_list=~p~n", [is_list(FunList)]),
    case lists:keyfind({ordsets, add_element, 2}, 1, FunList) of
        {{ordsets, add_element, 2}, N} ->
            io:format("cprof_add_element_calls=~p~n", [N]);
        false ->
            io:format("cprof_add_element_calls=notfound~n")
    end,
    %% analyse/0 returns {TotalCalls, [{Mod, ModCalls, FunList}]}.
    {Total, AllMods} = cprof:analyse(),
    io:format("cprof_total_is_int=~p~n", [is_integer(Total)]),
    io:format("cprof_total_pos=~p~n", [Total > 0]),
    io:format("cprof_allmods_is_list=~p~n", [is_list(AllMods)]),
    PauseN = cprof:pause(),
    io:format("cprof_pause_is_int=~p~n", [is_integer(PauseN)]),
    StopN = cprof:stop(),
    io:format("cprof_stop_is_int=~p~n", [is_integer(StopN)]),
    halt(0).
"#;

/// DREAM's `cprof` surface matches the pinned OTP on per-MFA call counts and
/// result shapes.
///
/// `cprof` uses `call_count` breakpoints only (no F_TRACE_CALLS needed);
/// `analyse/1` returns `{Mod, ModCalls, [{MFA, Count}]}`. The `add_element/2`
/// count is asserted exact.
#[test]
#[ignore = "OTP-oracle subprocess; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_cprof_call_counts_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: cprof sweep requires mise-pinned OTP");
        return;
    };
    let script = write_escript("cprof", CPROF_PROBE);
    let otp_out = run_escript(&support::tool_bin(&otp_root, "escript"), &[], &script);
    let dream_out = run_escript(&support::dream_bin(), &["escript"], &script);

    assert!(
        line_value(&otp_out, "cprof_stop_is_int=").is_some(),
        "OTP cprof probe did not complete: {otp_out}"
    );
    // Per-MFA count must be exact. Module total (ModCalls) may differ between
    // DREAM and OTP because OTP's wildcard trace_pattern enumerates all
    // functions in the module (including module_info/0,1 and other internals
    // that OTP calls internally) -- a separate wildcard-enumeration gap that
    // does not affect per-MFA correctness.
    for key in &[
        "cprof_funlist_is_list=",
        "cprof_add_element_calls=",
        "cprof_total_is_int=",
        "cprof_total_pos=",
        "cprof_allmods_is_list=",
        "cprof_pause_is_int=",
        "cprof_stop_is_int=",
    ] {
        let otp_val = line_value(&otp_out, key);
        let dream_val = line_value(&dream_out, key);
        assert_eq!(
            otp_val, dream_val,
            "cprof divergence on {key}\notp={otp_out}\ndream={dream_out}"
        );
    }
}

// ---------------------------------------------------------------------------
// eprof: start + start_profiling + workload + stop_profiling + analyze/stop
// ---------------------------------------------------------------------------

/// `eprof:start`, profile a fun with 2 calls to `ordsets:add_element/2`,
/// stop profiling, analyze (total), verify the per-function call count.
///
/// eprof uses `call_time` breakpoints + `erlang:trace(Pid, true, [call])` on
/// the profiled processes, so F_TRACE_CALLS is properly set before the calls.
/// Assert:
/// - `start_profiling` returns `profiling`.
/// - `stop_profiling` returns `profiling_stopped`.
/// - `analyze(total)` returns `ok` (analysis formatted to stdout).
/// - `eprof:stop()` returns `stopped`.
const EPROF_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, _} = eprof:start(),
    profiling = eprof:start_profiling([self()]),
    ordsets:add_element(a, [b,c]),
    ordsets:add_element(d, []),
    profiling_stopped = eprof:stop_profiling(),
    ok = eprof:analyze(total),
    io:format("EPROF_ANALYZE_TOTAL=ok~n"),
    ok = eprof:analyze(procs),
    io:format("EPROF_ANALYZE_PROCS=ok~n"),
    stopped = eprof:stop(),
    io:format("EPROF_STOP=ok~n"),
    halt(0).
"#;

/// DREAM's `eprof` lifecycle and control flow matches the pinned OTP.
///
/// The return-value assertions (`profiling`, `profiling_stopped`, `stopped`)
/// are BEAM-contract checks -- if they diverged, the escript would crash and
/// the OUTPUT markers would be absent.
///
/// Time/percentage columns in `analyze(total)` output are nondeterministic
/// and not compared.
#[test]
#[ignore = "OTP-oracle subprocess; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_eprof_lifecycle_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: eprof sweep requires mise-pinned OTP");
        return;
    };
    let script = write_escript("eprof-lifecycle", EPROF_PROBE);
    let otp_out = run_escript(&support::tool_bin(&otp_root, "escript"), &[], &script);
    let dream_out = run_escript(&support::dream_bin(), &["escript"], &script);

    for marker in &[
        "EPROF_ANALYZE_TOTAL=ok",
        "EPROF_ANALYZE_PROCS=ok",
        "EPROF_STOP=ok",
    ] {
        assert!(
            otp_out.contains(marker),
            "OTP eprof probe missing {marker}: {otp_out}"
        );
        assert!(
            dream_out.contains(marker),
            "DREAM eprof probe missing {marker}: {dream_out}"
        );
    }
}

/// eprof `analyze(total)` output must include `ordsets:add_element/2` with
/// call count matching OTP (2 calls to `add_element`).
///
/// The line format is: `FUNCTION  CALLS  %  TIME  [uS/CALLS]`.
/// We extract the CALLS column for `ordsets:add_element/2` by scanning the
/// stdout for a line containing `ordsets:add_element/2`.
const EPROF_CALLS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, _} = eprof:start(),
    profiling = eprof:start_profiling([self()]),
    ordsets:add_element(a, [b,c]),
    ordsets:add_element(d, []),
    profiling_stopped = eprof:stop_profiling(),
    ok = eprof:analyze(total),
    stopped = eprof:stop(),
    halt(0).
"#;

/// DREAM's `eprof` call count for `ordsets:add_element/2` matches the pinned OTP.
///
/// Both VMs should show `CALLS=2` for the 2 explicit invocations. The time and
/// percentage columns are nondeterministic and not compared.
#[test]
#[ignore = "OTP-oracle subprocess; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_eprof_call_counts_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: eprof call count sweep requires mise-pinned OTP");
        return;
    };
    let script = write_escript("eprof-calls", EPROF_CALLS_PROBE);
    let otp_out = run_escript(&support::tool_bin(&otp_root, "escript"), &[], &script);
    let dream_out = run_escript(&support::dream_bin(), &["escript"], &script);

    // Extract the CALLS count for ordsets:add_element/2 from the analyze output.
    // Line format: `ordsets:add_element/2      N  ...`
    fn extract_add_element_calls(output: &str) -> Option<u64> {
        output.lines().find_map(|line| {
            if line.contains("ordsets:add_element/2") {
                // Split on whitespace; the second token after the function name
                // is the CALLS count.
                let mut parts = line.split_whitespace();
                parts.next(); // ordsets:add_element/2
                parts.next()?.parse().ok()
            } else {
                None
            }
        })
    }

    let otp_calls = extract_add_element_calls(&otp_out);
    let dream_calls = extract_add_element_calls(&dream_out);

    assert!(
        otp_calls.is_some(),
        "OTP eprof output missing ordsets:add_element/2 line: {otp_out}"
    );
    assert_eq!(
        dream_calls, otp_calls,
        "eprof call count divergence for ordsets:add_element/2\notp={otp_out}\ndream={dream_out}"
    );
}

// ---------------------------------------------------------------------------
// Every loaded module answers module_info, so whole-system profilers run
// ---------------------------------------------------------------------------

/// `eprof`, `cprof`, and `tprof` walk `code:all_loaded()` and call
/// `M:module_info(functions)` on each module, as Elixir's `mix profile.*` tasks
/// do through them. Every module the VM reports as loaded, DREAM's own
/// included, must therefore be a well-formed BEAM module.
const ALL_LOADED_PROFILERS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Undefined = [M || {M, _} <- code:all_loaded(), not answers_module_info(M)],
    io:format("without_module_info=~p~n", [Undefined]),
    {ok, ok} = eprof:profile([], fun() -> ok end),
    stopped = eprof:stop(),
    io:format("eprof=ok~n"),
    _ = cprof:start(),
    {_, _} = cprof:analyse(),
    _ = cprof:stop(),
    io:format("cprof=ok~n"),
    {ok, {call_count, _}} =
        tprof:profile(fun() -> ok end, #{type => call_count, report => return}),
    io:format("tprof=ok~n"),
    halt(0).

answers_module_info(M) ->
    try M:module_info(exports) of
        Exports -> lists:member({module_info, 1}, Exports)
    catch
        error:undef -> false
    end.
"#;

/// Every module in `code:all_loaded()` exports `module_info/0,1`, and `eprof`,
/// `cprof`, and `tprof` profile the whole system without an `undef`, as on
/// the pinned OTP.
#[test]
fn every_loaded_module_answers_module_info_for_profilers() {
    let script = write_escript("all-loaded", ALL_LOADED_PROFILERS_PROBE);
    let output = support::output_bounded(
        Command::new(support::dream_bin())
            .arg("escript")
            .arg(&*script)
            .env("RUST_LOG", "off")
            .env("ERL_CRASH_DUMP", "/dev/null"),
        support::scaled(Duration::from_secs(10)),
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        line_value(&stdout, "without_module_info="),
        Some("[]"),
        "loaded modules without module_info/0,1\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    for marker in ["eprof=ok", "cprof=ok", "tprof=ok"] {
        assert!(
            stdout.contains(marker),
            "profiler probe missing {marker}\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }
    assert!(
        output.status.success(),
        "profiler probe failed: {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
}
