%% G3 failure-path fixture: code_change/3 raises an exception.
%%
%% OTP semantics verified against OTP-28 (gen_server.erl + sys.erl):
%%
%%   gen_server:system_code_change/4 (gen_server.erl:2667):
%%     case catch Mod:code_change(OldVsn, State, Extra) of
%%         {ok, NewState} -> {ok, [...]};
%%         Else -> Else
%%     end.
%%
%%   `catch` converts error:E (stacktrace elided) to {'EXIT', {E, Stack}}.
%%   system_code_change returns {'EXIT', {badarg, Stack}} as Else.
%%
%%   sys:do_change_code/5 (sys.erl:1073):
%%     {'EXIT', {badarg, Stack}} is not {ok, _}, so:
%%     {{error, {'EXIT', {badarg, Stack}}}, Misc}
%%
%%   sys:change_code/4 result: {error, {'EXIT', {badarg, Stack}}}
%%   Server stays alive and suspended with OLD state.
%%
%% This test:
%%   1. Start gen_server with state 10.
%%   2. Suspend.
%%   3. sys:change_code -> code_change/3 calls erlang:error(badarg).
%%      Expected result: {error, {'EXIT', {badarg, _Stack}}}.
%%   4. Verify error shape (ignore stack content).
%%   5. Resume (server is still alive).
%%   6. gen_server:call(get) -> 10 (OLD state preserved).
%%   7. Stop server.
%%   Returns: pass.
-module(g3_cc_exception_test).
-behaviour(gen_server).
-export([start_link/1, run/0]).
-export([init/1, handle_call/3, handle_cast/2, terminate/2, code_change/3]).

start_link(InitState) ->
    gen_server:start_link(?MODULE, InitState, []).

run() ->
    {ok, Pid} = gen_server:start_link(?MODULE, 10, []),
    10 = gen_server:call(Pid, get),
    ok = sys:suspend(Pid),
    %% code_change/3 will call erlang:error(badarg).
    %% sys:change_code wraps it: {error, {'EXIT', {badarg, Stack}}}.
    Result = sys:change_code(Pid, ?MODULE, undefined, crash),
    case Result of
        {error, {'EXIT', {badarg, _Stack}}} ->
            ok;
        Other ->
            erlang:error({unexpected_result, Other})
    end,
    %% Server is still alive, suspended. Resume it.
    ok = sys:resume(Pid),
    %% State must be the OLD value (exception keeps old state).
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

%% Raises error:badarg when Extra =:= crash; otherwise passes through.
code_change(_OldVsn, _State, crash) ->
    erlang:error(badarg);
code_change(_OldVsn, State, _Extra) ->
    {ok, State}.
