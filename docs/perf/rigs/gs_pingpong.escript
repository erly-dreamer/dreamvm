#!/usr/bin/env escript
%%! -noshell
%% gen_server:call ping/pong loop, the real "pingpong" app class (gen_server
%% dispatch + call_ext MFA resolution + reply machinery + term copy), a truer
%% proxy for the exit-criterion basket than bare send/receive.
%% Stable output contract:
%% schema=dreamvm-perf-v1 workload=gs_pingpong requested=N completed=N elapsed_ms=T
-behaviour(gen_server).
-export([init/1, handle_call/3, handle_cast/2]).

main([NS]) ->
    N = list_to_integer(NS),
    {ok, Pid} = gen_server:start_link(?MODULE, [], []),
    T0 = erlang:monotonic_time(millisecond),
    loop(Pid, N),
    T1 = erlang:monotonic_time(millisecond),
    Completed = sys:get_state(Pid),
    io:format(
        "schema=dreamvm-perf-v1 workload=gs_pingpong requested=~B completed=~B elapsed_ms=~B~n",
        [N, Completed, T1 - T0]
    ).

loop(_Pid, 0) -> ok;
loop(Pid, N) ->
    pong = gen_server:call(Pid, ping),
    loop(Pid, N - 1).

init([]) -> {ok, 0}.
handle_call(ping, _From, S) -> {reply, pong, S + 1}.
handle_cast(_, S) -> {noreply, S}.
