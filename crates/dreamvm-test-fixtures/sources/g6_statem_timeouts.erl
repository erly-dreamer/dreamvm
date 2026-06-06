%% G6 gen_statem probe: timeout actions.
%%
%% Verifies three timeout types:
%%   - event_timeout  (`timeout` event type)
%%   - state_timeout  (`state_timeout` event type)
%%   - generic_timeout (`{timeout, Name}` event type)
%%
%% All timeouts use Time=0 so they fire immediately (enqueued as synthetic
%% events, not via the real timer wheel). This keeps the probe deterministic
%% and fast -- no actual waiting.
%%
%% OTP citation for Time=0 semantics:
%%   "If Time is relative and 0 no timer is actually started, instead the
%%    time-out event is enqueued to ensure that it gets processed before any
%%    not yet received external event."
%%   lib/stdlib/src/gen_statem.erl:668-670 (event_timeout),
%%   gen_statem.erl:810 (state_timeout), gen_statem.erl:956 (generic_timeout).
%%
%% Lifecycle (three independent probes, each called from run/0):
%%
%%   event_timeout probe (test_event_timeout/0):
%%     1. start_link -> {ok, Pid}  (state=waiting, data=0)
%%     2. call(Pid, arm_event_timeout)
%%        -> {keep_state, Data, [0]}  (0 = event_timeout shorthand)
%%        -> `timeout` event fires immediately -> data becomes 1
%%     3. call(Pid, get_count) -> 1
%%     4. stop(Pid)
%%
%%   state_timeout probe (test_state_timeout/0):
%%     1. start_link -> {ok, Pid}  (state=waiting, data=0)
%%     2. call(Pid, arm_state_timeout)
%%        -> {keep_state, Data, [{state_timeout, 0, fired}]}
%%        -> `state_timeout` event fires -> data becomes 1
%%     3. call(Pid, get_count) -> 1
%%     4. stop(Pid)
%%
%%   generic_timeout probe (test_generic_timeout/0):
%%     1. start_link -> {ok, Pid}  (state=waiting, data=0)
%%     2. call(Pid, arm_generic_timeout)
%%        -> {keep_state, Data, [{{timeout, my_timer}, 0, fired}]}
%%        -> `{timeout, my_timer}` event fires -> data becomes 1
%%     3. call(Pid, get_count) -> 1
%%     4. stop(Pid)
%%
%% OTP citations:
%%   event_timeout shorthand (integer Time as action) --
%%     lib/stdlib/src/gen_statem.erl:1180
%%   state_timeout action -- lib/stdlib/src/gen_statem.erl:1196
%%   generic_timeout action -- lib/stdlib/src/gen_statem.erl:1188
%%   timeout event types -- lib/stdlib/src/gen_statem.erl:671
-module(g6_statem_timeouts).
-behaviour(gen_statem).

-export([run/0]).
-export([init/1, callback_mode/0, waiting/3, terminate/3]).

%% ---- Driver ----

run() ->
    event_timeout = test_event_timeout(),
    state_timeout = test_state_timeout(),
    generic_timeout = test_generic_timeout(),
    pass.

test_event_timeout() ->
    {ok, Pid} = gen_statem:start_link(?MODULE, [], []),
    ok = gen_statem:call(Pid, arm_event_timeout),
    1 = gen_statem:call(Pid, get_count),
    ok = gen_statem:stop(Pid),
    event_timeout.

test_state_timeout() ->
    {ok, Pid} = gen_statem:start_link(?MODULE, [], []),
    ok = gen_statem:call(Pid, arm_state_timeout),
    1 = gen_statem:call(Pid, get_count),
    ok = gen_statem:stop(Pid),
    state_timeout.

test_generic_timeout() ->
    {ok, Pid} = gen_statem:start_link(?MODULE, [], []),
    ok = gen_statem:call(Pid, arm_generic_timeout),
    1 = gen_statem:call(Pid, get_count),
    ok = gen_statem:stop(Pid),
    generic_timeout.

%% ---- gen_statem callbacks ----

init([]) ->
    {ok, waiting, 0}.

callback_mode() ->
    state_functions.

%% arm_event_timeout: the integer shorthand `0` is an event_timeout action.
%% OTP gen_statem.erl:1180 -- (Time :: event_timeout()) as action shorthand.
%% Fires `timeout` event type immediately (Time=0, relative zero).
waiting({call, From}, arm_event_timeout, Data) ->
    {keep_state, Data, [{reply, From, ok}, 0]};

%% arm_state_timeout: {state_timeout, Time, EventContent}.
%% OTP gen_statem.erl:1196.
%% Fires `state_timeout` event type immediately (Time=0, relative zero).
waiting({call, From}, arm_state_timeout, Data) ->
    {keep_state, Data, [{reply, From, ok}, {state_timeout, 0, fired}]};

%% arm_generic_timeout: {{timeout, Name}, Time, EventContent}.
%% OTP gen_statem.erl:1188.
%% Fires `{timeout, my_timer}` event type immediately (Time=0, relative zero).
waiting({call, From}, arm_generic_timeout, Data) ->
    {keep_state, Data, [{reply, From, ok}, {{timeout, my_timer}, 0, fired}]};

%% event_timeout fires: EventType = timeout.
waiting(timeout, _EventContent, Data) ->
    {keep_state, Data + 1};

%% state_timeout fires: EventType = state_timeout.
waiting(state_timeout, _EventContent, Data) ->
    {keep_state, Data + 1};

%% generic_timeout fires: EventType = {timeout, Name}.
waiting({timeout, my_timer}, _EventContent, Data) ->
    {keep_state, Data + 1};

waiting({call, From}, get_count, Data) ->
    {keep_state, Data, [{reply, From, Data}]};

waiting(_EventType, _Event, Data) ->
    {keep_state, Data}.

terminate(_Reason, _State, _Data) ->
    ok.
