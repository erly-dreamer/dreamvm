//! Differential: selected native call tracing and profiling policy transitions
//! match pinned OTP 29.0.5.
//!
//! # What it qualifies (Row 109 parity gap closure)
//!
//! Under active call tracing or profiling, native integer call nomination must be
//! declined so that bytecode breakpoints and profiling barriers fire with exact
//! OTP parity. Code epoch changes (such as trace pattern installation or removal)
//! must properly reconstruct ordinary bytecode state rather than continuing under
//! stale compilation policy.
//!
//! This suite qualifies against OTP 29.0.5:
//! 1. Untraced baseline: native and compiled execution proceeds without interception.
//! 2. Dynamic transition from untraced to call-traced:
//!    - Verifies local and recursive call count accuracy.
//! 3. Dynamic return tracing ({return_trace}):
//!    - Verifies delivery of return_from events with exact return values.
//! 4. Dynamic exception tracing ({exception_trace}):
//!    - Verifies delivery of exception_from events with error class and reason.
//! 5. Dynamic dispatch seams under active tracing:
//!    - Verifies dynamic apply(M, F, Args) and higher-order calls (lists:map).
//! 6. Complete profiling lifecycle:
//!    - Active -> paused -> restarted -> cleared for call_count across both
//!      compiled functions and native BIFs.
//! 7. Post-deactivation clean state:
//!    - Disabling tracing stops event delivery and leaves no stray mailbox events.
//! 8. Multi-scheduler qualification: runs with DREAMVM_SCHEDULERS=1 and 2.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;
use support::{otp_root, tempdir};

const PROBE_SRC: &str = r#"-module(dream_native_trace_profile_probe).
-export([main/0, int_leaf/1, leaf/1, recur/2, fail/1, apply_target/2, ho_target/1, keep/1]).
-compile({no_inline, [int_leaf/1, leaf/1, recur/2, fail/1, apply_target/2, ho_target/1, keep/1]}).

int_leaf(X) -> X + 1.
leaf(X) -> {leaf, X + 1}.
recur(0, Acc) -> Acc;
recur(N, Acc) -> recur(N - 1, Acc + N).
fail(X) -> erlang:error({boom, X}).
apply_target(A, B) -> {applied, A, B}.
ho_target(X) -> {ho, X * 2}.
keep(X) -> X.

line(Label, Value) -> io:format("~s -> ~p~n", [Label, Value]).

main() ->
    Self = self(),
    Collector = spawn(fun() ->
        Loop = fun F(Acc) ->
            receive
                {dump, To} ->
                    To ! {events, lists:reverse(Acc)},
                    F([]);
                Msg ->
                    F([Msg | Acc])
            end
        end,
        Loop([])
    end),

    IntLeafMFA = {?MODULE, int_leaf, 1},
    LeafMFA = {?MODULE, leaf, 1},
    RecurMFA = {?MODULE, recur, 2},
    FailMFA = {?MODULE, fail, 1},
    ApplyMFA = {?MODULE, apply_target, 2},
    HoMFA = {?MODULE, ho_target, 1},
    BifMFA = {erlang, term_to_binary, 1},

    %% 1. Untraced baseline: warm up native integer heads past INTEGER_COLD_OBSERVATIONS (8)
    [11 = int_leaf(10) || _ <- lists:seq(1, 12)],
    [55 = recur(10, 0) || _ <- lists:seq(1, 12)],
    {leaf, 11} = leaf(10),
    {applied, 1, 2} = apply(?MODULE, apply_target, [1, 2]),
    [{ho, 2}, {ho, 4}] = lists:map(fun ?MODULE:ho_target/1, [1, 2]),
    keep(erlang:term_to_binary(base)),
    line("baseline_untraced", ok),

    %% 2. Dynamic transition from untraced to call-traced
    1 = erlang:trace(Self, true, [call, {tracer, Collector}]),
    1 = erlang:trace_pattern(IntLeafMFA, true, [local]),
    1 = erlang:trace_pattern(LeafMFA, true, [local]),
    1 = erlang:trace_pattern(RecurMFA, true, [local]),
    21 = int_leaf(20),
    {leaf, 21} = leaf(20),
    6 = recur(3, 0), % 4 calls: (3,0), (2,3), (1,5), (0,6)
    Ref1 = erlang:trace_delivered(Self),
    receive {trace_delivered, Self, Ref1} -> ok end,
    Collector ! {dump, Self},
    receive {events, Evs1} ->
        IntLeafCalls = length([E || E <- Evs1, is_tuple(E), element(1, E) =:= trace, element(3, E) =:= call, element(4, E) =:= {?MODULE, int_leaf, [20]}]),
        LeafCalls = length([E || E <- Evs1, is_tuple(E), element(1, E) =:= trace, element(3, E) =:= call, element(4, E) =:= {?MODULE, leaf, [20]}]),
        RecurCalls = length([E || E <- Evs1, is_tuple(E), element(1, E) =:= trace, element(3, E) =:= call, element(1, element(4, E)) =:= ?MODULE, element(2, element(4, E)) =:= recur]),
        line("call_trace_counts", {IntLeafCalls, LeafCalls, RecurCalls})
    after 2000 -> error(timeout_evs1)
    end,

    %% 3. Return trace transition ({return_trace})
    1 = erlang:trace_pattern(LeafMFA, [{'_', [], [{return_trace}]}], [local]),
    {leaf, 100} = leaf(99),
    Ref2 = erlang:trace_delivered(Self),
    receive {trace_delivered, Self, Ref2} -> ok end,
    Collector ! {dump, Self},
    receive {events, Evs2} ->
        RetOk = lists:any(fun(E) -> is_tuple(E) andalso element(1, E) =:= trace andalso element(3, E) =:= return_from andalso element(4, E) =:= LeafMFA andalso element(5, E) =:= {leaf, 100} end, Evs2),
        line("return_trace_observed", RetOk)
    after 2000 -> error(timeout_evs2)
    end,

    %% 4. Exception trace transition ({exception_trace})
    1 = erlang:trace_pattern(FailMFA, [{'_', [], [{exception_trace}]}], [local]),
    try fail(kaboom) catch error:{boom, kaboom} -> ok end,
    Ref3 = erlang:trace_delivered(Self),
    receive {trace_delivered, Self, Ref3} -> ok end,
    Collector ! {dump, Self},
    receive {events, Evs3} ->
        ExcOk = lists:any(fun(E) -> is_tuple(E) andalso element(1, E) =:= trace andalso element(3, E) =:= exception_from andalso element(4, E) =:= FailMFA andalso element(5, E) =:= {error, {boom, kaboom}} end, Evs3),
        line("exception_trace_observed", ExcOk)
    after 2000 -> error(timeout_evs3)
    end,

    %% 5. Dynamic apply and higher-order calls under active trace
    1 = erlang:trace_pattern(ApplyMFA, true, [local]),
    1 = erlang:trace_pattern(HoMFA, true, [local]),
    {applied, 10, 20} = apply(?MODULE, apply_target, [10, 20]),
    [{ho, 10}, {ho, 20}] = lists:map(fun ?MODULE:ho_target/1, [5, 10]),
    Ref4 = erlang:trace_delivered(Self),
    receive {trace_delivered, Self, Ref4} -> ok end,
    Collector ! {dump, Self},
    receive {events, Evs4} ->
        ApplyCalls = length([E || E <- Evs4, is_tuple(E), element(1, E) =:= trace, element(3, E) =:= call, element(1, element(4, E)) =:= ?MODULE, element(2, element(4, E)) =:= apply_target]),
        HoCalls = length([E || E <- Evs4, is_tuple(E), element(1, E) =:= trace, element(3, E) =:= call, element(1, element(4, E)) =:= ?MODULE, element(2, element(4, E)) =:= ho_target]),
        line("dynamic_dispatch_traced", {ApplyCalls, HoCalls})
    after 2000 -> error(timeout_evs4)
    end,

    %% 6. Deactivate call tracing
    1 = erlang:trace(Self, false, [call]),
    1 = erlang:trace_pattern(IntLeafMFA, false, [local]),
    1 = erlang:trace_pattern(LeafMFA, false, [local]),
    1 = erlang:trace_pattern(RecurMFA, false, [local]),
    1 = erlang:trace_pattern(FailMFA, false, [local]),
    1 = erlang:trace_pattern(ApplyMFA, false, [local]),
    1 = erlang:trace_pattern(HoMFA, false, [local]),

    %% 7a. Profiling call_count: active -> paused -> restarted -> cleared
    1 = erlang:trace_pattern(IntLeafMFA, true, [call_count]),
    1 = erlang:trace_pattern(LeafMFA, true, [call_count]),
    1 = erlang:trace_pattern(RecurMFA, true, [call_count]),
    1 = erlang:trace_pattern(BifMFA, true, [call_count]),

    2 = int_leaf(1),
    3 = int_leaf(2),
    {leaf, 2} = leaf(1),
    {leaf, 3} = leaf(2),
    6 = recur(3, 0), % 4 calls
    keep(erlang:term_to_binary(p1)),
    keep(erlang:term_to_binary(p2)),

    {call_count, 2} = erlang:trace_info(IntLeafMFA, call_count),
    {call_count, 2} = erlang:trace_info(LeafMFA, call_count),
    {call_count, 4} = erlang:trace_info(RecurMFA, call_count),
    {call_count, 2} = erlang:trace_info(BifMFA, call_count),
    line("profile_active", true),

    %% Pause call_count
    1 = erlang:trace_pattern(IntLeafMFA, pause, [call_count]),
    1 = erlang:trace_pattern(LeafMFA, pause, [call_count]),
    1 = erlang:trace_pattern(RecurMFA, pause, [call_count]),
    1 = erlang:trace_pattern(BifMFA, pause, [call_count]),
    4 = int_leaf(3),
    {leaf, 4} = leaf(3),
    6 = recur(3, 0),
    keep(erlang:term_to_binary(p3)),
    {call_count, 2} = erlang:trace_info(IntLeafMFA, call_count),
    {call_count, 2} = erlang:trace_info(LeafMFA, call_count),
    {call_count, 4} = erlang:trace_info(RecurMFA, call_count),
    {call_count, 2} = erlang:trace_info(BifMFA, call_count),
    line("profile_paused", true),

    %% Restart call_count
    1 = erlang:trace_pattern(IntLeafMFA, restart, [call_count]),
    1 = erlang:trace_pattern(LeafMFA, restart, [call_count]),
    1 = erlang:trace_pattern(RecurMFA, restart, [call_count]),
    1 = erlang:trace_pattern(BifMFA, restart, [call_count]),
    {call_count, 0} = erlang:trace_info(IntLeafMFA, call_count),
    {call_count, 0} = erlang:trace_info(LeafMFA, call_count),
    {call_count, 0} = erlang:trace_info(RecurMFA, call_count),
    {call_count, 0} = erlang:trace_info(BifMFA, call_count),
    5 = int_leaf(4),
    {leaf, 5} = leaf(4),
    keep(erlang:term_to_binary(p4)),
    {call_count, 1} = erlang:trace_info(IntLeafMFA, call_count),
    {call_count, 1} = erlang:trace_info(LeafMFA, call_count),
    {call_count, 1} = erlang:trace_info(BifMFA, call_count),
    line("profile_restarted", true),

    %% Clear call_count
    1 = erlang:trace_pattern(IntLeafMFA, false, [call_count]),
    1 = erlang:trace_pattern(LeafMFA, false, [call_count]),
    1 = erlang:trace_pattern(RecurMFA, false, [call_count]),
    1 = erlang:trace_pattern(BifMFA, false, [call_count]),
    {call_count, false} = erlang:trace_info(IntLeafMFA, call_count),
    {call_count, false} = erlang:trace_info(LeafMFA, call_count),
    {call_count, false} = erlang:trace_info(RecurMFA, call_count),
    {call_count, false} = erlang:trace_info(BifMFA, call_count),
    line("profile_cleared", true),

    %% 7b. Profiling call_time: active -> paused -> restarted -> cleared
    %% Note: call_time profiling requires trace flag 'call' on the process.
    1 = erlang:trace(Self, true, [call]),
    1 = erlang:trace_pattern(IntLeafMFA, true, [call_time]),
    1 = erlang:trace_pattern(RecurMFA, true, [call_time]),
    2 = int_leaf(1),
    3 = int_leaf(2),
    6 = recur(3, 0),
    {call_time, CT_IntLeaf} = erlang:trace_info(IntLeafMFA, call_time),
    {call_time, CT_Recur} = erlang:trace_info(RecurMFA, call_time),
    [{Self, 2, Sec1, USec1}] = CT_IntLeaf,
    [{Self, 4, Sec2, USec2}] = CT_Recur,
    true = is_integer(Sec1) andalso is_integer(USec1) andalso is_integer(Sec2) andalso is_integer(USec2),
    line("call_time_active", true),

    %% Pause call_time
    1 = erlang:trace_pattern(IntLeafMFA, pause, [call_time]),
    1 = erlang:trace_pattern(RecurMFA, pause, [call_time]),
    4 = int_leaf(3),
    6 = recur(3, 0),
    {call_time, [{Self, 2, _, _}]} = erlang:trace_info(IntLeafMFA, call_time),
    {call_time, [{Self, 4, _, _}]} = erlang:trace_info(RecurMFA, call_time),
    line("call_time_paused", true),

    %% Restart call_time
    1 = erlang:trace_pattern(IntLeafMFA, restart, [call_time]),
    1 = erlang:trace_pattern(RecurMFA, restart, [call_time]),
    5 = int_leaf(4),
    {call_time, [{Self, 1, Sec3, USec3}]} = erlang:trace_info(IntLeafMFA, call_time),
    true = is_integer(Sec3) andalso is_integer(USec3),
    line("call_time_restarted", true),

    %% Clear call_time
    1 = erlang:trace_pattern(IntLeafMFA, false, [call_time]),
    1 = erlang:trace_pattern(RecurMFA, false, [call_time]),
    {call_time, false} = erlang:trace_info(IntLeafMFA, call_time),
    {call_time, false} = erlang:trace_info(RecurMFA, call_time),
    line("call_time_cleared", true),

    %% 7c. Profiling call_memory: active -> paused -> restarted -> cleared
    1 = erlang:trace_pattern(IntLeafMFA, true, [call_memory]),
    1 = erlang:trace_pattern(RecurMFA, true, [call_memory]),
    2 = int_leaf(1),
    3 = int_leaf(2),
    6 = recur(3, 0),
    {call_memory, CM_IntLeaf} = erlang:trace_info(IntLeafMFA, call_memory),
    {call_memory, CM_Recur} = erlang:trace_info(RecurMFA, call_memory),
    [{Self, 2, Words1}] = CM_IntLeaf,
    [{Self, 4, Words2}] = CM_Recur,
    true = is_integer(Words1) andalso is_integer(Words2),
    line("call_memory_active", true),

    %% Pause call_memory
    1 = erlang:trace_pattern(IntLeafMFA, pause, [call_memory]),
    1 = erlang:trace_pattern(RecurMFA, pause, [call_memory]),
    4 = int_leaf(3),
    6 = recur(3, 0),
    {call_memory, [{Self, 2, _}]} = erlang:trace_info(IntLeafMFA, call_memory),
    {call_memory, [{Self, 4, _}]} = erlang:trace_info(RecurMFA, call_memory),
    line("call_memory_paused", true),

    %% Restart call_memory
    1 = erlang:trace_pattern(IntLeafMFA, restart, [call_memory]),
    1 = erlang:trace_pattern(RecurMFA, restart, [call_memory]),
    5 = int_leaf(4),
    {call_memory, [{Self, 1, Words3}]} = erlang:trace_info(IntLeafMFA, call_memory),
    true = is_integer(Words3),
    line("call_memory_restarted", true),

    %% Clear call_memory
    1 = erlang:trace_pattern(IntLeafMFA, false, [call_memory]),
    1 = erlang:trace_pattern(RecurMFA, false, [call_memory]),
    {call_memory, false} = erlang:trace_info(IntLeafMFA, call_memory),
    {call_memory, false} = erlang:trace_info(RecurMFA, call_memory),
    1 = erlang:trace(Self, false, [call]),
    line("call_memory_cleared", true),

    %% 8. Post-deactivation clean baseline: verify no stray events
    Collector ! {dump, Self},
    receive {events, []} -> line("post_trace_clean", true)
    after 1000 -> line("post_trace_clean", false)
    end,
    line("test_done", ok),
    halt(0).
"#;

fn run_probe(cmd: Command, wall: Duration) -> String {
    let run = support::run_bounded(cmd, wall);
    let text = run.combined();
    assert!(
        !run.timed_out,
        "native trace/profile probe timed out:\n{text}"
    );
    assert!(
        run.status.success(),
        "native trace/profile probe failed with {:?}:\n{text}",
        run.status
    );
    text
}

#[test]
fn native_call_tracing_and_profiling_matches_otp() {
    let Some(otp_root) = otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5");
        return;
    };

    let dir = tempdir("native-trace-profile-diff");
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[("dream_native_trace_profile_probe", PROBE_SRC)],
    );

    let mut otp_cmd = Command::new(otp_root.join("bin/erl"));
    otp_cmd
        .args(["-noshell", "-pa"])
        .arg(&dir)
        .args(["-eval", "dream_native_trace_profile_probe:main()."])
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let otp_output = run_probe(otp_cmd, Duration::from_secs(20));
    let expected = support::verdicts(&otp_output, " -> ");

    for label in [
        "baseline_untraced -> ok",
        "call_trace_counts -> {1,1,4}",
        "return_trace_observed -> true",
        "exception_trace_observed -> true",
        "dynamic_dispatch_traced -> {1,2}",
        "profile_active -> true",
        "profile_paused -> true",
        "profile_restarted -> true",
        "profile_cleared -> true",
        "call_time_active -> true",
        "call_time_paused -> true",
        "call_time_restarted -> true",
        "call_time_cleared -> true",
        "call_memory_active -> true",
        "call_memory_paused -> true",
        "call_memory_restarted -> true",
        "call_memory_cleared -> true",
        "post_trace_clean -> true",
        "test_done -> ok",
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
            .args(["-eval", "dream_native_trace_profile_probe:main()."])
            .env("DREAMVM_OTP_ROOT", &otp_root)
            .env("DREAMVM_SCHEDULERS", schedulers)
            .env("RUST_LOG", "off");
        let dream_output = run_probe(dream_cmd, Duration::from_secs(20));
        let dream_verdicts = support::verdicts(&dream_output, " -> ");

        assert_eq!(
            dream_verdicts, expected,
            "DREAM native trace/profile differing from OTP on schedulers={schedulers}:\n=== DREAM ===\n{dream_output}\n=== OTP ===\n{otp_output}"
        );
    }
}
