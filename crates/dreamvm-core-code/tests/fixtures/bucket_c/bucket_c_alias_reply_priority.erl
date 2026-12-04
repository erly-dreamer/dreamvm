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
    %% Case 1: the peer replies twice over a reply_demonitor alias monitor.
    %% Only the first reply arrives, the alias monitor is auto-removed on that
    %% reply, and the alias reference's 'DOWN' never arrives. The ordinary
    %% spawn_monitor reference is waited on by its own identity, and every
    %% step reports a distinct outcome.
    {Pid1, Ref1} = spawn_monitor(fun() ->
        receive
            {req, AliasRef} ->
                AliasRef ! reply_one,
                AliasRef ! reply_two_dropped,
                Self ! peer_done
        end
    end),
    MonRef1 = monitor(process, Pid1, [{alias, reply_demonitor}]),
    Pid1 ! {req, MonRef1},
    PeerDone = receive peer_done -> peer_done after 1000 -> progress_timeout end,
    %% The ordinary spawn_monitor 'DOWN' can be queued ahead of the reply, so
    %% consume the mailbox head and record which it was: the receive must fail
    %% visibly on an early 'DOWN' instead of skipping it.
    FirstReply = receive
        reply_one -> reply_one;
        {'DOWN', _, process, _, _} -> down_before_reply
    after 500 ->
        reply_timeout
    end,
    OrdinaryDown = receive
        {'DOWN', Ref1, process, Pid1, normal} -> ordinary_down
    after 1000 ->
        ordinary_down_timeout
    end,
    AliasDown = receive
        {'DOWN', MonRef1, process, Pid1, _} -> alias_down_arrived
    after 500 ->
        alias_down_absent
    end,
    self() ! check_end,
    Remaining = drain_until_check_end([]),

    %% Case 2: the peer dies before replying -> its 'DOWN' arrives normally.
    {Pid2, _} = spawn_monitor(fun() -> exit(boom) end),
    receive {'DOWN', _, process, Pid2, boom} -> ok after 1000 -> ok end,
    MonRef2 = monitor(process, Pid2, [{alias, reply_demonitor}]),
    DownReason = receive
        {'DOWN', MonRef2, process, Pid2, R} -> R
    after 500 ->
        timeout
    end,
    {PeerDone, FirstReply, OrdinaryDown, AliasDown, Remaining, DownReason}.

drain_until_check_end(Acc) ->
    receive
        check_end -> lists:reverse(Acc);
        Other -> drain_until_check_end([Other | Acc])
    after 500 ->
        lists:reverse([timeout | Acc])
    end.
