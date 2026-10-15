-module(linked_rustler_loader).
-export([load/1, generation/1, resource_generation/1, resource_release/0]).

load(Bytes) ->
    Loaded = code:load_binary(
        linked_rustler_probe, "linked_rustler_probe.beam", list_to_binary(Bytes)),
    {module, linked_rustler_probe} = Loaded,
    true.

generation(Bytes) ->
    Retained = linked_rustler_probe:retained(),
    true = load(Bytes),
    {42, nif_not_loaded} = Retained(),
    true.

resource_generation(Bytes) ->
    Receiver = self(),
    {Holder, HolderMonitor} = spawn_monitor(fun() ->
        linked_rustler_probe:monitor_holder(Receiver, 77)
    end),
    Target = receive
        {resource_ready, Holder, Pid} -> Pid
    after 5000 -> erlang:error(resource_holder_not_ready)
    end,
    true = load(Bytes),
    Target ! stop,
    Tags = [receive
        {linked_resource_down, 77, Target, Tag, true} -> Tag
    after 5000 -> erlang:error(resource_down_missing)
    end || _ <- [1, 2]],
    [10, 30] = lists:sort(Tags),
    Holder ! inspect,
    receive
        {resource_inspected, Holder} -> ok
    after 5000 -> erlang:error(resource_old_generation_lost)
    end,
    Holder ! release,
    receive
        {linked_resource_closed, 77, 2, true} -> ok
    after 5000 -> erlang:error(resource_final_owner_not_released)
    end,
    receive
        {'DOWN', HolderMonitor, process, Holder, normal} -> ok
    after 5000 -> erlang:error(resource_holder_not_finished)
    end,
    receive
        {linked_resource_down, 77, _, _, _} -> erlang:error(resource_duplicate_down);
        {linked_resource_closed, 77, _, _} -> erlang:error(resource_duplicate_destructor)
    after 0 -> true
    end.

resource_release() ->
    Receiver = self(),
    {Holder, HolderMonitor} = spawn_monitor(fun() ->
        linked_rustler_probe:monitor_holder(Receiver, 88)
    end),
    Target = receive
        {resource_ready, Holder, Pid} -> Pid
    after 5000 -> erlang:error(resource_holder_not_ready)
    end,
    TargetMonitor = erlang:monitor(process, Target),
    Holder ! release,
    receive
        {linked_resource_closed, 88, 0, true} -> ok
    after 5000 -> erlang:error(resource_final_owner_not_released)
    end,
    receive
        {'DOWN', HolderMonitor, process, Holder, normal} -> ok
    after 5000 -> erlang:error(resource_holder_not_finished)
    end,
    Target ! stop,
    receive
        {'DOWN', TargetMonitor, process, Target, normal} -> ok
    after 5000 -> erlang:error(resource_target_not_finished)
    end,
    receive
        {linked_resource_down, 88, _, _, _} -> erlang:error(resource_dead_owner_down);
        {linked_resource_closed, 88, _, _} -> erlang:error(resource_duplicate_destructor)
    after 0 -> true
    end.
