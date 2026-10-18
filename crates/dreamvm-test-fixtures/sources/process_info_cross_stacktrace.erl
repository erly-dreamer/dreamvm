%% process_info_cross_stacktrace: cross-process `process_info/2` snapshot oracle
%% (ADR 0016).
%%
%% Process A spawns worker B, which descends through a known NON-TAIL call chain
%% (worker_loop/1 -> deeper/1 -> innermost/1) and parks in a `receive`. A then
%% calls `process_info(B, current_stacktrace)` -- a cross-process snapshot key
%% that DREAM serves through the owner-routed introspection protocol. The value
%% lives in B's layer-7 ProcessImpl and is available only to B's scheduler.
%%
%% The non-tail call chain is deliberate: each caller has a continuation after
%% the call (`R = f(...), {tag, R}`), so the frames are retained on the stack
%% (no last-call optimization erasing them). This makes the stacktrace MFA chain
%% deterministic: [innermost/1, deeper/1, worker_loop/1].
%%
%% OTP 29.0.1 (process_info(B, current_stacktrace) while B is parked in the
%% innermost receive) returns, verified live:
%%
%%   {current_stacktrace,
%%    [{process_info_cross_stacktrace, innermost,   1, [{file, _}, {line, _}]},
%%     {process_info_cross_stacktrace, deeper,      1, [{file, _}, {line, _}]},
%%     {process_info_cross_stacktrace, worker_loop, 1, [{file, _}, {line, _}]}]}
%%
%% The MFA chain is the exact compatibility assertion; the `[{file,_},{line,_}]`
%% location is layout-dependent. DREAM currently emits `[]` because it has no
%% source-location metadata; the differential oracle pins the MFA sequence and
%% wrapper shape instead.
%%
%% `run/0` returns `{ok, B, Stacktrace}` so the scheduler-driven test can pin the
%% reply structurally (B's pid by position, the MFA chain exactly).
-module(process_info_cross_stacktrace).
-export([run/0, depths/0, worker_loop/1, deep_worker/1]).

worker_loop(Parent) ->
    R = deeper(Parent),
    {worker_done, R}.

deeper(Parent) ->
    R = innermost(Parent),
    {deeper_done, R}.

innermost(Parent) ->
    Parent ! {ready, self()},
    receive
        stop -> innermost_result
    end.

run() ->
    Parent = self(),
    B = spawn(?MODULE, worker_loop, [Parent]),
    %% Synchronise: B signals readiness once it is parked in the innermost
    %% receive. After this, B's stack is the known three-frame chain.
    receive
        {ready, B} -> ok
    end,
    Stacktrace = process_info(B, current_stacktrace),
    B ! stop,
    {ok, B, Stacktrace}.

%% The VM-wide configured depth applies to another live owner's snapshot,
%% including zero. Keep its real continuation parked throughout each query.
depths() ->
    Parent = self(),
    B = spawn(?MODULE, worker_loop, [Parent]),
    receive {ready, B} -> ok end,
    Deep = spawn(?MODULE, deep_worker, [Parent]),
    receive {ready, Deep} -> ok end,
    Saved = erlang:system_flag(backtrace_depth, 0),
    try
        {current_stacktrace, Zero} = process_info(B, current_stacktrace),
        {current_stacktrace, SelfZero} = process_info(self(), current_stacktrace),
        {backtrace, BacktraceZero} = process_info(B, backtrace),
        true = is_binary(BacktraceZero) andalso byte_size(BacktraceZero) > 0,
        [{backtrace, MixedBacktraceFirst},
         {current_stacktrace, MixedStackFirstTrace}] =
            process_info(B, [backtrace, current_stacktrace]),
        true = is_binary(MixedBacktraceFirst) andalso
               byte_size(MixedBacktraceFirst) > 0,
        [] = MixedStackFirstTrace,
        [{current_stacktrace, MixedBacktraceSecondTrace},
         {backtrace, MixedBacktraceSecond}] =
            process_info(B, [current_stacktrace, backtrace]),
        true = is_binary(MixedBacktraceSecond) andalso
               byte_size(MixedBacktraceSecond) > 0,
        [] = MixedBacktraceSecondTrace,
        0 = erlang:system_flag(backtrace_depth, 1),
        {current_stacktrace, One} = process_info(B, current_stacktrace),
        {current_stacktrace, SelfOne} = process_info(self(), current_stacktrace),
        1 = erlang:system_flag(backtrace_depth, 2),
        {current_stacktrace, Two} = process_info(B, current_stacktrace),
        2 = erlang:system_flag(backtrace_depth, Saved),
        {current_stacktrace, Restored} = process_info(B, current_stacktrace),
        Saved = erlang:system_flag(backtrace_depth, 12),
        {current_stacktrace, DeepTrace} = process_info(Deep, current_stacktrace),
        12 = erlang:system_flag(backtrace_depth, Saved),
        [] = Zero,
        [] = SelfZero,
        [{?MODULE, innermost, 1}] = mfas(One),
        [{?MODULE, innermost, 1}, {?MODULE, deeper, 1}] = mfas(Two),
        [{?MODULE, innermost, 1}, {?MODULE, deeper, 1},
         {?MODULE, worker_loop, 1}] = mfas(Restored),
        [{?MODULE, depths, 0}] = mfas(SelfOne),
        DeepExpected = [{?MODULE, F, 1} || F <-
                        [innermost, deep10, deep9, deep8, deep7, deep6,
                         deep5, deep4, deep3, deep2, deep1, deep_worker]],
        DeepExpected = mfas(DeepTrace),
        true
    after
        erlang:system_flag(backtrace_depth, Saved),
        B ! stop,
        Deep ! stop
    end.

deep_worker(Parent) ->
    R = deep1(Parent),
    {done, R}.

deep1(Parent) ->
    R = deep2(Parent),
    {done, R}.

deep2(Parent) ->
    R = deep3(Parent),
    {done, R}.

deep3(Parent) ->
    R = deep4(Parent),
    {done, R}.

deep4(Parent) ->
    R = deep5(Parent),
    {done, R}.

deep5(Parent) ->
    R = deep6(Parent),
    {done, R}.

deep6(Parent) ->
    R = deep7(Parent),
    {done, R}.

deep7(Parent) ->
    R = deep8(Parent),
    {done, R}.

deep8(Parent) ->
    R = deep9(Parent),
    {done, R}.

deep9(Parent) ->
    R = deep10(Parent),
    {done, R}.

deep10(Parent) ->
    R = innermost(Parent),
    {done, R}.

mfas(Stack) -> [{M, F, A} || {M, F, A, _Location} <- Stack].
