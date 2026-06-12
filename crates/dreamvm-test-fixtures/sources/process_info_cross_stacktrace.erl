%% process_info_cross_stacktrace: cross-process `process_info/2` snapshot oracle
%% (observability O4a, ADR 0016).
%%
%% Process A spawns worker B, which descends through a known NON-TAIL call chain
%% (worker_loop/1 -> deeper/1 -> innermost/1) and parks in a `receive`. A then
%% calls `process_info(B, current_stacktrace)` -- a cross-process snapshot key
%% that DREAM serves via the O4a introspection-signal substrate (the value lives
%% in B's layer-7 ProcessImpl, reachable only from B's own dispatch context).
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
%% The MFA chain is the load-bearing, exact part; the `[{file,_},{line,_}]`
%% location is layout-dependent (DREAM emits `[]`, having no source locations at
%% v0.6 -- a documented additive structural difference, not a BEAM-semantic one).
%% The differential oracle pins the MFA sequence + the wrapper shape.
%%
%% `run/0` returns `{ok, B, Stacktrace}` so the scheduler-driven test can pin the
%% reply structurally (B's pid by position, the MFA chain exactly).
-module(process_info_cross_stacktrace).
-export([run/0, worker_loop/1]).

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
