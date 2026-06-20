%% G6 advanced gen_statem probe: next_event ordering vs external events.
%%
%% An external event `{ev, ext}` is cast first, then an `inject` event whose
%% action list injects TWO internal events [a, b] via next_event.  The
%% ordering contract:
%%   - the already-queued external `ext` is handled first (it arrived before
%%     inject was processed),
%%   - then the injected internals are processed in LIST order a then b,
%%     ahead of any later external event.
%%
%% OTP 29.0.1 ground truth (escript oracle):
%%   [{ext_recv, ext}, {internal_recv, a}, {internal_recv, b}]
%%
%% Root path under test: next_event prepends synthetic events onto the
%% gen_statem event queue; divergence would surface in DREAM's selective
%% receive / internal queue ordering, not gen_statem.beam.
%%
%% OTP citations:
%%   next_event action             -- lib/stdlib/src/gen_statem.erl:1103
%%   next_event inserted before queued external -- gen_statem.erl:802-804
-module(g6_statem_adv_next_event_order).
-behaviour(gen_statem).

-export([run/0]).
-export([init/1, callback_mode/0, s1/3, terminate/3]).

run() ->
    Self = self(),
    {ok, Pid} = gen_statem:start_link(?MODULE, Self, []),
    gen_statem:cast(Pid, {ev, ext}),
    gen_statem:cast(Pid, inject),
    ok = gen_statem:call(Pid, sync),
    ok = gen_statem:stop(Pid),
    [{ext_recv, ext}, {internal_recv, a}, {internal_recv, b}] = collect(),
    pass.

collect() ->
    receive {trace, T} -> [T | collect()]
    after 100 -> []
    end.

init(P) -> {ok, s1, P}.
callback_mode() -> state_functions.
terminate(_R, _S, _D) -> ok.

s1(cast, {ev, X}, P) ->
    P ! {trace, {ext_recv, X}},
    {keep_state, P};
s1(cast, inject, P) ->
    {keep_state, P, [{next_event, internal, a}, {next_event, internal, b}]};
s1(internal, X, P) ->
    P ! {trace, {internal_recv, X}},
    {keep_state, P};
s1({call, From}, sync, P) ->
    {keep_state, P, [{reply, From, ok}]};
s1(_T, _C, P) ->
    {keep_state, P}.
