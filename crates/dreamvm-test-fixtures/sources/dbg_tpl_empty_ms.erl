%% `:dbg` empty-match-spec call-trace smoke (observability O5 residual).
%%
%% Proves the `dbg:tpl(M, F, [])` / `dbg:tp(M, F, [])` path -- an EMPTY
%% match-spec list `[]` -- delivers an unconditional `{trace, Pid, call, MFA}`
%% to the dedicated tracer process, matching OTP 29.0.1.
%%
%% This is the gap the sibling `dbg_trace_smoke` fixture does NOT cover: that
%% fixture installs a NON-empty match-spec (`[{'_', [], [...]}]`), so its trace
%% pattern carries a real match program. The live OTP `dbg` server's default
%% `dbg:tpl(M, F, [])` instead passes the EMPTY list `[]`, which OTP treats as
%% the "shortway of specifying `[{'_', [], []}]`" -- enable the call breakpoint
%% with NO match program, so every call to the MFA emits unconditionally.
%%
%% DREAM previously routed `[]` through a zero-clause match program (which
%% matches nothing -> emit suppressed), so a call traced through the live `dbg`
%% server delivered nothing to the user handler. This fixture reproduces that
%% end-to-end: with `[]` the tracer MUST receive exactly one `call` message.
%%
%% The fixture plays the `dbg` role itself (self-contained, no OTP
%% `dbg.beam` needed): it spawns a dedicated tracer, installs the empty-MS
%% pattern via the real `erlang:trace_pattern(MFA, [], [local])` BIF (the
%% `dbg:tpl(M, F, [])` half), enables `call` tracing routed at that tracer via
%% `erlang:trace(W, true, [call, {tracer, T}])` (the `dbg:p` half, recon model),
%% on a PARKED worker, then releases it.
%%
%% Expected tracer mailbox (probed against OTP 29.0.1, in order):
%%   {trace, W, call, {dbg_tpl_empty_ms, step, [7]}}   (4-tuple; no {message,_})
%%
%% OTP source citations:
%%   - erts/emulator/beam/erl_bif_trace.c::erts_bif_trace_pattern_helper
%%       `if (is_nil(Pattern) || Pattern == am_true) { /* Shortway of
%%        specifying [{'_', [], []}] */ on = 1; }`
%%   - lib/runtime_tools/src/dbg.erl  (tpl/4 -> trace:function -> trace_pattern)
-module(dbg_tpl_empty_ms).
-export([run/0, work/1, step/1, tracer_loop/1]).

%% The traced function -- a plain identity-ish body; the call event is what
%% matters, not the return value (no {return_trace} action under an empty MS).
step(N) -> N + 1.

%% Deterministic traced workload: parks until released, then makes ONE traced
%% call so the expected sequence is a single message.
work(Owner) ->
    receive
        {go, Owner} ->
            _ = step(7),
            ok
    end.

%% Dedicated tracer process: collects every trace message in arrival order.
tracer_loop(Acc) ->
    receive
        {get, From} ->
            From ! {trace_msgs, lists:reverse(Acc)};
        Msg ->
            tracer_loop([Msg | Acc])
    end.

%% Drive the empty-match-spec `:dbg` flow and return the collected messages.
run() ->
    Owner = self(),
    Tracer = spawn(?MODULE, tracer_loop, [[]]),

    %% dbg:tpl(M, F, [])-style: install a call-trace pattern with the EMPTY
    %% match-spec list. OTP treats `[]` as "trace unconditionally" (the
    %% `[{'_', [], []}]` shortway), NOT as a zero-clause program.
    erlang:trace_pattern({?MODULE, step, 1}, [], [local]),

    %% Spawn the worker (parks waiting for `{go, Owner}`), then enable `call`
    %% tracing on it with the dedicated tracer as destination, BEFORE releasing
    %% it -- the parked-tracee path the live `dbg:p(W, call)` exercises.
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
