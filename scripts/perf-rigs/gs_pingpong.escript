#!/usr/bin/env escript
%%! -noshell +S 1
%% Selectable gen_server ping/pong protocol ladder. Every mode uses the same
%% server, ping request, handle_call callback, reply, state increment, and timed
%% loop boundary. Only the client-side request protocol changes.
%%
%% Usage:
%%   gs_pingpong.escript call_infinity N
%%   gs_pingpong.escript send_request N
%%   gs_pingpong.escript call_default N
%%
%% Modes:
%%   call_infinity  gen_server:call(Pid, ping, infinity)
%%   send_request   gen_server:send_request/2 then wait_response/2 at infinity
%%   call_default   gen_server:call(Pid, ping), with OTP's finite default timeout
%% Stable output contract:
%% schema=dreamvm-perf-v1 workload=gs_pingpong_MODE requested=N completed=N elapsed_ms=T
-behaviour(gen_server).
-export([init/1, handle_call/3, handle_cast/2]).

main([ModeS, NS]) ->
    1 = erlang:system_info(schedulers),
    Mode = parse_mode(ModeS),
    N = list_to_integer(NS),
    {ok, Pid} = gen_server:start_link(?MODULE, [], []),
    T0 = erlang:monotonic_time(millisecond),
    loop(Mode, Pid, N),
    T1 = erlang:monotonic_time(millisecond),
    Completed = sys:get_state(Pid),
    ok = gen_server:stop(Pid),
    io:format(
        "schema=dreamvm-perf-v1 workload=gs_pingpong_~s requested=~B completed=~B elapsed_ms=~B~n",
        [ModeS, N, Completed, T1 - T0]
    ).

parse_mode("call_infinity") -> call_infinity;
parse_mode("send_request") -> send_request;
parse_mode("call_default") -> call_default.

loop(_Mode, _Pid, 0) -> ok;
loop(Mode, Pid, N) when N > 0 ->
    pong = request(Mode, Pid),
    loop(Mode, Pid, N - 1).

request(call_infinity, Pid) ->
    gen_server:call(Pid, ping, infinity);
request(send_request, Pid) ->
    RequestId = gen_server:send_request(Pid, ping),
    {reply, Reply} = gen_server:wait_response(RequestId, infinity),
    Reply;
request(call_default, Pid) ->
    gen_server:call(Pid, ping).

init([]) -> {ok, 0}.
handle_call(ping, _From, S) -> {reply, pong, S + 1}.
handle_cast(_, S) -> {noreply, S}.
