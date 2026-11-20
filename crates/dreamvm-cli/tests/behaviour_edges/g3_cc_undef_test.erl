%% G3 failure-path fixture: code_change/3 not exported (undef).
%%
%% OTP semantics verified against OTP-28 (gen_server.erl + sys.erl):
%%
%%   gen_server:system_code_change/4 (gen_server.erl:2667):
%%     case catch Mod:code_change(OldVsn, State, Extra) of
%%         {ok, NewState} -> {ok, [...]};
%%         Else -> Else
%%     end.
%%
%%   When code_change/3 is not exported, `catch Mod:code_change(...)` returns
%%   {'EXIT', {undef, [{Mod, code_change, [OldVsn, State, Extra], []}|...]}}
%%   as Else (no actual crash -- `catch` absorbs the error).
%%
%%   sys:do_change_code/5 (sys.erl:1073):
%%     {'EXIT', {undef, _}} is not {ok, _}, so:
%%     {{error, {'EXIT', {undef, Stack}}}, Misc}
%%
%%   sys:change_code/4 result: {error, {'EXIT', {undef, _Stack}}}
%%   Server stays alive and suspended with OLD state.
%%
%%   OTP docs note: "if code_change/3 is not implemented, the callback call
%%   will crash with an undef error reason" -- this refers to the error returned
%%   to the caller, NOT a process crash. The gen_server survives.
%%
%% This test:
%%   1. Start gen_server with state 10.
%%   2. Suspend.
%%   3. sys:change_code -> code_change/3 is not exported -> undef.
%%      Expected result: {error, {'EXIT', {undef, _Stack}}}.
%%   4. Verify error shape (ignore stack content).
%%   5. Resume (server is still alive).
%%   6. gen_server:call(get) -> 10 (OLD state preserved).
%%   7. Stop server.
%%   Returns: pass.
-module(g3_cc_undef_test).
-behaviour(gen_server).
-export([start_link/1, run/0]).
-export([init/1, handle_call/3, handle_cast/2, terminate/2]).
%% NOTE: code_change/3 is intentionally NOT exported to test the undef path.

start_link(InitState) ->
    gen_server:start_link(?MODULE, InitState, []).

run() ->
    {ok, Pid} = gen_server:start_link(?MODULE, 10, []),
    10 = gen_server:call(Pid, get),
    ok = sys:suspend(Pid),
    %% code_change/3 is not exported -> undef.
    %% sys:change_code wraps it: {error, {'EXIT', {undef, Stack}}}.
    Result = sys:change_code(Pid, ?MODULE, undefined, any_extra),
    case Result of
        {error, {'EXIT', {undef, _Stack}}} ->
            ok;
        Other ->
            erlang:error({unexpected_result, Other})
    end,
    %% Server is still alive, suspended. Resume it.
    ok = sys:resume(Pid),
    %% State must be the OLD value (undef keeps old state unchanged).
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
