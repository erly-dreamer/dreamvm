-module(bucket_c_signal_noproc_relink).
-export([run_all/0, test_dead_pid_monitor/0, test_dead_pid_link_trapping/0, test_dead_pid_link_untrapped/0, test_relink_cancels_unlink/0]).

run_all() ->
    #{
        dead_monitor => test_dead_pid_monitor(),
        dead_link_trap => test_dead_pid_link_trapping(),
        dead_link_notrap => test_dead_pid_link_untrapped(),
        relink => test_relink_cancels_unlink()
    }.

spawn_dead_pid() ->
    {Pid, Ref} = spawn_monitor(fun() -> ok end),
    receive
        {'DOWN', Ref, process, Pid, normal} -> Pid
    after 1000 ->
        error(timeout_dead_pid)
    end.

test_dead_pid_monitor() ->
    Dead = spawn_dead_pid(),
    Ref = monitor(process, Dead),
    Down = receive
        {'DOWN', Ref, process, Dead, Reason} -> Reason
    after 1000 ->
        timeout
    end,
    Demon = demonitor(Ref, [flush]),
    {Down, Demon}.

test_dead_pid_link_trapping() ->
    Dead = spawn_dead_pid(),
    Self = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        process_flag(trap_exit, true),
        link(Dead),
        ExitReason = receive
            {'EXIT', Dead, R} -> R
        after 1000 ->
            timeout
        end,
        Self ! {trapped_exit, ExitReason}
    end),
    Res = receive
        {trapped_exit, R} -> R
    after 1000 ->
        timeout
    end,
    receive {'DOWN', Ref, process, Pid, normal} -> ok after 1000 -> error(worker_down_timeout) end,
    Res.

test_dead_pid_link_untrapped() ->
    Dead = spawn_dead_pid(),
    {Pid, Ref} = spawn_monitor(fun() ->
        link(Dead),
        timer:sleep(100)
    end),
    receive
        {'DOWN', Ref, process, Pid, {noproc, Stack}} when is_list(Stack), Stack =/= [] ->
            noproc_with_stacktrace;
        {'DOWN', Ref, process, Pid, Reason} ->
            Reason
    after 1000 ->
        timeout
    end.

test_relink_cancels_unlink() ->
    Self = self(),
    {Peer, PeerRef} = spawn_monitor(fun() ->
        receive
            die -> exit(relink_boom)
        end
    end),
    {Watcher, WatcherRef} = spawn_monitor(fun() ->
        process_flag(trap_exit, true),
        link(Peer),
        unlink(Peer),
        link(Peer),
        Self ! relinked,
        Res = receive
            {'EXIT', Peer, Reason} -> Reason
        after 1000 ->
            timeout
        end,
        Self ! {watcher_exit, Res}
    end),
    receive relinked -> ok after 1000 -> error(timeout_relinked) end,
    Peer ! die,
    WatcherExit = receive
        {watcher_exit, R} -> R
    after 1000 ->
        timeout
    end,
    receive {'DOWN', PeerRef, process, Peer, relink_boom} -> ok after 1000 -> error(peer_down_timeout) end,
    receive {'DOWN', WatcherRef, process, Watcher, normal} -> ok after 1000 -> error(watcher_down_timeout) end,
    WatcherExit.
