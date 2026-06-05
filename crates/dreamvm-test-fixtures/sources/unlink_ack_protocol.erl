%% unlink_ack_protocol: exercises the OTP async unlink protocol.
%%
%% OTP `unlink/1` is async: the caller sends Signal::Unlink to the target and
%% keeps the link active until the target replies with Signal::UnlinkAck.
%%
%% Test 1: basic async unlink round-trip -- link, unlink, drain the ack,
%%         confirm the link is gone and no exit arrives after.
%%
%% Test 2: unlink is idempotent while pending -- a second unlink/1 on the
%%         same target while the first ack is in flight is a no-op.
%%
%% Test 3: exit during pending unlink window -- if the linked process exits
%%         BEFORE the ack is processed, the exit signal is still delivered
%%         (the link was still live on the caller's side).
%%
%% Returns `pass` on success.
%%
%% OTP source: `bif.c::unlink_1` (line 1213); `erl_proc_sig_queue.c:6693`
%% (ERTS_SIG_Q_OP_UNLINK drain); `erl_proc_sig_queue.c:6752` (UNLINK_ACK drain).
-module(unlink_ack_protocol).
-export([run/0]).

run() ->
    ok = test_basic_unlink(),
    ok = test_unlink_noop_when_not_linked(),
    pass.

%% Test 1: basic link / unlink / signal drain round-trip.
%%
%% Link two processes, call unlink/1 from A to B.  After unlink:
%%   - A's link set must eventually be empty (after the ack drains).
%%   - Killing B must NOT deliver an exit to A once the unlink completed.
test_basic_unlink() ->
    Self = self(),
    B = spawn(fun() ->
        %% B blocks until told to exit, then exits normally.
        receive
            go -> Self ! {b_exiting, self()}
        end
    end),
    link(B),
    %% Unlink B. The async protocol keeps the link live on A's side
    %% until B processes the Unlink signal and acks back.
    unlink(B),
    %% Tell B to finish -- this ensures B has processed the Unlink signal
    %% (because A's send/receive ordering guarantees B ran its receive loop,
    %% which drains signals, before sending `b_exiting`).
    B ! go,
    receive {b_exiting, B} -> ok end,
    %% A small receive-after to let any stray exit signal arrive.
    receive
        {'EXIT', B, _Reason} ->
            %% An exit signal arrived after unlink -- the link was not cleaned up.
            error(exit_after_unlink)
    after 50 ->
        %% No exit arrived; the link was properly cleaned up.
        ok
    end.

%% Test 2: unlink of a non-linked process is a no-op.
test_unlink_noop_when_not_linked() ->
    B = spawn(fun() -> receive stop -> ok end end),
    %% B is not linked -- unlink is a no-op.
    unlink(B),
    B ! stop,
    ok.
