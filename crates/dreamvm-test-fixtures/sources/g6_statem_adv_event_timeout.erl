%% G6 advanced gen_statem probe: event_timeout cancel-on-any-event.
%%
%% An event_timeout ({timeout, Time, _}) is armed for 40ms.  Unlike a
%% state_timeout, ANY subsequent event cancels it.  A `poke` event at ~10ms
%% must cancel the event_timeout so it never fires.  This is the precise
%% behavioural contrast against g6_statem_adv_state_timeout's survives_event.
%%
%% OTP 29.0.1 ground truth (escript oracle):
%%   [poke]      (the event_timeout never fires)
%%
%% Root path under test: the cancel-on-event happens because gen_statem
%% restarts/cancels the erlang timer on each event; a divergence would
%% surface in DREAM's timer cancel BIF, not gen_statem.beam.
%%
%% OTP citations:
%%   event_timeout cancelled by any received event --
%%     lib/stdlib/src/gen_statem.erl (event_timeout handling clears on event).
-module(g6_statem_adv_event_timeout).
-behaviour(gen_statem).

-export([run/0]).
-export([init/1, callback_mode/0, s1/3, terminate/3]).

run() ->
    Self = self(),
    {ok, Pid} = gen_statem:start_link(?MODULE, Self, []),
    gen_statem:cast(Pid, arm),
    sleep(10),
    gen_statem:cast(Pid, poke),
    sleep(60),
    ok = gen_statem:stop(Pid),
    [poke] = collect(),
    pass.

sleep(Ms) ->
    receive after Ms -> ok end.

collect() ->
    receive {trace, T} -> [T | collect()]
    after 100 -> []
    end.

init(P) -> {ok, s1, P}.
callback_mode() -> state_functions.
terminate(_R, _S, _D) -> ok.

s1(cast, arm, P) ->
    {keep_state, P, [{timeout, 40, ev_fired}]};
s1(cast, poke, P) ->
    P ! {trace, poke},
    {keep_state, P};
s1(timeout, Content, P) ->
    P ! {trace, {event_timeout_fired, Content}},
    {keep_state, P};
s1(_T, _C, P) ->
    {keep_state, P}.
