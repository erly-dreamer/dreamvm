%% G6 advanced gen_statem probe: state_timeout lifecycle vs C BEAM.
%%
%% Exercises the three state_timeout behaviours that the Time=0 probe in
%% g6_statem_timeouts cannot reach, all against the REAL timer wheel:
%%
%%   survives_event  -- a state_timeout armed for 40ms is NOT cancelled by
%%                      an unrelated keep_state event at ~10ms; it still
%%                      fires.  (Only a state CHANGE or explicit cancel kills
%%                      a state_timeout -- this is the cancel-on-event
%%                      contrast vs event_timeout.)
%%   cancel          -- {state_timeout, cancel} before the deadline stops it
%%                      firing at all.
%%   update          -- {state_timeout, update, NewContent} swaps the fired
%%                      content without moving the deadline; the timer still
%%                      fires once, carrying the updated content.
%%
%% OTP 29.0.1 ground truth (escript oracle):
%%   survives_event -> [poke, {state_timeout_fired, st_fired}]
%%   cancel         -> []
%%   update         -> [{state_timeout_fired, st_updated}]
%%
%% Root path under test: gen_statem implements these via erlang timer
%% start/cancel BIFs and its internal timeout bookkeeping; a divergence
%% would surface in DREAM's timer start/cancel BIFs, not gen_statem.beam.
%%
%% OTP citations:
%%   state_timeout action          -- lib/stdlib/src/gen_statem.erl:1196
%%   cancel / update zero-or-cancel-- lib/stdlib/src/gen_statem.erl (timeout
%%                                    cancel/update handling in loop_*).
-module(g6_statem_adv_state_timeout).
-behaviour(gen_statem).

-export([run/0]).
-export([init/1, callback_mode/0, s1/3, terminate/3]).

run() ->
    survives_event = survives_event(),
    cancel = cancel(),
    update = update(),
    pass.

survives_event() ->
    Self = self(),
    {ok, Pid} = gen_statem:start_link(?MODULE, Self, []),
    gen_statem:cast(Pid, arm),
    sleep(10),
    gen_statem:cast(Pid, poke),
    sleep(80),
    ok = gen_statem:stop(Pid),
    [poke, {state_timeout_fired, st_fired}] = collect(),
    survives_event.

cancel() ->
    Self = self(),
    {ok, Pid} = gen_statem:start_link(?MODULE, Self, []),
    gen_statem:cast(Pid, arm),
    sleep(10),
    gen_statem:cast(Pid, cancel_stmo),
    sleep(60),
    ok = gen_statem:stop(Pid),
    [] = collect(),
    cancel.

update() ->
    Self = self(),
    {ok, Pid} = gen_statem:start_link(?MODULE, Self, []),
    gen_statem:cast(Pid, arm),
    sleep(10),
    gen_statem:cast(Pid, update_stmo),
    sleep(60),
    ok = gen_statem:stop(Pid),
    [{state_timeout_fired, st_updated}] = collect(),
    update.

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
    {keep_state, P, [{state_timeout, 40, st_fired}]};
s1(cast, poke, P) ->
    P ! {trace, poke},
    {keep_state, P};
s1(cast, cancel_stmo, P) ->
    {keep_state, P, [{state_timeout, cancel}]};
s1(cast, update_stmo, P) ->
    {keep_state, P, [{state_timeout, update, st_updated}]};
s1(state_timeout, Content, P) ->
    P ! {trace, {state_timeout_fired, Content}},
    {keep_state, P};
s1(_T, _C, P) ->
    {keep_state, P}.
