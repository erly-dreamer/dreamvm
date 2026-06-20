%% G6 advanced gen_statem probe: repeat_state re-runs the enter callback.
%%
%% With callback_mode [state_functions, state_enter], a {repeat_state, Data}
%% result re-enters the SAME state, which re-fires the enter callback.  This
%% distinguishes repeat_state from keep_state (keep_state does NOT re-enter).
%%
%% OTP 29.0.1 ground truth (escript oracle):
%%   [{enter, s1}, {handled, s1, repeat}, {enter, s1}]
%%
%% OTP citations:
%%   repeat_state result           -- lib/stdlib/src/gen_statem.erl (repeat_*
%%                                    state_callback_result variants).
%%   repeat re-runs enter          -- gen_statem.erl:787 region (repeat forces
%%                                    StateEnter regardless of state equality).
-module(g6_statem_adv_repeat_state).
-behaviour(gen_statem).

-export([run/0]).
-export([init/1, callback_mode/0, s1/3, terminate/3]).

run() ->
    Self = self(),
    {ok, Pid} = gen_statem:start_link(?MODULE, Self, []),
    gen_statem:cast(Pid, repeat),
    ok = gen_statem:call(Pid, sync),
    ok = gen_statem:stop(Pid),
    [{enter, s1}, {handled, s1, repeat}, {enter, s1}] = collect(),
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
s1(cast, repeat, P) ->
    P ! {trace, {handled, s1, repeat}},
    {repeat_state, P};
s1({call, From}, sync, P) ->
    {keep_state, P, [{reply, From, ok}]};
s1(_T, _C, P) ->
    {keep_state, P}.
