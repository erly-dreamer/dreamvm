-module(bucket_c_alias_reply_priority).
-export([run_all/0, test_reply_alias_once/0, test_priority_alias_ordering/0, test_unalias/0, test_monitor_reply_demonitor/0]).

run_all() ->
    #{
        reply_once => test_reply_alias_once(),
        priority_ordering => test_priority_alias_ordering(),
        unalias => test_unalias(),
        monitor_reply_demonitor => test_monitor_reply_demonitor()
    }.

test_reply_alias_once() ->
    ReplyAlias = alias([reply]),
    ReplyAlias ! first_reply,
    ReplyAlias ! second_dropped,
    self() ! sentinel,
    First = receive M1 -> M1 after 500 -> timeout end,
    Second = receive M2 -> M2 after 500 -> timeout end,
    {First, Second}.

test_priority_alias_ordering() ->
    Self = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        PrioAlias = alias([priority]),
        Self ! {ready, PrioAlias},
        receive
            go ->
                Msgs = drain_three(),
                Self ! {received, Msgs}
        end
    end),
    PrioAlias = receive
        {ready, A} -> A
    after 1000 ->
        error(timeout_ready)
    end,
    Pid ! normal_1,
    Pid ! normal_2,
    erlang:send(PrioAlias, prio_msg, [priority]),
    Pid ! go,
    Order = receive
        {received, Msgs} -> Msgs
    after 1000 ->
        timeout
    end,
    receive {'DOWN', Ref, process, Pid, normal} -> ok after 1000 -> ok end,
    Order.

drain_three() ->
    M1 = receive A -> A after 500 -> timeout end,
    M2 = receive B -> B after 500 -> timeout end,
    M3 = receive C -> C after 500 -> timeout end,
    [M1, M2, M3].

test_unalias() ->
    A = alias(),
    A ! before_unalias,
    WasActive = unalias(A),
    WasActiveAgain = unalias(A),
    A ! after_unalias_dropped,
    self() ! after_sentinel,
    M1 = receive X -> X after 500 -> timeout end,
    M2 = receive Y -> Y after 500 -> timeout end,
    {WasActive, WasActiveAgain, M1, M2}.

test_monitor_reply_demonitor() ->
    Self = self(),
    %% Case 1: Peer sends twice via monitor reply_demonitor alias; only first arrives and monitor is auto-removed
    {Pid1, _Ref1} = spawn_monitor(fun() ->
        receive
            {req, AliasRef} ->
                AliasRef ! reply_one,
                AliasRef ! reply_two_dropped,
                Self ! peer_done
        end
    end),
    MonRef1 = monitor(process, Pid1, [{alias, reply_demonitor}]),
    Pid1 ! {req, MonRef1},
    receive peer_done -> ok after 1000 -> error(timeout_peer) end,
    R1 = receive X1 -> X1 after 500 -> timeout end,
    %% Wait for Pid1 to exit; since reply_demonitor deactivated on reply_one, NO 'DOWN' for MonRef1 should arrive
    receive {'DOWN', _, process, Pid1, normal} -> ok after 1000 -> ok end,
    self() ! check_end,
    Remaining = drain_until_check_end([]),

    %% Case 2: Peer dies before replying -> 'DOWN' arrives normally
    {Pid2, _} = spawn_monitor(fun() -> exit(boom) end),
    receive {'DOWN', _, process, Pid2, boom} -> ok after 1000 -> ok end,
    MonRef2 = monitor(process, Pid2, [{alias, reply_demonitor}]),
    DownReason = receive
        {'DOWN', MonRef2, process, Pid2, R} -> R
    after 500 ->
        timeout
    end,
    {R1, Remaining, DownReason}.

drain_until_check_end(Acc) ->
    receive
        check_end -> lists:reverse(Acc);
        Other -> drain_until_check_end([Other | Acc])
    after 500 ->
        lists:reverse([timeout | Acc])
    end.
