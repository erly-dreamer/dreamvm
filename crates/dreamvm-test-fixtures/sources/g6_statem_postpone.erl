%% G6 gen_statem probe: postpone action.
%%
%% Verifies the postpone transition action: an event deferred in one state
%% is re-tried when the next state is entered.
%%
%% Scenario:
%%   State: collecting -> ready
%%   While in `collecting`, a `process` event arrives but cannot be handled
%%   yet; it is postponed. When gen_statem receives `done` and transitions
%%   to `ready`, the postponed `process` event is retried -- this time it
%%   is handled, incrementing the counter.
%%
%% Lifecycle:
%%   1. gen_statem:start_link/3 -> {ok, Pid}   (state=collecting, data=0)
%%   2. gen_statem:cast(Pid, process)            -- postponed in collecting
%%   3. gen_statem:cast(Pid, done)               -- collecting -> ready
%%      gen_statem retries `process` in `ready` -> data becomes 1
%%   4. gen_statem:call(Pid, get_count) -> 1
%%   5. gen_statem:stop(Pid) -> ok
%%   returns: pass
%%
%% OTP citations:
%%   postpone action -- lib/stdlib/src/gen_statem.erl:851
%%   postponed event retry on state change -- gen_statem.erl:799-801
-module(g6_statem_postpone).
-behaviour(gen_statem).

-export([run/0]).
-export([init/1, callback_mode/0, collecting/3, ready/3, terminate/3]).

%% ---- Driver ----

run() ->
    {ok, Pid} = gen_statem:start_link(?MODULE, [], []),
    %% Cast `process` first -- will be postponed in `collecting`.
    ok = gen_statem:cast(Pid, process),
    %% Cast `done` -- triggers transition to `ready`, which retries `process`.
    ok = gen_statem:cast(Pid, done),
    %% The postponed `process` event was retried in `ready` -> count = 1.
    1 = gen_statem:call(Pid, get_count),
    ok = gen_statem:stop(Pid),
    pass.

%% ---- gen_statem callbacks ----

init([]) ->
    {ok, collecting, 0}.

callback_mode() ->
    state_functions.

%% collecting state: postpone `process` events until transition to ready.
collecting(cast, process, Data) ->
    %% Postpone: gen_statem queues this event; retried on next state entry.
    %% OTP gen_statem.erl:851 -- {postpone, true} or the atom `postpone`.
    {keep_state, Data, [postpone]};
collecting(cast, done, Data) ->
    {next_state, ready, Data};
collecting({call, From}, get_count, Data) ->
    {keep_state, Data, [{reply, From, Data}]};
collecting(_EventType, _Event, Data) ->
    {keep_state, Data}.

%% ready state: handle the postponed `process` event (now retried here).
ready(cast, process, Data) ->
    {keep_state, Data + 1};
ready({call, From}, get_count, Data) ->
    {keep_state, Data, [{reply, From, Data}]};
ready(_EventType, _Event, Data) ->
    {keep_state, Data}.

terminate(_Reason, _State, _Data) ->
    ok.
