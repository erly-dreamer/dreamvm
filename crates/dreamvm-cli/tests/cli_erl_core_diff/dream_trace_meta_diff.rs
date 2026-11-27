//! Differential: custom meta call tracing matches pinned OTP 29.0.5.
//!
//! # What it qualifies (Row 110 parity gap closure)
//!
//! Meta tracing installs out-of-band call probes using `{meta, Tracer}` or
//! `{meta, erl_tracer, TracerPid}`. Unlike ordinary process call flags, meta
//! patterns fire independently of whether the calling process has the `call`
//! trace flag enabled.
//!
//! This suite qualifies against OTP 29.0.5:
//! 1. Meta call tracing with PAM `{message, Tag}` payload: delivers
//!    `{trace_ts, Tracee, call, MFA, Tag, Ts}` to the meta tracer.
//! 2. Meta return trace `{return_trace}`: delivers
//!    `{trace_ts, Tracee, return_from, MFA, ReturnValue, Ts}`.
//! 3. Meta exception trace `{exception_trace}`: delivers
//!    `{trace_ts, Tracee, exception_from, MFA, {Class, Reason}, Ts}`.
//! 4. Self-trace discard: when a tracee is its own meta tracer, meta
//!    events are discarded rather than entering an infinite recursion loop.
//! 5. Dynamic tracer death removal: when the meta tracer process terminates,
//!    the next call probe evaluates `trace_status`, receives `remove`, and
//!    clears the meta pattern from `trace_info(MFA, meta)`.
//! 6. Isolation from ordinary process trace flags: disabling ordinary `call`
//!    tracing on a process leaves its meta patterns active; clearing meta
//!    patterns leaves ordinary call tracing active.
//! 7. Multi-scheduler qualification: runs with DREAMVM_SCHEDULERS=1 and 2.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;
use support::{otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_trace_meta_probe).
-export([main/0, work/1, fail/1, ident/1]).
-compile({no_inline, [work/1, fail/1, ident/1]}).

work(X) -> {result, X}.
fail(X) -> erlang:error({boom, X}).
ident(X) -> X.

line(Label, Value) -> io:format("~s -> ~p~n", [Label, Value]).

main() ->
    Self = self(),
    Collector = spawn(fun() ->
        Loop = fun F(Acc) ->
            receive
                {dump, To} ->
                    To ! {events, self(), lists:reverse(Acc)},
                    F([]);
                Msg ->
                    F([Msg | Acc])
            end
        end,
        Loop([])
    end),
    MFA = {?MODULE, work, 1},
    FailMFA = {?MODULE, fail, 1},
    IdentMFA = {?MODULE, ident, 1},

    %% Test 1: Basic meta call trace with PAM {message, tag} and return_trace
    1 = erlang:trace_pattern(MFA, [{'_', [], [{message, meta_tag}, {return_trace}]}], [{meta, erl_tracer, Collector}]),
    {meta, Collector} = erlang:trace_info(MFA, meta),
    {result, 42} = work(42),
    Ref1 = erlang:trace_delivered(Self),
    receive {trace_delivered, Self, Ref1} -> ok end,
    Collector ! {dump, Self},
    receive {events, Collector, Evs1} ->
        CallOk = lists:any(fun(E) -> is_tuple(E) andalso element(1, E) =:= trace_ts andalso element(3, E) =:= call andalso element(5, E) =:= meta_tag end, Evs1),
        RetOk = lists:any(fun(E) -> is_tuple(E) andalso element(1, E) =:= trace_ts andalso element(3, E) =:= return_from andalso element(5, E) =:= {result, 42} end, Evs1),
        line("meta_call_and_return", CallOk andalso RetOk)
    after 2000 -> error(timeout_evs1)
    end,

    %% Test 2: Exception trace with meta
    1 = erlang:trace_pattern(FailMFA, [{'_', [], [{exception_trace}]}], [{meta, erl_tracer, Collector}]),
    {meta, Collector} = erlang:trace_info(FailMFA, meta),
    try fail(99) catch error:{boom, 99} -> ok end,
    Ref2 = erlang:trace_delivered(Self),
    receive {trace_delivered, Self, Ref2} -> ok end,
    Collector ! {dump, Self},
    receive {events, Collector, Evs2} ->
        ExcOk = lists:any(fun(E) -> is_tuple(E) andalso element(1, E) =:= trace_ts andalso element(3, E) =:= exception_from andalso element(5, E) =:= {error, {boom, 99}} end, Evs2),
        line("meta_exception", ExcOk)
    after 2000 -> error(timeout_evs2)
    end,

    %% Test 3: Self-trace discard
    1 = erlang:trace_pattern(IdentMFA, [{'_', [], []}], [{meta, erl_tracer, Self}]),
    {meta, Self} = erlang:trace_info(IdentMFA, meta),
    42 = ident(42),
    receive Any -> io:format("unexpected_self_msg -> ~p~n", [Any]) after 100 -> ok end,
    line("meta_self_discard", true),
    1 = erlang:trace_pattern(IdentMFA, false, [meta]),
    {meta, false} = erlang:trace_info(IdentMFA, meta),

    %% Test 4: Dynamic tracer death clears meta pattern on next call
    EphemeralTracer = spawn(fun() -> receive stop -> ok end end),
    MRef = monitor(process, EphemeralTracer),
    1 = erlang:trace_pattern(IdentMFA, [{'_', [], []}], [{meta, erl_tracer, EphemeralTracer}]),
    {meta, EphemeralTracer} = erlang:trace_info(IdentMFA, meta),
    EphemeralTracer ! stop,
    receive {'DOWN', MRef, process, EphemeralTracer, _} -> ok after 2000 -> error(tracer_exit_timeout) end,
    42 = ident(42),
    {meta, []} = erlang:trace_info(IdentMFA, meta),
    line("meta_tracer_death_cleared", true),

    %% Test 5: Isolation between ordinary process trace and meta pattern
    OrdinaryCollector = spawn(fun() ->
        Loop2 = fun F(Acc) ->
            receive
                {dump, To} ->
                    To ! {events, self(), lists:reverse(Acc)},
                    F([]);
                Msg ->
                    F([Msg | Acc])
            end
        end,
        Loop2([])
    end),
    1 = erlang:trace(Self, true, [call, {tracer, OrdinaryCollector}]),
    1 = erlang:trace_pattern(MFA, true, [local]),
    {result, 1} = work(1),
    Ref3 = erlang:trace_delivered(Self),
    receive {trace_delivered, Self, Ref3} -> ok end,
    %% Replies from different collectors can arrive in either order.
    Collector ! {dump, Self},
    OrdinaryCollector ! {dump, Self},
    MetaCount = receive {events, Collector, MEvs} -> length([E || E <- MEvs, is_tuple(E), element(3, E) =:= call]) after 1000 -> error(m_timeout) end,
    OrdCount = receive {events, OrdinaryCollector, OEvs} -> length([E || E <- OEvs, is_tuple(E), element(3, E) =:= call]) after 1000 -> error(o_timeout) end,
    line("isolation_both_active", MetaCount >= 1 andalso OrdCount >= 1),

    %% Now clear ordinary call tracing, meta must still fire
    1 = erlang:trace(Self, false, [call]),
    {result, 2} = work(2),
    Ref4 = erlang:trace_delivered(Self),
    receive {trace_delivered, Self, Ref4} -> ok end,
    Collector ! {dump, Self},
    OrdinaryCollector ! {dump, Self},
    MetaCount2 = receive {events, Collector, MEvs2} -> length([E || E <- MEvs2, is_tuple(E), element(3, E) =:= call]) after 1000 -> error(m_timeout2) end,
    OrdCount2 = receive {events, OrdinaryCollector, OEvs2} -> length([E || E <- OEvs2, is_tuple(E), element(3, E) =:= call]) after 1000 -> error(o_timeout2) end,
    line("isolation_meta_only", MetaCount2 >= 1 andalso OrdCount2 =:= 0),

    %% Clear meta tracing
    1 = erlang:trace_pattern(MFA, false, [meta]),
    1 = erlang:trace_pattern(FailMFA, false, [meta]),
    {meta, false} = erlang:trace_info(MFA, meta),
    {meta, false} = erlang:trace_info(FailMFA, meta),
    line("meta_done", ok),
    halt(0).
"#;

fn run_probe(cmd: Command, wall: Duration) -> String {
    let run = support::run_bounded(cmd, wall);
    let text = run.combined();
    assert!(!run.timed_out, "meta trace probe timed out:\n{text}");
    assert!(
        run.status.success(),
        "meta trace probe failed with {:?}:\n{text}",
        run.status
    );
    text
}

#[test]
fn meta_call_tracing_matches_otp() {
    let Some(otp_root) = otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5");
        return;
    };

    let dir = tempdir("meta-trace-diff");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[("dream_trace_meta_probe", PROBE_SRC)],
    );

    let mut otp_cmd = Command::new(otp_root.join("bin/erl"));
    otp_cmd
        .args(["-noshell", "-pa"])
        .arg(&dir)
        .args(["-eval", "dream_trace_meta_probe:main()."])
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let otp_output = run_probe(otp_cmd, Duration::from_secs(20));
    let expected = support::verdicts(&otp_output, " -> ");

    for label in [
        "meta_call_and_return -> true",
        "meta_exception -> true",
        "meta_self_discard -> true",
        "meta_tracer_death_cleared -> true",
        "isolation_both_active -> true",
        "isolation_meta_only -> true",
        "meta_done -> ok",
    ] {
        assert!(
            expected.contains(label),
            "OTP oracle missing expected verdict {label:?}:\n{otp_output}"
        );
    }

    for schedulers in ["1", "2"] {
        let mut dream_cmd = Command::new(support::dream_bin());
        dream_cmd
            .arg("erl")
            .args(["-noshell", "-pa"])
            .arg(&dir)
            .args(["-eval", "dream_trace_meta_probe:main()."])
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("DREAMVM_SCHEDULERS", schedulers)
            .env("RUST_LOG", "off");
        let dream_output = run_probe(dream_cmd, Duration::from_secs(20));
        let dream_verdicts = support::verdicts(&dream_output, " -> ");

        assert_eq!(
            dream_verdicts, expected,
            "DREAM meta trace differing from OTP on schedulers={schedulers}:\n=== DREAM ===\n{dream_output}\n=== OTP ===\n{otp_output}"
        );
    }
}
