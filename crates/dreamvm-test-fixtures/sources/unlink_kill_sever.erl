%% unlink_kill_sever: the unlink-before-kill BEAM-compat regression.
%%
%% Reproduces the divergence surfaced while proving R2: a NON-TRAPPING caller
%% that does `spawn_link(P)`, `unlink(P)`, then makes `P` die with reason
%% `kill`, then `spawn_link(P2)` must SURVIVE -- and `P2` must survive with it.
%% On C BEAM `unlink/1` removes the caller's half of the link from the caller's
%% point of view immediately, so the `kill` exit propagated back from the
%% now-unlinked `P` over the (severed) link is discarded: the caller stays
%% alive and `P2` stays alive.
%%
%% Before the fix DREAM kept the link active until the async `UnlinkAck`
%% drained, so the `kill` exit walked back over the still-live link and killed
%% the caller with reason `killed`; the caller's death then cascaded over its
%% live link to `P2`, so `P2` died `killed` too -- the "mis-routes a `killed`
%% signal onto the NEXT spawned process" symptom noted in the R2 driver. A
%% silent BEAM-compat divergence.
%%
%% `run/0` IS the non-trapping caller. `P` self-kills on `go` (so it is RUNNING
%% when it dies and reliably propagates EXIT_LINKED back -- no dependence on the
%% scheduler waking a parked process). To make the outcome observable without a
%% race, a separate trap_exit `Watcher` links `P2` and reports whether `P2`
%% died `killed`. If the bug is present `run/0` itself dies `killed` in the
%% kill window and never returns `pass`, and/or the Watcher reports `killed`.
%%
%% OTP authority: `erl_proc_sig_queue.c` exit-signal handler -- for an
%% `ERTS_SIG_Q_OP_EXIT_LINKED` signal, if the link is gone OR the link's
%% `unlinking` field is set, the handler sets `ignore = destroy = 1`
%% ("No longer active") and the signal is dropped without terminating the
%% receiver (OTP 29 lines 4674-4685). `unlink/1` sets `ilnk->unlinking`
%% (`bif.c::unlink_1`) without deleting the link from the tree.
-module(unlink_kill_sever).
-export([run/0]).

run() ->
    %% run/0 is the NON-TRAPPING caller -- it must NOT trap exits, or the kill
    %% would convert to a message instead of killing it.
    Self = self(),
    %% P self-kills on `go`, so it is RUNNING when it dies (no parked-process
    %% wake dependency) and reliably propagates EXIT_LINKED back over its links.
    P = spawn_link(fun() ->
        receive go -> exit(self(), kill) end
    end),
    %% Sever our half of the link. Per OTP this takes effect from our point of
    %% view immediately, even though the protocol is async.
    true = unlink(P),
    %% Trigger P's self-kill. P dies and propagates an EXIT_LINKED `kill` back
    %% over P's links. P still records us (the ack has not drained), so the
    %% signal is sent to us -- but we must DISCARD it (our half is severed).
    P ! go,
    %% Yield so P runs, dies, and the EXIT_LINKED kill walks back to us and is
    %% drained at this receive boundary. If the bug is present we die here
    %% (reason `killed`) and never reach the lines below.
    receive after 50 -> ok end,
    %% Spawn a second linked child. If we had died above this never runs; and if
    %% our death cascaded, this child would be reaped with `killed`.
    P2 = spawn_link(fun() -> receive stop -> ok end end),
    %% A trap_exit watcher linked to P2 reports if P2 goes down `killed`.
    Watcher = spawn(fun() ->
        process_flag(trap_exit, true),
        link(P2),
        Self ! watcher_ready,
        receive
            {'EXIT', P2, killed} -> Self ! {p2, killed};
            {'EXIT', P2, _Other} -> Self ! {p2, other}
        after 100 ->
            Self ! {p2, alive}
        end
    end),
    receive watcher_ready -> ok end,
    P2Verdict = receive {p2, V} -> V after 2000 -> timeout end,
    alive = P2Verdict,
    true = is_process_alive(P2),
    %% Clean up.
    P2 ! stop,
    exit(Watcher, shutdown),
    pass.
