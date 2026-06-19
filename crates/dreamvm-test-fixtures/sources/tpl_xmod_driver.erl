%% Driver half of the cross-module-tail `dbg:tpl` trace regression.
%%
%% `drive/1` tail-calls into `tpl_xmod_callee:step/1` (a CROSS-MODULE tail call,
%% `call_ext_only`). OTP's `[local]` breakpoint on the callee fires on this tail
%% call; DREAM's cross-module-tail user-module dispatch previously skipped the
%% call-trace seam, dropping the `{trace, Pid, call, ...}` event. This fixture
%% drives the full `:dbg`/`recon`-style flow and returns the collected messages.
%%
%% OTP source: lib/runtime_tools/src/dbg.erl (tpl/4), erts/emulator/beam/
%% beam_bp.c (erts_generic_breakpoint), erl_trace.c (erts_call_trace).
-module(tpl_xmod_driver).
-export([run/0, run_rt/0, work/1, drive/1, tracer_loop/1]).

%% Cross-module tail call -> `{call_ext_only,1,{extfunc,tpl_xmod_callee,step,1}}`.
drive(N) -> tpl_xmod_callee:step(N).

work(Owner) ->
    receive
        {go, Owner} ->
            _ = drive(5),
            _ = drive(0),
            _ = drive(-3),
            ok
    end.

tracer_loop(Acc) ->
    receive
        {get, From} -> From ! {trace_msgs, lists:reverse(Acc)};
        Msg -> tracer_loop([Msg | Acc])
    end.

go(MatchSpec) ->
    Owner = self(),
    Tracer = spawn(?MODULE, tracer_loop, [[]]),
    erlang:trace_pattern({tpl_xmod_callee, step, 1}, MatchSpec, [local]),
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

run() ->
    go([{'_', [], []}]).

run_rt() ->
    go([{'_', [], [{return_trace}]}]).
