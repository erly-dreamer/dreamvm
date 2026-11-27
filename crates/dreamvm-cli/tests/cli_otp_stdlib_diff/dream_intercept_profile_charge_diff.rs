//! Differential: `call_count`, `call_time`, and `call_memory` profiling for
//! intercepted MFAs and callers, DREAM vs the pinned OTP 29.
//!
//! Verifies exact `call_count`, non-negative `call_time` with exact call count,
//! `call_memory > 0` words for heap-allocating calls vs `0` for non-allocating
//! calls, and caller isolation (`wrap` excludes intercepted callee work)
//! without pinning OTP's internal process-dictionary hash-table word counts.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

const PROBE_SRC: &str = r#"-module(dream_intercept_profile_probe).
-export([main/0, wrap/2, build/2, args/1]).
-compile({no_inline, [wrap/2, build/2, args/1]}).

args(F) -> [F, []].

%% Conses once per iteration AND calls an intercepted MFA once per iteration.
wrap(0, Acc) -> Acc;
wrap(N, Acc) ->
    _ = erlang:put(k, N),
    wrap(N - 1, [N | Acc]).

%% The same loop with NO intercepted call: the control for the caller's own
%% allocation, so a double charge is visible as a difference.
build(0, Acc) -> Acc;
build(N, Acc) -> build(N - 1, [N | Acc]).

line(L, V) -> io:format("~s -> ~w~n", [L, V]).

only([X]) -> X;
only(L) -> L.
count({call_memory, L}) -> only([C || {_P, C, _W} <- L]);
count({call_time, L})   -> only([C || {_P, C, _S, _U} <- L]);
count(X) -> X.
words({call_memory, L}) -> only([W || {_P, _C, W} <- L]);
words(X) -> X.
time_nonneg({call_time, L}) ->
    only([S >= 0 andalso U >= 0 || {_P, _C, S, U} <- L]).

run(Kind, MFAs, Drive) ->
    [erlang:trace_pattern(M, true, [Kind]) || M <- MFAs],
    _ = erlang:trace(self(), true, [call]),
    _ = Drive(),
    R = [erlang:trace_info(M, Kind) || M <- MFAs],
    _ = erlang:trace(self(), false, [call]),
    [erlang:trace_pattern(M, false, [Kind]) || M <- MFAs],
    R.

main() ->
    Put = {erlang, put, 2},
    Erase = {erlang, erase, 0},
    Wrap = {?MODULE, wrap, 2},
    PGet = {persistent_term, get, 1},
    Dup = {lists, duplicate, 2},
    persistent_term:put(intercept_probe_imm, ok_atom),

    [CW, CP] = run(call_count, [Wrap, Put], fun() -> wrap(5, []) end),
    [MW, MP] = run(call_memory, [Wrap, Put], fun() -> wrap(5, []) end),
    [MB] = run(call_memory, [{?MODULE, build, 2}], fun() -> build(5, []) end),
    [TW, TP] = run(call_time, [Wrap, Put], fun() -> wrap(5, []) end),
    [CE] = run(call_count, [Erase], fun() -> erlang:erase() end),
    [TE] = run(call_time, [Erase], fun() -> erlang:erase() end),
    [ME] = run(call_memory, [Erase], fun() -> erlang:erase() end),

    %% Non-allocating call (`persistent_term:get/1` returning immediate) vs
    %% heap-allocating call (`lists:duplicate/2`).
    [CPG] = run(call_count, [PGet], fun() -> persistent_term:get(intercept_probe_imm) end),
    [TPG] = run(call_time, [PGet], fun() -> persistent_term:get(intercept_probe_imm) end),
    [MPG] = run(call_memory, [PGet], fun() -> persistent_term:get(intercept_probe_imm) end),
    [CDup] = run(call_count, [Dup], fun() -> lists:duplicate(4, a) end),
    [TDup] = run(call_time, [Dup], fun() -> lists:duplicate(4, a) end),
    [MDup] = run(call_memory, [Dup], fun() -> lists:duplicate(4, a) end),

    persistent_term:erase(intercept_probe_imm),

    %% `erlang:apply/2` is intercept-served too, and it is the one entry a
    %% dynamic `apply(M, F, A)` lands on.
    A2 = {erlang, apply, 2},
    M = list_to_atom("erlang"),
    F = list_to_atom("apply"),
    Dyn = fun() -> apply(M, F, args(fun() -> 1 end)) end,
    [CA] = run(call_count, [A2], Dyn),
    [TA] = run(call_time, [A2], Dyn),
    [MA] = run(call_memory, [A2], Dyn),
    %% The STATIC form compiles to `i_apply_fun`, never reaches the export
    %% entry, and must stay absent from the table entirely.
    [SA] = run(call_time, [A2], fun() -> erlang:apply(fun() -> 1 end, []) end),

    line("call_count_wrap", CW),
    line("call_count_put", CP),
    line("call_count_erase", CE),
    line("call_count_pget", CPG),
    line("call_count_dup", CDup),

    line("mem_count_put", count(MP)),
    line("time_count_put", count(TP)),
    line("time_nonneg_put", time_nonneg(TP)),
    line("mem_count_wrap", count(MW)),
    line("time_count_wrap", count(TW)),
    line("time_nonneg_wrap", time_nonneg(TW)),
    line("time_count_erase", count(TE)),
    line("time_nonneg_erase", time_nonneg(TE)),
    line("mem_count_erase", count(ME)),
    line("mem_nonneg_put", words(MP) >= 0),
    line("mem_nonneg_erase", words(ME) >= 0),

    line("pget_time_count", count(TPG)),
    line("pget_time_nonneg", time_nonneg(TPG)),
    line("pget_mem_zero", words(MPG) =:= 0),
    line("dup_time_count", count(TDup)),
    line("dup_time_nonneg", time_nonneg(TDup)),
    line("dup_mem_pos", words(MDup) > 0),

    %% The caller's words are its OWN: equal to the same loop with no
    %% intercepted call in it, and > 0 for heap-allocating calls.
    line("mem_words_wrap", words(MW)),
    line("mem_words_build_control", words(MB)),
    line("dyn_apply2_call_count", CA),
    line("dyn_apply2_time_count", count(TA)),
    line("dyn_apply2_time_nonneg", time_nonneg(TA)),
    line("dyn_apply2_mem_count", count(MA)),
    line("static_apply2_absent", SA),
    io:format("done -> ok~n"),
    halt(0).
"#;

fn erl_command(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_intercept_profile_probe:main()."])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn verdicts(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| line.contains(" -> "))
        .collect::<Vec<_>>()
        .join("\n")
}

fn run(mut command: Command) -> String {
    let out = command.output().expect("run probe");
    assert!(
        out.status.success(),
        "probe failed: {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn an_intercepted_mfa_is_charged_by_both_profile_classes() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("intercept-profile-charge");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[("dream_intercept_profile_probe", PROBE_SRC)],
    );

    let oracle_text = run(erl_command(
        otp_root.join("bin").join("erl"),
        false,
        &otp_root,
        &dir,
    ));
    let oracle = verdicts(&oracle_text);

    for expected in [
        "call_count_wrap -> {call_count,6}",
        "call_count_put -> {call_count,5}",
        "call_count_erase -> {call_count,1}",
        "call_count_pget -> {call_count,1}",
        "call_count_dup -> {call_count,1}",
        "mem_count_put -> 5",
        "time_count_put -> 5",
        "time_nonneg_put -> true",
        "mem_count_wrap -> 6",
        "time_count_wrap -> 6",
        "time_nonneg_wrap -> true",
        "time_count_erase -> 1",
        "time_nonneg_erase -> true",
        "mem_count_erase -> 1",
        "mem_nonneg_put -> true",
        "mem_nonneg_erase -> true",
        "pget_time_count -> 1",
        "pget_time_nonneg -> true",
        "pget_mem_zero -> true",
        "dup_time_count -> 1",
        "dup_time_nonneg -> true",
        "dup_mem_pos -> true",
        "mem_words_wrap -> 10",
        "mem_words_build_control -> 10",
        "dyn_apply2_call_count -> {call_count,1}",
        "dyn_apply2_time_count -> 1",
        "dyn_apply2_time_nonneg -> true",
        "dyn_apply2_mem_count -> 1",
        "static_apply2_absent -> {call_time,[]}",
        "done -> ok",
    ] {
        assert!(
            oracle.contains(expected),
            "OTP oracle drifted: expected {expected:?}\nOTP said:\n{oracle}"
        );
    }

    let dream_text = run(erl_command(support::dream_bin(), true, &otp_root, &dir));
    assert_eq!(
        verdicts(&dream_text),
        oracle,
        "an intercepted MFA must be charged by all profile classes, and must \
         not be charged to its caller\n=== DREAM ===\n{dream_text}\n=== ORACLE \
         ===\n{oracle_text}"
    );
}
