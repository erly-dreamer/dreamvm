//! Differential: function patterns per trace session, DREAM vs pinned OTP 29.
//!
//! `trace:function/4` (`erts_internal:trace_pattern/4`) sets one session's
//! pattern on a function; OTP keeps a generic breakpoint per session
//! (`beam_bp.c`). A traced call reports to each session whose pattern covers
//! it, through that session's tracer of the process, with that session's
//! match spec (`{return_trace}` here). The legacy session's
//! `erlang:trace_pattern/3` reports only to the legacy tracer. `call_count`
//! breakpoints count per session, `trace:info/3` reads a session's own pattern
//! and count back, and destroying a session leaves the others' intact.

#[allow(unused_imports)]
use crate::support;

use support::{erlc, otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_session_function_probe).
-export([main/0, work/1]).

%% Function patterns belong to a trace session (`trace:function/4`,
%% `erts_internal:trace_pattern/4`; one generic breakpoint per session in
%% `beam_bp.c`), and `trace:info/3` reads a session's own back.

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

tracer() -> spawn(fun() -> loop([]) end).
loop(Acc) ->
    receive
        {get, From} -> From ! {events, lists:reverse(Acc)}, loop([]);
        {trace, _, What, Mfa} -> loop([{What, Mfa} | Acc]);
        {trace, _, What, Mfa, Extra} -> loop([{What, Mfa, Extra} | Acc])
    end.
events(T, Pid) ->
    Ref = erlang:trace_delivered(Pid),
    receive {trace_delivered, Pid, Ref} -> ok end,
    T ! {get, self()},
    receive {events, E} -> E end.

work(Parent) ->
    receive
        {run, Fun} -> Fun(), Parent ! {done, self()}, work(Parent);
        stop -> ok
    end.
run(W, Fun) -> W ! {run, Fun}, receive {done, W} -> ok end.

main() ->
    T1 = tracer(), T2 = tracer(), T0 = tracer(),
    S1 = trace:session_create(s1, T1, []),
    S2 = trace:session_create(s2, T2, []),
    W = spawn(?MODULE, work, [self()]),
    line("process_s1", trace:process(S1, W, true, [call])),
    line("process_s2", trace:process(S2, W, true, [call])),
    line("legacy_process", erlang:trace(W, true, [call, {tracer, T0}])),
    line("function_s1", trace:function(S1, {lists, reverse, 1}, true, [local])),
    run(W, fun() -> lists:reverse([1, 2]) end),
    line("only_s1", {events(T1, W), events(T2, W), events(T0, W)}),
    line("function_s2", trace:function(S2, {lists, reverse, 1},
                                       [{'_', [], [{return_trace}]}], [local])),
    run(W, fun() -> lists:reverse([3]) end),
    line("both", {events(T1, W), events(T2, W), events(T0, W)}),
    line("legacy_pattern", erlang:trace_pattern({lists, sort, 1}, true, [local])),
    run(W, fun() -> lists:sort([2, 1]) end),
    line("legacy_only", {events(T1, W), events(T2, W), events(T0, W)}),
    line("info_s1", [trace:info(S1, {lists, reverse, 1}, traced),
                     trace:info(S2, {lists, sort, 1}, traced),
                     erlang:trace_info({lists, reverse, 1}, traced),
                     erlang:trace_info({lists, sort, 1}, traced)]),
    line("count_s1", trace:function(S1, {lists, seq, 2}, true, [call_count])),
    run(W, fun() -> lists:seq(1, 3), lists:seq(1, 2) end),
    line("counts", [trace:info(S1, {lists, seq, 2}, call_count),
                    trace:info(S2, {lists, seq, 2}, call_count),
                    erlang:trace_info({lists, seq, 2}, call_count)]),
    line("function_off_s1", trace:function(S1, {lists, reverse, 1}, false, [local])),
    run(W, fun() -> lists:reverse([4]) end),
    line("after_off", {events(T1, W), events(T2, W), events(T0, W)}),
    line("destroy_s2", trace:session_destroy(S2)),
    line("s1_after_destroy", trace:info(S1, {lists, seq, 2}, call_count)),
    line("bad_session", try trace:function(make_ref(), {lists, reverse, 1}, true, [])
                        catch C:R -> {C, R} end),
    W ! stop,
    halt(0).
"#;

#[test]
fn session_function_patterns_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let code_dir = tempdir("session-function");
    erlc(
        &otp_root.join("bin").join("erlc"),
        &code_dir,
        &[("dream_session_function_probe", PROBE_SRC)],
    );
    support::assert_erl_eval_matches_otp(
        "session function patterns",
        &otp_root,
        &code_dir,
        &[],
        "dream_session_function_probe:main().",
        &[],
        17,
    );
}
