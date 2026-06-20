%% Phoenix-Channel-like gen_statem composed stress probe.
%%
%% States: handshake -> joined -> leaving, with [state_functions, state_enter].
%% Composes, in ONE interleaved event sequence, the features a real Phoenix
%% Channel state machine leans on, to pin their INTERACTION ordering:
%%   - state_enter callbacks (init + each transition),
%%   - postpone of pushes received in handshake (wrong state),
%%   - postpone of await_join CALLS received in handshake, replied later from
%%     `joined` (reply-from-a-different-state-than-received),
%%   - the handshake->joined transition carries {next_event, internal, flush},
%%   - `joined`'s state_enter arms a generic {timeout, heartbeat},
%% so on entering `joined` the ordering contract under test is:
%%   state_enter callback  ->  transition's next_event (internal flush)  ->
%%   postponed events re-delivered FIFO (early1, await, await, early2)  ->
%%   later, the heartbeat generic-timeout fires.
%%
%% (next_event is NOT a legal state_enter action -- OTP raises
%% bad_state_enter_action_from_state_function -- so the flush next_event rides
%% on the {next_state, joined, ...} transition action list, which is where it
%% belongs and where the next-event-before-postpone ordering is observable.)
%%
%% gen_statem runs as OTP stdlib bytecode on DREAM, so any divergence here
%% routes into DREAM's timer / message-ordering / selective-receive BIFs, not
%% gen_statem itself. The probe self-asserts the OTP-29.0.1 ground-truth trace
%% (captured via the escript oracle below) and returns `pass`.
%%
%% OTP 29.0.1 ground truth (escript oracle, trace/0):
%%   [{enter,handshake},
%%    {hs_postpone,early1}, captured_await, captured_await, {hs_postpone,early2},
%%    {enter,joined}, flush,
%%    {joined_push,early1}, reply_await, reply_await, {joined_push,early2},
%%    {awaits,[joined_ok,joined_ok]}, heartbeat, {joined_push,live1}]
%%
%% OTP citations (lib/stdlib/src/gen_statem.erl):
%%   postpone action                         -- :851
%%   postponed retried on state change       -- :799-801
%%   next_event prepended before postponed   -- :802-804
%%   state_enter rejects next_event          -- loop_actions_next_event_bad/9
%%   generic {timeout, Name} action          -- :1188
-module(phx_channel_stress).
-behaviour(gen_statem).

-export([run/0, trace/0]).
-export([init/1, callback_mode/0, terminate/3]).
-export([handshake/3, joined/3, leaving/3]).

run() ->
    case trace() =:= expected() of
        true -> pass;
        false -> {fail, trace(), expected()}
    end.

expected() ->
    [{enter, handshake},
     {hs_postpone, early1},
     captured_await, captured_await,
     {hs_postpone, early2},
     {enter, joined},
     flush,
     {joined_push, early1},
     reply_await, reply_await,
     {joined_push, early2},
     {awaits, [joined_ok, joined_ok]},
     heartbeat,
     {joined_push, live1}].

trace() ->
    Self = self(),
    {ok, Pid} = gen_statem:start_link(?MODULE, Self, []),
    gen_statem:cast(Pid, {push, early1}),
    _P1 = spawn(fun() -> R = gen_statem:call(Pid, await_join, 2000),
                         Self ! {await_reply, 1, R} end),
    _P2 = spawn(fun() -> R = gen_statem:call(Pid, await_join, 2000),
                         Self ! {await_reply, 2, R} end),
    sleep(20),
    gen_statem:cast(Pid, {push, early2}),
    gen_statem:cast(Pid, join),
    R1 = receive {await_reply, 1, V1} -> V1 after 1000 -> timeout end,
    R2 = receive {await_reply, 2, V2} -> V2 after 1000 -> timeout end,
    Self ! {trace, {awaits, lists:sort([R1, R2])}},
    %% Let the heartbeat (30ms) fire.
    sleep(60),
    gen_statem:cast(Pid, {push, live1}),
    ok = gen_statem:call(Pid, sync),
    ok = gen_statem:stop(Pid),
    collect().

%% receive-after is the BEAM primitive `timer:sleep/1` itself uses; calling it
%% directly keeps the probe free of a `timer.beam` load and drives DREAM's own
%% selective-receive timeout path.
sleep(Ms) ->
    receive after Ms -> ok end.

collect() ->
    receive {trace, T} -> [T | collect()]
    after 200 -> []
    end.

init(P) -> {ok, handshake, P}.
callback_mode() -> [state_functions, state_enter].
terminate(_R, _S, _D) -> ok.

%% ---- handshake ----
handshake(enter, _Old, P) ->
    P ! {trace, {enter, handshake}},
    {keep_state, P};
handshake(cast, {push, X}, P) ->
    P ! {trace, {hs_postpone, X}},
    {keep_state, P, [postpone]};
handshake({call, _From}, await_join, P) ->
    P ! {trace, captured_await},
    {keep_state, P, [postpone]};
handshake(cast, join, P) ->
    {next_state, joined, P, [{next_event, internal, flush}]};
handshake(_T, _C, P) ->
    {keep_state, P}.

%% ---- joined ----
joined(enter, _Old, P) ->
    P ! {trace, {enter, joined}},
    {keep_state, P, [{{timeout, heartbeat}, 30, beat}]};
joined(internal, flush, P) ->
    P ! {trace, flush},
    {keep_state, P};
joined(cast, {push, X}, P) ->
    P ! {trace, {joined_push, X}},
    {keep_state, P};
joined({call, From}, await_join, P) ->
    P ! {trace, reply_await},
    {keep_state, P, [{reply, From, joined_ok}]};
joined({timeout, heartbeat}, beat, P) ->
    P ! {trace, heartbeat},
    {keep_state, P};
joined({call, From}, sync, P) ->
    {keep_state, P, [{reply, From, ok}]};
joined(_T, _C, P) ->
    {keep_state, P}.

%% ---- leaving ----
leaving(enter, _Old, P) ->
    P ! {trace, {enter, leaving}},
    {keep_state, P};
leaving(_T, _C, P) ->
    {keep_state, P}.
