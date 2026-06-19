%% Local-tail-call `dbg:tpl` trace regression (observability O5).
%%
%% Companion to `dbg_trace_smoke`: that fixture reaches the traced function via
%% a NON-tail `call` (`_ = step(N)` -- result bound, so the compiler emits
%% `call`). This fixture reaches it via a LOCAL TAIL call (`call_only` /
%% `call_last`), the form the compiler emits when the traced call is in tail
%% position (`drive(N) -> step(N).`).
%%
%% OTP's `[local]` breakpoint (`dbg:tpl`) fires on EVERY call into the patterned
%% MFA, tail or not (`erts_generic_breakpoint` is per-MFA, not per-call-shape).
%% DREAM's local tail-call opcode (`op_call_only`) previously emitted NOTHING:
%% the `{trace, Pid, call, {M,F,Args}}` message was dropped, so `dbg:tpl` +
%% `recon` + `et_collector` local tracing silently delivered zero messages for
%% any function reached via a local tail call. This fixture is the differential
%% repro (OTP 29.0.1 delivers the call message; DREAM must too).
%%
%% Two patterns are exercised so the oracle covers BOTH halves of the fix:
%%   run/0     -- match spec `[]`               -> just the `call` event
%%   run_rt/0  -- match spec `[{return_trace}]` -> `call` + `return_from`
%% The `return_from` half proves the synthetic tail-trace return frame
%% (TAIL_TRACE_RETURN_SENTINEL) fires `return_from` and re-returns through the
%% real caller without disturbing the tail call's semantics.
%%
%% OTP source citations:
%%   - lib/runtime_tools/src/dbg.erl       (tpl/4 -> trace_pattern, p/2 -> trace)
%%   - erts/emulator/beam/beam_bp.c        (erts_generic_breakpoint -- local bp)
%%   - erts/emulator/beam/erl_trace.c      (erts_call_trace / erts_trace_return)
-module(tpl_tail_call).
-export([run/0, run_rt/0, work/1, drive/1, step/1, tracer_loop/1]).

%% drive/1 tail-calls step/1: the compiler emits `{call_only,1,{f,step}}`
%% (a LOCAL tail call), NOT `call`/`call_ext`. This is the seam the bug missed.
drive(N) -> step(N).

%% The traced function. Distinct tags so `return_from` carries an observable
%% value.
step(N) when N > 0 -> positive;
step(N) when N =:= 0 -> zero;
step(N) when N < 0 -> negative.

%% Worker: parks until released, then runs the traced tail calls.
work(Owner) ->
    receive
        {go, Owner} ->
            _ = drive(5),
            _ = drive(0),
            _ = drive(-3),
            ok
    end.

%% Dedicated tracer: accumulate every trace message; reply on `{get, From}`.
tracer_loop(Acc) ->
    receive
        {get, From} -> From ! {trace_msgs, lists:reverse(Acc)};
        Msg -> tracer_loop([Msg | Acc])
    end.

%% Shared driver: install the given match spec on step/1 with [local], enable
%% `call` tracing on a fresh worker routed at a dedicated tracer, run the
%% workload, and return the collected trace messages in arrival order.
go(MatchSpec) ->
    Owner = self(),
    Tracer = spawn(?MODULE, tracer_loop, [[]]),
    erlang:trace_pattern({?MODULE, step, 1}, MatchSpec, [local]),
    Worker = spawn(?MODULE, work, [Owner]),
    erlang:trace(Worker, true, [call, {tracer, Tracer}]),
    Ref = erlang:monitor(process, Worker),
    Worker ! {go, Owner},
    receive
        {'DOWN', Ref, process, Worker, _} -> ok
    after 5000 ->
        erlang:demonitor(Ref, [flush])
    end,
    Tracer ! {get, Owner},
    receive
        {trace_msgs, Msgs} -> Msgs
    after 5000 ->
        []
    end.

%% Empty match spec: each traced tail call delivers one `call` message.
run() ->
    go([{'_', [], []}]).

%% Match spec with {return_trace}: each traced tail call delivers a `call`
%% message followed by a `return_from` message.
run_rt() ->
    go([{'_', [], [{return_trace}]}]).
