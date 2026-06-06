%% G6 gen_statem probe: handle_event_function callback mode.
%%
%% Verifies the handle_event_function callback mode where a single
%% handle_event/4 dispatcher receives all events with current state.
%%
%% Lifecycle:
%%   1. gen_statem:start_link/3 -> {ok, Pid}  (state=off, data=0)
%%   2. gen_statem:call(Pid, get_state) -> off
%%   3. gen_statem:cast(Pid, toggle)    -> ok   (off -> on)
%%   4. gen_statem:call(Pid, get_state) -> on
%%   5. gen_statem:call(Pid, get_count) -> 1    (toggled once)
%%   6. gen_statem:cast(Pid, toggle)    -> ok   (on -> off)
%%   7. gen_statem:call(Pid, get_count) -> 2
%%   8. gen_statem:stop(Pid) -> ok
%%   returns: pass
%%
%% Key contract:
%%   callback_mode() -> handle_event_function
%%   handle_event/4 receives (EventType, EventContent, State, Data)
%%   State can be any term (here: off | on atoms)
%%
%% OTP citations:
%%   gen_statem callback_mode handle_event_function --
%%     lib/stdlib/src/gen_statem.erl:723
%%   handle_event/4 callback contract --
%%     lib/stdlib/src/gen_statem.erl:1567
-module(g6_statem_hef).
-behaviour(gen_statem).

-export([run/0]).
-export([init/1, callback_mode/0, handle_event/4, terminate/3]).

%% ---- Driver ----

run() ->
    {ok, Pid} = gen_statem:start_link(?MODULE, [], []),
    off = gen_statem:call(Pid, get_state),
    ok = gen_statem:cast(Pid, toggle),
    on = gen_statem:call(Pid, get_state),
    1 = gen_statem:call(Pid, get_count),
    ok = gen_statem:cast(Pid, toggle),
    2 = gen_statem:call(Pid, get_count),
    off = gen_statem:call(Pid, get_state),
    ok = gen_statem:stop(Pid),
    pass.

%% ---- gen_statem callbacks ----

init([]) ->
    {ok, off, 0}.

callback_mode() ->
    handle_event_function.

%% handle_event/4: (EventType, EventContent, State, Data)
%% OTP gen_statem.erl:1567 -- Module:handle_event(EventType, EventContent,
%%   State, Data) when callback_mode =:= handle_event_function.
handle_event({call, From}, get_state, State, Data) ->
    {keep_state, Data, [{reply, From, State}]};
handle_event({call, From}, get_count, _State, Data) ->
    {keep_state, Data, [{reply, From, Data}]};
handle_event(cast, toggle, off, Data) ->
    {next_state, on, Data + 1};
handle_event(cast, toggle, on, Data) ->
    {next_state, off, Data + 1};
handle_event(_EventType, _EventContent, State, Data) ->
    {next_state, State, Data}.

terminate(_Reason, _State, _Data) ->
    ok.
