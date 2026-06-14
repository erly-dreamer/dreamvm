%% closure_spawn_runs: a closure-spawned child is scheduled and runs its body.
%%
%% Regression guard for the closure-spawn scheduling path. A child spawned
%% from a FUN (`spawn(fun() -> ... end)` / `spawn_link/1`) must be enqueued
%% on the run queue and run its closure body under reductions, exactly like
%% an `spawn(M, F, A)` child. The earlier bug was that the closure child was
%% created (it held a pid) but never enqueued, so its body never executed and
%% the parent's `receive` hung.
%%
%% This isolates the "closure child actually RUNS" behaviour from the unlink
%% machinery the `unlink_ack_protocol` fixture layers on top: if a future
%% change breaks closure scheduling, this fixture fails directly at the cause.
%%
%% OTP: `spawn/1` / `spawn_link/1` with a fun create a normal process that
%% runs the fun under reductions (`erlang.erl` `spawn/1` ->
%% `erlang:spawn_opt(erlang, apply, [F, []], [])`; DREAM resolves the fun's
%% generated function directly into a spawn intent). Returns `pass` on success.
-module(closure_spawn_runs).
-export([run/0]).

run() ->
    ok = closure_child_runs_body(),
    ok = linked_closure_child_runs_body(),
    pass.

%% A plain closure-spawned child runs its body and replies to the parent.
%% The child captures `Self` in its environment and sends `ran` back; if the
%% child were never scheduled the `receive` would block forever (the fixture
%% harness then reports a drained scheduler -- a hang).
closure_child_runs_body() ->
    Self = self(),
    _Child = spawn(fun() -> Self ! ran end),
    receive
        ran -> ok
    end.

%% Same proof for the `spawn_link/1` closure variant: the linked child runs
%% its body and replies. (It exits normally afterwards; a normal exit over a
%% link delivers no signal to a non-trapping parent, so the parent is
%% undisturbed.)
linked_closure_child_runs_body() ->
    Self = self(),
    _Child = spawn_link(fun() -> Self ! linked_ran end),
    receive
        linked_ran -> ok
    end.
