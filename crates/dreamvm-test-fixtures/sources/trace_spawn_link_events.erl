%% Spawn-link trace-event fixture (procs sub-events: parent spawn + link).
%%
%% The parent (the traced `run/0` process) performs a linked spawn in BOTH
%% the MFA form (`spawn_link/3`) and the fun form (`spawn_link/1`). Under
%% `[procs]` tracing on the parent, OTP delivers, for each linked spawn, a
%% PAIR of parent-side events in order: `spawn` then `link`.
%%
%% Expected parent-side sequence (probed against OTP 29.0.1, [procs] on the
%% parent; ChildA is the MFA child, ChildB is the fun child):
%%
%%   {trace, Parent, spawn, ChildA, {trace_spawn_link_events, worker, []}}
%%   {trace, Parent, link,  ChildA}
%%   {trace, Parent, spawn, ChildB, {erlang, apply, [Fun, []]}}
%%   {trace, Parent, link,  ChildB}
%%
%% Note the fun-form spawn MFA is `{erlang, apply, [Fun, []]}` carrying the
%% ORIGINAL fun term -- NOT the closure's lowered `{Mod, '-fun-name-', []}`.
%%
%% OTP source citations:
%%   - erts/emulator/beam/erl_process.c:12885 (trace_proc_spawn am_spawn)
%%   - erts/emulator/beam/erl_process.c:12887 (trace_proc am_link, SPO_LINK)
%%   - erts/preloaded/src/erlang.erl spawn_link/1 (erlang:apply/[F,[]] lowering)
-module(trace_spawn_link_events).
-export([run/0, worker/0]).

%% A trivial linked child: exit normally right away.
worker() -> ok.

%% Perform an MFA linked spawn, then a fun linked spawn. Each emits a
%% parent-side `spawn` + `link` pair on the tracer.
run() ->
    _A = erlang:spawn_link(trace_spawn_link_events, worker, []),
    _B = erlang:spawn_link(fun trace_spawn_link_events:worker/0),
    ok.
