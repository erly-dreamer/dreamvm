%%% gizmo_state: a gen_statem with two states, `idle` and `active`.
%%%
%%% A handle_event-style state machine. `activate` moves idle -> active and
%%% `quiesce` moves active -> idle; `status` is a state-enter-independent read
%%% that always reports the current state name and how many times the machine
%%% has entered `active`. Exercises gen_statem's state_functions callback mode,
%%% next-state transitions, and a state-data counter.
-module(gizmo_state).
-behaviour(gen_statem).

-export([start_link/0, activate/0, quiesce/0, status/0]).
-export([callback_mode/0, init/1, idle/3, active/3]).

start_link() ->
    gen_statem:start_link({local, ?MODULE}, ?MODULE, [], []).

activate() ->
    gen_statem:call(?MODULE, activate).

quiesce() ->
    gen_statem:call(?MODULE, quiesce).

status() ->
    gen_statem:call(?MODULE, status).

callback_mode() ->
    state_functions.

init([]) ->
    %% Data is the count of activations seen so far.
    {ok, idle, 0}.

idle({call, From}, activate, Activations) ->
    NewCount = Activations + 1,
    {next_state, active, NewCount,
     [{reply, From, {ok, active}}]};
idle({call, From}, quiesce, Activations) ->
    %% Already idle: a no-op that still replies.
    {keep_state, Activations, [{reply, From, {ok, idle}}]};
idle({call, From}, status, Activations) ->
    {keep_state, Activations,
     [{reply, From, {idle, Activations}}]}.

active({call, From}, quiesce, Activations) ->
    {next_state, idle, Activations,
     [{reply, From, {ok, idle}}]};
active({call, From}, activate, Activations) ->
    %% Already active: a no-op that still replies.
    {keep_state, Activations, [{reply, From, {ok, active}}]};
active({call, From}, status, Activations) ->
    {keep_state, Activations,
     [{reply, From, {active, Activations}}]}.
