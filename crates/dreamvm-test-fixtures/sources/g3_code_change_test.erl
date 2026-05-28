%% G3 acceptance fixture: code_change/3 callback via sys:change_code.
%%
%% Exercises the full code_change/3 protocol as defined in OTP:
%%
%%   1. gen_server:start_link/3 -> {ok, Pid}   (start with initial state 1)
%%   2. gen_server:call(Pid, get) -> 1           (verify initial state)
%%   3. sys:suspend(Pid) -> ok                   (suspend before code change)
%%   4. sys:change_code(Pid, ?MODULE, undefined, double) -> ok
%%      -> gen_server:system_code_change/4
%%      -> ?MODULE:code_change(undefined, State, double)
%%      -> {ok, State * 2}
%%   5. sys:resume(Pid) -> ok                    (resume after code change)
%%   6. gen_server:call(Pid, get) -> 2           (verify state was doubled)
%%   7. gen_server:stop(Pid) -> ok
%%   Returns: pass
%%
%% OTP source citations:
%%   sys:change_code/4       -- lib/stdlib/src/sys.erl:change_code/4
%%   sys:suspend/1           -- lib/stdlib/src/sys.erl:suspend/1
%%   sys:resume/1            -- lib/stdlib/src/sys.erl:resume/1
%%   gen_server:system_code_change/4 -- lib/stdlib/src/gen_server.erl:2667
%%   sys:do_change_code/5    -- lib/stdlib/src/sys.erl:1073
%%     (destructures {ok, NMisc} -> Res=ok, NMisc=NewMisc)
%%
%% Note on sys:change_code return value:
%%   sys:do_cmd(suspended, {change_code,...}) calls do_change_code/5 which
%%   returns {Res, NMisc}. do_change_code destructures system_code_change/4's
%%   {ok, NewMisc} as Res=ok, NMisc=NewMisc. handle_system_msg replies with
%%   Res (= ok) to the caller. So sys:change_code/4 returns ok on success,
%%   not {ok, something}.  OTP spec: sys:change_code/4 -> 'ok' | {error, Reason}.
%%
%% Note on sys:suspend requirement:
%%   sys:do_cmd only handles {change_code,...} when SysState =:= suspended.
%%   Calling sys:change_code on a running process returns
%%   {error, {unknown_system_msg, {change_code,...}}} instead.
%%   sys:suspend must be called first.
-module(g3_code_change_test).
-behaviour(gen_server).
-export([start_link/0, get/1, run/0]).
-export([init/1, handle_call/3, handle_cast/2, terminate/2, code_change/3]).

%% ---- Public API ----

start_link() ->
    gen_server:start_link(?MODULE, 1, []).

get(Pid) ->
    gen_server:call(Pid, get).

run() ->
    %% Step 1: Start with initial state 1.
    {ok, Pid} = gen_server:start_link(?MODULE, 1, []),
    %% Step 2: Verify initial state.
    1 = gen_server:call(Pid, get),
    %% Step 3: Suspend before code change (required by sys protocol).
    ok = sys:suspend(Pid),
    %% Step 4: Trigger code_change/3; state should double.
    ok = sys:change_code(Pid, ?MODULE, undefined, double),
    %% Step 5: Resume.
    ok = sys:resume(Pid),
    %% Step 6: Verify state was doubled (1 * 2 = 2).
    2 = gen_server:call(Pid, get),
    %% Step 7: Clean shutdown.
    ok = gen_server:stop(Pid),
    pass.

%% ---- gen_server callbacks ----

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

%% code_change/3: doubles the state when Extra =:= double.
%% Called by gen_server:system_code_change/4 during sys:change_code.
%% OTP: gen_server.erl:2667 -- Mod:code_change(OldVsn, State, Extra).
code_change(_OldVsn, State, double) ->
    {ok, State * 2};
code_change(_OldVsn, State, _Extra) ->
    {ok, State}.
