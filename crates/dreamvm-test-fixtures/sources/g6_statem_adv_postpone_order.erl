%% G6 advanced gen_statem probe: postpone re-delivery ORDER.
%%
%% Two events are postponed in state `s1` in FIFO order, then a `go` event
%% triggers s1 -> s2. On entering s2 the two postponed events are
%% re-delivered in their ORIGINAL order (a before b), and BEFORE a later
%% event `c` that was queued after `go`. This pins the exact ordering
%% contract that selective re-queue must honour.
%%
%% The gen_statem child traces each handled event to the driver process;
%% the driver asserts the full trace.
%%
%% OTP 29.0.1 ground truth (escript oracle):
%%   [{s1_recv,a},{s1_recv,b},{s2_recv,a},{s2_recv,b},{s2_recv,c}]
%%
%% Root path under test: the postpone queue lives in gen_statem.beam, so a
%% divergence here would surface in DREAM's message-ordering / selective
%% receive substrate, not in gen_statem itself.
%%
%% OTP citations:
%%   postpone action               -- lib/stdlib/src/gen_statem.erl:851
%%   postponed retried on change   -- lib/stdlib/src/gen_statem.erl:799-801
-module(g6_statem_adv_postpone_order).
-behaviour(gen_statem).

-export([run/0]).
-export([init/1, callback_mode/0, s1/3, s2/3, terminate/3]).

run() ->
    Self = self(),
    {ok, Pid} = gen_statem:start_link(?MODULE, Self, []),
    gen_statem:cast(Pid, {ev, a}),
    gen_statem:cast(Pid, {ev, b}),
    gen_statem:cast(Pid, go),
    gen_statem:cast(Pid, {ev, c}),
    ok = gen_statem:call(Pid, sync),
    ok = gen_statem:stop(Pid),
    [{s1_recv, a}, {s1_recv, b}, {s2_recv, a}, {s2_recv, b}, {s2_recv, c}] =
        collect(),
    pass.

collect() ->
    receive {trace, T} -> [T | collect()]
    after 100 -> []
    end.

init(P) -> {ok, s1, P}.
callback_mode() -> state_functions.
terminate(_R, _S, _D) -> ok.

s1(cast, {ev, X}, P) ->
    P ! {trace, {s1_recv, X}},
    {keep_state, P, [postpone]};
s1(cast, go, P) ->
    {next_state, s2, P};
s1({call, From}, sync, P) ->
    {keep_state, P, [{reply, From, ok}]};
s1(_T, _C, P) ->
    {keep_state, P}.

s2(cast, {ev, X}, P) ->
    P ! {trace, {s2_recv, X}},
    {keep_state, P};
s2({call, From}, sync, P) ->
    {keep_state, P, [{reply, From, ok}]};
s2(_T, _C, P) ->
    {keep_state, P}.
