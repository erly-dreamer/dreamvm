%% G3 acceptance fixture: gen_statem code_change/4 callback via sys:change_code.
%%
%% Exercises the full code_change/4 protocol as defined in OTP gen_statem:
%%
%%   1. gen_statem:start_link/3 -> {ok, Pid}   (state=off, data=0)
%%   2. sys:suspend(Pid) -> ok                  (required before code change)
%%   3. sys:change_code(Pid, ?MODULE, 1, double) -> ok
%%      -> gen_statem:system_code_change/4 (gen_statem.erl:3398)
%%         try Module:code_change(OldVsn=1, State=off, Data=0, Extra=double)
%%         -> {ok, off, 42}    (state unchanged, data changed 0->42)
%%   4. sys:resume(Pid) -> ok
%%   5. gen_statem:call(Pid, get_data) -> 42
%%   6. gen_statem:stop(Pid) -> ok
%%   Returns: pass
%%
%% Key contract verified:
%%   - code_change/4 arity (not /3): gen_statem passes (OldVsn, State, Data, Extra).
%%   - return shape {ok, NewState, NewData} (3-tuple, not 2-tuple like gen_server).
%%   - sys:suspend required before sys:change_code (same protocol as gen_server).
%%
%% OTP source citations:
%%   gen_statem:system_code_change/4  -- lib/stdlib/src/gen_statem.erl:3398
%%     try Module:code_change(OldVsn, State, Data, Extra)
%%     catch Result -> Result end
%%     -> {ok,NewState,NewData} -> update state_data to {NewState,NewData}
%%   sys:change_code/4                -- lib/stdlib/src/sys.erl:change_code/4
%%   sys:suspend/1                    -- lib/stdlib/src/sys.erl:suspend/1
%%   sys:do_change_code/5             -- lib/stdlib/src/sys.erl:1073
%%     returns ok (not {ok,_}) on success
%%   gen_statem -callback code_change/4 -- lib/stdlib/src/gen_statem.erl:1800
-module(g3_statem_cc_test).
-behaviour(gen_statem).
-export([start_link/0, get_data/1, run/0]).
-export([init/1, callback_mode/0, terminate/3, code_change/4]).
-export([off/3]).

%% ---- Public API ----

start_link() ->
    gen_statem:start_link(?MODULE, [], []).

get_data(Pid) ->
    gen_statem:call(Pid, get_data).

run() ->
    %% Step 1: Start with state=off, data=0.
    {ok, Pid} = gen_statem:start_link(?MODULE, [], []),
    %% Step 2: Suspend before code change (required by sys protocol).
    ok = sys:suspend(Pid),
    %% Step 3: Trigger code_change/4 with OldVsn=1, Extra=double.
    %% code_change/4 receives (1, off, 0, double) -> {ok, off, 42}.
    ok = sys:change_code(Pid, ?MODULE, 1, double),
    %% Step 4: Resume.
    ok = sys:resume(Pid),
    %% Step 5: Verify data was changed to 42 by code_change/4.
    42 = gen_statem:call(Pid, get_data),
    %% Step 6: Clean shutdown.
    ok = gen_statem:stop(Pid),
    pass.

%% ---- gen_statem callbacks ----

init([]) ->
    {ok, off, 0}.

callback_mode() ->
    state_functions.

%% State: off
off({call, From}, get_data, Data) ->
    {keep_state, Data, [{reply, From, Data}]};
off(_EventType, _Event, Data) ->
    {keep_state, Data}.

terminate(_Reason, _State, _Data) ->
    ok.

%% code_change/4: changes data when Extra =:= double.
%% Called by gen_statem:system_code_change/4 during sys:change_code.
%% OTP: gen_statem.erl:3403 -- try Module:code_change(OldVsn, State, Data, Extra).
%% Must return {ok, NewState, NewData} (3-tuple -- NOT the gen_server 2-tuple shape).
code_change(_OldVsn, State, _Data, double) ->
    {ok, State, 42};
code_change(_OldVsn, State, Data, _Extra) ->
    {ok, State, Data}.
