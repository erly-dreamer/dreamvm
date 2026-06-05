%% Trace-events fixture.
%%
%% Used by dreamvm-sched trace-hook integration tests to exercise the
%% return_to, send, recv, spawn, exit, and gc event emission paths.
%%
%% OTP source citations:
%%   - erts/emulator/beam/erl_trace.c  (trace event shapes)
%%   - erts/preloaded/src/erlang.erl   (trace/3 API)
-module(trace_events).
-export([add/2, call_add/2, send_msg/2, recv_one/0, spawn_child/0, do_gc/0, do_nothing_exit/0]).

%% Used for return_to and call tracing.
add(A, B) -> A + B.

%% Calls add/2 twice so the first call is not the last, ensuring a
%% Return opcode fires when add/2 returns to call_add/2 for the first call.
call_add(A, B) ->
    R1 = add(A, B),
    R2 = add(R1, A),
    R2.

%% Sends a message to a pid and returns the message.
send_msg(To, Msg) ->
    To ! Msg,
    Msg.

%% Waits to receive one message and returns it.
recv_one() ->
    receive
        M -> M
    after 0 ->
        no_message
    end.

%% Spawns a child process that immediately exits.
spawn_child() ->
    erlang:spawn(trace_events, do_nothing_exit, []).

do_nothing_exit() ->
    ok.

%% Explicitly requests a GC (to trigger the gc_requested flag path).
do_gc() ->
    erlang:garbage_collect(),
    ok.
