-module(node_eval_probe).
-export([add/2, pair/2, boom/0, stuck/0, shutdown_master/0,
         off_heap_after_unread_self_send/0,
         atom_limit/0, scheduler_info/0, scheduler_mask/2,
         park_scheduler_workers/2, internal_walltime_values/0,
         host_capabilities/0, binary_list/0, vm_information_defaults/0,
         accounting_statistics/0, accounting_statistics/1]).

add(A, B) ->
    A + B.

pair(A, B) ->
    {A, B}.

%% Keep one spanless on-heap self-message unread when the final flag change
%% asks the ordered system task to copy it into an off-heap fragment. Four
%% occurrences of the shared list make that copy exceed the original tail.
off_heap_after_unread_self_send() ->
    process_flag(message_queue_data, on_heap),
    Big = large_list(2048, []),
    self() ! {Big, Big, Big, Big},
    process_flag(message_queue_data, off_heap).

large_list(0, Acc) -> Acc;
large_list(N, Acc) -> large_list(N - 1, [N | Acc]).

binary_list() ->
    [<<"red">>, <<"dwarf">>].

accounting_statistics(GroupLeader) ->
    true = group_leader(GroupLeader, self()),
    accounting_statistics().

accounting_statistics() ->
    {WallBefore, _} = erlang:statistics(wall_clock),
    {RedsBefore, _} = erlang:statistics(reductions),
    {WallAfter, WallDelta} = erlang:statistics(wall_clock),
    {RedsAfter, RedsDelta} = erlang:statistics(reductions),
    true = WallAfter >= WallBefore andalso WallDelta =:= WallAfter - WallBefore,
    true = RedsAfter >= RedsBefore andalso RedsDelta =:= RedsAfter - RedsBefore,
    {CollectionsBefore, WordsBefore, 0} = erlang:statistics(garbage_collection),
    true = erts_internal:garbage_collect(major),
    {CollectionsAfter, WordsAfter, 0} = erlang:statistics(garbage_collection),
    {{input, InBefore}, {output, OutBefore}} = erlang:statistics(io),
    Port = open_port({spawn_executable, "/bin/cat"}, [binary]),
    true = port_command(Port, <<"accounting">>),
    receive {Port, {data, <<"accounting">>}} -> ok end,
    {{input, InAfter}, {output, OutAfter}} = erlang:statistics(io),
    true = port_close(Port),
    ok = io:put_chars("terminal-accounting-probe\n"),
    {{input, _}, {output, OutTerminal}} = erlang:statistics(io),
    CollectionsAfter > CollectionsBefore andalso WordsAfter >= WordsBefore
        andalso InBefore >= 0 andalso InAfter >= InBefore + 10
        andalso OutAfter >= OutBefore + 10
        andalso OutTerminal =:= OutAfter.

vm_information_defaults() ->
    Processes = erlang:system_info(process_count),
    AtomCount = erlang:system_info(atom_count),
    Schedulers = erlang:system_info(schedulers),
    Online = erlang:system_info(schedulers_online),
    Dirty = erlang:system_info(dirty_cpu_schedulers),
    DirtyOnline = erlang:system_info(dirty_cpu_schedulers_online),
    [{max_heap_size, Max}, {min_bin_vheap_size, Bin},
     {min_heap_size, Min}, {fullsweep_after, Sweep}] =
        erlang:system_info(garbage_collection),
    Previous = erlang:system_flag(fullsweep_after, 149),
    try
        [Processes > 0 andalso erlang:system_info(process_limit) >= Processes,
         AtomCount > 0 andalso erlang:system_info(atom_limit) >= AtomCount,
         Schedulers >= Online andalso Online > 0,
         Dirty >= DirtyOnline andalso DirtyOnline > 0,
         erlang:system_info(run_queues) =:= Schedulers,
         erlang:system_info(min_heap_size) =:= {min_heap_size, Min},
         erlang:system_info(min_bin_vheap_size) =:= {min_bin_vheap_size, Bin},
         erlang:map_get(size, erlang:system_info(max_heap_size)) =:= Max,
         Previous =:= Sweep,
         erlang:system_info(fullsweep_after) =:= {fullsweep_after, 149},
         erlang:system_info(garbage_collection) =:=
             [{max_heap_size, Max}, {min_bin_vheap_size, Bin},
              {min_heap_size, Min}, {fullsweep_after, 149}]]
    after
        erlang:system_flag(fullsweep_after, Previous)
    end.

boom() ->
    erlang:error(byebye).

stuck() ->
    receive
    after infinity ->
        ok
    end.

shutdown_master() ->
    process_flag(trap_exit, true),
    receive
        {'EXIT', _From, shutdown} -> shutdown_received
    end.

atom_limit() ->
    erlang:system_info(atom_limit).

%% Public-embedding topology probe. The children remain runnable long enough
%% to exercise repeated admission-owner slices, then report the scheduler that
%% completed them. The mask is independent of arrival order and does not rely
%% on stdlib modules in a minimal runtime bundle.
scheduler_info() ->
    {erlang:system_info(schedulers), erlang:system_info(schedulers_online)}.

scheduler_mask(Count, Reductions) when Count > 0, Reductions >= 0 ->
    Parent = self(),
    spawn_scheduler_workers(Count, Reductions, Parent),
    collect_scheduler_mask(Count, 0).

park_scheduler_workers(Count, Reductions) when Count > 0, Reductions >= 0 ->
    Parent = self(),
    spawn_parked_workers(Count, Reductions, Parent),
    collect_scheduler_mask(Count, 0).

spawn_parked_workers(0, _Reductions, _Parent) ->
    ok;
spawn_parked_workers(Count, Reductions, Parent) ->
    spawn(fun() ->
        spin(Reductions),
        Parent ! {scheduler, erlang:system_info(scheduler_id)},
        receive after infinity -> ok end
    end),
    spawn_parked_workers(Count - 1, Reductions, Parent).

spawn_scheduler_workers(0, _Reductions, _Parent) ->
    ok;
spawn_scheduler_workers(Count, Reductions, Parent) ->
    spawn(fun() ->
        spin(Reductions),
        Parent ! {scheduler, erlang:system_info(scheduler_id)}
    end),
    spawn_scheduler_workers(Count - 1, Reductions, Parent).

collect_scheduler_mask(0, Mask) ->
    Mask;
collect_scheduler_mask(Count, Mask) ->
    receive
        {scheduler, Id} ->
            collect_scheduler_mask(Count - 1, Mask bor (1 bsl (Id - 1)))
    end.

spin(0) ->
    ok;
spin(Count) ->
    spin(Count - 1).

%% The internal primitive treats every value except true as disabling.
internal_walltime_values() ->
    _ = erts_internal:scheduler_wall_time(false),
    [erts_internal:scheduler_wall_time(false),
     erts_internal:scheduler_wall_time(true),
     erts_internal:scheduler_wall_time(123),
     erts_internal:scheduler_wall_time(false)].

%% Host observations use runtime facts, so compare their semantic contracts.
host_capabilities() ->
    Configured = erlang:system_info(logical_processors),
    Available = erlang:system_info(logical_processors_available),
    Online = erlang:system_info(logical_processors_online),
    {Family, Os} = erlang:system_info(os_type),
    {Major, Minor, Release} = erlang:system_info(os_version),
    Endian = erlang:system_info(endian),
    {Compiler, _Version} = erlang:system_info(c_compiler_used),
    [is_integer(Configured) andalso Configured > 0,
     is_integer(Available) andalso Available > 0,
     is_integer(Online) andalso Online > 0,
     is_atom(Family) andalso is_atom(Os),
     is_integer(Major) andalso is_integer(Minor) andalso is_integer(Release),
     Endian =:= little orelse Endian =:= big,
     is_atom(Compiler),
     is_list(erlang:system_info(system_architecture)),
     erlang:system_info(heap_type) =:= private,
     is_atom(erlang:system_info(dynamic_trace)),
     is_boolean(erlang:system_info(dynamic_trace_probes))].
