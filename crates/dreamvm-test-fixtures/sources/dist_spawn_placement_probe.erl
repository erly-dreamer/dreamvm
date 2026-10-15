-module(dist_spawn_placement_probe).
-export([child/2, relay/0, run/1]).

child(Parent, Tag) ->
    Home = erlang:system_info(scheduler_id),
    Binding = process_flag(scheduler, 0),
    Parent ! {entered, Tag, self(), group_leader(), Home, Binding},
    receive {finish, Reason} -> exit(Reason) end.

relay() ->
    process_flag(trap_exit, true),
    receive
        {spawn_placement, Controller, Target, Tag, Options} ->
            Ref = spawn_request(Target, ?MODULE, child, [self(), Tag], Options),
            receive
                {spawn_reply, Ref, ok, Child} ->
                    Controller ! {placement_reply, Tag, Child, group_leader()},
                    relay_child(Controller, Tag, Ref, Child);
                {spawn_reply, Ref, error, Reason} ->
                    Controller ! {placement_error, Tag, Reason}
            after 5000 -> error({missing_spawn_reply, Tag})
            end,
            relay()
    end.

relay_child(Controller, Tag, Ref, Child) ->
    receive
        {entered, Tag, Child, Leader, Home, Binding} ->
            Controller ! {placement_entered, Tag, Child, Leader, Home, Binding}
    after 5000 -> error({missing_child_entry, Tag})
    end,
    receive
        {finish_placement, Tag} -> Child ! {finish, Tag}
    after 5000 -> error({missing_child_release, Tag})
    end,
    await_terminal(Ref, Child, Tag, false, false),
    Controller ! {placement_retired, Tag, Child}.

await_terminal(_, _, _, true, true) -> ok;
await_terminal(Ref, Child, Reason, Down, Linked) ->
    receive
        {'DOWN', Ref, process, Child, Reason} ->
            await_terminal(Ref, Child, Reason, true, Linked);
        {'EXIT', Child, Reason} ->
            await_terminal(Ref, Child, Reason, Down, true)
    after 5000 -> error({missing_original_terminal, Reason, Down, Linked})
    end.

run(Peer) ->
    2 = erlang:system_info(schedulers),
    {Child, Leader} = start(Peer, online, [link, monitor, {scheduler, 2}]),
    entered(online, Child, Leader, 2, 2),
    finish(Peer, online, Child),
    lists:foreach(fun(Value) ->
        {relay, Peer} ! {spawn_placement, self(), node(), invalid, [{scheduler, Value}]},
        receive {placement_error, invalid, badopt} -> ok
        after 5000 -> error({invalid_target_not_refused, Value}) end
    end, [-1, 1.0, 3]),
    {Unbound, Leader} = start(Peer, unbound, [link, monitor, {scheduler, 0}]),
    receive
        {placement_entered, unbound, Unbound, Leader, Home, 0} when Home >= 1, Home =< 2 -> ok
    after 5000 -> error(unbound_child_did_not_enter) end,
    finish(Peer, unbound, Unbound),
    2 = erlang:system_flag(schedulers_online, 1),
    try
        {Parked, Leader} = start(Peer, offline, [link, monitor, {scheduler, 2}]),
        {reductions, 0} = process_info(Parked, reductions),
        receive {placement_entered, offline, _, _, _, _} -> error(executed_offline)
        after 0 -> ok end,
        1 = erlang:system_flag(schedulers_online, 2),
        entered(offline, Parked, Leader, 2, 2),
        finish(Peer, offline, Parked)
    after
        erlang:system_flag(schedulers_online, 2)
    end,
    true = lists:member(Peer, nodes()),
    true.

start(Peer, Tag, Options) ->
    {relay, Peer} ! {spawn_placement, self(), node(), Tag, Options},
    receive
        {placement_reply, Tag, Child, Leader} -> {Child, Leader};
        {placement_error, Tag, Reason} -> error({spawn_refused, Tag, Reason})
    after 5000 -> error({missing_reply_before_execution, Tag}) end.

entered(Tag, Child, Leader, Home, Binding) ->
    receive
        {placement_entered, Tag, Child, Leader, Home, Binding} -> ok;
        {placement_entered, Tag, Child, _, ActualHome, ActualBinding} ->
            error({wrong_placement, Tag, ActualHome, ActualBinding})
    after 5000 -> error({missing_entry, Tag}) end.

finish(Peer, Tag, Child) ->
    {relay, Peer} ! {finish_placement, Tag},
    receive {placement_retired, Tag, Child} -> ok
    after 5000 -> error({missing_retirement, Tag}) end.
