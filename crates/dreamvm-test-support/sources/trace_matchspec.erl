%% Trace match-spec fixture (observability O1).
%%
%% Exercises `erlang:trace_pattern/3` match-spec EVALUATION at a traced call:
%%   - a guard that gates whether the `call` event fires,
%%   - the `{return_trace}` action (emits `return_from` with the return value),
%%   - the `{message, X}` action (appends `X` to the `call` trace tuple).
%%
%% The driver runs a deterministic, single-tracee workload so the trace
%% message sequence is reproducible (design section 7: single-order workloads,
%% pids pinned structurally). Used by the O1 differential trace oracle
%% (`dreamvm/tests/trace_matchspec_oracle.rs`) whose expected sequence is
%% probed against OTP 29.0.1.
%%
%% OTP source citations:
%%   - erts/emulator/beam/erl_db_util.c  (db_prog_match -- shared MS engine)
%%   - erts/emulator/beam/erl_trace.c    (erts_call_trace / erts_trace_return)
%%   - erts/emulator/nifs/common/erl_tracer_nif.c (trace tuple shape)
-module(trace_matchspec).
-export([classify/1, run_classify/0]).
-export([boom/1, run_boom_caught/0, run_boom_uncaught/0]).

%% A function whose single integer argument we trace + match on.
%% Returns a tag atom so `return_from` carries an observable value.
classify(N) when N > 0 -> positive;
classify(0) -> zero;
classify(N) when N < 0 -> negative.

%% Call classify/1 three times with a known argument order so the traced
%% sequence is deterministic.
run_classify() ->
    A = classify(5),
    B = classify(0),
    C = classify(-3),
    {A, B, C}.

%% A traced function that RAISES, for the `{exception_trace}` action's
%% `exception_from`-on-unwind half (observability O1 follow-on). The reason is
%% an observable term so `exception_from` carries `{error, {boom, N}}`.
boom(N) when N > 0 -> error({boom, N}).

%% Caught: the exception unwinds past the `{exception_trace}`-armed `boom/1`
%% frame to this `try`, which catches it. OTP 29.0.1 traces:
%%   {trace, P, call, {trace_matchspec, boom, [7]}}
%%   {trace, P, exception_from, {trace_matchspec, boom, 1}, {error, {boom, 7}}}
run_boom_caught() ->
    try boom(7)
    catch C:R -> {caught, C, R}
    end.

%% Uncaught: the exception propagates out of `run_boom_uncaught/0` to process
%% termination. OTP 29.0.1 traces the same call + exception_from pair with
%% reason `{error, {boom, 9}}`.
run_boom_uncaught() ->
    boom(9).
