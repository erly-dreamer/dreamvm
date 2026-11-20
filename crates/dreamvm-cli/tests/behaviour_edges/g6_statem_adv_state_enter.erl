%% G6 advanced gen_statem probe: state_enter fires only on state CHANGE.
%%
%% With callback_mode [state_functions, state_enter], the enter call must
%% fire on init (entering s1) and on every state CHANGE, but NOT on a
%% keep_state that stays in the same state.  This probe interleaves
%% keep/change/keep and pins the exact enter-call ordering.
%%
%% OTP 29.0.1 ground truth (escript oracle):
%%   [{enter, s1}, {handled, s1, keep}, {enter, s2}, {handled, s2, keep}]
%%
%% Contrast with g6_statem_adv_repeat_state which exercises the
%% repeat_state path (enter DOES re-fire on repeat_state).
%%
%% OTP citations:
%%   state_enter flag              -- lib/stdlib/src/gen_statem.erl:728
%%   enter call only on state change -- gen_statem.erl:787 (enter dispatch
%%                                    guarded by NextState =/= State).
-module(g6_statem_adv_state_enter).
-behaviour(gen_statem).

-export([run/0]).
-export([init/1, callback_mode/0, s1/3, s2/3, terminate/3]).

run() ->
    Self = self(),
    {ok, Pid} = gen_statem:start_link(?MODULE, Self, []),
    gen_statem:cast(Pid, keep),
    gen_statem:cast(Pid, change),
    gen_statem:cast(Pid, keep),
    ok = gen_statem:call(Pid, sync),
    ok = gen_statem:stop(Pid),
    [{enter, s1}, {handled, s1, keep}, {enter, s2}, {handled, s2, keep}] =
        collect(),
    pass.

collect() ->
    receive {trace, T} -> [T | collect()]
    after 100 -> []
    end.

init(P) -> {ok, s1, P}.
callback_mode() -> [state_functions, state_enter].
terminate(_R, _S, _D) -> ok.

s1(enter, _Old, P) ->
    P ! {trace, {enter, s1}},
    {keep_state, P};
s1(cast, keep, P) ->
    P ! {trace, {handled, s1, keep}},
    {keep_state, P};
s1(cast, change, P) ->
    {next_state, s2, P};
s1({call, From}, sync, P) ->
    {keep_state, P, [{reply, From, ok}]};
s1(_T, _C, P) ->
    {keep_state, P}.

s2(enter, _Old, P) ->
    P ! {trace, {enter, s2}},
    {keep_state, P};
s2(cast, keep, P) ->
    P ! {trace, {handled, s2, keep}},
    {keep_state, P};
s2({call, From}, sync, P) ->
    {keep_state, P, [{reply, From, ok}]};
s2(_T, _C, P) ->
    {keep_state, P}.
