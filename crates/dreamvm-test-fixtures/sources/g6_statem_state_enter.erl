%% G6 gen_statem probe: state_enter callbacks.
%%
%% Verifies that state_enter callbacks fire when entering a state.
%% The probe uses a counter stored in Data to record how many enter
%% calls have fired; the driver then asserts the enter count.
%%
%% callback_mode() -> [state_functions, state_enter]
%%
%% Lifecycle:
%%   1. gen_statem:start_link/3 -> {ok, Pid}
%%      init returns {ok, idle, #{enters => 0}}
%%      gen_statem fires idle(enter, idle, Data) -> {keep_state, Data#{enters := 1}}
%%   2. gen_statem:call(Pid, get_enters) -> 1
%%   3. gen_statem:call(Pid, go) -> ok  (idle -> active; fires active enter)
%%      gen_statem fires active(enter, idle, Data) -> {keep_state, Data#{enters := 2}}
%%   4. gen_statem:call(Pid, get_enters) -> 2
%%   5. gen_statem:stop(Pid) -> ok
%%   returns: pass
%%
%% OTP citations:
%%   state_enter flag in callback_mode() --
%%     lib/stdlib/src/gen_statem.erl:728
%%   enter call dispatch (enter, OldState, Data) for state_functions --
%%     lib/stdlib/src/gen_statem.erl:787
%%   state_enter_result/1 type --
%%     lib/stdlib/src/gen_statem.erl:1303
-module(g6_statem_state_enter).
-behaviour(gen_statem).

-export([run/0]).
-export([init/1, callback_mode/0, idle/3, active/3, terminate/3]).

%% ---- Driver ----

run() ->
    {ok, Pid} = gen_statem:start_link(?MODULE, [], []),
    %% After init + initial enter call into idle, enters = 1.
    1 = gen_statem:call(Pid, get_enters),
    %% Transition idle -> active; enter call fires for active -> enters = 2.
    ok = gen_statem:call(Pid, go),
    2 = gen_statem:call(Pid, get_enters),
    ok = gen_statem:stop(Pid),
    pass.

%% ---- gen_statem callbacks ----

init([]) ->
    {ok, idle, #{enters => 0}}.

%% state_enter flag: gen_statem calls the state function with EventType=enter
%% whenever the state is entered (including on init).
%% OTP gen_statem.erl:728 -- add state_enter to callback_mode list.
callback_mode() ->
    [state_functions, state_enter].

%% idle state: handle enter event and regular calls.
idle(enter, _OldState, Data) ->
    %% Fired by gen_statem on entry into idle state.
    {keep_state, Data#{enters => maps:get(enters, Data) + 1}};
idle({call, From}, get_enters, Data) ->
    {keep_state, Data, [{reply, From, maps:get(enters, Data)}]};
idle({call, From}, go, Data) ->
    {next_state, active, Data, [{reply, From, ok}]};
idle(_EventType, _Event, Data) ->
    {keep_state, Data}.

%% active state: handle enter event and regular calls.
active(enter, _OldState, Data) ->
    %% Fired by gen_statem on entry into active state.
    {keep_state, Data#{enters => maps:get(enters, Data) + 1}};
active({call, From}, get_enters, Data) ->
    {keep_state, Data, [{reply, From, maps:get(enters, Data)}]};
active(_EventType, _Event, Data) ->
    {keep_state, Data}.

terminate(_Reason, _State, _Data) ->
    ok.
