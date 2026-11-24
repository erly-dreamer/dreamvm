%% gen_server ping-pong benchmark driver.
%%
%% Runs N round-trips against a g1_counter gen_server via gen_server:call/2.
%% Each round-trip is one `increment` call followed by one `get_count` call.
%%
%% API:
%%   ping_pong_bench:run(N) -> FinalCount
%%
%% `FinalCount` equals N on success (one increment per round-trip).
%%
%% OTP citation:
%%   gen_server:call/2 in ~/github/erlang/otp/lib/stdlib/src/gen_server.erl
-module(ping_pong_bench).
-export([run/1]).

run(N) when N >= 0 ->
    {ok, Pid} = g1_counter:start_link(),
    loop(Pid, N),
    Count = g1_counter:get_count(Pid),
    ok = g1_counter:stop(Pid),
    Count.

loop(_Pid, 0) ->
    ok;
loop(Pid, N) when N > 0 ->
    ok = g1_counter:increment(Pid),
    loop(Pid, N - 1).
