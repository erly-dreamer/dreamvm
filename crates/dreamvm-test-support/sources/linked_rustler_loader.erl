-module(linked_rustler_loader).
-export([load/1, generation/1, resource_generation/1, resource_release/0, caller_death/1, load_rollback/2]).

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

caller_death(Bytes) ->
    Receiver = self(),
    Id = 99,
    {Owner, OwnerMonitor} = spawn_monitor(fun() ->
        linked_rustler_probe:held_owner(Receiver, Id)
    end),
    {Caller, BinaryOwner} = receive
        {held_ready, Id, Owner, C, B} -> {C, B}
    after 5000 -> error(held_owner_not_ready)
    end,
    CallerMonitor = monitor(process, Caller),
    BinaryMonitor = monitor(process, BinaryOwner),
    try
        receive {linked_held_entered, Id, Caller} -> ok
        after 5000 -> error(dirty_body_not_admitted) end,
        true = load(Bytes),
        true = try linked_rustler_probe:held_body_state(not_a_resource) of _ -> false
               catch error:nif_not_loaded -> true end,
        true = exit(Caller, kill),
        ok = await_dirty_caller_closing(Caller, erlang:monotonic_time(millisecond) + 5000),
        Owner ! inspect,
        receive {held_waiting, Id, {1, 0}} -> ok
        after 5000 -> error(dirty_body_did_not_remain_admitted) end,
        receive {linked_held_closed, Id, _, _} -> error(resource_retired_before_body)
        after 0 -> ok end,
        Owner ! release_body,
        receive {held_finished, Id, {1, 1}} -> ok
        after 5000 -> error(original_dirty_body_not_finished) end,
        receive {'DOWN', CallerMonitor, process, Caller, killed} -> ok
        after 5000 -> error(original_dirty_caller_not_killed) end,
        Owner ! release_owner,
        receive {'DOWN', OwnerMonitor, process, Owner, normal} -> ok
        after 5000 -> error(original_resource_owner_not_finished) end,
        BinaryOwner ! inspect,
        receive {held_binary_retained, Id, BinaryOwner} -> ok
        after 5000 -> error(old_generation_binary_lost) end,
        receive {linked_held_closed, Id, _, _} -> error(resource_retired_before_binary)
        after 0 -> ok end,
        BinaryOwner ! release,
        receive {'DOWN', BinaryMonitor, process, BinaryOwner, normal} -> ok
        after 5000 -> error(binary_owner_not_finished) end,
        receive {linked_held_closed, Id, 1, 1} -> ok
        after 5000 -> error(resource_final_owner_not_retired) end,
        receive
            {unexpected_held_return, Id, _} -> error(killed_caller_resumed);
            {linked_held_closed, Id, _, _} -> error(duplicate_resource_terminal);
            {'DOWN', CallerMonitor, process, Caller, _} -> error(duplicate_caller_terminal)
        after 0 -> true end
    after
        %% Release the original gate even when an oracle assertion fails.
        Owner ! inspect,
        Owner ! release_body,
        Owner ! release_owner,
        BinaryOwner ! release
    end.

await_dirty_caller_closing(Caller, Deadline) ->
    case process_info(Caller, status) of
        undefined -> ok;
        {status, exiting} -> ok;
        _ ->
            true = erlang:monotonic_time(millisecond) < Deadline,
            receive after 1 -> await_dirty_caller_closing(Caller, Deadline) end
    end.


load_rollback(Bytes, FallbackBytes) ->
    Key = {linked_rustler_probe, load_info},
    Me = self(),
    Marker = make_ref(),
    put(linked_load_marker, Marker),
    Me ! {linked_load_unread, Marker},
    true = load(FallbackBytes),
    try
        lists:foreach(fun(Mode) ->
            persistent_term:put(Key, {Mode, Me}),
            {error, on_load_failure} = code:load_binary(
                linked_rustler_probe, "linked_rustler_probe.beam", list_to_binary(Bytes)),
            receive {linked_load_entered, Mode} -> ok
            after 5000 -> error(load_callback_not_entered) end,
            %% A failed candidate must not replace the committed BEAM fallback.
            true = try linked_rustler_probe:increment(not_an_integer) of _ -> false
                   catch error:nif_not_loaded -> true end,
            true = try linked_rustler_probe:held_body_state(not_a_resource) of _ -> false
                   catch error:nif_not_loaded -> true end
        end, [1, 2]),
        persistent_term:put(Key, {0, Me}),
        true = load(Bytes),
        receive {linked_load_entered, 0} -> ok
        after 5000 -> error(valid_load_callback_not_entered) end,
        42 = linked_rustler_probe:increment(41),
        Resource = linked_rustler_probe:new_counter(73),
        73 = linked_rustler_probe:read_counter(Resource),
        Resource = linked_rustler_probe:echo_counter(Resource),
        Me = self(),
        Marker = get(linked_load_marker),
        receive {linked_load_unread, Marker} -> ok
        after 0 -> error(load_callback_consumed_original_mail) end,
        receive {linked_load_entered, _} -> error(duplicate_load_callback)
        after 0 -> true end
    after
        %% Cleanup, not restoration: the keys only ever hold values this call
        %% wrote, so erase (not restore) is the correct rollback.
        persistent_term:erase(Key),
        erase(linked_load_marker)
    end.
