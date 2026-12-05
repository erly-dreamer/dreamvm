%% Reconstruct the recorded process-owned live-data and discarded-allocation
%% cases independently of the existing mailbox-accounting fixture. A list has
%% two heap words per cons cell. Build the retained list before enabling the
%% limit so the explicit remote collection runs with live retained data.
%%
%% OTP authority: erl_gc.c::major_collection includes allocated unused space
%% and the prospective young block; minor_collection includes the potential
%% old block and prospective young block before copying or reclaiming garbage.
-module(max_heap_size_policy_probe).
-export([live/0, churn/0, retain/1, churn_loop/1,
         sequence_boundaries/0, boundary_churn_loop/2,
         integer_identity/0, rebuild_integer/1, shared_map_binary_age/0,
         copied_map_aliases/0, persistent_map_binary_origin/0, remote_kill_phase/0,
         persistent_mutation_origins/0, persistent_snapshot_binary_origin/0,
         persistent_retained_value_origin/0, running_kill_phase/0,
         running_minor_kill_phase/0, running_minor_fallback_phase/0,
         heap_reservation_boundaries/0, heap_reservation_target/2,
         message_fit_boundaries/0, message_fit_target/2,
         heap_reservation_edges/0, message_fit_send_first_boundaries/0,
         message_fit_strict_boundaries/0, message_fit_strict_target/2,
         introspection_reply_limit/0, introspection_reply_target/1,
         cold_message_edges/0, cold_message_edges_raw/0, cold_message_target/2,
         cold_port_monitor_reason/0,
         float_message_edges/0, float_message_edges_raw/0,
         float_port_monitor_reason/0,
         identity_message_edges_raw/0, identity_immediate_roundtrips/0,
         identity_roundtrip_target/2, identity_independent_immediates/0, persistent_literal_release/0,
         persistent_literal_copy_origins/0, persistent_qualified_binary_origins/0,
         persistent_unread_release/0, persistent_unread_target/2,
         persistent_unread_bare_release/0, persistent_unread_bare_target/1,
         persistent_release_dependency_target/2,
         persistent_unread_nested_release/0, persistent_unread_nested_target/2,
         persistent_map_head_origins/0, persistent_map_version_release/0,
         shared_map_unread_accounting/0, magic_backing_limits/0,
         magic_recovery_limits/0, shared_map_magic_accounting/0, magic_unread_carrier/0,
         magic_birth_and_recovery_credit/0]).

live() ->
    [{Words, live_probe(Words)} || Words <- [1000, 3000, 4000, 6000, 8000]].

live_probe(Words) ->
    Parent = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        Data = lists:seq(1, Words div 2),
        process_flag(max_heap_size,
                     #{size => 8192, kill => true, error_logger => false}),
        Parent ! {ready, self()},
        retain(Data)
    end),
    receive
        {ready, Pid} ->
            Collected = erlang:garbage_collect(Pid),
            {Collected, verdict(Pid, Ref)};
        {'DOWN', Ref, process, Pid, Reason} -> {before_ready, Reason}
    after 5000 -> error(live_ready_timeout)
    end.

retain(Data) ->
    receive
        inspect -> {length(Data), hd(Data), lists:last(Data)}
    end.

churn() ->
    [{Iterations, churn_probe(Iterations)} || Iterations <- [1, 10, 100, 1000]].

churn_probe(Iterations) ->
    {Pid, Ref} = spawn_opt(?MODULE, churn_loop, [Iterations],
        [monitor,
         {max_heap_size, #{size => 4096, kill => true, error_logger => false}}]),
    receive
        {'DOWN', Ref, process, Pid, Reason} -> Reason
    after 5000 -> error(churn_timeout)
    end.

churn_loop(0) -> ok;
churn_loop(Count) ->
    _ = lists:seq(1, 300),
    churn_loop(Count - 1).

%% Canonical Small admission crosses 2^59. Keep the historical 2^60 payload
%% edge as a separate boxed control beside an integer boxed at both edges.
%% Each actual sequence crosses its named boundary or contains only the
%% boxed value's successors.
sequence_boundaries() ->
    [{Name, Iterations, boundary_churn_probe(Start, Iterations)} ||
        {Name, Start} <- [{otp_edge, (1 bsl 59) - 150},
                         {resident_edge, (1 bsl 60) - 150},
                         {boxed, 1 bsl 80}],
        Iterations <- [1, 10, 100]].

boundary_churn_probe(Start, Iterations) ->
    {Pid, Ref} = spawn_opt(?MODULE, boundary_churn_loop, [Iterations, Start],
        [monitor,
         {max_heap_size, #{size => 4096, kill => true, error_logger => false}}]),
    receive
        {'DOWN', Ref, process, Pid, Reason} -> Reason
    after 5000 -> error(boundary_churn_timeout)
    end.

boundary_churn_loop(0, _) -> ok;
boundary_churn_loop(Count, Start) ->
    _ = lists:seq(Start, Start + 299),
    boundary_churn_loop(Count - 1, Start).

%% Separate runtime conversions preserve actual boxed-object identity. Value
%% equality and self-identity are controls for the same/2 observation.
integer_identity() ->
    [integer_identity_probe(Value) ||
        Value <- [(1 bsl 59) - 1, 1 bsl 59, (1 bsl 60) - 1,
                  1 bsl 60, 1 bsl 80]].

integer_identity_probe(Value) ->
    Binary = integer_to_binary(Value),
    A = rebuild_integer(Binary),
    B = rebuild_integer(Binary),
    {Value, A =:= B, erts_debug:same(A, A), erts_debug:same(A, B)}.

rebuild_integer(Binary) -> binary_to_integer(Binary).

verdict(Pid, Ref) ->
    case is_process_alive(Pid) of
        true ->
            exit(Pid, kill),
            receive
                {'DOWN', Ref, process, Pid, killed} -> alive
            after 5000 -> error(cleanup_timeout)
            end;
        false ->
            receive
                {'DOWN', Ref, process, Pid, Reason} -> Reason
            after 5000 -> error(down_timeout)
            end
    end.

%% Sending a literal-backed map with a runtime binary exercises the retained
%% Store import. A later immediate-key update must preserve the original
%% binary shell, independently of the new map header's allocation age.
shared_map_binary_age() ->
    Parent = self(),
    {Pid, Ref} = spawn_opt(fun() -> map_age_receive(Parent) end,
                          [monitor, {min_heap_size, 10000}]),
    Map = maps:put(0, binary:copy(<<7>>, 1024), map_age_base()),
    Pid ! {initial, Map},
    receive
        {map_ready, Pid} -> ok
    after 5000 -> error(map_age_ready_timeout)
    end,
    true = erlang:garbage_collect(Pid, [{type, major}]),
    Full = map_binary_usage(Pid),
    true = erlang:garbage_collect(Pid, [{type, minor}]),
    Promoted = map_binary_usage(Pid),
    Pid ! overlay,
    receive
        {overlay_ready, Pid} -> ok
    after 5000 -> error(map_age_overlay_timeout)
    end,
    Overlay = map_binary_usage(Pid),
    true = erlang:garbage_collect(Pid, [{type, minor}]),
    Retained = map_binary_usage(Pid),
    Pid ! identity,
    Identity = receive
        {map_identity, Pid, Report} -> Report
    after 5000 -> error(map_age_identity_timeout)
    end,
    alive = verdict(Pid, Ref),
    {Full, Promoted, Overlay, Retained, Identity}.

map_binary_usage(Pid) ->
    {garbage_collection_info, Info} =
        process_info(Pid, garbage_collection_info),
    {proplists:get_value(bin_vheap_size, Info),
     proplists:get_value(bin_old_vheap_size, Info)}.

map_age_receive(Parent) ->
    receive
        {initial, Map} ->
            Parent ! {map_ready, self()},
            map_age_original(Parent, Map)
    after 5000 -> error(map_age_initial_timeout)
    end.

map_age_original(Parent, Map) ->
    receive
        overlay ->
            Updated = maps:put(100, true, Map),
            Parent ! {overlay_ready, self()},
            map_age_updated(Parent, Map, Updated)
    after 5000 -> error(map_age_update_timeout)
    end.

map_age_updated(Parent, Map, Updated) ->
    receive
        identity ->
            OriginalBinary = maps:get(0, Map),
            UpdatedBinary = maps:get(0, Updated),
            Report = {erts_debug:same(OriginalBinary, UpdatedBinary),
                      OriginalBinary =:= UpdatedBinary,
                      byte_size(OriginalBinary), map_size(Map),
                      map_size(Updated)},
            Parent ! {map_identity, self(), Report},
            receive stop -> {Map, Updated} end
    after 5000 -> error(map_age_inspect_timeout)
    end.

map_age_base() ->
    #{0 => false, 1 => 1, 2 => 2, 3 => 3, 4 => 4, 5 => 5,
      6 => 6, 7 => 7, 8 => 8, 9 => 9, 10 => 10, 11 => 11,
      12 => 12, 13 => 13, 14 => 14, 15 => 15, 16 => 16,
      17 => 17, 18 => 18, 19 => 19, 20 => 20, 21 => 21,
      22 => 22, 23 => 23, 24 => 24, 25 => 25, 26 => 26,
      27 => 27, 28 => 28, 29 => 29, 30 => 30, 31 => 31,
      32 => 32, 33 => 33, 34 => 34, 35 => 35, 36 => 36,
      37 => 37, 38 => 38, 39 => 39}.

%% A local send copies these binary shells apart. Preserve that source-copy
%% distinction while reusing each received shell across later local updates.
copied_map_aliases() ->
    Binary = binary:copy(<<7>>, 1024),
    First = maps:put(0, Binary, map_age_base()),
    Second = maps:put(100, true, First),
    Source = map_alias_report(First, Second, Binary),
    Parent = self(),
    {Pid, Ref} = spawn_opt(fun() ->
        receive
            {maps, A, B, Outer} ->
                Parent ! {aliases, self(), map_alias_report(A, B, Outer)},
                receive stop -> {A, B, Outer} end
        after 5000 -> error(alias_message_timeout)
        end
    end, [monitor, {min_heap_size, 10000}]),
    Pid ! {maps, First, Second, Binary},
    Copied = receive
        {aliases, Pid, Report} -> Report
    after 5000 -> error(alias_report_timeout)
    end,
    alive = verdict(Pid, Ref),
    {Source, Copied}.

map_alias_report(First, Second, Outer) ->
    A = maps:get(0, First),
    B = maps:get(0, Second),
    {erts_debug:same(A, B), erts_debug:same(A, Outer),
     erts_debug:same(B, Outer), A =:= B, A =:= Outer}.

%% A table lookup borrows its original immutable value. Sample the fresh
%% child's binary usage before nested lookups can create any new result.
persistent_map_binary_origin() ->
    Key = {?MODULE, persistent_map_binary_origin},
    Binary = binary:copy(<<7>>, 1024),
    Map = maps:put(bin, Binary,
                   maps:from_list([{I, I} || I <- lists:seq(1, 40)])),
    ok = persistent_term:put(Key, Map),
    Parent = self(),
    {Pid, Ref} = spawn_opt(fun() ->
        First = persistent_term:get(Key),
        Second = persistent_term:get(Key),
        Parent ! {global_ready, self()},
        receive
            identity ->
                A = maps:get(bin, First),
                B = maps:get(bin, Second),
                Report = {erts_debug:same(First, Second),
                          erts_debug:same(A, B), A =:= B,
                          byte_size(A), map_size(First)},
                Parent ! {global_identity, self(), Report},
                receive stop -> {First, Second} end
        after 5000 -> error(global_inspect_timeout)
        end
    end, [monitor, {min_heap_size, 10000}]),
    receive
        {global_ready, Pid} -> ok
    after 5000 -> error(global_ready_timeout)
    end,
    Usage = map_binary_usage(Pid),
    Pid ! identity,
    Report = receive
        {global_identity, Pid, Value} -> Value
    after 5000 -> error(global_identity_timeout)
    end,
    Pid ! stop,
    receive
        {'DOWN', Ref, process, Pid, normal} -> ok
    after 5000 -> error(global_down_timeout)
    end,
    true = persistent_term:erase(Key),
    {Report, Usage}.

%% OTP erl_gc.c rejects max-heap admission before allocating the Full
%% replacement. The system task still replies true, without a completed GC.
remote_kill_phase() ->
    process_flag(min_heap_size, 100000),
    true = erlang:garbage_collect(),
    Parent = self(),
    Tracer = spawn_opt(fun() -> collect_kill_events([]) end,
                       [{min_heap_size, 10000}]),
    {Pid, Monitor} = spawn_monitor(fun() ->
        Data = lists:seq(1, 1500),
        process_flag(max_heap_size,
                     #{size => 8192, kill => true, error_logger => false}),
        Parent ! {ready, self()},
        retain(Data)
    end),
    receive
        {ready, Pid} -> ok;
        {'DOWN', Monitor, process, Pid, ExitReason} -> error({ready_exit, ExitReason})
    after 5000 -> error(ready_timeout) end,
    1 = erlang:trace(Pid, true, [garbage_collection, {tracer, Tracer}]),
    Before = erlang:statistics(garbage_collection),
    Reply = erlang:garbage_collect(Pid),
    Reason = receive {'DOWN', Monitor, process, Pid, R} -> R
             after 5000 -> error(down_timeout) end,
    Barrier = erlang:trace_delivered(Pid),
    receive {trace_delivered, Pid, Barrier} -> ok
    after 5000 -> error(barrier_timeout) end,
    After = erlang:statistics(garbage_collection),
    Tracer ! {finish, Parent},
    Events = receive {events, Tracer, E} -> E
             after 5000 -> error(tracer_timeout) end,
    {Reply, Reason, Before =:= After, kill_event_shape(Pid, Events)}.

collect_kill_events(Acc) ->
    receive
        {finish, Parent} -> Parent ! {events, self(), lists:reverse(Acc)};
        Event -> collect_kill_events([Event | Acc])
    end.

kill_event_shape(Pid, [{trace, Pid, gc_major_start, Start},
                      {trace, Pid, gc_max_heap_size, Max}]) ->
    [{wordsize, 0} | Info] = Start,
    Keys = [old_heap_block_size, heap_block_size, mbuf_size, recent_size,
            stack_size, old_heap_size, heap_size, bin_vheap_size,
            bin_vheap_block_size, bin_old_vheap_size, bin_old_vheap_block_size],
    Keys = [Key || {Key, _} <- Info],
    Keys = [Key || {Key, _} <- Max],
    true = lists:all(fun({_, N}) -> is_integer(N) andalso N >= 0 end,
                     Info ++ Max),
    %% Only the prospective replacement adds to the original block facts.
    Same = fun({heap_block_size, _}) -> false; (_) -> true end,
    true = lists:filter(Same, Info) =:= lists:filter(Same, Max),
    {heap_block_size, Prior} = lists:keyfind(heap_block_size, 1, Info),
    {heap_block_size, Prospective} = lists:keyfind(heap_block_size, 1, Max),
    true = Prospective > Prior,
    [gc_major_start, gc_max_heap_size];
kill_event_shape(_, Other) -> {unexpected_events, Other}.

%% get/0 copies the association list, pair and key graph, but its values
%% remain the same table-owned objects across independent snapshots.
persistent_snapshot_binary_origin() ->
    Key = {?MODULE, snapshot_key, binary:copy(<<9>>, 1024)},
    Binary = binary:copy(<<7>>, 1024),
    Map = maps:put(bin, Binary,
                   maps:from_list([{I, I} || I <- lists:seq(1, 40)])),
    ok = persistent_term:put(Key, Map),
    Parent = self(),
    {Pid, Ref} = spawn_opt(fun() ->
        First = persistent_term:get(),
        Second = persistent_term:get(),
        PairA = persistent_snapshot_pair(First),
        PairB = persistent_snapshot_pair(Second),
        {KeyA = {_, _, KeyBinaryA}, ValueA} = PairA,
        {KeyB = {_, _, KeyBinaryB}, ValueB} = PairB,
        ValueBinaryA = maps:get(bin, ValueA),
        ValueBinaryB = maps:get(bin, ValueB),
        Identities = {erts_debug:same(First, Second),
                      erts_debug:same(PairA, PairB),
                      erts_debug:same(KeyA, KeyB),
                      erts_debug:same(KeyBinaryA, KeyBinaryB),
                      erts_debug:same(ValueA, ValueB),
                      erts_debug:same(ValueBinaryA, ValueBinaryB)},
        Complete = KeyBinaryA =:= binary:copy(<<9>>, 1024)
            andalso KeyBinaryA =:= KeyBinaryB
            andalso ValueBinaryA =:= binary:copy(<<7>>, 1024)
            andalso ValueBinaryA =:= ValueBinaryB
            andalso ValueA =:= ValueB,
        Parent ! {snapshot_identity, self(),
                  {Identities, Complete, byte_size(KeyBinaryA),
                   byte_size(ValueBinaryA), map_size(ValueA), map_size(ValueB)}},
        receive stop -> {First, Second} end
    end, [monitor, {min_heap_size, 10000}]),
    Report = receive
        {snapshot_identity, Pid, Value} -> Value
    after 5000 -> error(snapshot_identity_timeout)
    end,
    Pid ! stop,
    receive
        {'DOWN', Ref, process, Pid, normal} -> ok
    after 5000 -> error(snapshot_down_timeout)
    end,
    true = persistent_term:erase(Key),
    Report.

%% Select the snapshot pair by its {?MODULE, snapshot_key, _} prefix. The
%% fixture owns that namespace (the one entry above, erased on exit), so
%% the first prefix match is the inserted key; the child's Complete check
%% re-verifies the selected key binary afterwards.
persistent_snapshot_pair([{{?MODULE, snapshot_key, _}, _} = Pair | _]) -> Pair;
persistent_snapshot_pair([_ | Rest]) -> persistent_snapshot_pair(Rest).

%% A no-op put and an unrelated update retain the original global value.
%% Replacing or erasing the binding cannot invalidate a reader's old value.
persistent_retained_value_origin() ->
    [{Mode, persistent_retained_value(Mode)} || Mode <- [replace, erase]].

persistent_retained_value(Mode) ->
    Key = {?MODULE, retained_value, Mode},
    OtherKey = {?MODULE, unrelated_value, Mode},
    ok = persistent_term:put(Key, persistent_retained_map(7)),
    Parent = self(),
    {Pid, Ref} = spawn_opt(fun() ->
        First = persistent_term:get(Key),
        Second = persistent_term:get(Key),
        A = maps:get(bin, First),
        B = maps:get(bin, Second),
        Before = {erts_debug:same(First, Second), erts_debug:same(A, B)},
        Parent ! {retained_ready, self()},
        receive stable -> ok after 5000 -> error(retained_stable_timeout) end,
        Third = persistent_term:get(Key),
        C = maps:get(bin, Third),
        Stable = {erts_debug:same(First, Third), erts_debug:same(A, C)},
        Parent ! {retained_stable, self()},
        receive mutated -> ok after 5000 -> error(retained_mutation_timeout) end,
        Current = persistent_term:get(Key, missing),
        Parent ! {retained_mutated, self()},
        receive inspect -> ok after 5000 -> error(retained_inspect_timeout) end,
        OldComplete = First =:= persistent_retained_map(7)
            andalso First =:= Second andalso First =:= Third
            andalso A =:= binary:copy(<<7>>, 1024) andalso A =:= B
            andalso A =:= C,
        CurrentComplete = case Mode of
            replace -> Current =:= persistent_retained_map(8)
                andalso not erts_debug:same(First, Current)
                andalso not erts_debug:same(A, maps:get(bin, Current));
            erase -> Current =:= missing
        end,
        Parent ! {retained_report, self(),
                  {Before, Stable, OldComplete, CurrentComplete,
                   byte_size(A), map_size(First)}},
        receive stop -> {First, Second, Third, Current} end
    end, [monitor, {min_heap_size, 10000}]),
    receive {retained_ready, Pid} -> ok
    after 5000 -> error(retained_ready_timeout) end,
    ok = persistent_term:put(OtherKey, unrelated),
    ok = persistent_term:put(Key, persistent_retained_map(7)),
    Pid ! stable,
    receive {retained_stable, Pid} -> ok
    after 5000 -> error(retained_stable_report_timeout) end,
    case Mode of
        replace -> ok = persistent_term:put(Key, persistent_retained_map(8));
        erase -> true = persistent_term:erase(Key)
    end,
    Pid ! mutated,
    receive {retained_mutated, Pid} -> ok
    after 5000 -> error(retained_mutated_timeout) end,
    true = erlang:garbage_collect(Pid),
    Pid ! inspect,
    Report = receive {retained_report, Pid, Value} -> Value
    after 5000 -> error(retained_report_timeout) end,
    Pid ! stop,
    receive {'DOWN', Ref, process, Pid, normal} -> ok
    after 5000 -> error(retained_down_timeout) end,
    case Mode of
        replace -> true = persistent_term:erase(Key);
        erase -> false = persistent_term:erase(Key)
    end,
    true = persistent_term:erase(OtherKey),
    Report.

persistent_retained_map(Byte) ->
    maps:put(bin, binary:copy(<<Byte>>, 1024),
             maps:from_list([{I, I} || I <- lists:seq(1, 40)])).

%% The same retained data and limit must refuse a self-requested collection
%% before copying, without increasing completed-GC statistics or ending it.
running_kill_phase() ->
    process_flag(min_heap_size, 100000),
    true = erlang:garbage_collect(),
    Parent = self(),
    Tracer = spawn_opt(fun() -> collect_kill_events([]) end,
                       [{min_heap_size, 10000}]),
    {Pid, Monitor} = spawn_monitor(fun() ->
        Data = lists:seq(1, 1500),
        process_flag(max_heap_size,
                     #{size => 8192, kill => true, error_logger => false}),
        Parent ! {ready, self()},
        receive collect -> ok after 5000 -> error(collect_timeout) end,
        true = erlang:garbage_collect(),
        retain(Data)
    end),
    receive
        {ready, Pid} -> ok;
        {'DOWN', Monitor, process, Pid, ExitReason} -> error({ready_exit, ExitReason})
    after 5000 -> error(ready_timeout) end,
    1 = erlang:trace(Pid, true, [garbage_collection, {tracer, Tracer}]),
    Before = erlang:statistics(garbage_collection),
    Pid ! collect,
    Reason = receive {'DOWN', Monitor, process, Pid, R} -> R
             after 5000 -> error(down_timeout) end,
    Barrier = erlang:trace_delivered(Pid),
    receive {trace_delivered, Pid, Barrier} -> ok
    after 5000 -> error(barrier_timeout) end,
    After = erlang:statistics(garbage_collection),
    Tracer ! {finish, Parent},
    Events = receive {events, Tracer, E} -> E
             after 5000 -> error(tracer_timeout) end,
    {Reason, Before =:= After, kill_event_shape(Pid, Events)}.

%% Keep first-Minor refusal and an accepted-Minor/Full fallback separate.
running_minor_kill_phase() -> running_minor_kill_phase(5000).
running_minor_fallback_phase() -> running_minor_kill_phase(8192).

running_minor_kill_phase(Limit) ->
    process_flag(min_heap_size, 100000),
    true = erlang:garbage_collect(),
    Parent = self(),
    Tracer = spawn_opt(fun() -> collect_kill_events([]) end,
                       [{min_heap_size, 10000}]),
    {Pid, Monitor} = spawn_monitor(fun() ->
        Data = lists:seq(1, 1500),
        process_flag(max_heap_size,
                     #{size => Limit, kill => true, error_logger => false}),
        Parent ! {ready, self()},
        receive collect -> ok after 5000 -> error(collect_timeout) end,
        true = erts_internal:garbage_collect(minor),
        retain(Data)
    end),
    receive
        {ready, Pid} -> ok;
        {'DOWN', Monitor, process, Pid, ExitReason} -> error({ready_exit, ExitReason})
    after 5000 -> error(ready_timeout) end,
    1 = erlang:trace(Pid, true, [garbage_collection, {tracer, Tracer}]),
    Before = erlang:statistics(garbage_collection),
    Pid ! collect,
    Reason = receive {'DOWN', Monitor, process, Pid, R} -> R
             after 5000 -> error(down_timeout) end,
    Barrier = erlang:trace_delivered(Pid),
    receive {trace_delivered, Pid, Barrier} -> ok
    after 5000 -> error(barrier_timeout) end,
    After = erlang:statistics(garbage_collection),
    Tracer ! {finish, Parent},
    Events = receive {events, Tracer, E} -> E
             after 5000 -> error(tracer_timeout) end,
    {Reason, Before =:= After, minor_kill_event_shape(Pid, Events)}.

minor_kill_event_shape(Pid, [{trace, Pid, gc_minor_start, Start},
                            {trace, Pid, gc_max_heap_size, Max}]) ->
    [{wordsize, 0} | Info] = Start,
    Keys = [old_heap_block_size, heap_block_size, mbuf_size, recent_size,
            stack_size, old_heap_size, heap_size, bin_vheap_size,
            bin_vheap_block_size, bin_old_vheap_size, bin_old_vheap_block_size],
    Keys = [Key || {Key, _} <- Info],
    Keys = [Key || {Key, _} <- Max],
    true = lists:all(fun({_, N}) -> is_integer(N) andalso N >= 0 end,
                     Info ++ Max),
    Same = fun({heap_block_size, _}) -> false;
              ({old_heap_block_size, _}) -> false;
              (_) -> true end,
    true = lists:filter(Same, Info) =:= lists:filter(Same, Max),
    {heap_block_size, YoungBefore} = lists:keyfind(heap_block_size, 1, Info),
    {heap_block_size, YoungMax} = lists:keyfind(heap_block_size, 1, Max),
    {old_heap_block_size, OldBefore} = lists:keyfind(old_heap_block_size, 1, Info),
    {old_heap_block_size, OldMax} = lists:keyfind(old_heap_block_size, 1, Max),
    true = YoungMax >= YoungBefore andalso OldMax >= OldBefore,
    true = YoungMax + OldMax > YoungBefore + OldBefore,
    [gc_minor_start, gc_max_heap_size];
minor_kill_event_shape(Pid, [{trace, Pid, gc_minor_start, Start},
                            {trace, Pid, gc_minor_end, Start},
                            {trace, Pid, gc_major_start, Start},
                            {trace, Pid, gc_max_heap_size, Max}]) ->
    [gc_major_start, gc_max_heap_size] = kill_event_shape(Pid,
        [{trace, Pid, gc_major_start, Start}, {trace, Pid, gc_max_heap_size, Max}]),
    [gc_minor_start, gc_minor_end, gc_major_start, gc_max_heap_size];
minor_kill_event_shape(_, Other) -> {unexpected_events, Other}.


%% Bracket the initial 233-word block with the original 4/2/1 seq groups.
%% An external MFA avoids a copied closure. The first traced Full establishes
%% the actual empty young baseline before the one runtime allocation.
heap_reservation_boundaries() ->
    process_flag(min_heap_size, 100000),
    true = erlang:garbage_collect(),
    [{Count, heap_reservation_boundary(Count)} || Count <- [111,112,113,114,115,116]].

heap_reservation_boundary(Count) ->
    Parent = self(),
    Tracer = spawn_opt(fun() -> collect_kill_events([]) end,
                       [{min_heap_size, 10000}]),
    {Pid, Monitor} = spawn_opt(?MODULE, heap_reservation_target, [Parent, Count],
                               [monitor, {min_heap_size, 233}]),
    1 = erlang:trace(Pid, true, [garbage_collection, {tracer, Tracer}]),
    Pid ! go,
    receive ready -> ok after 5000 -> error(reservation_ready_timeout) end,
    Barrier = erlang:trace_delivered(Pid),
    receive {trace_delivered, Pid, Barrier} -> ok
    after 5000 -> error(reservation_barrier_timeout) end,
    Tracer ! {finish, Parent},
    Events = receive {events, Tracer, E} -> E
             after 5000 -> error(reservation_trace_timeout) end,
    Pid ! {finish, Parent},
    receive {reservation_data, Pid, Data} ->
        Data = lists:seq(1, Count)
    after 5000 -> error(reservation_data_timeout) end,
    receive {'DOWN', Monitor, process, Pid, normal} -> ok
    after 5000 -> error(reservation_down_timeout) end,
    heap_reservation_shape(Pid, Events).

heap_reservation_target(Parent, Count) ->
    receive go -> ok after 5000 -> error(reservation_go_timeout) end,
    true = erlang:garbage_collect(),
    Data = lists:seq(1, Count),
    Parent ! ready,
    heap_reservation_hold(Data).

heap_reservation_hold(Data) ->
    receive {finish, Parent} -> Parent ! {reservation_data, self(), Data}
    after 5000 -> error(reservation_finish_timeout) end.

heap_reservation_shape(Pid, [{trace, Pid, gc_major_start, Start},
                             {trace, Pid, gc_major_end, End} | Rest]) ->
    Keys = [wordsize, old_heap_block_size, heap_block_size, mbuf_size,
            recent_size, stack_size, old_heap_size, heap_size, bin_vheap_size,
            bin_vheap_block_size, bin_old_vheap_size, bin_old_vheap_block_size],
    true = lists:all(fun({trace, Who, _, Info}) ->
        Pid =:= Who andalso [Key || {Key, _} <- Info] =:= Keys
            andalso lists:all(fun({_, V}) -> is_integer(V) andalso V >= 0 end, Info)
    end, [{trace, Pid, gc_major_start, Start}, {trace, Pid, gc_major_end, End} | Rest]),
    {heap_block_size, 233} = lists:keyfind(heap_block_size, 1, End),
    {heap_size, 0} = lists:keyfind(heap_size, 1, End),
    {recent_size, 0} = lists:keyfind(recent_size, 1, End),
    {old_heap_size, 0} = lists:keyfind(old_heap_size, 1, End),
    {stack_size, Stack} = lists:keyfind(stack_size, 1, End),
    {Stack, [Tag || {trace, Pid, Tag, _} <- Rest]};
heap_reservation_shape(_, Other) -> {unexpected_events, Other}.


%% Runtime messages use HEAP_LIMIT's redzone and a strict free > copy-size
%% comparison. The target keeps only immediate arguments and its runtime list.
message_fit_boundaries() ->
    process_flag(min_heap_size, 100000),
    true = erlang:garbage_collect(),
    [{Count, message_fit_boundary(Count)} || Count <- [92,93,94,95]].

message_fit_boundary(Count) ->
    Parent = self(),
    {Pid, Monitor} = spawn_opt(?MODULE, message_fit_target, [Parent, Count],
                               [monitor, {min_heap_size, 233}]),
    Pid ! go,
    receive ready -> ok after 5000 -> error(message_fit_ready_timeout) end,
    true = erlang:suspend_process(Pid),
    {garbage_collection_info, Before} = process_info(Pid, garbage_collection_info),
    Payload = lists:seq(1, 20),
    Pid ! Payload,
    {garbage_collection_info, After} = process_info(Pid, garbage_collection_info),
    true = erlang:resume_process(Pid),
    Pid ! stop,
    receive {message_fit_data, Pid, Data, Received} ->
        Data = lists:seq(1, Count),
        Payload = Received
    after 5000 -> error(message_fit_data_timeout) end,
    receive {'DOWN', Monitor, process, Pid, normal} -> ok
    after 5000 -> error(message_fit_down_timeout) end,
    message_fit_shape(Count, Before, After).

message_fit_target(Parent, Count) ->
    receive go -> ok after 5000 -> error(message_fit_go_timeout) end,
    process_flag(message_queue_data, on_heap),
    true = erlang:garbage_collect(),
    Data = lists:seq(1, Count),
    Parent ! ready,
    receive stop -> ok after 5000 -> error(message_fit_stop_timeout) end,
    receive Payload when is_list(Payload) ->
        Parent ! {message_fit_data, self(), Data, Payload}
    after 5000 -> error(message_fit_payload_timeout) end.

message_fit_shape(Count, Before, After) ->
    Keys = [old_heap_block_size, heap_block_size, mbuf_size, recent_size,
            stack_size, old_heap_size, heap_size, bin_vheap_size,
            bin_vheap_block_size, bin_old_vheap_size, bin_old_vheap_block_size],
    true = lists:all(fun(Info) ->
        Keys =:= [Key || {Key, _} <- Info]
            andalso lists:all(fun({_, V}) -> is_integer(V) andalso V >= 0 end, Info)
    end, [Before, After]),
    {heap_block_size, 233} = lists:keyfind(heap_block_size, 1, Before),
    {heap_block_size, 233} = lists:keyfind(heap_block_size, 1, After),
    {heap_size, Occupied} = lists:keyfind(heap_size, 1, Before),
    true = Occupied =:= 2 * Count,
    {mbuf_size, 0} = lists:keyfind(mbuf_size, 1, Before),
    {recent_size, 0} = lists:keyfind(recent_size, 1, Before),
    {old_heap_size, 0} = lists:keyfind(old_heap_size, 1, Before),
    {old_heap_size, 0} = lists:keyfind(old_heap_size, 1, After),
    {stack_size, Stack} = lists:keyfind(stack_size, 1, Before),
    {stack_size, Stack} = lists:keyfind(stack_size, 1, After),
    {heap_size, NewOccupied} = lists:keyfind(heap_size, 1, After),
    {mbuf_size, FragmentWords} = lists:keyfind(mbuf_size, 1, After),
    {Stack, NewOccupied - Occupied, FragmentWords}.


%% Preserve the raw baseline provider-stack observation in the entry above.
%% This report asks only whether the later sequence crosses its real heap check.
heap_reservation_edges() ->
    [{Count, Edges} || {Count, {_BaselineStack, Edges}}
                          <- heap_reservation_boundaries()].

%% A preliminary GC-info query allocates its own reply on the DREAM target.
%% Keep that separate before-law above; this entry observes the send first.
message_fit_send_first_boundaries() ->
    process_flag(min_heap_size, 100000),
    true = erlang:garbage_collect(),
    [{Count, message_fit_send_first_boundary(Count)} || Count <- [92,93,94,95]].

message_fit_send_first_boundary(Count) ->
    message_fit_send_first_boundary(Count, message_fit_target, lists:seq(1, 20)).

message_fit_send_first_boundary(Count, Target, Payload) ->
    Parent = self(),
    Tracer = spawn_opt(fun() -> collect_kill_events([]) end,
                       [{min_heap_size, 10000}]),
    {Pid, Monitor} = spawn_opt(?MODULE, Target, [Parent, Count],
                               [monitor, {min_heap_size, 233}]),
    1 = erlang:trace(Pid, true, [garbage_collection, {tracer, Tracer}]),
    Pid ! go,
    receive ready -> ok after 5000 -> error(message_fit_ready_timeout) end,
    true = erlang:suspend_process(Pid),
    Pid ! Payload,
    {garbage_collection_info, After} = process_info(Pid, garbage_collection_info),
    Barrier = erlang:trace_delivered(Pid),
    receive {trace_delivered, Pid, Barrier} -> ok
    after 5000 -> error(message_fit_barrier_timeout) end,
    Tracer ! {finish, Parent},
    Events = receive {events, Tracer, E} -> E
             after 5000 -> error(message_fit_trace_timeout) end,
    {_BaselineStack, []} = heap_reservation_shape(Pid, Events),
    true = erlang:resume_process(Pid),
    Pid ! stop,
    receive {message_fit_data, Pid, Data, Received} ->
        Data = lists:seq(1, Count),
        Payload = Received
    after 5000 -> error(message_fit_data_timeout) end,
    receive {'DOWN', Monitor, process, Pid, normal} -> ok
    after 5000 -> error(message_fit_down_timeout) end,
    Keys = [old_heap_block_size, heap_block_size, mbuf_size, recent_size,
            stack_size, old_heap_size, heap_size, bin_vheap_size,
            bin_vheap_block_size, bin_old_vheap_size, bin_old_vheap_block_size],
    Keys = [Key || {Key, _} <- After],
    true = lists:all(fun({_, V}) -> is_integer(V) andalso V >= 0 end, After),
    {heap_block_size, 233} = lists:keyfind(heap_block_size, 1, After),
    {recent_size, 0} = lists:keyfind(recent_size, 1, After),
    {old_heap_size, 0} = lists:keyfind(old_heap_size, 1, After),
    {stack_size, Stack} = lists:keyfind(stack_size, 1, After),
    {heap_size, Occupied} = lists:keyfind(heap_size, 1, After),
    {mbuf_size, FragmentWords} = lists:keyfind(mbuf_size, 1, After),
    {Stack, Occupied - 2 * Count, FragmentWords}.


%% A tuple and two copied ten-cell edges require exactly 43 words. The
%% receiver has 45, 43 and 41 free words after its actual stack and redzone.
%% The equal-size case must stay fragmented: HEAP_LIMIT requires free > size.
message_fit_strict_boundaries() ->
    process_flag(min_heap_size, 100000),
    true = erlang:garbage_collect(),
    List = lists:seq(1, 10),
    [{Count, message_fit_send_first_boundary(Count, message_fit_strict_target,
                                            {List, List})}
     || Count <- [91,92,93]].

message_fit_strict_target(Parent, Count) ->
    receive go -> ok after 5000 -> error(message_fit_go_timeout) end,
    process_flag(message_queue_data, on_heap),
    true = erlang:garbage_collect(),
    Data = lists:seq(1, Count),
    Parent ! ready,
    receive stop -> ok after 5000 -> error(message_fit_stop_timeout) end,
    receive Payload when is_tuple(Payload) ->
        Parent ! {message_fit_data, self(), Data, Payload}
    after 5000 -> error(message_fit_payload_timeout) end.


%% A live 180-word list and the original flag result fit the 233-word floor.
%% A remote GC-info reply belongs to its requester, so it must not create
%% target pressure before an otherwise allocation-free acknowledgement.
introspection_reply_limit() ->
    process_flag(min_heap_size, 100000),
    true = erlang:garbage_collect(),
    Parent = self(),
    {Pid, Monitor} = spawn_opt(?MODULE, introspection_reply_target, [Parent],
                               [monitor, {min_heap_size, 233}]),
    Pid ! go,
    receive ready -> ok after 5000 -> error(query_limit_ready_timeout) end,
    true = erlang:suspend_process(Pid),
    {garbage_collection_info, Info} = process_info(Pid, garbage_collection_info),
    {heap_block_size, 233} = lists:keyfind(heap_block_size, 1, Info),
    {heap_size, Occupied} = lists:keyfind(heap_size, 1, Info),
    {stack_size, Stack} = lists:keyfind(stack_size, 1, Info),
    true = Occupied >= 180,
    true = Occupied + Stack + 4 =< 233,
    true = Occupied + Stack + 4 + 58 > 233,
    true = erlang:resume_process(Pid),
    Pid ! inspect,
    receive
        {reply, Pid, Data} when is_list(Data) ->
            Data = lists:seq(1, 90),
            receive {'DOWN', Monitor, process, Pid, normal} -> complete
            after 5000 -> error(query_limit_down_timeout) end;
        {'DOWN', Monitor, process, Pid, Reason} -> {target_down, Reason}
    after 5000 -> error(query_limit_reply_timeout) end.

introspection_reply_target(Parent) ->
    receive go -> ok after 5000 -> error(query_limit_go_timeout) end,
    true = erlang:garbage_collect(),
    Data = lists:seq(1, 90),
    process_flag(max_heap_size, 233),
    Parent ! ready,
    receive inspect -> Parent ! {reply, self(), Data}
    after 5000 -> error(query_limit_inspect_timeout) end.


%% The dynamic boxed value has a header and two 64-bit limbs. A tuple with
%% two incoming edges therefore requires nine copied words, independent of
%% the source graph's six unique words. Source aliases are intentional.
cold_message_edges() ->
    [{Count, SourceSame, ReceivedSame, FlatWords, Fragmented}
     || {Count, SourceSame, ReceivedSame, FlatWords, Fragmented, _Info}
        <- cold_message_edges_raw()].

cold_message_edges_raw() ->
    process_flag(min_heap_size, 100000),
    true = erlang:garbage_collect(),
    Big = (1 bsl 80) + erlang:unique_integer([positive]),
    3 = erts_debug:flat_size(Big),
    Payload = {Big, Big},
    true = erts_debug:same(element(1, Payload), element(2, Payload)),
    9 = erts_debug:flat_size(Payload),
    [cold_message_boundary(Count, Payload) || Count <- [108,109,110]].

cold_message_boundary(Count, Payload) ->
    Parent = self(),
    {Pid, Monitor} = spawn_opt(?MODULE, cold_message_target, [Parent, Count],
                               [monitor, {min_heap_size, 233}]),
    Pid ! go,
    receive ready -> ok after 5000 -> error(cold_message_ready_timeout) end,
    true = erlang:suspend_process(Pid),
    Pid ! Payload,
    {garbage_collection_info, Info} = process_info(Pid, garbage_collection_info),
    true = erlang:resume_process(Pid),
    Pid ! stop,
    ReceivedSame = receive {cold_message_data, Pid, Data, Received, Same} ->
        Data = lists:seq(1, Count),
        Payload = Received,
        Same
    after 5000 -> error(cold_message_data_timeout) end,
    receive {'DOWN', Monitor, process, Pid, normal} -> ok
    after 5000 -> error(cold_message_down_timeout) end,
    Keys = [old_heap_block_size, heap_block_size, mbuf_size, recent_size,
            stack_size, old_heap_size, heap_size, bin_vheap_size,
            bin_vheap_block_size, bin_old_vheap_size, bin_old_vheap_block_size],
    Keys = [Key || {Key, _} <- Info],
    true = lists:all(fun({_, V}) -> is_integer(V) andalso V >= 0 end, Info),
    {heap_block_size, 233} = lists:keyfind(heap_block_size, 1, Info),
    {stack_size, 4} = lists:keyfind(stack_size, 1, Info),
    {recent_size, 0} = lists:keyfind(recent_size, 1, Info),
    {old_heap_size, 0} = lists:keyfind(old_heap_size, 1, Info),
    {mbuf_size, FragmentWords} = lists:keyfind(mbuf_size, 1, Info),
    {Count, true, ReceivedSame, erts_debug:flat_size(Payload),
     FragmentWords > 0, Info}.

cold_message_target(Parent, Count) ->
    receive go -> ok after 5000 -> error(cold_message_go_timeout) end,
    process_flag(message_queue_data, on_heap),
    true = erlang:garbage_collect(),
    Data = lists:seq(1, Count),
    Parent ! ready,
    receive stop -> ok after 5000 -> error(cold_message_stop_timeout) end,
    receive Payload when is_tuple(Payload), tuple_size(Payload) =:= 2 ->
        Same = erts_debug:same(element(1, Payload), element(2, Payload)),
        Parent ! {cold_message_data, self(), Data, Payload, Same}
    after 5000 -> error(cold_message_payload_timeout) end.

cold_port_monitor_reason() ->
    Big = (1 bsl 80) + erlang:unique_integer([positive]),
    3 = erts_debug:flat_size(Big),
    Reason = {Big, Big},
    true = erts_debug:same(element(1, Reason), element(2, Reason)),
    Port = open_port({spawn, "/bin/cat"}, [binary]),
    Monitor = erlang:monitor(port, Port),
    true = unlink(Port),
    true = exit(Port, Reason),
    receive {'DOWN', Monitor, port, Port, Received} ->
        Reason = Received,
        {true, erts_debug:same(element(1, Received), element(2, Received)),
         erts_debug:flat_size(Received)}
    after 5000 -> error(cold_port_down_timeout) end.


%% A dynamic boxed float uses two words. Repeated tuple edges require seven
%% copied words, between the same receiver's eight and six free-word cases.
float_message_edges() ->
    [{Count, SourceSame, ReceivedSame, FlatWords, Fragmented}
     || {Count, SourceSame, ReceivedSame, FlatWords, Fragmented, _Info}
        <- float_message_edges_raw()].

float_message_edges_raw() ->
    process_flag(min_heap_size, 100000),
    true = erlang:garbage_collect(),
    Float = float(erlang:unique_integer([positive])) / 8,
    2 = erts_debug:flat_size(Float),
    Payload = {Float, Float},
    true = erts_debug:same(element(1, Payload), element(2, Payload)),
    7 = erts_debug:flat_size(Payload),
    [cold_message_boundary(Count, Payload) || Count <- [108,109,110]].

float_port_monitor_reason() ->
    Float = float(erlang:unique_integer([positive])) / 8,
    2 = erts_debug:flat_size(Float),
    Reason = {Float, Float},
    true = erts_debug:same(element(1, Reason), element(2, Reason)),
    Port = open_port({spawn, "/bin/cat"}, [binary]),
    Monitor = erlang:monitor(port, Port),
    true = unlink(Port),
    true = exit(Port, Reason),
    receive {'DOWN', Monitor, port, Port, Received} ->
        Reason = Received,
        {true, erts_debug:same(element(1, Received), element(2, Received)),
         erts_debug:flat_size(Received)}
    after 5000 -> error(float_port_down_timeout) end.


%% Internal PID/Port values are BEAM immediates, while references and external
%% identities have allocated shells. Counts retain the original receiver and
%% bracket each copied tuple's flat size using free = 226 - 2*Count.
identity_message_edges_raw() ->
    process_flag(min_heap_size, 100000),
    true = erlang:garbage_collect(),
    Ref = make_ref(),
    Float = float(erlang:unique_integer([positive])) / 8,
    Node = atom_to_binary('message_identity@fixture', utf8),
    Id = erlang:unique_integer([positive]) band 16#3ffff,
    ExternalPid = binary_to_term(<<131,88,119,(byte_size(Node)),Node/binary,
                                   Id:32,3:32,1:32>>),
    ExternalPort = binary_to_term(<<131,120,119,(byte_size(Node)),Node/binary,
                                    Id:64,1:32>>),
    ExternalRef = binary_to_term(<<131,90,3:16,119,(byte_size(Node)),Node/binary,
                                   1:32,Id:32,7:32,9:32>>),
    Port = open_port({spawn, "/bin/cat"}, [binary]),
    Monitor = erlang:monitor(port, Port),
    true = unlink(Port),
    try
        [identity_message_case(local_pid, self(), 0, [110,111,112]),
         identity_message_case(local_port, Port, 0, [110,111,112]),
         identity_message_case(reference, Ref, 3, [108,109,110]),
         identity_message_case(external_pid, ExternalPid, 4, [107,108,109]),
         identity_message_case(external_port, ExternalPort, 4, [107,108,109]),
         identity_message_case(external_reference, ExternalRef, 5, [106,107,108]),
         identity_message_case(mixed_reference_float, {Ref,Float}, 8, [103,104,105])]
    after
        true = exit(Port, normal),
        receive {'DOWN', Monitor, port, Port, normal} -> ok
        after 5000 -> error(identity_port_cleanup_timeout) end
    end.

identity_message_case(Kind, Value, LeafWords, Counts) ->
    LeafWords = erts_debug:flat_size(Value),
    Payload = {Value,Value},
    true = erts_debug:same(element(1, Payload), element(2, Payload)),
    CopiedWords = 3 + 2*LeafWords,
    CopiedWords = erts_debug:flat_size(Payload),
    {Kind, [cold_message_boundary(Count, Payload) || Count <- Counts]}.

%% A roundtrip does not allocate a BEAM shell for an internal PID or Port.
%% Compare against the original value, separately from boxed-edge alias tests.
identity_immediate_roundtrips() ->
    Port = open_port({spawn, "/bin/cat"}, [binary]),
    Monitor = erlang:monitor(port, Port),
    true = unlink(Port),
    try
        [{pid, identity_immediate_roundtrip(self())},
         {port, identity_immediate_roundtrip(Port)}]
    after
        true = exit(Port, normal),
        receive {'DOWN', Monitor, port, Port, normal} -> ok
        after 5000 -> error(identity_roundtrip_port_cleanup_timeout) end
    end.

identity_immediate_roundtrip(Value) ->
    0 = erts_debug:flat_size(Value),
    {Pid, Monitor} = spawn_opt(?MODULE, identity_roundtrip_target, [self(), Value],
                               [monitor, {min_heap_size, 233}]),
    Same = receive {identity_roundtrip, Pid, Received} ->
        Value = Received,
        erts_debug:same(Value, Received)
    after 5000 -> error(identity_roundtrip_reply_timeout) end,
    receive {'DOWN', Monitor, process, Pid, normal} -> ok
    after 5000 -> error(identity_roundtrip_down_timeout) end,
    {true, Same, 0}.

identity_roundtrip_target(Parent, Value) ->
    Parent ! {identity_roundtrip, self(), Value}.


%% Obtain the same immediate identity through independently authored producers.
identity_independent_immediates() ->
    Port = open_port({spawn, "/bin/cat"}, [binary]),
    Monitor = erlang:monitor(port, Port),
    true = unlink(Port),
    try
        [ListedPort] = [P || P <- erlang:ports(), P =:= Port],
        {Pid, ChildMonitor} = spawn_monitor(?MODULE, identity_roundtrip_target,
                                           [self(), 7]),
        PidSame = receive {identity_roundtrip, ReportedPid, 7} ->
            Pid = ReportedPid,
            erts_debug:same(Pid, ReportedPid)
        after 5000 -> error(identity_independent_pid_timeout) end,
        receive {'DOWN', ChildMonitor, process, Pid, normal} -> ok
        after 5000 -> error(identity_independent_down_timeout) end,
        {PidSame, erts_debug:same(Port, ListedPort)}
    after
        true = exit(Port, normal),
        receive {'DOWN', Monitor, port, Port, normal} -> ok
        after 5000 -> error(identity_independent_port_timeout) end
    end.

%% Real writes force-copy both roles; equal puts retain their original value.
persistent_mutation_origins() ->
    KeyA = {?MODULE, first},
    KeyB = {?MODULE, second},
    Binary = binary:copy(<<7>>, 1024),
    Map = maps:put(bin, Binary, maps:from_list([{I,I} || I <- lists:seq(1,40)])),
    ok = persistent_term:put(KeyA, Map),
    Old = persistent_term:get(KeyA),
    OldBinary = maps:get(bin, Old),
    ok = persistent_term:put(KeyB, Old),
    New = persistent_term:get(KeyB),
    NewBinary = maps:get(bin, New),
    Rebound = {erts_debug:same(Old,New), erts_debug:same(OldBinary,NewBinary), Old=:=New},
    ok = persistent_term:put(Old, persistent_rebound_key),
    First = persistent_mutation_key(persistent_term:get()),
    Second = persistent_mutation_key(persistent_term:get()),
    FirstBinary = maps:get(bin,First),
    SecondBinary = maps:get(bin,Second),
    KeyCopy = {erts_debug:same(Old,First), erts_debug:same(OldBinary,FirstBinary),
               erts_debug:same(First,Second), erts_debug:same(FirstBinary,SecondBinary),
               First=:=Old andalso First=:=Second},
    ok = persistent_term:put(KeyA,New),
    Unchanged = persistent_term:get(KeyA),
    EqualPut = {erts_debug:same(Old,Unchanged),
                erts_debug:same(OldBinary,maps:get(bin,Unchanged))},
    Complete = Old=:=Map andalso New=:=Map andalso First=:=Map andalso Second=:=Map
        andalso OldBinary=:=binary:copy(<<7>>,1024) andalso OldBinary=:=NewBinary
        andalso OldBinary=:=FirstBinary andalso OldBinary=:=SecondBinary
        andalso map_size(Old)=:=41 andalso byte_size(OldBinary)=:=1024,
    true = persistent_term:erase(KeyA),
    true = persistent_term:erase(KeyB),
    true = persistent_term:erase(Old),
    {Rebound,KeyCopy,EqualPut,Complete}.
persistent_mutation_key([{Key,persistent_rebound_key}|_]) -> Key;
persistent_mutation_key([_|Rest]) -> persistent_mutation_key(Rest).

%% Observe actual literal release before collecting the retained binary again.
%% OTP links the copied BinRef into OLD without crediting its virtual heap yet.
persistent_literal_release() ->
    [{Mode, persistent_literal_release(Mode)} || Mode <- [replace, erase]].

persistent_literal_release(Mode) ->
    Key = {?MODULE, Mode},
    ok = persistent_term:put(Key, {retained, binary:copy(<<7>>, 1024)}),
    Parent = self(),
    Deadline = erlang:monotonic_time(millisecond) + 5000,
    {Pid, Monitor} = spawn_opt(fun() ->
        First = persistent_term:get(Key),
        Second = persistent_term:get(Key),
        Parent ! {literal_release_ready, self()},
        receive
            inspect ->
                {retained, A} = First,
                {retained, B} = Second,
                Parent ! {literal_release_report, self(),
                    {erts_debug:same(First, Second), erts_debug:same(A, B),
                     First =:= Second andalso A =:= binary:copy(<<7>>, 1024),
                     byte_size(A)}},
                receive stop -> {First, Second} end
        end
    end, [monitor, {min_heap_size, 10000}]),
    receive {literal_release_ready, Pid} -> ok
    after persistent_release_remaining(Deadline) -> error(literal_release_ready_timeout)
    end,
    {0, Before} = persistent_release_info(Pid),
    {0, 0} = Before,
    case Mode of
        replace -> ok = persistent_term:put(Key, replaced);
        erase -> true = persistent_term:erase(Key)
    end,
    Released = persistent_release_wait(Pid, Deadline),
    true = erlang:garbage_collect(Pid, [{type, minor}]),
    {OldAfterMinor, Minor} = persistent_release_info(Pid),
    true = OldAfterMinor > 0,
    true = erlang:garbage_collect(Pid),
    {0, Full} = persistent_release_info(Pid),
    Pid ! inspect,
    Report = receive {literal_release_report, Pid, Value} -> Value
    after persistent_release_remaining(Deadline) -> error(literal_release_report_timeout)
    end,
    Pid ! stop,
    receive {'DOWN', Monitor, process, Pid, normal} -> ok
    after persistent_release_remaining(Deadline) -> error(literal_release_down_timeout)
    end,
    case Mode of
        replace -> true = persistent_term:erase(Key);
        erase -> false = persistent_term:erase(Key)
    end,
    {Before, Released, Minor, Full, Report}.

persistent_release_info(Pid) ->
    {garbage_collection_info, Info} = process_info(Pid, garbage_collection_info),
    {proplists:get_value(old_heap_size, Info),
     {proplists:get_value(bin_vheap_size, Info),
      proplists:get_value(bin_old_vheap_size, Info)}}.

persistent_release_wait(Pid, Deadline) ->
    case persistent_release_info(Pid) of
        {Old, Usage} when is_integer(Old), Old > 0 -> Usage;
        {0, {0, 0}} ->
            _ = persistent_release_remaining(Deadline),
            erlang:yield(),
            persistent_release_wait(Pid, Deadline)
    end.

persistent_release_remaining(Deadline) ->
    case Deadline - erlang:monotonic_time(millisecond) of
        Remaining when Remaining > 0 -> Remaining;
        _ -> error(literal_release_timeout)
    end.

%% OTP copy_literals keeps runtime sharing and flat-copies actual module or
%% persistent literal edges. unique_integer keeps the runtime DAG off the
%% compiler literal pool; the source literal comes from compiled BEAM bytes.
persistent_literal_copy_origins() ->
    Literal = persistent_copy_literal_leaf(),
    Runtime = persistent_copy_runtime_aliases(erlang:unique_integer([positive])),
    Wrapped = {Literal, Literal, Runtime, Runtime},
    Key = {?MODULE, literal_copy},
    ok = persistent_term:put(Key, Wrapped),
    {First, Second, RuntimeFirst, RuntimeSecond} = persistent_term:get(Key),
    {RuntimeLeafA, RuntimeLeafB} = RuntimeFirst,
    Binary = binary:copy(<<90>>, 1024),
    Shared = {Binary, Binary},
    OldKey = {?MODULE, old_copy},
    NewKey = {?MODULE, new_copy},
    ok = persistent_term:put(OldKey, Shared),
    OldA = persistent_term:get(OldKey),
    OldB = persistent_term:get(OldKey),
    ok = persistent_term:put(NewKey, {OldA, OldB}),
    {NewA, NewB} = persistent_term:get(NewKey),
    {NewBinaryA, NewBinaryB} = NewA,
    ok = persistent_term:put(Literal, 17),
    MixedRoles = persistent_term:get(Literal) =:= 17,
    Complete = First =:= Literal andalso Second =:= Literal
        andalso RuntimeFirst =:= Runtime andalso RuntimeSecond =:= Runtime
        andalso NewA =:= Shared andalso NewB =:= Shared
        andalso NewBinaryA =:= Binary andalso NewBinaryB =:= Binary,
    Result = {{erts_debug:same(Literal, Literal), erts_debug:same(First, Second)},
              {erts_debug:same(RuntimeFirst, RuntimeSecond),
               erts_debug:same(RuntimeLeafA, RuntimeLeafB)},
              {erts_debug:same(OldA, OldB), erts_debug:same(NewA, NewB),
               erts_debug:same(NewBinaryA, NewBinaryB)}, MixedRoles, Complete},
    true = persistent_term:erase(Key),
    true = persistent_term:erase(OldKey),
    true = persistent_term:erase(NewKey),
    true = persistent_term:erase(Literal),
    Result.

persistent_copy_literal_leaf() -> {persistent_copy_literal_leaf, 31}.
persistent_copy_runtime_aliases(Value) ->
    Leaf = {Value},
    {Leaf, Leaf}.

persistent_qualified_binary_origins() ->
    Key = {?MODULE, qualified_snapshot, binary:copy(<<9>>, 1024)},
    Binary = binary:copy(<<91>>, 1024),
    ok = persistent_term:put(Key, {Binary, Binary}),
    Parent = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        A = persistent_term:get(Key),
        B = persistent_term:get(Key),
        {BA, BB} = A,
        {garbage_collection_info, Info} = process_info(self(), garbage_collection_info),
        Counters = {proplists:get_value(bin_vheap_size, Info),
                    proplists:get_value(bin_old_vheap_size, Info)},
        First = persistent_term:get(),
        Second = persistent_term:get(),
        PairA = persistent_qualified_snapshot_pair(First),
        PairB = persistent_qualified_snapshot_pair(Second),
        {KeyA = {_, _, KeyBinaryA}, ValueA} = PairA,
        {KeyB = {_, _, KeyBinaryB}, ValueB} = PairB,
        Complete = A =:= B andalso A =:= ValueA andalso A =:= ValueB
            andalso BA =:= binary:copy(<<91>>, 1024)
            andalso BB =:= BA andalso length(First) =:= length(Second)
            andalso KeyBinaryA =:= binary:copy(<<9>>, 1024)
            andalso KeyBinaryB =:= KeyBinaryA,
        Parent ! {qualified, self(),
            {{erts_debug:same(A, B), erts_debug:same(BA, BB),
              erts_debug:same(A, ValueA)},
             {erts_debug:same(First, Second), erts_debug:same(PairA, PairB),
              erts_debug:same(KeyA, KeyB), erts_debug:same(KeyBinaryA, KeyBinaryB),
              erts_debug:same(ValueA, ValueB),
              erts_debug:same(A, ValueB)}, Counters, Complete, byte_size(BA)}}
    end),
    Result = receive {qualified, Pid, R} -> R
             after 5000 -> error(qualified_report_timeout) end,
    receive {'DOWN', Ref, process, Pid, normal} -> ok
    after 5000 -> error(qualified_down_timeout) end,
    true = persistent_term:erase(Key),
    Result.

persistent_qualified_snapshot_pair([{{?MODULE, qualified_snapshot, _}, _} = Pair | _]) -> Pair;
persistent_qualified_snapshot_pair([_ | Rest]) -> persistent_qualified_snapshot_pair(Rest).

%% Copy only the retired binding in each original unread message.
%% The off-heap memory increase witnesses completion without querying messages,
%% whose reply copies cannot reveal the aliases retained in the actual inbox.
persistent_unread_literal() -> {module_literal, kept}.
persistent_unread_release() ->
    [persistent_unread_probe(Mode) || Mode <- [on_heap, off_heap]].
persistent_unread_probe(Mode) ->
    Key = {?MODULE, Mode}, OtherKey = {?MODULE, published},
    ok = persistent_term:put(Key, {retired, binary:copy(<<7>>, 1024)}),
    ok = persistent_term:put(OtherKey, {published, erlang:unique_integer([positive])}),
    Old = persistent_term:get(Key), Other = persistent_term:get(OtherKey),
    Literal = persistent_unread_literal(), Parent = self(),
    {Pid, Monitor} = spawn_opt(?MODULE, persistent_unread_target, [Parent, Mode],
        [monitor, {min_heap_size, 10000}, {message_queue_data, Mode}]),
    receive
        {ready, Pid} -> ok;
        {'DOWN', Monitor, process, Pid, ExitReason} -> error({ready_exit, ExitReason})
    after 5000 -> error(ready_timeout) end,
    Deadline = erlang:monotonic_time(millisecond) + 5000,
    1 = erlang:trace(Pid, true, [garbage_collection]),
    Pid ! {payload, 1, Old, Old, Other, Other, Literal, Literal},
    Pid ! {payload, 2, Old, Old, Other, Other, Literal, Literal},
    Before = persistent_unread_info(Pid), {memory,MemoryBefore}=process_info(Pid,memory),
    Flat = erts_debug:flat_size(Old),
    true = persistent_term:erase(Key),
    After = persistent_unread_wait(Pid, Mode, Before, MemoryBefore, 4*Flat*erlang:system_info(wordsize), Deadline),
    {memory,MemoryAfter}=process_info(Pid,memory),
    Ref = erlang:trace_delivered(Pid),
    Events = persistent_unread_events(Pid, Ref, [], Deadline),
    1 = erlang:trace(Pid, false, [garbage_collection]),
    Pid ! inspect,
    Result = receive {report, Pid, Value1, Value2, Flags} ->
        {payload,1,Old,Old,Other,Other,Literal,Literal} = Value1,
        {payload,2,Old,Old,Other,Other,Literal,Literal} = Value2,
        Received = persistent_unread_info(Pid),
        Pid ! minor,
        receive {minor_done,Pid} -> ok after persistent_unread_remaining(Deadline) -> error(minor_timeout) end,
        Minor = persistent_unread_info(Pid),
        Pid ! full,
        receive {full_done,Pid} -> ok after persistent_unread_remaining(Deadline) -> error(full_timeout) end,
        Full = persistent_unread_info(Pid),
        {Mode, Flat, MemoryAfter-MemoryBefore, Before, After, Events,
         true, Flags, Received, Minor, Full}
    after persistent_unread_remaining(Deadline) -> error(report_timeout) end,
    Pid ! stop,
    receive {'DOWN', Monitor, process, Pid, normal} -> ok
    after persistent_unread_remaining(Deadline) -> error(down_timeout) end,
    true = persistent_term:erase(OtherKey),
    Result.

persistent_unread_target(Parent, _Mode) ->
    true = erlang:garbage_collect(),
    Parent ! {ready, self()},
    receive inspect -> ok after 5000 -> error(inspect_timeout) end,
    M1 = receive {payload,1,_,_,_,_,_,_}=A -> A after 5000 -> error(first_timeout) end,
    M2 = receive {payload,2,_,_,_,_,_,_}=B -> B after 5000 -> error(second_timeout) end,
    V1 = element(3,M1), V2 = element(4,M1), V3 = element(3,M2),
    Flags = {erts_debug:same(V1,V2),erts_debug:same(V1,V3),
        erts_debug:same(element(2,V1),element(2,V2)),
        erts_debug:same(element(5,M1),element(6,M1)),
        erts_debug:same(element(5,M1),element(5,M2)),
        erts_debug:same(element(7,M1),element(8,M1)),
        erts_debug:same(element(7,M1),element(7,M2))},
    Parent ! {report,self(),M1,M2,Flags},
    receive minor -> true = erlang:garbage_collect(self(), [{type,minor}])
    after 5000 -> error(minor_timeout) end,
    Parent ! {minor_done,self()},
    receive full -> true = erlang:garbage_collect()
    after 5000 -> error(full_timeout) end,
    Parent ! {full_done,self()},
    receive stop -> {M1,M2} after 5000 -> error(stop_timeout) end.

persistent_unread_info(Pid) ->
    {garbage_collection_info, Info} = process_info(Pid, garbage_collection_info),
    Info.
persistent_unread_wait(Pid, Mode, Before, MemoryBefore, CopiedBytes, Deadline) ->
    Info=persistent_unread_info(Pid), {memory,Memory}=process_info(Pid,memory),
    Ready=case Mode of
        on_heap -> proplists:get_value(old_heap_size,Info)>proplists:get_value(old_heap_size,Before);
        off_heap -> Memory>=MemoryBefore+CopiedBytes
    end,
    case Ready of
        true -> Info;
        false -> _=persistent_unread_remaining(Deadline), erlang:yield(), persistent_unread_wait(Pid,Mode,Before,MemoryBefore,CopiedBytes,Deadline)
    end.

persistent_unread_events(Pid, Ref, Acc, Deadline) ->
    receive
        {trace,Pid,Tag,_Info} -> persistent_unread_events(Pid,Ref,[Tag|Acc],Deadline);
        {trace_delivered,Pid,Ref} -> lists:reverse(Acc)
    after persistent_unread_remaining(Deadline) -> error(trace_timeout) end.
persistent_unread_remaining(Deadline) ->
    case Deadline-erlang:monotonic_time(millisecond) of
        N when N>0 -> N;
        _ -> error(unread_release_timeout)
    end.

%% Bare literal roots copy in both modes without a resident Major.
persistent_unread_bare_release() -> [persistent_unread_bare_probe(M) || M <- [on_heap,off_heap]].
persistent_unread_bare_probe(Mode) ->
 K={?MODULE,Mode},ok=persistent_term:put(K,{retired,binary:copy(<<7>>,1024)}),
 V=persistent_term:get(K),P=self(),
 {T,R}=spawn_opt(?MODULE,persistent_unread_bare_target,[P],[monitor,{min_heap_size,10000},{message_queue_data,Mode}]),
 receive {ready,T}->ok after 5000->error(ready) end,
 D=erlang:monotonic_time(millisecond)+5000,
 1=erlang:trace(T,true,[garbage_collection]),T!V,T!V,
 Before=persistent_unread_bare_info(T),{memory,MB}=process_info(T,memory),
 true=persistent_term:erase(K),
 After=persistent_unread_bare_wait(T,MB+2*erts_debug:flat_size(V)*erlang:system_info(wordsize),D),
 {memory,MA}=process_info(T,memory),TR=erlang:trace_delivered(T),E=persistent_unread_bare_events(T,TR,[],D),
 T!inspect,Report=receive {report,T,A,B,Same}->V=A,V=B,Same after 5000->error(report) end,
 T!stop,receive {'DOWN',R,process,T,normal}->ok after 5000->error(down) end,
 {Mode,MA-MB,Before,After,E,Report}.
persistent_unread_bare_target(P) -> true=garbage_collect(),P!{ready,self()},
 receive inspect->ok after 5000->error(inspect) end,
 A=receive {retired,_}=X->X after 5000->error(a) end,
 B=receive {retired,_}=Y->Y after 5000->error(b) end,
 P!{report,self(),A,B,{erts_debug:same(A,B),erts_debug:same(element(2,A),element(2,B))}},
 receive stop->{A,B} after 5000->error(stop) end.
persistent_unread_bare_info(T)->{garbage_collection_info,I}=process_info(T,garbage_collection_info),I.
%% Observe async-copy memory readiness before sampling the returned GC info.
%% Otherwise copying between the two requests can leave that snapshot stale.
persistent_unread_bare_wait(T,M,D)->{memory,N}=process_info(T,memory),I=persistent_unread_bare_info(T),case N>=M of true->I;false->true=erlang:monotonic_time(millisecond)<D,erlang:yield(),persistent_unread_bare_wait(T,M,D)end.
persistent_unread_bare_events(T,R,A,D)->receive {trace,T,X,_}->persistent_unread_bare_events(T,R,[X|A],D);{trace_delivered,T,R}->lists:reverse(A) after 5000->error(trace)end.

%% A real CallExt holder followed by a visible send. The scheduler regression
%% captures its original persistent-term generation before a separate binding
%% retires, then checks that its result precedes only the release's service.
persistent_release_dependency_target(Parent, LookupKey) ->
    Value = persistent_term:get(LookupKey),
    Parent ! {release_dependency_after_get, self(), Value},
    receive stop -> ok end.

%% Nested BinRef occurrences retain payload bytes but get distinct carriers.
persistent_unread_nested_literal() -> {module_literal, kept}.
persistent_unread_nested_release() ->
    [persistent_unread_nested_probe(Mode) || Mode <- [on_heap, off_heap]].
persistent_unread_nested_probe(Mode) ->
    Key = {?MODULE, Mode}, OtherKey = {?MODULE, published},
    ok = persistent_term:put(Key, {retired, (fun() -> B = binary:copy(<<7>>, 1024), {B,B} end)()}),
    ok = persistent_term:put(OtherKey, {published, erlang:unique_integer([positive])}),
    Old = persistent_term:get(Key), Other = persistent_term:get(OtherKey),
    Literal = persistent_unread_nested_literal(), Parent = self(),
    {Pid, Monitor} = spawn_opt(?MODULE, persistent_unread_nested_target, [Parent, Mode],
        [monitor, {min_heap_size, 10000}, {message_queue_data, Mode}]),
    receive
        {ready, Pid} -> ok;
        {'DOWN', Monitor, process, Pid, ExitReason} -> error({ready_exit, ExitReason})
    after 5000 -> error(ready_timeout) end,
    Deadline = erlang:monotonic_time(millisecond) + 5000,
    1 = erlang:trace(Pid, true, [garbage_collection]),
    Pid ! {payload, 1, Old, Old, Other, Other, Literal, Literal},
    Pid ! {payload, 2, Old, Old, Other, Other, Literal, Literal},
    Before = persistent_unread_nested_info(Pid), {memory,MemoryBefore}=process_info(Pid,memory),
    Flat = erts_debug:flat_size(Old),
    true = persistent_term:erase(Key),
    After = persistent_unread_nested_wait(Pid, Mode, Before, MemoryBefore, 4*Flat*erlang:system_info(wordsize), Deadline),
    {memory,MemoryAfter}=process_info(Pid,memory),
    Ref = erlang:trace_delivered(Pid),
    Events = persistent_unread_nested_events(Pid, Ref, [], Deadline),
    1 = erlang:trace(Pid, false, [garbage_collection]),
    Pid ! inspect,
    Result = receive {report, Pid, Value1, Value2, Flags} ->
        {payload,1,Old,Old,Other,Other,Literal,Literal} = Value1,
        {payload,2,Old,Old,Other,Other,Literal,Literal} = Value2,
        Received = persistent_unread_nested_info(Pid),
        Pid ! minor,
        receive {minor_done,Pid} -> ok after persistent_unread_nested_remaining(Deadline) -> error(minor_timeout) end,
        Minor = persistent_unread_nested_info(Pid),
        Pid ! full,
        receive {full_done,Pid} -> ok after persistent_unread_nested_remaining(Deadline) -> error(full_timeout) end,
        Full = persistent_unread_nested_info(Pid),
        {Mode, Flat, MemoryAfter-MemoryBefore, Before, After, Events,
         true, Flags, Received, Minor, Full}
    after persistent_unread_nested_remaining(Deadline) -> error(report_timeout) end,
    Pid ! stop,
    receive {'DOWN', Monitor, process, Pid, normal} -> ok
    after persistent_unread_nested_remaining(Deadline) -> error(down_timeout) end,
    true = persistent_term:erase(OtherKey),
    Result.

persistent_unread_nested_target(Parent, _Mode) ->
    true = erlang:garbage_collect(),
    Parent ! {ready, self()},
    receive inspect -> ok after 5000 -> error(inspect_timeout) end,
    M1 = receive {payload,1,_,_,_,_,_,_}=A -> A after 5000 -> error(first_timeout) end,
    M2 = receive {payload,2,_,_,_,_,_,_}=B -> B after 5000 -> error(second_timeout) end,
    V1 = element(3,M1), V2 = element(4,M1), V3 = element(3,M2),
    Flags = {erts_debug:same(element(1,element(2,V1)),element(2,element(2,V1))),
        erts_debug:same(V1,V2),erts_debug:same(V1,V3),
        erts_debug:same(element(2,V1),element(2,V2)),
        erts_debug:same(element(5,M1),element(6,M1)),
        erts_debug:same(element(5,M1),element(5,M2)),
        erts_debug:same(element(7,M1),element(8,M1)),
        erts_debug:same(element(7,M1),element(7,M2))},
    Parent ! {report,self(),M1,M2,Flags},
    receive minor -> true = erlang:garbage_collect(self(), [{type,minor}])
    after 5000 -> error(minor_timeout) end,
    Parent ! {minor_done,self()},
    receive full -> true = erlang:garbage_collect()
    after 5000 -> error(full_timeout) end,
    Parent ! {full_done,self()},
    receive stop -> {M1,M2} after 5000 -> error(stop_timeout) end.

persistent_unread_nested_info(Pid) ->
    {garbage_collection_info, Info} = process_info(Pid, garbage_collection_info),
    Info.
persistent_unread_nested_wait(Pid, Mode, Before, MemoryBefore, CopiedBytes, Deadline) ->
    Info=persistent_unread_nested_info(Pid), {memory,Memory}=process_info(Pid,memory),
    Ready=case Mode of
        on_heap -> proplists:get_value(old_heap_size,Info)>proplists:get_value(old_heap_size,Before);
        off_heap -> Memory>=MemoryBefore+CopiedBytes
    end,
    case Ready of
        true -> Info;
        false -> _=persistent_unread_nested_remaining(Deadline), erlang:yield(), persistent_unread_nested_wait(Pid,Mode,Before,MemoryBefore,CopiedBytes,Deadline)
    end.

persistent_unread_nested_events(Pid, Ref, Acc, Deadline) ->
    receive
        {trace,Pid,Tag,_Info} -> persistent_unread_nested_events(Pid,Ref,[Tag|Acc],Deadline);
        {trace_delivered,Pid,Ref} -> lists:reverse(Acc)
    after persistent_unread_nested_remaining(Deadline) -> error(trace_timeout) end.
persistent_unread_nested_remaining(Deadline) ->
    case Deadline-erlang:monotonic_time(millisecond) of
        N when N>0 -> N;
        _ -> error(unread_release_timeout)
    end.


%% Equal independently decoded heads stay distinct; repeated paths retain the
%% same head through persistent lookup, spawn arguments and local messages.
%% Rebinding a resident version must copy its inherited literal interiors,
%% while keeping aliases authored in the resident graph.
persistent_map_head_origins() ->
    Key = {?MODULE, map_heads},
    Encoded = term_to_binary(maps:from_list([{I, {I}} || I <- lists:seq(1,40)])),
    Raw = binary_to_term(Encoded),
    Twin = binary_to_term(Encoded),
    Joined = maps:put(extra, {erlang:unique_integer([positive]), Raw}, Raw),
    ok = persistent_term:put(Key, {Raw, Raw, Twin, Joined, {nested, Raw}}),
    Value = persistent_term:get(Key),
    {Old, _, _, _, _} = Value,
    ReboundKey = {?MODULE, map_heads_rebound},
    RuntimeLeaf = {erlang:unique_integer([positive])},
    Version = maps:put(extra, {RuntimeLeaf, RuntimeLeaf}, Old),
    ok = persistent_term:put(ReboundKey, {Old, Old, Version, Version}),
    Parent = self(),
    {Pid, Monitor} = spawn_monitor(fun() ->
        {CopiedA, CopiedB, VersionA, VersionB} = persistent_term:get(ReboundKey),
        {RuntimeA, RuntimeB} = maps:get(extra, VersionA),
        Rebound = {erts_debug:same(Old, CopiedA),
                   erts_debug:same(Old, VersionA),
                   erts_debug:same(maps:get(17, Old), maps:get(17, CopiedA)),
                   erts_debug:same(maps:get(17, Old), maps:get(17, VersionA)),
                   erts_debug:same(CopiedA, CopiedB),
                   erts_debug:same(VersionA, VersionB),
                   erts_debug:same(RuntimeA, RuntimeB),
                   CopiedA =:= Old andalso CopiedB =:= Old andalso
                       maps:get(17, VersionA) =:= maps:get(17, Old) andalso
                       map_size(VersionA) =:= 41},
        receive {map_heads, Received} ->
            Lookup = persistent_term:get(Key),
            {A, Alias, B, Updated, {nested, Nested}} = Lookup,
            Snapshot = persistent_term:get(),
            {_, SnapshotValue} = lists:keyfind(Key, 1, Snapshot),
            Parent ! {map_heads_report, self(),
                {erts_debug:same(Value, Received),
                 erts_debug:same(Received, Lookup),
                 erts_debug:same(Lookup, SnapshotValue),
                 erts_debug:same(A, Alias), erts_debug:same(A, B),
                 erts_debug:same(A, Updated), erts_debug:same(A, Nested),
                 erts_debug:same(A, element(2, maps:get(extra, Updated))),
                 A =:= B andalso map_size(A) =:= 40 andalso
                     map_size(Updated) =:= 41 andalso maps:get(17, Updated) =:= {17}},
                Rebound}
        after 5000 -> error(map_heads_receive_timeout) end
    end),
    Pid ! {map_heads, Value},
    Result = receive {map_heads_report, Pid, Heads, Rebound} -> {Heads, Rebound}
    after 5000 -> error(map_heads_report_timeout) end,
    receive {'DOWN', Monitor, process, Pid, normal} -> ok
    after 5000 -> error(map_heads_down_timeout) end,
    true = persistent_term:erase(ReboundKey),
    true = persistent_term:erase(Key),
    Result.

%% Direct literal roots and resident map versions retain one shared payload
%% when erase copies the retired area. Inspect the actual receiver's values.
persistent_map_version_release() ->
    Key = {?MODULE, map_versions},
    OtherKey = {?MODULE, map_versions_other},
    Leaf = {erlang:unique_integer([positive]), binary:copy(<<73>>, 1024)},
    Map = maps:from_list([{I, Leaf} || I <- lists:seq(1,40)]),
    ok = persistent_term:put(Key, Map),
    ok = persistent_term:put(OtherKey, {unrelated, Leaf}),
    Parent = self(),
    Deadline = erlang:monotonic_time(millisecond) + 5000,
    {Pid, Monitor} = spawn_opt(fun() ->
        Original = persistent_term:get(Key),
        Again = persistent_term:get(Key),
        First = maps:put(1, first_version, Original),
        Second = maps:put(2, second_version, First),
        Other = persistent_term:get(OtherKey),
        Module = persistent_unread_literal(),
        Before = persistent_map_version_identity(Original, Again, First, Second),
        Parent ! {map_versions_ready, self(), Before},
        receive inspect ->
            After = persistent_map_version_identity(Original, Again, First, Second),
            Parent ! {map_versions_report, self(),
                {After, erts_debug:same(Other, persistent_term:get(OtherKey)),
                 erts_debug:same(Module, persistent_unread_literal()),
                 maps:get(1, First) =:= first_version andalso
                 maps:get(2, Second) =:= second_version andalso
                 map_size(Original) =:= 40 andalso
                 byte_size(element(2, maps:get(17, Second))) =:= 1024}},
            receive stop -> {Original, Again, First, Second, Other, Module} end
        after 5000 -> error(map_versions_inspect_timeout) end
    end, [monitor, {min_heap_size, 10000}]),
    Before = receive {map_versions_ready, Pid, Flags} -> Flags
    after persistent_release_remaining(Deadline) -> error(map_versions_ready_timeout) end,
    true = persistent_term:erase(Key),
    _ = persistent_release_wait(Pid, Deadline),
    Pid ! inspect,
    After = receive {map_versions_report, Pid, Report} -> Report
    after persistent_release_remaining(Deadline) -> error(map_versions_report_timeout) end,
    Pid ! stop,
    receive {'DOWN', Monitor, process, Pid, normal} -> ok
    after persistent_release_remaining(Deadline) -> error(map_versions_down_timeout) end,
    true = persistent_term:erase(OtherKey),
    {Before, After}.

persistent_map_version_identity(Original, Again, First, Second) ->
    Leaf = maps:get(17, Original),
    {erts_debug:same(Original, Again),
     erts_debug:same(Original, First), erts_debug:same(First, Second),
     erts_debug:same(Leaf, maps:get(18, Original)),
     erts_debug:same(Leaf, maps:get(17, First)),
     erts_debug:same(Leaf, maps:get(17, Second))}.

%% Keep a resident map version and an unread self-message rooted through
%% retirement of their shared persistent literal and two collection modes.
shared_map_unread_accounting() ->
    [shared_map_unread_probe(Shape, Mode, Limit) ||
        Shape <- [flat, hamt], Mode <- [on_heap, off_heap],
        Limit <- [survive, kill]].

shared_map_unread_base(flat) -> #{1 => one, 2 => two, 3 => three};
shared_map_unread_base(hamt) -> map_age_base().

shared_map_unread_probe(Shape, Mode, Limit) ->
    Key = {?MODULE, shared_map_unread, Shape, Mode, Limit},
    Leaf = {erlang:unique_integer([positive]), binary:copy(<<73>>, 1600000)},
    Map = maps:put(bin, Leaf, shared_map_unread_base(Shape)),
    ok = persistent_term:put(Key, Map),
    Parent = self(),
    Deadline = erlang:monotonic_time(millisecond) + 5000,
    {Pid, Monitor} = spawn_opt(fun() ->
        Original = persistent_term:get(Key),
        Version = maps:put(1, updated, Original),
        self() ! {unread_map, Original},
        Parent ! {shared_ready, self()},
        receive {limit, Include} ->
            process_flag(max_heap_size, #{size => 100000, kill => true,
                error_logger => false, include_shared_binaries => Include})
        after 5000 -> error(shared_limit_timeout) end,
        Parent ! {shared_limited, self()},
        receive inspect ->
            Received = receive {unread_map, Value} -> Value
                       after 5000 -> error(shared_payload_timeout) end,
            OriginalLeaf = maps:get(bin, Original),
            VersionLeaf = maps:get(bin, Version),
            ReceivedLeaf = maps:get(bin, Received),
            Report = {erts_debug:same(Original, Received),
                erts_debug:same(OriginalLeaf, VersionLeaf),
                erts_debug:same(OriginalLeaf, ReceivedLeaf),
                Original =:= Received, maps:get(1, Version) =:= updated,
                byte_size(element(2, ReceivedLeaf)), map_size(Original)},
            Parent ! {shared_report, self(), Report},
            receive stop -> {Original, Version, Received} end
        after 5000 -> error(shared_inspect_timeout) end
    end, [monitor, {min_heap_size, 10000}, {message_queue_data, Mode}]),
    receive {shared_ready, Pid} -> ok
    after persistent_release_remaining(Deadline) -> error(shared_ready_timeout) end,
    {0, {0, 0}} = persistent_release_info(Pid),
    true = persistent_term:erase(Key),
    _ = persistent_release_wait(Pid, Deadline),
    Pid ! {limit, Limit =:= kill},
    receive {shared_limited, Pid} -> ok
    after persistent_release_remaining(Deadline) -> error(shared_limited_timeout) end,
    Before = map_binary_usage(Pid),
    Minor = erlang:garbage_collect(Pid, [{type, minor}]),
    MinorUsage = map_binary_usage(Pid),
    Full = erlang:garbage_collect(Pid, [{type, major}]),
    FullUsage = map_binary_usage(Pid),
    Final = erlang:garbage_collect(Pid, [{type, major}]),
    Result = case Limit of
        survive ->
            Pid ! inspect,
            Report = receive {shared_report, Pid, Value} -> Value
                     after persistent_release_remaining(Deadline) -> error(shared_report_timeout) end,
            Pid ! stop,
            receive {'DOWN', Monitor, process, Pid, normal} -> ok
            after persistent_release_remaining(Deadline) -> error(shared_down_timeout) end,
            Report;
        kill ->
            receive {'DOWN', Monitor, process, Pid, Reason} -> Reason
            after persistent_release_remaining(Deadline) -> error(shared_kill_timeout) end
    end,
    {Shape, Mode, Limit, Before, Minor, MinorUsage, Full, FullUsage, Final, Result}.

%% OTP charges magic binary orig_size at birth and when a collection moves its
%% reference. Set the limit after creation so this exercises collection.
magic_backing_limits() ->
    [{Kind, Count, Include, magic_backing_probe(Kind, Count, Include)} ||
        Kind <- [atomics, counters, write_concurrency], Count <- [100, 200000],
        Include <- [false, true]].

magic_backing_probe(Kind, Count, Include) ->
    Parent = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        Value = magic_backing_new(Kind, Count),
        process_flag(max_heap_size, #{size => 10000, kill => true,
            error_logger => false, include_shared_binaries => Include}),
        true = erlang:garbage_collect(),
        Parent ! {magic_completed, self(), magic_backing_get(Kind, Value)}
    end),
    magic_backing_result(Pid, Ref).

magic_backing_new(atomics, Count) -> atomics:new(Count, []);
magic_backing_new(counters, Count) -> counters:new(Count, [atomics]);
magic_backing_new(write_concurrency, Count) -> counters:new(Count, [write_concurrency]).

magic_backing_get(atomics, Value) -> atomics:get(Value, 1);
magic_backing_get(_, Value) -> counters:get(Value, 1).

magic_backing_result(Pid, Ref) ->
    receive
        {magic_completed, Pid, 0} ->
            receive {'DOWN', Ref, process, Pid, normal} -> completed
            after 5000 -> error(magic_down_timeout) end;
        {'DOWN', Ref, process, Pid, killed} -> killed
    after 5000 -> error(magic_result_timeout) end.

%% Recover a live same-VM magic reference from ETF after setting the limit.
magic_recovery_limits() ->
    [{Include, magic_recovery_probe(Include)} || Include <- [false, true]].

magic_recovery_probe(Include) ->
    Parent = self(),
    Value = atomics:new(200000, []),
    Encoded = term_to_binary(Value),
    {Pid, Ref} = spawn_monitor(fun() ->
        process_flag(max_heap_size, #{size => 10000, kill => true,
            error_logger => false, include_shared_binaries => Include}),
        Parent ! {magic_ready, self()},
        receive {magic_encoded, Binary} ->
            Recovered = binary_to_term(Binary),
            true = erlang:garbage_collect(),
            Parent ! {magic_completed, self(), atomics:get(Recovered, 1)}
        after 5000 -> error(magic_encoded_timeout) end
    end),
    receive {magic_ready, Pid} -> Pid ! {magic_encoded, Encoded}
    after 5000 -> error(magic_ready_timeout) end,
    Result = magic_backing_result(Pid, Ref),
    0 = atomics:get(Value, 1),
    Result.

%% Sibling versions share both a binary and a magic reference through literal
%% release while an original map remains in the receiver's unread queue.
shared_map_magic_accounting() ->
    [shared_map_magic_probe(Shape, Mode, Include) ||
        Shape <- [flat, hamt], Mode <- [on_heap, off_heap],
        Include <- [false, true]].

shared_map_magic_probe(Shape, Mode, Include) ->
    Key = {?MODULE, shared_map_magic, Shape, Mode, Include},
    Magic = atomics:new(200000, []),
    Leaf = {binary:copy(<<73>>, 1024), Magic},
    Map = maps:put(magic_leaf, Leaf, shared_map_unread_base(Shape)),
    ok = persistent_term:put(Key, Map),
    Parent = self(),
    Deadline = erlang:monotonic_time(millisecond) + 5000,
    {Pid, Monitor} = spawn_opt(fun() ->
        Original = persistent_term:get(Key),
        First = maps:put(1, first, Original),
        Second = maps:put(2, second, Original),
        self() ! {magic_unread, Original},
        Parent ! {magic_map_ready, self()},
        receive magic_map_limit ->
            process_flag(max_heap_size, #{size => 100000, kill => true,
                error_logger => false, include_shared_binaries => Include})
        after 5000 -> error(magic_map_limit_timeout) end,
        Parent ! {magic_map_limited, self()},
        receive magic_map_inspect ->
            Received = receive {magic_unread, Value} -> Value
                       after 5000 -> error(magic_map_unread_timeout) end,
            OriginalLeaf = maps:get(magic_leaf, Original),
            FirstLeaf = maps:get(magic_leaf, First),
            SecondLeaf = maps:get(magic_leaf, Second),
            ReceivedLeaf = maps:get(magic_leaf, Received),
            Report = {erts_debug:same(OriginalLeaf, FirstLeaf),
                erts_debug:same(OriginalLeaf, SecondLeaf),
                erts_debug:same(OriginalLeaf, ReceivedLeaf),
                Original =:= Received, maps:get(1, First) =:= first,
                maps:get(2, Second) =:= second,
                byte_size(element(1, ReceivedLeaf)),
                atomics:get(element(2, ReceivedLeaf), 1)},
            Parent ! {magic_map_report, self(), Report},
            receive magic_map_stop -> {Original, First, Second, Received} end
        after 5000 -> error(magic_map_inspect_timeout) end
    end, [monitor, {min_heap_size, 10000}, {message_queue_data, Mode}]),
    receive {magic_map_ready, Pid} -> ok
    after persistent_release_remaining(Deadline) -> error(magic_map_ready_timeout) end,
    true = persistent_term:erase(Key),
    _ = persistent_release_wait(Pid, Deadline),
    Pid ! magic_map_limit,
    receive {magic_map_limited, Pid} -> ok
    after persistent_release_remaining(Deadline) -> error(magic_map_limited_timeout) end,
    Before = map_binary_usage(Pid),
    Minor = erlang:garbage_collect(Pid, [{type, minor}]),
    MinorUsage = map_binary_usage(Pid),
    Full = erlang:garbage_collect(Pid, [{type, major}]),
    Result = case process_info(Pid, status) of
        undefined ->
            receive {'DOWN', Monitor, process, Pid, Reason} -> Reason
            after persistent_release_remaining(Deadline) -> error(magic_map_kill_timeout) end;
        _ ->
            FullUsage = map_binary_usage(Pid),
            Final = erlang:garbage_collect(Pid, [{type, major}]),
            case process_info(Pid, status) of
                undefined ->
                    receive {'DOWN', Monitor, process, Pid, Reason} -> {FullUsage, Final, Reason}
                    after persistent_release_remaining(Deadline) -> error(magic_map_final_kill_timeout) end;
                _ ->
                    Pid ! magic_map_inspect,
                    Report = receive {magic_map_report, Pid, Value} -> Value
                             after persistent_release_remaining(Deadline) -> error(magic_map_report_timeout) end,
                    Pid ! magic_map_stop,
                    receive {'DOWN', Monitor, process, Pid, normal} -> ok
                    after persistent_release_remaining(Deadline) -> error(magic_map_down_timeout) end,
                    {FullUsage, Final, Report}
            end
    end,
    0 = atomics:get(Magic, 1),
    {Shape, Mode, Include, Before, Minor, MinorUsage, Full, Result}.

%% An unread copied shell in an off-heap message stays deferred until the
%% receiver actually collects it after dequeue. An on-heap shell moves during
%% the first collection, while the message is still unread.
magic_unread_carrier() ->
    [magic_unread_carrier_probe(Mode) || Mode <- [on_heap, off_heap]].

magic_unread_carrier_probe(Mode) ->
    Parent = self(),
    Magic = atomics:new(200000, []),
    {Pid, Ref} = spawn_opt(fun() ->
        receive magic_carrier_go -> ok
        after 5000 -> error(magic_carrier_go_timeout) end,
        %% Baseline sampled after the parent's remote pre-collection (it runs
        %% before `magic_carrier_go` is sent): the deltas below therefore span
        %% dequeue and the receiver's own collection, not message arrival.
        Before = map_binary_usage(self()),
        receive {magic_carrier_value, Value} ->
            Dequeued = map_binary_usage(self()),
            true = erlang:garbage_collect(),
            Collected = map_binary_usage(self()),
            Parent ! {magic_carrier_report, self(), Before, Dequeued,
                      Collected, atomics:get(Value, 1)}
        after 5000 -> error(magic_carrier_value_timeout) end
    end, [monitor, {message_queue_data, Mode}]),
    Pid ! {magic_carrier_value, Magic},
    true = erlang:garbage_collect(Pid),
    Pid ! magic_carrier_go,
    Result = receive {magic_carrier_report, Pid, Before, Dequeued, Collected, N} ->
        {Before, Dequeued, Collected, N}
    after 5000 -> error(magic_carrier_report_timeout) end,
    receive {'DOWN', Ref, process, Pid, normal} -> ok
    after 5000 -> error(magic_carrier_down_timeout) end,
    0 = atomics:get(Magic, 1),
    {Mode, Result}.

%% Observe each producer with enough ordinary and binary virtual heap to avoid
%% collection between producing the reference and observing its credit. The
%% minima are a best-effort precondition: the probe asserts the before/after
%% credit delta itself, not a collection count across the interval.
magic_birth_and_recovery_credit() ->
    [magic_birth_credit(Kind) || Kind <- [atomics, counters, write_concurrency]]
        ++ [magic_recovery_credit()].

magic_birth_credit(Kind) ->
    Parent = self(),
    {Pid, Ref} = spawn_opt(fun() ->
        Before = map_binary_usage(self()),
        Value = magic_backing_new(Kind, 200000),
        After = map_binary_usage(self()),
        Parent ! {magic_credit, self(), Before, After,
                  magic_backing_get(Kind, Value)}
    end, [monitor, {min_heap_size, 10000}, {min_bin_vheap_size, 1000000}]),
    magic_credit_result(Kind, Pid, Ref).

magic_recovery_credit() ->
    Parent = self(),
    Original = atomics:new(200000, []),
    Encoded = term_to_binary(Original),
    {Pid, Ref} = spawn_opt(fun() ->
        receive {magic_credit_encoded, Binary} ->
            Before = map_binary_usage(self()),
            Recovered = binary_to_term(Binary),
            After = map_binary_usage(self()),
            Parent ! {magic_credit, self(), Before, After,
                      atomics:get(Recovered, 1)}
        after 5000 -> error(magic_credit_encoded_timeout) end
    end, [monitor, {min_heap_size, 10000}, {min_bin_vheap_size, 1000000}]),
    Pid ! {magic_credit_encoded, Encoded},
    Result = magic_credit_result(recovery, Pid, Ref),
    0 = atomics:get(Original, 1),
    Result.

magic_credit_result(Kind, Pid, Ref) ->
    Result = receive {magic_credit, Pid, Before, After, Value} ->
        {Kind, Before, After, Value}
    after 5000 -> error(magic_credit_timeout) end,
    receive {'DOWN', Ref, process, Pid, normal} -> ok
    after 5000 -> error(magic_credit_down_timeout) end,
    Result.
