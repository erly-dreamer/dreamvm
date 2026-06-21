%% Minimal `[local]` call-trace delivery fixture (observability O5).
%%
%% The bare `erlang:trace_pattern(MFA, true, [local])` form -- NOT a match-spec
%% list, but the literal atom `true` (`MatchSpecValue::Enable`). This is the
%% exact shape `dbg:tpl(M,F)` / `:recon_trace` / `et:trace_me/5` install when no
%% match spec is supplied, and the shape the iex call-trace lane re-confirmed
%% delivers ZERO messages in DREAM while OTP delivers one per matching call.
%%
%% Companion to `dbg_trace_smoke` (which uses a real match-spec list carrying
%% `{message,_}`/`{return_trace}` actions) and `tpl_tail_call` (match-spec
%% `[{'_',[],[]}]` reached via a local tail call). This fixture isolates the
%% bare `true` + non-tail local `call` path: the 90% `dbg:tpl(M,F)` case.
%%
%% Workload: `work/0` calls the traced `classify/1` three times (5, 0, -3) via a
%% plain (non-tail) local `call`, returning a tag atom.
%%
%% Expected tracer mailbox (probed against OTP 29.0.1, in order):
%%   {trace, W, call, {tpl_bare_local, classify, [5]}}
%%   {trace, W, call, {tpl_bare_local, classify, [0]}}
%%   {trace, W, call, {tpl_bare_local, classify, [-3]}}
%%
%% Note the 4-tuple shape: with the bare `true` pattern (no `{message,_}`
%% action) there is NO 5th element -- distinct from `dbg_trace_smoke`'s
%% 5-tuples.
%%
%% OTP source citations:
%%   - erts/emulator/beam/erl_bif_trace.c  (trace_pattern_3, the `local` flag)
%%   - erts/emulator/beam/erl_trace.c      (erts_call_trace -- the message emit)
-module(tpl_bare_local).
-export([run/0, work/1, classify/1, tracer_loop/1]).

%% The traced function, reached via a plain (non-tail) local call from work/0.
classify(N) when N > 0 -> positive;
classify(N) when N =:= 0 -> zero;
classify(N) when N < 0 -> negative.

%% Deterministic traced workload: waits for `{go, Owner}` so the owner can arm
%% call tracing on it FIRST (no trace-flag-vs-first-call race), then runs three
%% non-tail local calls into classify/1.
work(Owner) ->
    receive
        {go, Owner} ->
            _ = classify(5),
            _ = classify(0),
            _ = classify(-3),
            ok
    end.

%% Dedicated tracer: accumulates messages in arrival order, replies on `{get,_}`.
tracer_loop(Acc) ->
    receive
        {get, From} ->
            From ! {trace_msgs, lists:reverse(Acc)};
        Msg ->
            tracer_loop([Msg | Acc])
    end.

%% Drive the bare-`true` `[local]` flow and return the collected trace messages.
run() ->
    Owner = self(),
    Tracer = spawn(?MODULE, tracer_loop, [[]]),

    %% The bare form: `true`, not a match-spec list. `[local]` scope.
    erlang:trace_pattern({?MODULE, classify, '_'}, true, [local]),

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
