%% kill_uncatchable_in_receive: a `kill` exit signal delivered to a process
%% blocked in a `receive` (with or without an `after` clause) must terminate it
%% UNTRAPPABLY -- it must NOT surface as a catchable `exit:killed` exception that
%% an enclosing `try ... catch` can swallow.
%%
%% This is the supervisor `exit(Child, kill)` escalation path (a child that
%% traps exit and ignores `shutdown` past its timeout is force-killed): the kill
%% lands while the child's gen_server is parked in a `receive ... after`. On C
%% BEAM the kill is unconditional -- `erts_set_self_exiting(c_p, killed)` is
%% called directly, never routed through `handle_error`/the catch stack
%% (`erl_proc_sig_queue.c:4768-4782`). DREAM drained the kill at the
%% `LoopRec`/`Wait`/`WaitTimeout` boundary and raised it as an ORDINARY
%% exit-class exception, which the dispatch loop then offered to the catch stack
%% -- so a `try` around the `receive` caught `exit:killed`, the process survived
%% and exited `normal`. A silent BEAM-compat divergence: a force-killed child
%% would refuse to die, hanging supervisor shutdown.
%%
%% OTP authority: `erl_proc_sig_queue.c` handle_exit_signal -- for a direct
%% `exit/2` whose reason is `kill` (`op == ERTS_SIG_Q_OP_EXIT && reason ==
%% am_kill`), the handler rewrites the reason to `killed` and calls
%% `erts_set_self_exiting` (lines 4768-4782); it does not consult `c_p->catches`.
%% The EXF_PANIC flag (`error.h`) marks the uncatchable class.
%%
%% Each `probe_*/0` spawns a child blocked in the named receive shape wrapped in
%% a `try ... catch C:R -> {caught, C, R} end`. A trap_exit watcher linked to
%% the child reports the child's exit reason. The child is killed with
%% `exit(Child, kill)`. Correct (OTP) outcome: the watcher observes `killed`
%% and the child never ran its catch handler. If the kill were catchable the
%% child would exit `normal` (the catch swallowed it and the body fell through).
-module(kill_uncatchable_in_receive).
-export([probe_after_infinity/0, probe_after_timeout/0, probe_plain_receive/0]).

probe_after_infinity() ->
    run_probe(fun() ->
        try receive after infinity -> ok end
        catch C:R -> erlang:error({caught, C, R}) end
    end).

probe_after_timeout() ->
    run_probe(fun() ->
        %% A timer long enough that the kill (delivered ~50ms in) reliably
        %% precedes it, but bounded so a regression that lets the kill be caught
        %% does not stall the test on a multi-minute timer.
        try receive after 5000 -> ok end
        catch C:R -> erlang:error({caught, C, R}) end
    end).

probe_plain_receive() ->
    run_probe(fun() ->
        try receive never -> ok end
        catch C:R -> erlang:error({caught, C, R}) end
    end).

%% Spawn Body in a child, watch it, kill it, and report the child's exit reason.
%% Returns `killed` on the correct (untrappable) path. If the kill were catchable
%% the child would survive its receive, run nothing catchable (kill is not an
%% exception), and exit `normal` -> the watcher reports `normal`.
run_probe(Body) ->
    Self = self(),
    Child = spawn(Body),
    Watcher = spawn(fun() ->
        process_flag(trap_exit, true),
        link(Child),
        Self ! watcher_ready,
        receive
            {'EXIT', Child, Reason} -> Self ! {child_exit, Reason}
        after 2000 ->
            Self ! {child_exit, no_exit}
        end
    end),
    receive watcher_ready -> ok end,
    %% Let the child reach its receive, then force-kill it.
    receive after 50 -> ok end,
    exit(Child, kill),
    Verdict = receive {child_exit, R} -> R after 3000 -> timeout end,
    exit(Watcher, shutdown),
    Verdict.
