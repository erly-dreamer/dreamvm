%% monitor_link_signal_battery: differential battery for monitor / demonitor /
%% link / unlink + exit-signal + DOWN-message semantics vs OTP 29.0.1.
%%
%% Every expected value here was captured live from OTP 29.0.1 (the mise pin).
%% The module returns `pass` only if DREAM matches OTP on every assertion; a
%% mismatch crashes with a descriptive {Tag, Got} reason so the failing leg is
%% obvious in the scheduler's RunResult::Exception.
%%
%% Single-scheduler determinism note: under DREAM's cooperative test scheduler
%% a freshly spawned child does not run until the parent yields (blocks on a
%% receive). The legs are written so the monitor/link is established before the
%% child is told to proceed.
-module(monitor_link_signal_battery).
-export([
    run/0,
    link_kill_order/0,
    linked_normal_exit_nontrapping_noop/0,
    linked_normal_exit_trapping_delivers_message/0,
    linked_abnormal_exit_kills_nontrapping_partner/0,
    demonitor_before_exit_suppresses_down/0,
    late_trap_exit_flip_traps_linked_exit/0,
    ring_send_receive/0,
    gen_server_ping_pong/0,
    alias_reply_demonitor_order/0,
    receive_timeout_variants/0,
    save_pointer_signal_conversion/0,
    priority_ordering/0,
    seq_trace_propagation/0
]).

%% Focused entry for the same-sender signal-order regression. OTP queues the
%% link operation before the later direct kill, so the trapping linker sees
%% only the established link's `killed` exit -- never a late `noproc`.
link_kill_order() ->
    link_bidirectional_kill().

run() ->
    ok = down_reason_pid_target(),
    ok = down_reason_crash_term(),
    ok = down_reason_killed(),
    ok = monitor_dead_pid_noproc(),
    ok = monitor_unregistered_name_noproc(),
    ok = name_monitor_object_on_normal_exit(),
    ok = name_monitor_object_after_unregister(),
    ok = demonitor_info_active(),
    ok = demonitor_info_fired(),
    ok = demonitor_flush_scrubs(),
    ok = demonitor_madeup_ref(),
    ok = exit_kill_to_trapper_dies_killed(),
    ok = exit_normal_to_other_is_noop(),
    ok = link_then_monitor_order(),
    ok = monitor_self_no_immediate_down(),
    ok = link_dead_trapping_delivers_exit_noproc(),
    ok = exit_one_arg_reason_propagates(),
    ok = monitor_tag_custom_down(),
    ok = monitor_alias_send_reaches_caller(),
    ok = message_then_down_fifo_order(),
    ok = double_monitor_both_fire(),
    ok = spawn_monitor_fast_exit(),
    ok = link_bidirectional_kill(),
    ok = unlink_then_crash_survives(),
    ok = name_monitor_with_custom_tag(),
    ok = unregistered_name_monitor_with_tag_noproc(),
    ok = demonitor_flush_active_monitor_noop(),
    ok = unlink_then_immediate_kill_severs(),
    ok = linked_normal_exit_nontrapping_noop(),
    ok = linked_normal_exit_trapping_delivers_message(),
    ok = linked_abnormal_exit_kills_nontrapping_partner(),
    ok = demonitor_before_exit_suppresses_down(),
    ok = late_trap_exit_flip_traps_linked_exit(),
    ok = ring_send_receive(),
    ok = gen_server_ping_pong(),
    ok = alias_reply_demonitor_order(),
    ok = receive_timeout_variants(),
    ok = save_pointer_signal_conversion(),
    ok = priority_ordering(),
    ok = seq_trace_propagation(),
    pass.

%% A live pid monitored, exits normal -> {'DOWN',Ref,process,Pid,normal},
%% 4th element is the PID (not a name tuple).
down_reason_pid_target() ->
    P = spawn(fun() -> receive go -> ok end end),
    R = monitor(process, P),
    P ! go,
    receive
        {'DOWN', R, process, Obj, normal} when Obj =:= P -> ok;
        Other -> error({down_reason_pid_target, Other})
    after 1000 -> error({down_reason_pid_target, timeout})
    end.

%% A live pid that crashes with a term reason -> the exact term is the DOWN
%% reason.
down_reason_crash_term() ->
    P = spawn(fun() -> receive go -> exit({my_crash, 42}) end end),
    R = monitor(process, P),
    P ! go,
    receive
        {'DOWN', R, process, P, {my_crash, 42}} -> ok;
        Other -> error({down_reason_crash_term, Other})
    after 1000 -> error({down_reason_crash_term, timeout})
    end.

%% A pid killed by exit(P, kill) -> DOWN reason is `killed`.
down_reason_killed() ->
    P = spawn(fun() -> receive go -> ok end end),
    R = monitor(process, P),
    exit(P, kill),
    receive
        {'DOWN', R, process, P, killed} -> ok;
        Other -> error({down_reason_killed, Other})
    after 1000 -> error({down_reason_killed, timeout})
    end.

%% Monitoring an already-dead local pid -> immediate noproc DOWN, 4th = pid.
monitor_dead_pid_noproc() ->
    P = spawn(fun() -> ok end),
    ok = wait_dead(P, 200),
    R = monitor(process, P),
    receive
        {'DOWN', R, process, P, noproc} -> ok;
        Other -> error({monitor_dead_pid_noproc, Other})
    after 1000 -> error({monitor_dead_pid_noproc, timeout})
    end.

%% Monitoring an unregistered local NAME -> immediate noproc DOWN whose 4th
%% element is {Name, node()}.
monitor_unregistered_name_noproc() ->
    Name = some_unregistered_name_xyz,
    R = monitor(process, Name),
    Node = node(),
    receive
        {'DOWN', R, process, {Name, Node}, noproc} -> ok;
        Other -> error({monitor_unregistered_name_noproc, Other})
    after 1000 -> error({monitor_unregistered_name_noproc, timeout})
    end.

%% Monitoring a live registered NAME, it exits normal -> DOWN object is
%% {Name, node()}, NOT the pid.
name_monitor_object_on_normal_exit() ->
    Name = named_target_a,
    register(Name, spawn(fun() -> receive go -> ok end end)),
    R = monitor(process, Name),
    Node = node(),
    Name ! go,
    receive
        {'DOWN', R, process, {Name, Node}, normal} -> ok;
        Other -> error({name_monitor_object_on_normal_exit, Other})
    after 1000 -> error({name_monitor_object_on_normal_exit, timeout})
    end.

%% A name-monitor whose name is unregistered BEFORE the process exits still
%% reports {Name, node()} as the DOWN object.
name_monitor_object_after_unregister() ->
    Name = named_target_b,
    register(Name, spawn(fun() -> receive go -> ok end end)),
    R = monitor(process, Name),
    Node = node(),
    Pid = whereis(Name),
    unregister(Name),
    Pid ! go,
    receive
        {'DOWN', R, process, {Name, Node}, normal} -> ok;
        Other -> error({name_monitor_object_after_unregister, Other})
    after 1000 -> error({name_monitor_object_after_unregister, timeout})
    end.

%% demonitor(Ref, [info]) on a still-active monitor returns true.
demonitor_info_active() ->
    P = spawn(fun() -> receive go -> ok end end),
    R = monitor(process, P),
    case demonitor(R, [info]) of
        true -> P ! go, ok;
        Other -> error({demonitor_info_active, Other})
    end.

%% demonitor(Ref, [info]) on a monitor that already fired returns false,
%% and [flush] scrubs its stale DOWN. Observe the original DOWN before
%% testing retirement; receiving the preceding ack alone does not establish
%% that the child has finished its terminal progression.
demonitor_info_fired() ->
    Self = self(),
    P = spawn(fun() -> Self ! child_ack, ok end),
    R = monitor(process, P),
    Down = receive
        OriginalDown = {'DOWN', R, process, P, _Reason} -> OriginalDown
    after 1000 -> error({demonitor_info_fired, timeout})
    end,
    %% The child's ack precedes its DOWN in the same sender's signal order.
    receive child_ack -> ok
    after 0 -> error({demonitor_info_fired, missing_ack})
    end,
    Self ! Down,
    case demonitor(R, [flush, info]) of
        false ->
            receive
                {'DOWN', R, process, P, _} -> error({demonitor_info_fired, down_leaked})
            after 0 -> ok
            end;
        Other -> error({demonitor_info_fired, Other})
    end.

%% demonitor(Ref, [flush]) scrubs an in-mailbox DOWN; returns true.
demonitor_flush_scrubs() ->
    Self = self(),
    P = spawn(fun() -> Self ! child_ack2, ok end),
    R = monitor(process, P),
    receive child_ack2 -> ok end,
    true = demonitor(R, [flush]),
    receive
        {'DOWN', R, process, P, _} -> error({demonitor_flush_scrubs, down_leaked})
    after 0 -> ok
    end.

%% demonitor of a made-up reference -> [info] returns false (never active).
demonitor_madeup_ref() ->
    R = make_ref(),
    case demonitor(R, [info]) of
        false -> ok;
        Other -> error({demonitor_madeup_ref, Other})
    end.

%% exit(Pid, kill) to a trap_exit process: the process DIES (kill is
%% untrappable), it does NOT receive {'EXIT',_,killed}. We observe via a
%% monitor that the DOWN reason is `killed`.
exit_kill_to_trapper_dies_killed() ->
    Self = self(),
    P = spawn(fun() ->
        process_flag(trap_exit, true),
        Self ! ready,
        receive M -> Self ! {trapped, M} end
    end),
    receive ready -> ok end,
    R = monitor(process, P),
    exit(P, kill),
    receive
        {trapped, _} -> error({exit_kill_to_trapper_dies_killed, kill_was_trapped})
    after 0 -> ok
    end,
    receive
        {'DOWN', R, process, P, killed} -> ok;
        Other -> error({exit_kill_to_trapper_dies_killed, Other})
    after 1000 -> error({exit_kill_to_trapper_dies_killed, timeout})
    end.

%% exit(Pid, normal) to ANOTHER (non-self) process is a no-op: the target
%% survives.
exit_normal_to_other_is_noop() ->
    P = spawn(fun() -> receive go -> ok end end),
    exit(P, normal),
    case is_process_alive(P) of
        true -> P ! go, ok;
        false -> error({exit_normal_to_other_is_noop, target_died})
    end.

%% A process that both links and monitors a crashing target receives the
%% EXIT before the DOWN (links walked before monitors in the exit walk).
link_then_monitor_order() ->
    process_flag(trap_exit, true),
    P = spawn(fun() -> receive go -> exit(boom) end end),
    link(P),
    R = monitor(process, P),
    P ! go,
    First = receive X -> X after 1000 -> timeout end,
    Second = receive Y -> Y after 1000 -> timeout end,
    process_flag(trap_exit, false),
    case {First, Second} of
        {{'EXIT', P, boom}, {'DOWN', R, process, P, boom}} -> ok;
        Other -> error({link_then_monitor_order, Other})
    end.

%% monitor(process, self()) returns a ref and fires no immediate DOWN.
monitor_self_no_immediate_down() ->
    R = monitor(process, self()),
    true = is_reference(R),
    receive
        {'DOWN', R, process, _, _} -> error({monitor_self_no_immediate_down, unexpected_down})
    after 50 -> ok
    end.

%% link/1 to an already-dead pid from a TRAPPING process: link/1 returns true
%% (it does NOT raise), and the synthesised noproc exit is delivered as a
%% trappable `{'EXIT', DeadPid, noproc}` message rather than killing the caller.
link_dead_trapping_delivers_exit_noproc() ->
    process_flag(trap_exit, true),
    P = spawn(fun() -> ok end),
    ok = wait_dead(P, 200),
    true = link(P),
    R = receive
        {'EXIT', P, noproc} -> ok;
        Other -> {unexpected, Other}
    after 1000 -> timeout
    end,
    process_flag(trap_exit, false),
    case R of
        ok -> ok;
        Bad -> error({link_dead_trapping_delivers_exit_noproc, Bad})
    end.

%% A process that crashes via exit(Reason) (1-arg) propagates the bare Reason
%% atom to a monitor (no stacktrace wrapping for exit/1).
exit_one_arg_reason_propagates() ->
    P = spawn(fun() -> receive go -> exit(my_reason) end end),
    R = monitor(process, P),
    P ! go,
    receive
        {'DOWN', R, process, P, my_reason} -> ok;
        Other -> error({exit_one_arg_reason_propagates, Other})
    after 1000 -> error({exit_one_arg_reason_propagates, timeout})
    end.

%% monitor/3 with {tag, Tag}: the DOWN message's FIRST element is the custom
%% tag instead of 'DOWN'.
monitor_tag_custom_down() ->
    P = spawn(fun() -> receive go -> ok end end),
    R = monitor(process, P, [{tag, my_tag}]),
    P ! go,
    receive
        {my_tag, R, process, P, normal} -> ok;
        Other -> error({monitor_tag_custom_down, Other})
    after 1000 -> error({monitor_tag_custom_down, timeout})
    end.

%% monitor/3 with {alias, explicit_unalias}: a message sent to the returned ref
%% (used as an alias) is delivered to the caller's mailbox.
monitor_alias_send_reaches_caller() ->
    P = spawn(fun() -> receive _ -> ok end end),
    Alias = monitor(process, P, [{alias, explicit_unalias}]),
    Alias ! {hello, via_alias},
    receive
        {hello, via_alias} ->
            %% Tear the monitor down with flush so the target's subsequent
            %% normal-exit DOWN does not linger in the mailbox and cross-match
            %% a later order-sensitive leg.
            demonitor(Alias, [flush]),
            P ! stop,
            ok;
        Other -> error({monitor_alias_send_reaches_caller, Other})
    after 1000 -> error({monitor_alias_send_reaches_caller, timeout})
    end.

%% A monitored target that sends a normal message and THEN crashes: the
%% observer must see the normal message BEFORE the DOWN. The DOWN signal is
%% ordered after the message that was sent first (FIFO across the message and
%% the exit signal). A reordered DOWN is a real BEAM-compat bug.
message_then_down_fifo_order() ->
    ok = drain_mailbox(),
    Self = self(),
    P = spawn(fun() -> receive go -> Self ! {from_child, 1}, exit(boom) end end),
    R = monitor(process, P),
    P ! go,
    First = receive A -> A after 1000 -> timeout end,
    Second = receive B -> B after 1000 -> timeout end,
    case {First, Second} of
        {{from_child, 1}, {'DOWN', R, process, P, boom}} -> ok;
        Other -> error({message_then_down_fifo_order, Other})
    end.

%% The same observer monitoring the same target twice gets TWO DOWN messages,
%% each carrying its own distinct ref.
double_monitor_both_fire() ->
    ok = drain_mailbox(),
    P = spawn(fun() -> receive go -> ok end end),
    Ra = monitor(process, P),
    Rb = monitor(process, P),
    true = Ra =/= Rb,
    P ! go,
    D1 = receive {'DOWN', X1, process, P, normal} -> X1 after 1000 -> timeout end,
    D2 = receive {'DOWN', X2, process, P, normal} -> X2 after 1000 -> timeout end,
    case lists:sort([D1, D2]) =:= lists:sort([Ra, Rb]) of
        true -> ok;
        false -> error({double_monitor_both_fire, {[D1, D2], [Ra, Rb]}})
    end.

%% spawn_monitor where the child exits before the parent reaches its receive:
%% the DOWN is still delivered with the child's reason (atomic monitor setup).
spawn_monitor_fast_exit() ->
    {P, R} = spawn_monitor(fun() -> exit(quick) end),
    receive
        {'DOWN', R, process, P, quick} -> ok;
        Other -> error({spawn_monitor_fast_exit, Other})
    after 1000 -> error({spawn_monitor_fast_exit, timeout})
    end.

%% link/1 establishes a BIDIRECTIONAL link: linking A->B means B's death (via
%% kill) reaches A. A trapping A sees `{'EXIT', B, killed}`.
link_bidirectional_kill() ->
    Self = self(),
    process_flag(trap_exit, true),
    P = spawn(fun() -> Self ! {ready, self()}, receive go -> ok end end),
    receive {ready, _} -> ok end,
    link(P),
    exit(P, kill),
    R = receive
        {'EXIT', P, killed} -> ok;
        Other -> {unexpected, Other}
    after 1000 -> timeout
    end,
    process_flag(trap_exit, false),
    case R of
        ok -> ok;
        Bad -> error({link_bidirectional_kill, Bad})
    end.

%% After an unlink completes (the target acked, proven by a round-trip), a
%% later abnormal exit from the (now unlinked) target does NOT reach the
%% non-trapping caller: it survives.
unlink_then_crash_survives() ->
    Self = self(),
    P = spawn(fun() -> receive ping -> Self ! pong, receive go -> exit(late_crash) end end end),
    link(P),
    unlink(P),
    P ! ping,
    receive pong -> ok end,
    P ! go,
    receive after 50 -> ok end,
    case is_process_alive(Self) of
        true -> ok;
        false -> error({unlink_then_crash_survives, caller_died})
    end.

%% A name-target monitor with a custom {tag, T}: the DOWN combines BOTH the
%% `{Name, node()}` object AND the custom first-element tag. This exercises the
%% combined name-override + tag path (`down_message_with_object_tagged`).
name_monitor_with_custom_tag() ->
    Name = named_tagged_c,
    register(Name, spawn(fun() -> receive go -> ok end end)),
    R = monitor(process, Name, [{tag, mytag}]),
    Node = node(),
    Name ! go,
    receive
        {mytag, R, process, {Name, Node}, normal} -> ok;
        Other -> error({name_monitor_with_custom_tag, Other})
    after 1000 -> error({name_monitor_with_custom_tag, timeout})
    end.

%% An unregistered-name monitor with a custom tag: the immediate noproc DOWN
%% uses BOTH the custom tag AND the `{Name, node()}` object.
unregistered_name_monitor_with_tag_noproc() ->
    Name = never_registered_zzz,
    R = monitor(process, Name, [{tag, t2}]),
    Node = node(),
    receive
        {t2, R, process, {Name, Node}, noproc} -> ok;
        Other -> error({unregistered_name_monitor_with_tag_noproc, Other})
    after 1000 -> error({unregistered_name_monitor_with_tag_noproc, timeout})
    end.

%% demonitor(Ref, [flush]) on a STILL-ACTIVE monitor (target alive, no DOWN
%% yet): returns true and no DOWN ever lands after the target later exits.
demonitor_flush_active_monitor_noop() ->
    P = spawn(fun() -> receive go -> ok end end),
    R = monitor(process, P),
    true = demonitor(R, [flush]),
    P ! go,
    ok = wait_dead(P, 200),
    receive
        {'DOWN', R, process, P, _} -> error({demonitor_flush_active_monitor_noop, down_leaked})
    after 50 -> ok
    end.

%% `link(P)` then `unlink(P)` then `exit(P, kill)`: the kill is issued AFTER
%% the unlink, so even though the unlink ack is async, the caller's link half
%% is already marked `unlinking` and the kill-propagated exit is dropped. A
%% TRAPPING caller receives NOTHING.
unlink_then_immediate_kill_severs() ->
    ok = drain_mailbox(),
    process_flag(trap_exit, true),
    P = spawn(fun() -> receive _ -> ok end end),
    link(P),
    unlink(P),
    exit(P, kill),
    receive after 50 -> ok end,
    Got = receive M -> M after 0 -> nothing end,
    process_flag(trap_exit, false),
    case Got of
        nothing -> ok;
        Other -> error({unlink_then_immediate_kill_severs, Other})
    end.

%% Normal exit from linked process to a non-trapping partner is a no-op:
%% partner survives and receives no exit message.
linked_normal_exit_nontrapping_noop() ->
    ok = drain_mailbox(),
    OldTrap = process_flag(trap_exit, false),
    Self = self(),
    P = spawn_link(fun() -> receive go -> exit(normal) end end),
    P ! go,
    Res = receive
        Msg -> error({linked_normal_exit_nontrapping_noop, unexpected_msg, Msg})
    after 50 -> ok
    end,
    process_flag(trap_exit, OldTrap),
    case is_process_alive(Self) of
        true -> Res;
        false -> error({linked_normal_exit_nontrapping_noop, caller_died})
    end.

%% Normal exit from linked process to a trapping partner delivers
%% {'EXIT', Pid, normal}.
linked_normal_exit_trapping_delivers_message() ->
    ok = drain_mailbox(),
    OldTrap = process_flag(trap_exit, true),
    P = spawn_link(fun() -> receive go -> exit(normal) end end),
    P ! go,
    R = receive
        {'EXIT', P, normal} -> ok;
        Other -> {unexpected, Other}
    after 1000 -> timeout
    end,
    process_flag(trap_exit, OldTrap),
    case R of
        ok -> ok;
        Err -> error({linked_normal_exit_trapping_delivers_message, Err})
    end.

%% Abnormal exit from linked process kills a non-trapping partner; observer
%% sees middleman die with the child abnormal reason.
linked_abnormal_exit_kills_nontrapping_partner() ->
    ok = drain_mailbox(),
    Self = self(),
    M = spawn(fun() ->
        receive
            {link_and_wait, Child} ->
                link(Child),
                Self ! {linked, self()},
                receive hold -> ok end
        end
    end),
    Ref = monitor(process, M),
    C = spawn(fun() ->
        receive go -> exit({crash, 123}) end
    end),
    M ! {link_and_wait, C},
    receive {linked, M} -> ok after 1000 -> error({linked_abnormal_exit_kills_nontrapping_partner, link_timeout}) end,
    C ! go,
    receive
        {'DOWN', Ref, process, M, {crash, 123}} -> ok;
        Other -> error({linked_abnormal_exit_kills_nontrapping_partner, Other})
    after 1000 -> error({linked_abnormal_exit_kills_nontrapping_partner, timeout})
    end.

%% demonitor before target exits suppresses the DOWN message.
demonitor_before_exit_suppresses_down() ->
    ok = drain_mailbox(),
    P = spawn(fun() -> receive go -> exit(normal) end end),
    Ref = monitor(process, P),
    true = demonitor(Ref, [flush]),
    P ! go,
    ok = wait_dead(P, 200),
    receive
        {'DOWN', Ref, process, P, _} ->
            error({demonitor_before_exit_suppresses_down, down_leaked})
    after 50 -> ok
    end.

%% Late process_flag(trap_exit, true) flip traps an exit from a process linked
%% while trap_exit was false.
late_trap_exit_flip_traps_linked_exit() ->
    ok = drain_mailbox(),
    OldTrap = process_flag(trap_exit, false),
    Child = spawn_link(fun() ->
        exit({late_crash, 42})
    end),
    process_flag(trap_exit, true),
    R = receive
        {'EXIT', Child, {late_crash, 42}} -> ok;
        Other -> {unexpected, Other}
    after 1000 -> timeout
    end,
    process_flag(trap_exit, OldTrap),
    case R of
        ok -> ok;
        Err -> error({late_trap_exit_flip_traps_linked_exit, Err})
    end.

%% Token passing around a cyclic ring of processes.
ring_send_receive() ->
    ok = drain_mailbox(),
    Self = self(),
    Starter = spawn(fun() ->
        receive
            {start, Procs, Hops} ->
                ring_loop(Procs, Self, Hops)
        end
    end),
    P3 = spawn(fun() -> ring_node(Starter) end),
    P2 = spawn(fun() -> ring_node(P3) end),
    P1 = spawn(fun() -> ring_node(P2) end),
    Starter ! {start, P1, 10},
    receive
        {ring_finished, 0} -> ok;
        Other -> error({ring_send_receive, Other})
    after 1000 -> error({ring_send_receive, timeout})
    end.

ring_node(Next) ->
    receive
        {hop, 0, Boss} ->
            Next ! {hop, 0, Boss},
            ok;
        {hop, N, Boss} ->
            Next ! {hop, N - 1, Boss},
            ring_node(Next)
    end.

ring_loop(_Next, Boss, 0) ->
    Boss ! {ring_finished, 0};
ring_loop(Next, Boss, Hops) ->
    Next ! {hop, Hops, Boss},
    receive
        {hop, 0, Boss} ->
            Boss ! {ring_finished, 0};
        {hop, Remaining, Boss} ->
            ring_loop(Next, Boss, Remaining)
    end.

%% gen_server ping-pong: simulated $gen_call request-reply with [alias | Ref]
%% alias-demonitor protocol across multiple sequential ping-pong rounds.
gen_server_ping_pong() ->
    ok = drain_mailbox(),
    Server = spawn(fun ServerLoop() ->
        receive
            {'$gen_call', {_To, [alias | Alias]}, ping} ->
                Alias ! {Alias, pong},
                ServerLoop();
            {'$gen_call', {_To, [alias | Alias]}, {ping, N}} ->
                Alias ! {Alias, {pong, N}},
                ServerLoop();
            stop -> ok
        end
    end),
    Call = fun(Req) ->
        Alias = monitor(process, Server, [{alias, reply_demonitor}]),
        Server ! {'$gen_call', {self(), [alias | Alias]}, Req},
        receive
            {Alias, Reply} -> Reply
        after 1000 -> error({gen_server_ping_pong, timeout, Req})
        end
    end,
    pong = Call(ping),
    {pong, 1} = Call({ping, 1}),
    {pong, 2} = Call({ping, 2}),
    {pong, 3} = Call({ping, 3}),
    Server ! stop,
    ok = wait_dead(Server, 200),
    receive
        {'DOWN', _, process, Server, _} -> error({gen_server_ping_pong, down_leaked})
    after 50 -> ok
    end,
    ok.

%% Alias reply mode auto-deactivates after first reply; DOWN-before-reply delivers DOWN;
%% demonitor withdraws alias.
alias_reply_demonitor_order() ->
    ok = drain_mailbox(),
    %% Leg A: reply_demonitor withdraws monitor upon reply; subsequent server exit emits no DOWN.
    Server1 = spawn(fun() ->
        receive {req, Alias} ->
            Alias ! {reply, ok},
            receive after 10 -> exit(normal) end
        end
    end),
    Alias1 = monitor(process, Server1, [{alias, reply_demonitor}]),
    Server1 ! {req, Alias1},
    receive
        {reply, ok} -> ok;
        Other1 -> error({alias_reply_demonitor_order, leg_a, Other1})
    after 1000 -> error({alias_reply_demonitor_order, leg_a_timeout})
    end,
    ok = wait_dead(Server1, 200),
    receive
        {'DOWN', Alias1, process, Server1, _} ->
            error({alias_reply_demonitor_order, down_after_reply_demonitor})
    after 50 -> ok
    end,

    %% Leg B: DOWN before reply: server crashes before replying -> caller sees DOWN.
    Server2 = spawn(fun() ->
        receive crash -> exit({server_crash, 99}) end
    end),
    Alias2 = monitor(process, Server2, [{alias, reply_demonitor}]),
    Server2 ! crash,
    receive
        {'DOWN', Alias2, process, Server2, {server_crash, 99}} -> ok;
        Other2 -> error({alias_reply_demonitor_order, leg_b, Other2})
    after 1000 -> error({alias_reply_demonitor_order, leg_b_timeout})
    end,

    %% Leg C: alias reply mode auto-deactivates after first message; second send is dropped.
    Alias3 = alias([reply]),
    Alias3 ! msg_first,
    Alias3 ! msg_second,
    receive
        msg_first -> ok;
        Other3 -> error({alias_reply_demonitor_order, leg_c, Other3})
    after 1000 -> error({alias_reply_demonitor_order, leg_c_timeout})
    end,
    receive
        msg_second -> error({alias_reply_demonitor_order, second_reply_alias_delivered})
    after 50 -> ok
    end,
    ok.

%% Zero, finite, and infinity receive timeout variants.
receive_timeout_variants() ->
    ok = drain_mailbox(),
    ZeroRes1 = receive _ -> error(unexpected) after 0 -> ok end,
    ok = ZeroRes1,

    Self = self(),
    Self ! zero_msg,
    ZeroRes2 = receive zero_msg -> ok after 0 -> error(timeout) end,
    ok = ZeroRes2,

    Self ! other_msg,
    ZeroRes3 = receive target_msg -> error(unexpected) after 0 -> ok end,
    ok = ZeroRes3,
    receive other_msg -> ok after 0 -> error(missing_message) end,

    FiniteRes1 = receive _ -> error(unexpected) after 10 -> ok end,
    ok = FiniteRes1,

    Self ! finite_msg,
    FiniteRes2 = receive finite_msg -> ok after 1000 -> error(timeout) end,
    ok = FiniteRes2,

    Self ! infinity_msg,
    InfRes = receive infinity_msg -> ok after infinity -> error(timeout) end,
    ok = InfRes,
    ok.

%% Selective receive save-pointer preserves skipped messages across signal-to-message conversion.
save_pointer_signal_conversion() ->
    ok = drain_mailbox(),
    Self = self(),
    Self ! junk1,
    Self ! junk2,
    P = spawn(fun() -> receive go -> exit(reason1) end end),
    Ref = monitor(process, P),
    P ! go,
    Down = receive {'DOWN', Ref, process, _, R} -> R after 1000 -> timeout end,
    reason1 = Down,
    J1 = receive junk1 -> ok after 0 -> missing end,
    J2 = receive junk2 -> ok after 0 -> missing end,
    ok = J1,
    ok = J2,

    OldTrap = process_flag(trap_exit, true),
    Self ! ordinary_a,
    L = spawn_link(fun() -> receive go -> exit(reason2) end end),
    L ! go,
    Exit = receive {'EXIT', L, R2} -> R2 after 1000 -> timeout end,
    reason2 = Exit,
    A = receive ordinary_a -> ok after 0 -> missing end,
    ok = A,
    process_flag(trap_exit, OldTrap),
    ok.

%% Priority flag transitions and higher-priority process execution precedence.
priority_ordering() ->
    ok = drain_mailbox(),
    Self = self(),
    normal = process_flag(priority, high),
    high = process_flag(priority, low),
    low = process_flag(priority, max),
    max = process_flag(priority, normal),

    P_Normal = spawn(fun() ->
        Self ! {ready, normal},
        receive go -> Self ! {finished, normal} end
    end),
    P_High = spawn(fun() ->
        process_flag(priority, high),
        Self ! {ready, high},
        receive go -> Self ! {finished, high} end
    end),
    receive {ready, normal} -> ok end,
    receive {ready, high} -> ok end,
    P_Normal ! go,
    P_High ! go,
    First = receive {finished, L1} -> L1 after 1000 -> error({priority_ordering, timeout_first}) end,
    Second = receive {finished, L2} -> L2 after 1000 -> error({priority_ordering, timeout_second}) end,
    case {First, Second} of
        {high, normal} -> ok;
        Other -> error({priority_ordering, Other})
    end.

%% Sequential trace token propagation across send/receive.
seq_trace_propagation() ->
    ok = drain_mailbox(),
    Self = self(),
    erlang:seq_trace(label, 42),
    erlang:seq_trace(send, true),
    erlang:seq_trace('receive', true),
    Worker = spawn(fun() ->
        receive
            {ping, From} ->
                {label, Label} = erlang:seq_trace_info(label),
                erlang:seq_trace(sequential_trace_token, []),
                From ! {pong, Label}
        end
    end),
    Worker ! {ping, Self},
    erlang:seq_trace(send, false),
    erlang:seq_trace('receive', false),
    erlang:seq_trace(sequential_trace_token, []),
    receive
        {pong, 42} -> ok;
        Other -> error({seq_trace_propagation, Other})
    after 1000 -> error({seq_trace_propagation, timeout})
    end.

%% --- helpers ---

wait_dead(_P, 0) -> error(still_alive);
wait_dead(P, N) ->
    case is_process_alive(P) of
        false -> ok;
        true -> receive after 1 -> ok end, wait_dead(P, N - 1)
    end.

%% Discard any stray messages left in the mailbox by a prior leg so an
%% order-sensitive `receive Any` does not cross-match them.
drain_mailbox() ->
    receive _ -> drain_mailbox() after 0 -> ok end.
