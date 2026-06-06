%% G6 gen_statem probe: next_event action (synthetic internal events).
%%
%% Verifies the next_event action: a transition can inject a synthetic
%% internal event that is processed before any queued external event.
%%
%% Scenario:
%%   The `init` state handles a `start` cast and replies with a
%%   `{next_event, internal, bootstrap}` action, which immediately
%%   injects a synthetic internal event. The `init` state handles
%%   the internal `bootstrap` event and transitions to `running`,
%%   incrementing Data.
%%
%% Lifecycle:
%%   1. gen_statem:start_link/3 -> {ok, Pid}   (state=init_state, data=0)
%%   2. gen_statem:cast(Pid, start)
%%      -> next_event {internal, bootstrap} injected
%%      -> init_state(internal, bootstrap, Data) -> {next_state, running, 1}
%%   3. gen_statem:call(Pid, get_count) -> 1
%%   4. gen_statem:call(Pid, get_state_name) -> running
%%   5. gen_statem:stop(Pid) -> ok
%%   returns: pass
%%
%% OTP citations:
%%   next_event action -- lib/stdlib/src/gen_statem.erl:1103
%%   internal event type -- lib/stdlib/src/gen_statem.erl:629
%%   next_event inserts before external events -- gen_statem.erl:802-804
-module(g6_statem_next_event).
-behaviour(gen_statem).

-export([run/0]).
-export([init/1, callback_mode/0, init_state/3, running/3, terminate/3]).

%% ---- Driver ----

run() ->
    {ok, Pid} = gen_statem:start_link(?MODULE, [], []),
    ok = gen_statem:cast(Pid, start),
    %% The cast triggers a next_event internal -> bootstrap -> transition to running.
    1 = gen_statem:call(Pid, get_count),
    running = gen_statem:call(Pid, get_state_name),
    ok = gen_statem:stop(Pid),
    pass.

%% ---- gen_statem callbacks ----

init([]) ->
    {ok, init_state, 0}.

callback_mode() ->
    state_functions.

%% init_state: on `start`, inject an internal `bootstrap` event via next_event.
init_state(cast, start, Data) ->
    %% next_event inserts a synthetic internal event before any queued external
    %% event. The gen_statem engine processes it immediately in the same state.
    %% OTP gen_statem.erl:1103 -- {next_event, EventType, EventContent}.
    {keep_state, Data, [{next_event, internal, bootstrap}]};
init_state(internal, bootstrap, Data) ->
    %% Synthetic internal event injected by the previous next_event action.
    {next_state, running, Data + 1};
init_state({call, From}, get_count, Data) ->
    {keep_state, Data, [{reply, From, Data}]};
init_state({call, From}, get_state_name, Data) ->
    {keep_state, Data, [{reply, From, init_state}]};
init_state(_EventType, _Event, Data) ->
    {keep_state, Data}.

%% running: steady state after bootstrap.
running({call, From}, get_count, Data) ->
    {keep_state, Data, [{reply, From, Data}]};
running({call, From}, get_state_name, Data) ->
    {keep_state, Data, [{reply, From, running}]};
running(_EventType, _Event, Data) ->
    {keep_state, Data}.

terminate(_Reason, _State, _Data) ->
    ok.
