#!/usr/bin/env escript
%%! -noshell
%% Two processes ping-ponging N messages -- the "pingpong" gating class proxy.
%% Single-scheduler (+S1) is the v0.7 exit-criterion baseline: pure dispatch +
%% local send + mailbox + process-table lookup cost, no parallelism.
main([NS]) ->
    N = list_to_integer(NS),
    T0 = erlang:monotonic_time(millisecond),
    Me = self(),
    Pong = spawn(fun() -> pong() end),
    ping(N, Pong, Me),
    receive done -> ok end,
    T1 = erlang:monotonic_time(millisecond),
    io:format("~p ms~n", [T1 - T0]).

ping(0, _Pong, Parent) -> Parent ! done;
ping(N, Pong, Parent) ->
    Pong ! {ping, self()},
    receive pong -> ok end,
    ping(N - 1, Pong, Parent).

pong() ->
    receive {ping, From} -> From ! pong, pong() end.
