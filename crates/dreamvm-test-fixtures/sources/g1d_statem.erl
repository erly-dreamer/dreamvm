%% G1d gen_statem callback: two-state on/off FSM.
%%
%% Used to verify gen_statem callback shapes load and lower to IR cleanly.
%% Full state-transition end-to-end (start_link, call, cast) requires the
%% same proc_lib spawn + cross-module-fun-from-BIF substrate path as the
%% supervisor end-to-end test; that runs via the smoke driver below and is
%% currently `#[ignore]`'d pending v0.4 follow-up (G1e).
%%
%% OTP citation:
%%   gen_statem callback contracts in lib/stdlib/src/gen_statem.erl.
-module(g1d_statem).
-behaviour(gen_statem).

-export([start_link/0, get_state/1, toggle/1]).
-export([init/1, callback_mode/0, off/3, on/3, terminate/3]).

start_link() ->
    gen_statem:start_link(?MODULE, [], []).

get_state(Pid) ->
    gen_statem:call(Pid, get_state).

toggle(Pid) ->
    gen_statem:cast(Pid, toggle).

%% Callbacks

init([]) ->
    {ok, off, no_data}.

callback_mode() ->
    state_functions.

off({call, From}, get_state, Data) ->
    {keep_state, Data, [{reply, From, off}]};
off(cast, toggle, Data) ->
    {next_state, on, Data};
off(_EventType, _Event, Data) ->
    {keep_state, Data}.

on({call, From}, get_state, Data) ->
    {keep_state, Data, [{reply, From, on}]};
on(cast, toggle, Data) ->
    {next_state, off, Data};
on(_EventType, _Event, Data) ->
    {keep_state, Data}.

terminate(_Reason, _State, _Data) ->
    ok.
