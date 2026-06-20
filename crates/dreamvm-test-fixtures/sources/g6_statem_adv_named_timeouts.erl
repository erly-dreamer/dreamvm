%% G6 advanced gen_statem probe: named/generic timeout independence.
%%
%% Two named timeouts are armed in one action list: t1=50ms and t2=20ms.
%% They are INDEPENDENT timers keyed by name -- both fire, and they fire
%% in deadline order (t2 before t1), proving DREAM's timer wheel orders
%% concurrent timers by deadline rather than by arm order.
%%
%% OTP 29.0.1 ground truth (escript oracle):
%%   [{named_fired, t2, t2c}, {named_fired, t1, t1c}]
%%
%% Root path under test: each named timeout maps to a distinct erlang
%% timer; divergence would surface in DREAM's timer wheel ordering, not
%% gen_statem.beam.
%%
%% OTP citations:
%%   generic_timeout action        -- lib/stdlib/src/gen_statem.erl:1188
%%   named timeouts keyed by name  -- lib/stdlib/src/gen_statem.erl (timeout
%%                                    map keyed on {timeout, Name}).
-module(g6_statem_adv_named_timeouts).
-behaviour(gen_statem).

-export([run/0]).
-export([init/1, callback_mode/0, s1/3, terminate/3]).

run() ->
    Self = self(),
    {ok, Pid} = gen_statem:start_link(?MODULE, Self, []),
    gen_statem:cast(Pid, arm),
    sleep(90),
    ok = gen_statem:stop(Pid),
    [{named_fired, t2, t2c}, {named_fired, t1, t1c}] = collect(),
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
    {keep_state, P, [{{timeout, t1}, 50, t1c}, {{timeout, t2}, 20, t2c}]};
s1({timeout, Name}, Content, P) ->
    P ! {trace, {named_fired, Name, Content}},
    {keep_state, P};
s1(_T, _C, P) ->
    {keep_state, P}.
