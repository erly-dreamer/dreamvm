%% G1b acceptance driver: end-to-end gen_server start_link/call/cast/stop.
%%
%% Exercises the full gen_server lifecycle from a single driver process:
%%   1. start_link/0  -> {ok, Pid}   (spawn + init handshake via proc_lib)
%%   2. get_count(Pid) -> 0           (handle_call callback on initial state)
%%   3. increment(Pid) -> ok          (handle_call increment)
%%   4. get_count(Pid) -> 1           (handle_call get_count after increment)
%%   5. stop(Pid)     -> ok           (gen_server:stop; clean shutdown)
%%
%% Returns the atom `pass` on success; pattern-match failures propagate as
%% function_clause errors (which become InterpError::Exception in DREAM, not
%% a silent wrong result).
%%
%% OTP citation:
%%   gen_server:start_link/3 in ~/github/erlang/otp/lib/stdlib/src/gen_server.erl
%%   gen_server:call/2        in the same file
%%   gen_server:stop/1        in the same file
-module(g1b_driver).
-export([run/0]).

run() ->
    {ok, Pid} = g1_counter:start_link(),
    0          = g1_counter:get_count(Pid),
    ok         = g1_counter:increment(Pid),
    1          = g1_counter:get_count(Pid),
    ok         = g1_counter:stop(Pid),
    pass.
