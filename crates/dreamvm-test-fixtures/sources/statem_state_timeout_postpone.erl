%% gen_statem composed stress probe: a state_timeout that fires WHILE events sit
%% postponed, then those postponed events re-deliver across a repeat_state.
%%
%% On entering `waiting` a {state_timeout, 30, deadline} is armed. Two `{ev,_}`
%% events are postponed in `waiting`; the postpones are keep_state, NOT a state
%% change, so the state_timeout survives them and fires on its deadline. The
%% timeout drives waiting -> active; in `active` the postponed `a` re-delivers
%% and returns {repeat_state, _} (re-firing the enter callback), then `b`
%% re-delivers after the re-entry. This pins the state_timeout-survives-postpone
%% contract AND the postpone-queue-across-repeat_state ordering in one sequence.
%%
%% gen_statem runs as OTP stdlib bytecode, so a divergence routes into DREAM's
%% timer / message-ordering / selective-receive BIFs. Self-asserts the
%% OTP-29.0.1 trace and returns `pass`.
%%
%% OTP 29.0.1 ground truth (escript oracle, trace/0):
%%   [{enter,waiting}, {wait_postpone,a}, {wait_postpone,b},
%%    deadline_fired, {enter,active},
%%    {active,a}, {enter,active}, {active,b}]
%%
%% OTP citations (lib/stdlib/src/gen_statem.erl):
%%   state_timeout cancelled only on state change -- :799-801 (postponed retried)
%%   repeat_state re-fires enter                  -- :790 (repeat_state action)
%%   postpone action                              -- :851
-module(statem_state_timeout_postpone).
-behaviour(gen_statem).

-export([run/0, trace/0]).
-export([init/1, callback_mode/0, terminate/3, waiting/3, active/3]).

run() ->
    case trace() =:= expected() of
        true -> pass;
        false -> {fail, trace(), expected()}
    end.

expected() ->
    [{enter, waiting},
     {wait_postpone, a}, {wait_postpone, b},
     deadline_fired, {enter, active},
     {active, a}, {enter, active}, {active, b}].

trace() ->
    Self = self(),
    {ok, Pid} = gen_statem:start_link(?MODULE, Self, []),
    gen_statem:cast(Pid, {ev, a}),
    gen_statem:cast(Pid, {ev, b}),
    %% No `go`: the state_timeout (30ms) drives the transition.
    sleep(80),
    ok = gen_statem:call(Pid, sync),
    ok = gen_statem:stop(Pid),
    collect().

sleep(Ms) -> receive after Ms -> ok end.

collect() ->
    receive {trace, T} -> [T | collect()]
    after 200 -> []
    end.

init(P) -> {ok, waiting, P}.
callback_mode() -> [state_functions, state_enter].
terminate(_R, _S, _D) -> ok.

waiting(enter, _Old, P) ->
    P ! {trace, {enter, waiting}},
    {keep_state, P, [{state_timeout, 30, deadline}]};
waiting(cast, {ev, X}, P) ->
    P ! {trace, {wait_postpone, X}},
    {keep_state, P, [postpone]};
waiting(state_timeout, deadline, P) ->
    P ! {trace, deadline_fired},
    {next_state, active, P};
waiting({call, From}, sync, P) ->
    {keep_state, P, [{reply, From, ok}]};
waiting(_T, _C, P) ->
    {keep_state, P}.

active(enter, _Old, P) ->
    P ! {trace, {enter, active}},
    {keep_state, P};
active(cast, {ev, a}, P) ->
    P ! {trace, {active, a}},
    {repeat_state, P};
active(cast, {ev, b}, P) ->
    P ! {trace, {active, b}},
    {keep_state, P};
active({call, From}, sync, P) ->
    {keep_state, P, [{reply, From, ok}]};
active(_T, _C, P) ->
    {keep_state, P}.
