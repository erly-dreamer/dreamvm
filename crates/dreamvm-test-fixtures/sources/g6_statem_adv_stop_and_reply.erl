%% G6 advanced gen_statem probe: {stop_and_reply, Reason, Replies, Data}.
%%
%% A {stop_and_reply, normal, [{reply, From, Msg}], Data} result both answers
%% the pending call AND terminates the state machine. This distinguishes it
%% from a plain {stop, Reason, Data} (which leaves the caller's gen_statem:call
%% to observe the exit) and from a {reply, ...} action without stop (which keeps
%% the machine alive). terminate/3 must still run with the stop reason.
%%
%% OTP 29.0.1 ground truth (escript oracle):
%%   Reply   = stopping
%%   Trace   = [{terminate, normal}]
%%   Alive   = false   (the server is gone after the reply is delivered)
%%
%% OTP citations:
%%   stop_and_reply result -- lib/stdlib/src/gen_statem.erl (stop_and_reply
%%                            state_callback_result; delivers Replies then
%%                            terminates with Reason).
%%   reply before terminate -- gen_statem.erl reply_then_terminate path: the
%%                             {reply, From, Msg} actions fire before terminate/3.
-module(g6_statem_adv_stop_and_reply).
-behaviour(gen_statem).

-export([run/0]).
-export([init/1, callback_mode/0, s1/3, terminate/3]).

run() ->
    Self = self(),
    {ok, Pid} = gen_statem:start_link(?MODULE, Self, []),
    Reply = gen_statem:call(Pid, stop_now),
    stopping = Reply,
    %% terminate/3 emits its trace as part of stop_and_reply; collect waits for
    %% it (with a bounded after), so no separate sleep is needed.
    [{terminate, normal}] = collect(),
    %% The stop_and_reply terminated the server: it must be gone.
    false = is_process_alive(Pid),
    pass.

collect() ->
    receive {trace, T} -> [T | collect()]
    after 100 -> []
    end.

init(P) -> {ok, s1, P}.
callback_mode() -> [state_functions].
terminate(Reason, _State, P) ->
    P ! {trace, {terminate, Reason}},
    ok.

s1({call, From}, stop_now, P) ->
    {stop_and_reply, normal, [{reply, From, stopping}], P};
s1(_T, _C, P) ->
    {keep_state, P}.
