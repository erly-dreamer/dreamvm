#!/usr/bin/env escript
%%! -noshell +S 1
%% Two processes ping-ponging N messages, the "pingpong" gating class proxy.
%% Single-scheduler (+S1) is the v0.7 exit-criterion baseline: pure dispatch +
%% local send + mailbox + process-table lookup cost, no parallelism.
%% Stable output contract:
%% schema=dreamvm-perf-v1 workload=pingpong requested=N completed=N elapsed_ms=T
main([NS]) ->
    1 = erlang:system_info(schedulers),
    N = list_to_integer(NS),
    T0 = erlang:monotonic_time(millisecond),
    Me = self(),
    Pong = spawn(fun() -> pong() end),
    ping(N, Pong, Me),
    receive done -> ok end,
    T1 = erlang:monotonic_time(millisecond),
    io:format(
        "schema=dreamvm-perf-v1 workload=pingpong requested=~B completed=~B elapsed_ms=~B~n",
        [N, N, T1 - T0]
    ).

ping(0, _Pong, Parent) -> Parent ! done;
ping(N, Pong, Parent) ->
    Pong ! {ping, self()},
    receive pong -> ok end,
    ping(N - 1, Pong, Parent).

pong() ->
    receive {ping, From} -> From ! pong, pong() end.
