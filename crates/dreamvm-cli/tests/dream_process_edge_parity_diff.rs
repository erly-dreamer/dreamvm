//! Focused OTP differential for monitor flushing, PID locality, registration
//! liveness, ordered process information, local spawn monitoring, and
//! timer arming and access option validation.

mod support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r##"#!/usr/bin/env escript
%%! -noshell

has_monitor_message(Ref, [{_, R, _, _, _} | _]) when R =:= Ref -> true;
has_monitor_message(Ref, [_ | Rest]) -> has_monitor_message(Ref, Rest);
has_monitor_message(_, []) -> false.

wait_monitor_message(_, 0) -> timeout;
wait_monitor_message(Ref, Left) ->
    {messages, Messages} = process_info(self(), messages),
    case has_monitor_message(Ref, Messages) of
        true -> queued;
        false -> timer:sleep(1), wait_monitor_message(Ref, Left - 1)
    end.

flush_tail(Ref) -> demonitor(Ref, [flush, info]).

send_fun_error(Function, Arguments) ->
    try apply(Function, Arguments) of _ -> unexpected_success
    catch error:badarg:Stack ->
        [{Module, FrameFunction, FrameArguments, _} | _] = Stack,
        {Module, FrameFunction, length(FrameArguments), FrameArguments =:= Arguments}
    end.

send_error(Function, Arguments) ->
    try apply(erlang, Function, Arguments) of _ -> unexpected_success
    catch error:badarg:Stack ->
        [{Module, FrameFunction, FrameArguments, _} | _] = Stack,
        {Module, FrameFunction, length(FrameArguments), FrameArguments =:= Arguments}
    end.

timer_error(Function, Arguments) ->
    try apply(erlang, Function, Arguments) of _ -> unexpected_success
    catch
        error:badarg:Stack ->
            [{erlang, Function, Arguments, Location} | _] = Stack,
            Info = proplists:get_value(error_info, Location, #{}),
            {badarg, maps:get(cause, Info, none), maps:get(module, Info, none)}
    end.

timer_delivery(Function, Time, Options, Message) ->
    Arguments = case Options of
        no_options -> [Time, self(), Message];
        _ -> [Time, self(), Message, Options]
    end,
    Ref = apply(erlang, Function, Arguments),
    receive
        {timeout, Ref, Message} when Function =:= start_timer -> wrapped;
        Message when Function =:= send_after -> bare
    after 2000 -> timeout
    end.

info_error(Key) ->
    try process_info(self(), Key) of _ -> unexpected_success
    catch error:badarg -> badarg end.

wait_hibernated(_, 0) -> timeout;
wait_hibernated(Pid, Left) ->
    case process_info(Pid, current_function) of
        {current_function, {erlang, hibernate, 3}} -> hibernated;
        _ -> timer:sleep(1), wait_hibernated(Pid, Left - 1)
    end.

main(_) ->
    io:format("process_iterator_initial|~p~n", [erlang:processes_iterator()]),

    Target1 = spawn(fun() -> receive stop -> ok end end),
    LivePids = processes(),
    io:format("processes_live_membership|~p~n", [{lists:member(self(), LivePids),
        lists:member(Target1, LivePids), length(LivePids) =:= length(lists:usort(LivePids))}]),
    Ref1 = monitor(process, Target1, [{tag, custom_down}]),
    exit(Target1, kill),
    queued = wait_monitor_message(Ref1, 2000),
    true = demonitor(Ref1, [flush]),
    Flush = receive {_, Ref1, _, _, _} -> left_behind after 0 -> flushed end,
    io:format("custom_tag_flush|~p~n", [Flush]),

    FreshRef = make_ref(),
    <<131, 90, RefWords:16, 119, RefNodeLen:8, RefNode:RefNodeLen/binary,
      RefCreation:32, RefIds/binary>> = term_to_binary(FreshRef),
    OtherRefNode = <<"other@nowhere">>,
    ForeignRef = binary_to_term(<<131, 90, RefWords:16, 119,
                                  (byte_size(OtherRefNode)):8, OtherRefNode/binary,
                                  RefCreation:32, RefIds/binary>>),
    StaleRef = binary_to_term(<<131, 90, RefWords:16, 119, RefNodeLen:8,
                                RefNode/binary, (RefCreation bxor 1):32,
                                RefIds/binary>>),
    MagicRef = atomics:new(1, []),
    Demonitor = fun(Ref) ->
        try {demonitor(Ref), demonitor(Ref, [info])}
        catch error:badarg -> badarg end
    end,
    io:format("demonitor_reference_kinds|~p~n",
              [{Demonitor(FreshRef), Demonitor(ForeignRef),
                Demonitor(StaleRef), Demonitor(MagicRef)}]),

    %% OTP flushes the first matching five-tuple, regardless of its tag or
    %% origin. The receive also fetches self-send arrivals still in transit.
    self() ! {user_first, FreshRef, any, object, reason},
    self() ! {user_second, FreshRef, any, object, reason},
    false = demonitor(FreshRef, [flush, info, flush]),
    OrdinaryFlush = receive
        {user_first, FreshRef, _, _, _} -> wrong_first
    after 0 ->
        receive {user_second, FreshRef, _, _, _} -> first_only
        after 0 -> wrong_second end
    end,
    self() ! {user_magic, MagicRef, any, object, reason},
    true = demonitor(MagicRef, [flush]),
    MagicFlush = receive {user_magic, MagicRef, _, _, _} -> left_behind
                 after 0 -> flushed end,
    io:format("demonitor_user_tuple_flush|~p~n", [{OrdinaryFlush, MagicFlush}]),

    TailRef = make_ref(),
    self() ! {user_tail, TailRef, any, object, reason},
    false = flush_tail(TailRef),
    TailFlush = receive {user_tail, TailRef, _, _, _} -> left_behind
                after 0 -> flushed end,
    ApplyRef = make_ref(),
    self() ! {user_apply, ApplyRef, any, object, reason},
    false = apply(fun erlang:demonitor/2, [ApplyRef, [flush, info]]),
    ApplyFlush = receive {user_apply, ApplyRef, _, _, _} -> left_behind
                 after 0 -> flushed end,
    LiveTarget = spawn(fun() -> receive stop -> ok end end),
    LiveRef = monitor(process, LiveTarget),
    InvalidOptions = try demonitor(LiveRef, [flush | bad_tail]) of
        _ -> unexpected_success
    catch error:badarg -> badarg end,
    DuplicateOptions = demonitor(LiveRef, [info, flush, info]),
    Inactive = demonitor(LiveRef, [info]),
    LiveTarget ! stop,
    io:format("demonitor_continuations_options|~p~n",
              [{TailFlush, ApplyFlush, InvalidOptions, DuplicateOptions, Inactive}]),

    Target2 = spawn(fun() -> receive after infinity -> ok end end),
    exit(Target2, kill),
    false = is_process_alive(Target2),
    Register = try register(observed_dead_name, Target2) of
        true -> unregister(observed_dead_name), unexpected_success
    catch
        error:badarg -> badarg
    end,
    io:format("register_observed_dead|~p~n", [Register]),

    %% NEW_PID_EXT with this node's atom and another creation is an old local
    %% incarnation. A different node atom names a genuinely remote PID.
    <<131, 88, 119, NodeLen:8, Node:NodeLen/binary,
      Id:32, Serial:32, Creation:32>> = term_to_binary(self()),
    Stale = binary_to_term(<<131, 88, 119, NodeLen:8, Node/binary,
                             Id:32, Serial:32, (Creation bxor 1):32>>),
    RemoteNode = <<"other@nowhere">>,
    Remote = binary_to_term(<<131, 88, 119, (byte_size(RemoteNode)):8,
                              RemoteNode/binary, Id:32, Serial:32, Creation:32>>),
    Alive = fun(Pid) ->
        try is_process_alive(Pid) of Value -> Value
        catch error:badarg -> badarg end
    end,
    io:format("pid_locality|~p~n",
              [{node(Stale) =:= node(), Alive(Stale),
                node(Remote) =/= node(), Alive(Remote)}]),

    MonitorDown = fun(Target, ExpectedObject) ->
        MonitorRef = monitor(process, Target),
        receive
            {'DOWN', MonitorRef, process, Object, Reason} ->
                {Object =:= ExpectedObject, Reason}
        after 2000 -> timeout
        end
    end,
    RemoteName = try monitor(process, {edge_missing_monitor, 'unconnected@nowhere'}) of
        _ -> unexpected_success
    catch error:badarg -> badarg end,
    io:format("monitor_immediate_objects|~0p~n", [{
        MonitorDown(Target2, Target2), MonitorDown(Stale, Stale),
        MonitorDown(Remote, Remote),
        MonitorDown(edge_missing_monitor, {edge_missing_monitor, node()}),
        MonitorDown({edge_missing_monitor, node()}, {edge_missing_monitor, node()}),
        RemoteName}]),

    SelfMonitor = monitor(process, self()),
    true = register(edge_self_monitor, self()),
    SelfNameMonitor = monitor(process, edge_self_monitor),
    {monitors, SelfMonitors} = process_info(self(), monitors),
    io:format("monitor_self_no_relation|~0p~n", [{
        is_reference(SelfMonitor), is_reference(SelfNameMonitor),
        lists:member({process, self()}, SelfMonitors),
        lists:member({process, {edge_self_monitor, node()}}, SelfMonitors),
        demonitor(SelfMonitor, [info]), demonitor(SelfNameMonitor, [info])}]),
    true = unregister(edge_self_monitor),

    OldNameOwner = spawn(fun() -> receive after infinity -> ok end end),
    NewNameOwner = spawn(fun() -> receive stop_rebound_name -> ok end end),
    true = register(edge_rebound_monitor, OldNameOwner),
    StableNameMonitor = monitor(process, edge_rebound_monitor),
    {monitors, StableOrigin} = process_info(self(), monitors),
    true = unregister(edge_rebound_monitor),
    true = register(edge_rebound_monitor, NewNameOwner),
    exit(OldNameOwner, kill),
    StableDown = receive
        {'DOWN', StableNameMonitor, process, ObjectName, killed} ->
            ObjectName =:= {edge_rebound_monitor, node()}
    after 2000 -> timeout
    end,
    io:format("monitor_registered_name_rebind|~0p~n", [{
        lists:member({process, {edge_rebound_monitor, node()}}, StableOrigin),
        StableDown, whereis(edge_rebound_monitor) =:= NewNameOwner,
        is_process_alive(NewNameOwner)}]),
    true = unregister(edge_rebound_monitor),
    NewNameOwner ! stop_rebound_name,

    IdentityBadarg = fun(Function, Text) ->
        try apply(erlang, Function, [Text]) of _ -> unexpected_success
        catch error:badarg -> badarg end
    end,
    RemotePort = binary_to_term(<<131, 89, 119, (byte_size(RemoteNode)):8,
                                  RemoteNode/binary, 17:64, Creation:32>>),
    RemoteRef = binary_to_term(<<131, 90, 3:16, 119, (byte_size(RemoteNode)):8,
                                 RemoteNode/binary, Creation:32, 1:32, 0:32, 3:32>>),
    io:format("identity_text_boundaries|~0p~n", [{
        pid_to_list(list_to_pid("<18446744073709551616.18446744073709551616.0>")),
        port_to_list(list_to_port("#Port<4294967296.18446744073709551616>")),
        ref_to_list(list_to_ref("#Ref<0.18446744073709551616.0.1>")),
        list_to_pid("<0.17.0>" ++ [0,255]) =:= list_to_pid("<0.17.0>"),
        list_to_port("#Port<0.17>" ++ [0,255]) =:= list_to_port("#Port<0.17>"),
        list_to_ref("#Ref<0.3.0.1>" ++ [0,255]) =:= list_to_ref("#Ref<0.3.0.1>"),
        IdentityBadarg(list_to_pid, pid_to_list(Remote)),
        IdentityBadarg(list_to_port, port_to_list(RemotePort)),
        IdentityBadarg(list_to_ref, ref_to_list(RemoteRef))}]),

    SystemQuery = fun(Pid) ->
        try erts_internal:is_system_process(Pid) of Value -> Value
        catch error:badarg -> badarg end
    end,
    SystemParent = self(),
    SystemPid = erts_internal:spawn_system_process(erlang, apply,
        [fun() ->
            SystemParent ! {system_ready, self(), erts_internal:is_system_process(self())},
            receive after infinity -> ok end
         end, []]),
    SystemSelf = receive {system_ready, SystemPid, Value} -> Value
                 after 2000 -> timeout end,
    SystemLive = SystemQuery(SystemPid),
    OrdinarySystem = spawn(fun() -> receive stop_system_probe -> ok end end),
    OrdinaryQuery = SystemQuery(OrdinarySystem),
    OrdinarySystemMonitor = monitor(process, OrdinarySystem),
    OrdinarySystem ! stop_system_probe,
    receive {'DOWN', OrdinarySystemMonitor, process, OrdinarySystem, _} -> ok
    after 2000 -> timeout end,
    io:format("system_process_query|~p~n", [{SystemSelf, SystemLive,
        OrdinaryQuery, SystemQuery(OrdinarySystem), SystemQuery(Stale),
        SystemQuery(Remote), SystemQuery(not_a_pid)}]),

    Abandon = fun(Request) ->
        try spawn_request_abandon(Request)
        catch error:badarg -> badarg end
    end,
    io:format("spawn_request_abandon_unknown|~p~n",
              [{Abandon(make_ref()), Abandon(not_a_reference)}]),

    NameOwner = spawn(fun() -> receive stop_name_owner -> ok end end),
    1 = erlang:trace(NameOwner, true, [procs, {tracer, self()}]),
    true = register(edge_registered_owner, NameOwner),
    RegisterTrace = receive
        {trace, NameOwner, register, edge_registered_owner} -> register
    after 2000 -> timeout
    end,
    OccupiedCause = element(2, timer_error(register, [edge_registered_owner, self()])),
    NamedCause = element(2, timer_error(register, [edge_other_name, NameOwner])),
    true = unregister(edge_registered_owner),
    UnregisterTrace = receive
        {trace, NameOwner, unregister, edge_registered_owner} -> unregister
    after 2000 -> timeout
    end,
    io:format("name_registry_transactions|~0p~n",
              [{whereis(edge_registered_owner), OccupiedCause, NamedCause,
                RegisterTrace, UnregisterTrace}]),
    1 = erlang:trace(NameOwner, false, [procs]),
    NameOwner ! stop_name_owner,

    DefaultInfo = process_info(self()),
    DefaultKeys = [Key || {Key, _} <- DefaultInfo],
    false = lists:keymember(registered_name, 1, DefaultInfo),
    register(process_info_probe, self()),
    RegisteredNamesBefore = lists:member(process_info_probe, registered()),
    RegisteredInfo = process_info(self()),
    RegisteredName = proplists:get_value(registered_name, RegisteredInfo),
    RegisteredFirst = element(1, hd(RegisteredInfo)),
    unregister(process_info_probe),
    RegisteredNamesAfter = lists:member(process_info_probe, registered()),
    io:format("registered_names_snapshot|~p~n",
              [{RegisteredNamesBefore, RegisteredNamesAfter}]),
    {DeadInfoPid, DeadInfoRef} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', DeadInfoRef, process, DeadInfoPid, _} -> ok end,

    GroupTarget = spawn(fun() -> receive stop_group_target -> ok end end),
    GroupRef = make_ref(),
    ok = erts_internal:group_leader(self(), GroupTarget, GroupRef),
    GroupReply = receive {GroupRef, GroupStatus} -> GroupStatus
        after 3000 -> no_group_reply end,
    GroupChanged = process_info(GroupTarget, group_leader) == {group_leader, self()},
    GroupTarget ! stop_group_target,
    DeadGroupRef = make_ref(),
    ok = erts_internal:group_leader(self(), DeadInfoPid, DeadGroupRef),
    DeadGroupReply = receive {DeadGroupRef, DeadGroupStatus} -> DeadGroupStatus
        after 3000 -> no_dead_group_reply end,
    io:format("group_leader_signal|~0p~n", [{GroupReply, GroupChanged, DeadGroupReply}]),
    BadInfo = try process_info(not_a_pid) of
        _ -> unexpected_success
    catch
        error:badarg -> badarg
    end,
    io:format("process_info_default|~0p~n",
              [{DefaultKeys, proplists:get_value(trap_exit, DefaultInfo),
                RegisteredFirst, RegisteredName, process_info(DeadInfoPid), BadInfo}]),

    %% These are the live consumer keys used by observer and recon. The
    %% values include VM-dependent counters, so compare their contracts.
    InfoKeys = [binary, monitors, monitored_by, links, group_leader, dictionary,
        last_calls, memory, total_heap_size, heap_size, stack_size, min_heap_size,
        min_bin_vheap_size, garbage_collection, garbage_collection_info,
        message_queue_len, messages, current_function, current_location,
        current_stacktrace, initial_call, status, priority, reductions, trap_exit,
        error_handler, catchlevel, backtrace, magic_ref, async_dist, parent, label,
        max_heap_size, message_queue_data, fullsweep_after, sequential_trace_token,
        suspending, trace, priority_messages],
    InfoItems = process_info(self(), InfoKeys),
    HeapWords = proplists:get_value(heap_size, InfoItems),
    TotalWords = proplists:get_value(total_heap_size, InfoItems),
    MemoryBytes = proplists:get_value(memory, InfoItems),
    StackWords = proplists:get_value(stack_size, InfoItems),
    {reductions, BeforeBump} = process_info(self(), reductions),
    true = erlang:bump_reductions(2001),
    {reductions, AfterBump} = process_info(self(), reductions),
    {garbage_collection, Gc} = process_info(self(), garbage_collection),
    {garbage_collection_info, GcInfo} = process_info(self(), garbage_collection_info),
    {max_heap_size, MaxHeap} = process_info(self(), max_heap_size),
    {min_bin_vheap_size, BinFloor} = process_info(self(), min_bin_vheap_size),
    io:format("process_info_values|~w~n", [{
        [K || {K, _} <- InfoItems] =:= InfoKeys,
        lists:all(fun(K) -> {K, _} = process_info(self(), K), true end, InfoKeys),
        is_integer(HeapWords) andalso HeapWords >= 0,
        is_integer(TotalWords) andalso TotalWords >= HeapWords,
        is_integer(MemoryBytes) andalso MemoryBytes >= 0,
        is_integer(StackWords) andalso StackWords >= 0,
        AfterBump >= BeforeBump + 2001,
        proplists:get_value(status, InfoItems),
        proplists:get_value(priority, InfoItems),
        proplists:get_value(trap_exit, InfoItems),
        is_integer(proplists:get_value(catchlevel, InfoItems)),
        proplists:get_value(label, InfoItems),
        [K || {K, _} <- Gc], [K || {K, _} <- GcInfo],
        lists:sort(maps:keys(MaxHeap)),
        proplists:get_value(max_heap_size, Gc) =:= MaxHeap,
        BinFloor, proplists:get_value(min_bin_vheap_size, Gc),
        proplists:get_value(bin_vheap_block_size, GcInfo)}]),

    InfoOwner = self(),
    {InfoPid, InfoRef} = spawn_monitor(fun() ->
        put(info_lookup_key, {value, #{nested => [1, <<2,3>>]}}),
        InfoOwner ! {info_ready, self()},
        receive stop -> ok end
    end),
    receive {info_ready, InfoPid} -> ok end,
    InfoRequest = [registered_name, {dictionary, info_lookup_key},
        trap_exit, {dictionary, missing_info_key}, registered_name],
    true = link(InfoPid),
    InfoResult = process_info(InfoPid, InfoRequest),
    {links, InfoLinks} = process_info(InfoPid, links),
    {monitored_by, MonitoredBy} = process_info(InfoPid, monitored_by),
    io:format("process_info_requests|~w~n", [{
        process_info(self(), registered_name), process_info(InfoPid, []),
        process_info(InfoPid, {dictionary, info_lookup_key}),
        InfoResult, InfoLinks =:= [self()], MonitoredBy =:= [self()],
        [info_error([trap_exit, 42]), info_error([{unknown_key, value}]),
         info_error([trap_exit | bad_tail]), info_error(unknown_key)]}]),
    InfoPid ! stop,
    receive {'DOWN', InfoRef, process, InfoPid, normal} -> ok end,
    io:format("process_info_dead_keys|~w~n", [{
        process_info(InfoPid, trap_exit), process_info(InfoPid, InfoRequest)}]),

    {ExitingInfoPid, ExitingInfoRef} = spawn_monitor(fun() ->
        receive stop -> ok end
    end),
    exit(ExitingInfoPid, kill),
    io:format("process_info_exit_order|~w~n", [{
        process_info(ExitingInfoPid, [links, registered_name, trap_exit,
                                    message_queue_len, status, priority]),
        process_info(ExitingInfoPid, trap_exit)}]),
    receive {'DOWN', ExitingInfoRef, process, ExitingInfoPid, killed} -> ok end,

    InfoOne = fun(Pid) ->
        try process_info(Pid) of Info -> Info catch error:badarg -> badarg end
    end,
    InfoRead = fun(Pid, Key) ->
        try process_info(Pid, Key) of Info -> Info catch error:badarg -> badarg end
    end,
    io:format("process_info_locality|~w~n", [{
        InfoOne(Remote), InfoRead(Remote, priority),
        InfoOne(Stale), InfoRead(Stale, priority),
        InfoRead(Stale, unknown_key), InfoRead(InfoPid, unknown_key)}]),

    {sequential_trace_token, []} = process_info(self(), sequential_trace_token),
    0 = seq_trace:set_token(label, 17),
    false = seq_trace:set_token('receive', true),
    false = seq_trace:set_token(print, true),
    {sequential_trace_token, TraceToken} = process_info(self(), sequential_trace_token),
    TracePrior = seq_trace:set_token([]),
    {sequential_trace_token, ClearedToken} = process_info(self(), sequential_trace_token),
    TraceAgain = seq_trace:set_token([]),
    TraceBad = try erlang:seq_trace(sequential_trace_token, 7) of
        _ -> unexpected_success
    catch error:badarg -> badarg end,
    io:format("process_info_trace_token|~w~n", [{
        TraceToken =:= {6,17,0,self(),0}, TracePrior =:= TraceToken,
        ClearedToken, TraceAgain, TraceBad,
        process_info(self(), sequential_trace_token)}]),

    {HibernatePid, HibernateRef} = spawn_monitor(fun() ->
        erlang:hibernate(erlang, self, [])
    end),
    HibernateState = wait_hibernated(HibernatePid, 100),
    io:format("process_info_hibernated|~w~n", [{HibernateState,
        process_info(HibernatePid, current_function)}]),
    exit(HibernatePid, kill),
    receive {'DOWN', HibernateRef, process, HibernatePid, killed} -> ok end,

    {MfaPid, MfaRef} = spawn_monitor(erlang, self, []),
    MfaDown = receive
        {'DOWN', MfaRef, process, MfaPid, Reason} -> Reason
    after 2000 -> timeout
    end,
    InvalidMfa = try spawn_monitor(42, self, []) of
        _ -> unexpected_success
    catch
        error:badarg -> badarg
    end,
    io:format("spawn_monitor_mfa|~p~n",
              [{is_pid(MfaPid), is_reference(MfaRef), MfaDown, InvalidMfa}]),

    ZeroFunPid = spawn_opt(fun() -> receive stop -> ok end end, []),
    ZeroInitial = process_info(ZeroFunPid, initial_call),
    ZeroFunPid ! stop,
    io:format("spawn_opt_initial_call|~p~n",
              [{is_pid(ZeroFunPid), ZeroInitial}]),

    BadarityFun = fun(_) -> ok end,
    {FunPid, FunRef} = spawn_opt(BadarityFun, [monitor]),
    FunDown = receive
        {'DOWN', FunRef, process, FunPid,
         {{badarity, {BadarityFun, []}}, _}} -> badarity
    after 2000 -> timeout
    end,
    InvalidFun = try spawn_monitor(BadarityFun) of
        _ -> unexpected_success
    catch
        error:badarg -> badarg
    end,
    io:format("spawn_opt_fun|~p~n",
              [{is_pid(FunPid), is_reference(FunRef), FunDown, InvalidFun}]),

    SendMessage = {callable_send, #{nested => [1, {two, <<3,4>>}]}},
    Bang = fun erlang:'!'/2,
    SendReturned = Bang(self(), SendMessage),
    SendReceived = receive SendMessage -> true after 2000 -> timeout end,
    DirectBang = try Bang(dream_missing_send_name, SendMessage) of
        _ -> unexpected_success
    catch error:badarg:DirectBangStack ->
        [{BangModule, BangFunction, BangArguments, _} | _] = DirectBangStack,
        {BangModule, BangFunction, length(BangArguments),
         BangArguments =:= [dream_missing_send_name, SendMessage]}
    end,
    io:format("send_callable|~w~n", [{SendReturned =:= SendMessage, SendReceived,
        DirectBang,
        send_fun_error(Bang, [dream_missing_send_name, SendMessage]),
        send_error('!', [dream_missing_send_name, SendMessage]),
        send_error(send, [dream_missing_send_name, SendMessage]),
        send_error(send, [dream_missing_send_name, SendMessage, [nosuspend, noconnect]])}]),

    io:format("timer_delivery|~p~n", [[
        timer_delivery(start_timer, 0, no_options, start_three),
        timer_delivery(send_after, 0, no_options, send_three),
        timer_delivery(start_timer, 0, [{abs, true}, {abs, false}], start_four),
        timer_delivery(send_after, 0, [{abs, true}, {abs, false}], send_four),
        timer_delivery(start_timer, erlang:monotonic_time(millisecond) - 1,
                       [{abs, false}, {abs, true}], start_past),
        timer_delivery(send_after, erlang:monotonic_time(millisecond) - 1,
                       [{abs, false}, {abs, true}], send_past)
    ]]),
    TimerBegin = erlang:convert_time_unit(erlang:system_info(start_time),
                                         native, millisecond),
    TimerEnd = erlang:convert_time_unit(erlang:system_info(end_time),
                                       native, millisecond),
    EndRefs = [apply(erlang, F, [TimerEnd, self(), never, [{abs, true}]])
               || F <- [start_timer, send_after]],
    SignedRefs = [apply(erlang, F, [-1, self(), never, [{abs, true}]])
                  || F <- [start_timer, send_after]],
    Bounds = {lists:all(fun is_reference/1, EndRefs ++ SignedRefs),
              timer_delivery(start_timer, TimerBegin, [{abs, true}], start_begin),
              timer_delivery(send_after, TimerBegin, [{abs, true}], send_begin)},
    [erlang:cancel_timer(R) || R <- EndRefs ++ SignedRefs],
    io:format("timer_absolute_bounds|~p~n", [Bounds]),
    io:format("timer_validation|~w~n", [[
        [timer_error(F, [-1, 42, [{not_used, message}], [{unknown, true}]]),
         timer_error(F, [-1, 42, message, [{abs, false}]]),
         timer_error(F, [0, 42, message, []]),
         timer_error(F, [0, self(), message, [{abs, not_boolean}]]),
         timer_error(F, [0, self(), message, [{abs, true} | improper]]),
         timer_error(F, [0, self(), message, [{async, true}]]),
         timer_error(F, [TimerBegin - 1, self(), message, [{abs, true}]]),
         timer_error(F, [TimerEnd + 1, self(), message, [{abs, true}]]),
         timer_error(F, [1 bsl 80, self(), message]),
         timer_error(F, [-(1 bsl 80), self(), message, [{abs, true}]]),
         timer_error(F, [0.0, self(), message]),
         timer_error(F, [bad_time, 42, message])]
        || F <- [start_timer, send_after]
    ]]),
    DeadTimerRefs = lists:append([
        [apply(erlang, F, [60000, Target2, dead_destination]),
         apply(erlang, F, [60000, Target2, dead_destination, []])]
        || F <- [start_timer, send_after]]),
    [erlang:cancel_timer(R) || R <- DeadTimerRefs],
    io:format("timer_destination|~w~n", [{
        lists:all(fun is_reference/1, DeadTimerRefs),
        [[timer_error(F, [0, Remote, message]),
          timer_error(F, [0, Remote, message, []])]
         || F <- [start_timer, send_after]]
    }]),
    io:format("timer_relative_end|~w~n", [[
        timer_error(F, [TimerEnd - erlang:monotonic_time(millisecond) + 60000,
                        self(), never]) || F <- [start_timer, send_after]
    ]]),
    %% A registered destination is resolved on expiry, after arming.
    NameRef = erlang:send_after(100, dream_timer_late_name, late_name_message),
    true = register(dream_timer_late_name, self()),
    LateName = receive late_name_message -> true after 2000 -> timeout end,
    true = unregister(dream_timer_late_name),
    io:format("timer_late_name|~p~n", [{is_reference(NameRef), LateName}]),

    Timer = erlang:start_timer(60000, self(), never),
    Read = try erlang:read_timer(Timer, [{info, false}]) of
        _ -> unexpected_success
    catch
        error:badarg -> badarg
    end,
    Cancel = erlang:cancel_timer(Timer, [{info, false}]),
    io:format("timer_option_split|~p~n", [{Read, Cancel}]),

    Timer2 = erlang:start_timer(60000, self(), never),
    ok = erlang:read_timer(Timer2, [{async, true}]),
    AsyncRead = receive
        {read_timer, Timer2, Remaining} -> is_integer(Remaining)
    after 2000 -> timeout
    end,
    erlang:cancel_timer(Timer2),
    io:format("read_timer_async|~p~n", [AsyncRead]),

    MonitorTag = #{nested => [make_ref(), {tag, [1,2,3]}]},
    TaggedDown = fun(MonitorTarget, ExpectedObject) ->
        TaggedRef = monitor(process, MonitorTarget, [{tag, discarded}, {tag, MonitorTag}]),
        receive
            {MonitorTag, TaggedRef, process, TaggedObject, TaggedReason} ->
                {TaggedObject =:= ExpectedObject, TaggedReason}
        after 2000 -> timeout
        end
    end,
    io:format("monitor_options_tag|~0p~n", [{
        TaggedDown(Target2, Target2), TaggedDown(Stale, Stale),
        TaggedDown(Remote, Remote),
        TaggedDown(edge_missing_tagged_monitor, {edge_missing_tagged_monitor, node()})}]),
    MonitorAlias = fun(Mode) ->
        AliasTarget = spawn(fun() -> receive after infinity -> ok end end),
        AliasMonitor = monitor(process, AliasTarget, [{alias, explicit_unalias},
                                                     {alias, Mode}]),
        AliasMonitor ! {alias_reply, Mode},
        AliasDelivered = receive {alias_reply, Mode} -> true after 2000 -> timeout end,
        exit(AliasTarget, kill),
        false = is_process_alive(AliasTarget),
        AliasDown = case Mode of
            reply_demonitor -> receive {'DOWN', AliasMonitor, _, _, _} -> unexpected_down
                              after 0 -> none end;
            _ -> receive {'DOWN', AliasMonitor, process, AliasTarget, killed} -> killed
                 after 2000 -> timeout end
        end,
        {AliasDelivered, AliasDown, unalias(AliasMonitor), demonitor(AliasMonitor, [info])}
    end,
    io:format("monitor_options_alias|~0p~n", [{
        MonitorAlias(demonitor), MonitorAlias(reply_demonitor),
        MonitorAlias(explicit_unalias)}]),
    PriorityMarker = make_ref(),
    self() ! {ordinary_monitor_marker, PriorityMarker},
    PriorityMonitor = monitor(process, Target2, [priority, {tag, PriorityMarker}]),
    %% Priority orders messages already received. Ensure the asynchronous DOWN
    %% is in the mailbox before competing with the earlier ordinary message.
    WaitPriority = fun Loop(0) -> timeout;
                       Loop(Attempts) ->
                           {messages, PriorityMessages} = process_info(self(), messages),
                           case lists:any(fun
                               ({Tag, Ref, process, _, noproc}) ->
                                   Tag =:= PriorityMarker andalso Ref =:= PriorityMonitor;
                               (_) -> false
                           end, PriorityMessages) of
                               true -> ready;
                               false -> Loop(Attempts - 1)
                           end
                   end,
    ready = WaitPriority(1000),
    PriorityFirst = receive
        {PriorityMarker, PriorityMonitor, process, Target2, noproc} -> priority;
        {ordinary_monitor_marker, PriorityMarker} -> ordinary
    after 2000 -> timeout end,
    PrioritySecond = receive
        {PriorityMarker, PriorityMonitor, process, Target2, noproc} -> priority;
        {ordinary_monitor_marker, PriorityMarker} -> ordinary
    after 2000 -> timeout end,
    io:format("monitor_options_priority|~0p~n", [{PriorityFirst, PrioritySecond}]),
    BadMonitorOptions = fun(Options) ->
        try monitor(process, self(), Options) of _ -> unexpected_success
        catch error:badarg -> badarg end
    end,
    TaggedSelf = monitor(process, self(), [{tag, MonitorTag}]),
    io:format("monitor_options_validation|~0p~n", [{
        is_reference(TaggedSelf), demonitor(TaggedSelf, [info]),
        BadMonitorOptions([priority | improper]), BadMonitorOptions([unknown]),
        BadMonitorOptions([{alias, unknown}]), BadMonitorOptions([{tag}])}]),

    StaleExitPort = binary_to_term(<<131, 120, 119, NodeLen:8, Node/binary,
                                    1:64, (Creation bxor 1):32>>),
    ForeignExitPort = binary_to_term(<<131, 120, 119, (byte_size(RemoteNode)):8,
                                      RemoteNode/binary, 1:64, Creation:32>>),
    ExitPortResults = fun(PortTarget) ->
        [try apply(erlang, Function, Arguments) of ExitPortValue -> ExitPortValue
         catch error:badarg -> badarg end ||
            {Function, Arguments} <- [{exit, [PortTarget, normal]},
                                      {exit, [PortTarget, normal, [priority]]},
                                      {exit_signal, [PortTarget, normal]},
                                      {exit_signal, [PortTarget, normal, [priority]]}]]
    end,
    io:format("exit_external_ports|~0p~n", [{
        ExitPortResults(StaleExitPort), ExitPortResults(ForeignExitPort)}]),

    BadBump = fun(Value) ->
        try erlang:bump_reductions(Value) of Result -> Result
        catch error:badarg -> badarg end
    end,
    io:format("bump_reductions|~p~n",
              [{erlang:bump_reductions(0), erlang:bump_reductions(2001),
                BadBump(-1), BadBump(1 bsl 80)}]),
    halt(0).
"##;

#[test]
fn process_edge_semantics_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("process-edge-parity", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_eq!(
        otp,
        vec![
            "process_iterator_initial|{0,[]}",
            "processes_live_membership|{true,true,true}",
            "custom_tag_flush|flushed",
            "demonitor_reference_kinds|{{true,false},badarg,{true,false},{true,false}}",
            "demonitor_user_tuple_flush|{first_only,flushed}",
            "demonitor_continuations_options|{flushed,flushed,badarg,true,false}",
            "register_observed_dead|badarg",
            "pid_locality|{true,false,true,badarg}",
            "monitor_immediate_objects|{{true,noproc},{true,noproc},{true,noconnection},{true,noproc},{true,noproc},badarg}",
            "monitor_self_no_relation|{true,true,false,false,false,false}",
            "monitor_registered_name_rebind|{true,true,true,true}",
            "identity_text_boundaries|{\"<0.0.0>\",\"#Port<0.0>\",\"#Ref<0.0.0.1>\",true,true,true,badarg,badarg,badarg}",
            "system_process_query|{true,true,false,false,false,badarg,badarg}",
            "spawn_request_abandon_unknown|{false,badarg}",
            "name_registry_transactions|{undefined,none,registered_name,register,unregister}",
            "registered_names_snapshot|{true,false}",
            "group_leader_signal|{true,true,badarg}",
            "process_info_default|{[current_function,initial_call,status,\
message_queue_len,links,dictionary,trap_exit,error_handler,priority,\
group_leader,total_heap_size,heap_size,stack_size,reductions,\
garbage_collection,suspending],false,registered_name,process_info_probe,undefined,badarg}",
            "process_info_values|{true,true,true,true,true,true,true,running,normal,false,true,undefined,[max_heap_size,min_bin_vheap_size,min_heap_size,fullsweep_after,minor_gcs],[old_heap_block_size,heap_block_size,mbuf_size,recent_size,stack_size,old_heap_size,heap_size,bin_vheap_size,bin_vheap_block_size,bin_old_vheap_size,bin_old_vheap_block_size],[error_logger,include_shared_binaries,kill,size],true,46422,46422,46422}",
            "process_info_requests|{[],[],{{dictionary,info_lookup_key},{value,#{nested => [1,<<2,3>>]}}},[{registered_name,[]},{{dictionary,info_lookup_key},{value,#{nested => [1,<<2,3>>]}}},{trap_exit,false},{{dictionary,missing_info_key},undefined},{registered_name,[]}],true,true,[badarg,badarg,badarg,badarg]}",
            "process_info_dead_keys|{undefined,undefined}",
            "process_info_exit_order|{undefined,undefined}",
            "process_info_locality|{badarg,badarg,undefined,undefined,badarg,badarg}",
            "process_info_trace_token|{true,true,[],[],badarg,{sequential_trace_token,[]}}",
            "process_info_hibernated|{hibernated,{current_function,{erlang,hibernate,3}}}",
            "spawn_monitor_mfa|{true,true,normal,badarg}",
            "spawn_opt_initial_call|{true,{initial_call,{erlang,apply,2}}}",
            "spawn_opt_fun|{true,true,badarity,badarg}",
            "send_callable|{true,true,{erlang,send,2,true},{erlang,'!',2,true},{erlang,'!',2,true},{erlang,send,2,true},{erlang,send,3,true}}",
            "timer_delivery|[wrapped,bare,wrapped,bare,wrapped,bare]",
            "timer_absolute_bounds|{true,wrapped,bare}",
            "timer_validation|[[{badarg,badopt,erl_erts_errors},{badarg,time,erl_erts_errors},{badarg,n\
one,erl_erts_errors},{badarg,badopt,erl_erts_errors},{badarg,badopt,erl_erts_errors},{bada\
rg,badopt,erl_erts_errors},{badarg,time,erl_erts_errors},{badarg,time,erl_erts_errors},{ba\
darg,time,erl_erts_errors},{badarg,time,erl_erts_errors},{badarg,time,erl_erts_errors},{ba\
darg,time,erl_erts_errors}],[{badarg,badopt,erl_erts_errors},{badarg,time,erl_erts_errors}\
,{badarg,none,erl_erts_errors},{badarg,badopt,erl_erts_errors},{badarg,badopt,erl_erts_err\
ors},{badarg,badopt,erl_erts_errors},{badarg,time,erl_erts_errors},{badarg,time,erl_erts_e\
rrors},{badarg,time,erl_erts_errors},{badarg,time,erl_erts_errors},{badarg,time,erl_erts_e\
rrors},{badarg,time,erl_erts_errors}]]",
            "timer_destination|{true,[[{badarg,none,erl_erts_errors},{badarg,none,erl_erts_errors}],[{b\
adarg,none,erl_erts_errors},{badarg,none,erl_erts_errors}]]}",
            "timer_relative_end|[{badarg,time,erl_erts_errors},{badarg,time,erl_erts_errors}]",
            "timer_late_name|{true,true}",
            "timer_option_split|{badarg,ok}",
            "read_timer_async|true",
            "monitor_options_tag|{{true,noproc},{true,noproc},{true,noconnection},{true,noproc}}",
            "monitor_options_alias|{{true,killed,false,false},{true,none,false,false},{true,killed,true,false}}",
            "monitor_options_priority|{priority,ordinary}",
            "monitor_options_validation|{true,false,badarg,badarg,badarg,badarg}",
            "exit_external_ports|{[true,true,true,true],[badarg,badarg,badarg,badarg]}",
            "bump_reductions|{true,true,badarg,badarg}",
        ],
        "sanity: pinned OTP process-edge baseline changed:\n{otp:#?}"
    );
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM process-edge behavior diverged from pinned OTP",
    );
}

const MONITOR_DISTRIBUTION_PROBE: &str = r##"#!/usr/bin/env escript
%%! -noshell

main([NodeName]) ->
    {ok, _} = net_kernel:start([list_to_atom(NodeName), shortnames]),
    MonitorDown = fun(Target) ->
        Ref = monitor(process, Target),
        receive
            {'DOWN', Ref, process, Object, Reason} ->
                {Object =:= Target, Reason}
        after 5000 -> timeout
        end
    end,
    <<131, 88, 119, NodeLen:8, _:NodeLen/binary,
      Id:32, Serial:32, Creation:32>> = term_to_binary(self()),
    InvalidNode = <<"arbitrary_node_atom">>,
    InvalidPeerPid = binary_to_term(<<131, 88, 119, (byte_size(InvalidNode)):8,
        InvalidNode/binary, Id:32, Serial:32, Creation:32>>),
    io:format("monitor_distributed_atoms|~0p~n", [{
        MonitorDown({missing_monitor_name, arbitrary_node_atom}),
        MonitorDown({missing_monitor_name, 'nonode@nohost'}),
        MonitorDown(InvalidPeerPid)}]),
    io:format("monitor_distributed_connect_failure|~0p~n", [
        MonitorDown({missing_monitor_name, 'missing_monitor_peer@localhost'})]),
    ok = net_kernel:stop().
"##;

#[test]
fn monitor_distribution_targets_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile(
        "monitor-distribution-parity",
        ".escript",
        MONITOR_DISTRIBUTION_PROBE,
    );
    let node_name = format!("dream_monitor_edge_{}", std::process::id());
    let otp_out = run_otp_escript(&otp_root, &script, &[&node_name]);
    let dream_out = run_dream_escript(&otp_root, &script, &[&node_name]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);
    assert_eq!(
        otp,
        vec![
            "monitor_distributed_atoms|{{true,noconnection},{true,noconnection},{true,noconnection}}",
            "monitor_distributed_connect_failure|{true,noconnection}",
        ],
        "the pinned oracle must exercise arbitrary atom endpoints and connect failure",
    );
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "distributed monitor target semantics",
    );
}
