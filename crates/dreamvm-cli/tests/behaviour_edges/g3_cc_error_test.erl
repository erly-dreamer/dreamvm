%% G3 failure-path fixture: code_change/3 returns {error, Reason}.
%%
%% OTP semantics verified against OTP-28 (gen_server.erl + sys.erl):
%%
%%   gen_server:system_code_change/4 (gen_server.erl:2667):
%%     case catch Mod:code_change(OldVsn, State, Extra) of
%%         {ok, NewState} -> {ok, [ServerData, NewState, Timer, Hib]};
%%         Else -> Else   %% {error, Reason} passes through unchanged
%%     end.
%%
%%   sys:do_change_code/5 (sys.erl:1073):
%%     try Mod:system_code_change(Misc, Module, Vsn, Extra) of
%%         {ok, _} = Res -> Res;
%%         Else -> {{error, Else}, Misc}   %% wraps once more -> {error, {error, Reason}}
%%     ...
%%
%%   sys:do_cmd/8 (sys.erl:948):
%%     {Res, NMisc} = do_change_code(...)
%%     {suspended, Res, Debug, NMisc}      %% NMisc = OLD Misc (state not changed)
%%
%%   sys:change_code/4 result: {error, {error, my_reason}}
%%   Server stays alive and suspended with OLD state.
%%
%% This test:
%%   1. Start gen_server with state 10.
%%   2. Suspend.
%%   3. sys:change_code -> code_change/3 returns {error, my_reason}.
%%      Expected result from sys:change_code: {error, {error, my_reason}}.
%%   4. Verify error shape.
%%   5. Resume (server is still alive).
%%   6. gen_server:call(get) -> 10 (OLD state preserved).
%%   7. Stop server.
%%   Returns: pass.
-module(g3_cc_error_test).
-behaviour(gen_server).
-export([start_link/1, run/0]).
-export([init/1, handle_call/3, handle_cast/2, terminate/2, code_change/3]).

start_link(InitState) ->
    gen_server:start_link(?MODULE, InitState, []).

run() ->
    {ok, Pid} = gen_server:start_link(?MODULE, 10, []),
    10 = gen_server:call(Pid, get),
    ok = sys:suspend(Pid),
    %% code_change/3 will return {error, my_reason}.
    %% sys:change_code wraps it: {error, {error, my_reason}}.
    {error, {error, my_reason}} = sys:change_code(Pid, ?MODULE, undefined, fail),
    %% Server is still alive, suspended. Resume it.
    ok = sys:resume(Pid),
    %% State must be the OLD value (code_change error keeps old state).
    10 = gen_server:call(Pid, get),
    ok = gen_server:stop(Pid),
    pass.

init(N) ->
    {ok, N}.

handle_call(get, _From, N) ->
    {reply, N, N};
handle_call(_Req, _From, N) ->
    {reply, {error, unknown}, N}.

handle_cast(_Msg, N) ->
    {noreply, N}.

terminate(_Reason, _N) ->
    ok.

%% Returns {error, Reason} when Extra =:= fail; otherwise passes through.
code_change(_OldVsn, _State, fail) ->
    {error, my_reason};
code_change(_OldVsn, State, _Extra) ->
    {ok, State}.
