#!/usr/bin/env escript
%%! -noshell
%% Compute-parallel scaling repro for R6 #31.
%% N top-level workers, each the root of a binary tree of depth D; every node
%% does W busy iterations. All N roots are born on the escript-main scheduler
%% (the clump); steal-on must spread them, and each node spawns its children on
%% whatever scheduler it lands on (the dynamic secondary-clump the flat microbench
%% does not model). Prints wall-clock ms to drain the whole forest.
main([NS, DS, WS]) ->
    N = list_to_integer(NS),
    D = list_to_integer(DS),
    W = list_to_integer(WS),
    T0 = erlang:monotonic_time(millisecond),
    Me = self(),
    _ = [spawn(fun() -> worker(D, W, Me) end) || _ <- lists:seq(1, N)],
    collect(N),
    T1 = erlang:monotonic_time(millisecond),
    io:format("~p ms~n", [T1 - T0]).

worker(0, W, Parent) ->
    busy(W),
    Parent ! done;
worker(D, W, Parent) ->
    Me = self(),
    _ = spawn(fun() -> worker(D - 1, W, Me) end),
    _ = spawn(fun() -> worker(D - 1, W, Me) end),
    busy(W),
    collect(2),
    Parent ! done.

busy(0) -> ok;
busy(N) -> busy(N - 1).

collect(0) -> ok;
collect(N) -> receive done -> collect(N - 1) end.
