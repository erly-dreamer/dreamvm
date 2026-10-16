%% Selected erlang:process_flag/2 lexical CallExt and OTP differential oracle.
%% Compiled with the OTP version pinned in mise.toml.
-module(process_flag_selected).
-export([run/0, invalid/0, invalid_nonmutation/0, min_bin_limits/0,
         tail/0, tail_target/0,
         trap_exit_consumer/0, trap_exit_reason_consumer/0,
         priority_consumer/0, priority_peer/0,
         monitor_nodes_consumer/0,
         save_calls_consumer/0, save_calls_mark/1,
         save_calls_events/0, save_calls_sensitive/0, save_calls_target/2,
         save_calls_boundaries/0,
         save_calls_activation/0, save_calls_activation_target/2,
         save_calls_traced_entry/0, save_calls_traced_target/1,
         save_calls_activation_progress/0,
         async_dist_consumer/0, async_dist_plain/0,
         remote_run/0, remote_target/1, remote_exit/0, remote_invalid/3]).

run() ->
    Trap0 = process_flag(trap_exit, true),
    Trap1 = process_flag(trap_exit, false),
    Priority0 = process_flag(priority, high),
    Priority1 = process_flag(priority, normal),
    Async0 = process_flag(async_dist, true),
    Async1 = process_flag(async_dist, false),
    Handler0 = process_flag(error_handler, process_flag_selected),
    Handler1 = process_flag(error_handler, Handler0),
    MinHeap0 = process_flag(min_heap_size, 100),
    MinHeap1 = process_flag(min_heap_size, 400),
    MinHeap2 = process_flag(min_heap_size, 100),
    Fullsweep0 = process_flag(fullsweep_after, 70000),
    Fullsweep1 = process_flag(fullsweep_after, Fullsweep0),
    MinBin0 = process_flag(min_bin_vheap_size, 100),
    MinBin1 = process_flag(min_bin_vheap_size, 50000),
    MinBin2 = process_flag(min_bin_vheap_size, 100),
    Max0 = process_flag(max_heap_size,
                        #{size => 2000,
                          kill => false,
                          error_logger => false,
                          include_shared_binaries => true,
                          ignored => accepted}),
    Max1 = process_flag(max_heap_size, Max0),
    Queue0 = process_flag(message_queue_data, off_heap),
    Queue1 = process_flag(message_queue_data, on_heap),
    Sensitive0 = process_flag(sensitive, true),
    Sensitive1 = process_flag(sensitive, false),
    MonitorBare0 = process_flag(monitor_nodes, true),
    MonitorList1 = process_flag({monitor_nodes, #{list => true}}, true),
    MonitorNil2 = process_flag({monitor_nodes, []}, true),
    MonitorBareOff3 = process_flag(monitor_nodes, false),
    MonitorEmpty0 = process_flag({monitor_nodes, #{}}, true),
    MonitorFalse1 = process_flag(
                      {monitor_nodes, #{connection_id => false}}, true),
    MonitorEmptyOff2 = process_flag({monitor_nodes, #{}}, false),
    MonitorMap0 = process_flag(
                    {monitor_nodes,
                     #{connection_id => true,
                       nodedown_reason => false,
                       node_type => all}},
                    true),
    MonitorMap1 = process_flag(
                    {monitor_nodes,
                     #{connection_id => true,
                       nodedown_reason => false,
                       node_type => all}},
                    false),
    Save0 = process_flag(save_calls, 2),
    Save1 = process_flag(save_calls, 3),
    Save2 = process_flag(save_calls, 0),
    {Trap0, Trap1, Priority0, Priority1, Async0, Async1,
     Handler0, Handler1, MinHeap0, MinHeap1, MinHeap2, Fullsweep0,
     Fullsweep1, MinBin0, MinBin1, MinBin2, Max0, Max1, Queue0, Queue1,
     Sensitive0, Sensitive1, MonitorBare0, MonitorList1, MonitorNil2,
     MonitorBareOff3, MonitorEmpty0, MonitorFalse1, MonitorEmptyOff2,
     MonitorMap0, MonitorMap1, Save0, Save1, Save2}.

invalid() ->
    [badopt_cause(unknown_flag),
     badopt_cause(17),
     caught(async_dist, not_boolean),
     caught(error_handler, 17),
     caught(min_heap_size, -1),
     caught(min_heap_size, 1 bsl 100),
     caught(fullsweep_after, -1),
     caught(fullsweep_after, 1 bsl 100),
     caught(min_bin_vheap_size, -1),
     caught(min_bin_vheap_size, 1 bsl 100),
     caught(max_heap_size, -1),
     caught(max_heap_size, false),
     caught(max_heap_size, #{size => -1}),
     caught(max_heap_size, #{size => false}),
     caught(max_heap_size, #{size => 2000, error_logger => nope}),
     caught(max_heap_size, #{size => 2000,
                             include_shared_binaries => nope}),
     caught(message_queue_data, neither),
     caught(message_queue_data, 17),
     caught(priority, 17),
     caught(sensitive, not_boolean),
     caught(monitor_nodes, not_boolean),
     caught({monitor_nodes, #{}}, not_boolean),
     caught({monitor_nodes}, true),
     caught({not_monitor_nodes, #{}}, true),
     caught({monitor_nodes, 17}, true),
     caught({monitor_nodes, #{connection_id => nope}}, true),
     caught({monitor_nodes, #{nodedown_reason => nope}}, true),
     caught({monitor_nodes, #{node_type => nowhere}}, true),
     caught(save_calls, -1),
     caught(save_calls, 1 bsl 100),
     caught(save_calls, 10001),
     caught(max_heap_size, #{kill => true}),
     caught(max_heap_size, #{size => 2000, kill => nope}),
     caught(max_heap_size, 1),
     caught({monitor_nodes, #{unknown => true}}, true),
     caught({monitor_nodes, #{list => false}}, true),
     caught(priority, impossible),
     caught(trap_exit, 1)].

invalid_nonmutation() ->
    TrapBad = caught(trap_exit, 1),
    TrapPrior = process_flag(trap_exit, true),
    TrapRestore = process_flag(trap_exit, false),

    PriorityBad = caught(priority, impossible),
    PriorityPrior = process_flag(priority, high),
    PriorityRestore = process_flag(priority, normal),

    AsyncBad = caught(async_dist, not_boolean),
    AsyncPrior = process_flag(async_dist, true),
    AsyncRestore = process_flag(async_dist, false),

    HandlerBad = caught(error_handler, 17),
    HandlerPrior = process_flag(error_handler, process_flag_selected),
    HandlerRestore = process_flag(error_handler, HandlerPrior),

    MinHeapBad = caught(min_heap_size, -1),
    MinHeapPrior = process_flag(min_heap_size, 400),
    MinHeapRestore = process_flag(min_heap_size, 100),

    FullsweepBad = caught(fullsweep_after, -1),
    FullsweepPrior = process_flag(fullsweep_after, 42),
    FullsweepRestore = process_flag(fullsweep_after, 65535),

    MinBinBad = caught(min_bin_vheap_size, -1),
    MinBinPrior = process_flag(min_bin_vheap_size, 50000),
    MinBinRestore = process_flag(min_bin_vheap_size, 100),

    MaxBad = caught(max_heap_size, -1),
    MaxPrior = process_flag(max_heap_size, 2000),
    MaxRestore = process_flag(max_heap_size, MaxPrior),

    QueueBad = caught(message_queue_data, neither),
    QueuePrior = process_flag(message_queue_data, off_heap),
    QueueRestore = process_flag(message_queue_data, on_heap),

    SensitiveBad = caught(sensitive, not_boolean),
    SensitivePrior = process_flag(sensitive, true),
    SensitiveRestore = process_flag(sensitive, false),

    MonitorBad = caught(monitor_nodes, not_boolean),
    MonitorPrior = process_flag(monitor_nodes, true),
    MonitorRestore = process_flag(monitor_nodes, false),

    SaveBad = caught(save_calls, 10001),
    SavePrior = process_flag(save_calls, 2),
    SaveRestore = process_flag(save_calls, 0),

    {TrapBad, TrapPrior, TrapRestore,
     PriorityBad, PriorityPrior, PriorityRestore,
     AsyncBad, AsyncPrior, AsyncRestore,
     HandlerBad, HandlerPrior, HandlerRestore,
     MinHeapBad, MinHeapPrior, MinHeapRestore,
     FullsweepBad, FullsweepPrior, FullsweepRestore,
     MinBinBad, MinBinPrior, MinBinRestore,
     MaxBad, MaxPrior, MaxRestore,
     QueueBad, QueuePrior, QueueRestore,
     SensitiveBad, SensitivePrior, SensitiveRestore,
     MonitorBad, MonitorPrior, MonitorRestore,
     SaveBad, SavePrior, SaveRestore}.

badopt_cause(Flag) ->
    try process_flag(Flag, true) of
        Value -> {unexpected, Value}
    catch
        error:Reason:Stack ->
            case Stack of
                [{erlang, process_flag, _Args, FrameInfo} | _] ->
                    ErrorInfo = frame_error_info(FrameInfo),
                    {Reason, maps:get(cause, ErrorInfo, none)};
                _ ->
                    {Reason, no_process_flag_frame}
            end
    end.

frame_error_info([{error_info, ErrorInfo} | _]) -> ErrorInfo;
frame_error_info([_ | Rest]) -> frame_error_info(Rest);
frame_error_info([]) -> #{}.

caught(Flag, Value) ->
    try process_flag(Flag, Value) of
        Value -> {unexpected, Value}
    catch
        error:badarg -> badarg
    end.

tail() ->
    tail_target().

tail_target() ->
    process_flag(trap_exit, false).

trap_exit_consumer() ->
    false = process_flag(trap_exit, true),
    receive
        {'EXIT', _From, boom} -> trapped
    end.

trap_exit_reason_consumer() ->
    false = process_flag(trap_exit, true),
    receive
        {'EXIT', _From, Reason} -> Reason
    end.

priority_consumer() ->
    normal = process_flag(priority, high),
    true = erlang:yield(),
    raised.

priority_peer() ->
    peer.

monitor_nodes_consumer() ->
    Opts = #{connection_id => true,
             node_type => all,
             nodedown_reason => true},
    0 = process_flag({monitor_nodes, Opts}, true),
    1 = process_flag({monitor_nodes, Opts}, true),
    receive
        {nodeup, 'peer@host', #{connection_id := 7,
                               node_type := visible}} ->
            receive _Duplicate -> duplicate after 0 -> 73 end
    end.

save_calls_consumer() ->
    0 = process_flag(save_calls, 3),
    one = ?MODULE:save_calls_mark(one),
    two = ?MODULE:save_calls_mark(two),
    process_info(self(), last_calls).

save_calls_mark(Value) ->
    Value.

async_dist_consumer() ->
    false = process_flag(async_dist, true),
    receive stop -> ok end.

async_dist_plain() ->
    true = erlang:yield(),
    receive stop -> ok end.

%% Changing the configured floor does not resize either current binary limit.
min_bin_limits() ->
    {garbage_collection_info, Before} = process_info(self(), garbage_collection_info),
    Prior = process_flag(min_bin_vheap_size, 50000),
    {min_bin_vheap_size, Current} = process_info(self(), min_bin_vheap_size),
    {garbage_collection_info, After} = process_info(self(), garbage_collection_info),
    {bin_vheap_block_size, YoungBefore} = gc_info_entry(bin_vheap_block_size, Before),
    {bin_vheap_block_size, YoungAfter} = gc_info_entry(bin_vheap_block_size, After),
    {bin_old_vheap_block_size, OldBefore} = gc_info_entry(bin_old_vheap_block_size, Before),
    {bin_old_vheap_block_size, OldAfter} = gc_info_entry(bin_old_vheap_block_size, After),
    {Prior, Current, YoungBefore =:= YoungAfter, OldBefore =:= OldAfter}.

gc_info_entry(Key, [{Key, Value} | _]) -> {Key, Value};
gc_info_entry(Key, [_ | Rest]) -> gc_info_entry(Key, Rest);
gc_info_entry(Key, []) -> erlang:error({missing_gc_info, Key}).

%% The internal form returns a real reference and sends an ordinary reply.
%% Subsequent messages from the same requester cannot pass that mutation.
remote_run() ->
    Self0 = erts_internal:process_flag(self(), save_calls, 3),
    Self3 = erts_internal:process_flag(self(), save_calls, 0),
    BadSelf = erts_internal:process_flag(self(), trap_exit, true),
    Target = spawn(?MODULE, remote_target, [self()]),
    Ref = erts_internal:process_flag(Target, save_calls, 4),
    true = is_reference(Ref),
    receive {Ref, Prior0} -> ok end,
    Prior4 = process_flag(Target, save_calls, 2),
    BadRef = erts_internal:process_flag(Target, save_calls, 10001),
    true = is_reference(BadRef),
    receive {BadRef, BadRemote} -> ok end,
    Prior2 = process_flag(Target, save_calls, 0),
    PublicBad = try process_flag(Target, trap_exit, true) of
                    _ -> unexpected
                catch error:badarg -> badarg end,
    Parent = self(),
    {Requester, Monitor} = spawn_monitor(fun() ->
        Issued = erts_internal:process_flag(Target, save_calls, 5),
        true = is_reference(Issued),
        Target ! {verify, Parent}
    end),
    receive {'DOWN', Monitor, process, Requester, normal} -> ok end,
    receive {Target, Verified5} -> ok end,
    Death = monitor(process, Target),
    Target ! stop,
    receive {'DOWN', Death, process, Target, normal} -> ok end,
    Dead = erts_internal:process_flag(Target, save_calls, 1),
    BadType = erts_internal:process_flag(not_a_pid, save_calls, 1),
    {Self0, Self3, BadSelf, Prior0, Prior4, BadRemote, Prior2,
     PublicBad, Verified5, Dead, BadType}.

remote_target(Parent) ->
    receive
        {verify, Parent} ->
            Parent ! {self(), process_flag(save_calls, 0)},
            remote_target(Parent);
        stop -> ok
    end.

%% With one scheduler, both signals are issued in this caller turn. The
%% target must settle the already issued reference even though kill is first.
remote_exit() ->
    Target = spawn(fun() -> receive after infinity -> ok end end),
    exit(Target, kill),
    Ref = erts_internal:process_flag(Target, save_calls, 2),
    IsReference = is_reference(Ref),
    receive {Ref, Result} -> {IsReference, Result} end.

%% Return without receiving the RPC reply. The controller holds the target's
%% original scheduler idle until this requester has physically retired.
remote_invalid(Target, Flag, Value) ->
    Ref = erts_internal:process_flag(Target, Flag, Value),
    true = is_reference(Ref),
    issued.

%% The target is quiescent before the remote setter acknowledges activation.
%% This keeps event history independent of the caller's enable transition.
save_calls_events() -> save_calls_start(events).
save_calls_sensitive() -> save_calls_start(sensitive).

save_calls_start(Mode) ->
    Parent = self(),
    Target = spawn(?MODULE, save_calls_target, [Parent, Mode]),
    receive {Target, waiting} -> ok end,
    Depth = case Mode of position -> 1; _ -> 16 end,
    0 = process_flag(Target, save_calls, Depth),
    Target ! start,
    case Mode of
        position ->
            receive {Target, ready} -> ok end,
            Info = process_info(Target, last_calls),
            Target ! stop,
            receive {Target, done} -> Info end;
        timer ->
            receive {Target, armed} -> ok end,
            save_calls_await_waiting(Target, 1000),
            Target ! matched,
            receive {Target, Result} -> Result end;
        _ -> receive {Target, Result} -> Result end
    end.

save_calls_await_waiting(Target, Left) when Left > 0 ->
    case process_info(Target, status) of
        {status, waiting} -> ok;
        _ -> save_calls_await_waiting(Target, Left - 1)
    end;
save_calls_await_waiting(_Target, 0) -> error(target_never_waited).

save_calls_boundaries() ->
    {save_calls_start(refusals), save_calls_start(dead_alias),
     save_calls_start(timer), save_calls_start(depth),
     save_calls_start(position)}.

save_calls_target(Parent, Mode) ->
    Parent ! {self(), waiting},
    receive start -> ok end,
    Result = case Mode of
        events ->
            one = ?MODULE:save_calls_mark(one),
            self() ! skipped,
            self() ! matched,
            receive matched -> ok end,
            receive absent -> unexpected after 0 -> ok end,
            process_info(self(), last_calls);
        refusals ->
            NoConnect = erlang:send({absent, 'save_calls_absent@127.0.0.1'}, ignored,
                                    [noconnect]),
            Badarg = try erlang:send({malformed}, ignored) of
                _ -> unexpected
            catch error:badarg -> badarg end,
            {NoConnect, Badarg, process_info(self(), last_calls)};
        dead_alias ->
            {Dead, Ref} = spawn_monitor(fun() -> ok end),
            receive {'DOWN', Ref, process, Dead, normal} -> ok end,
            Alias = alias(),
            true = unalias(Alias),
            16 = process_flag(save_calls, 16),
            Dead ! discarded,
            Alias ! discarded,
            process_info(self(), last_calls);
        timer ->
            Parent ! {self(), armed},
            receive matched -> ok after 5000 -> error(canceled_timer_fired) end,
            receive absent -> unexpected after 1 -> ok end,
            process_info(self(), last_calls);
        depth ->
            Previous = process_flag(save_calls, 3),
            self() ! matched,
            receive matched -> ok end,
            receive absent -> unexpected after 0 -> ok end,
            Info = process_info(self(), last_calls),
            3 = process_flag(save_calls, 0),
            {Previous, Info, process_info(self(), last_calls)};
        position ->
            one = ?MODULE:save_calls_mark(one),
            Parent ! {self(), ready},
            receive stop -> done end;
        sensitive ->
            false = process_flag(sensitive, true),
            one = ?MODULE:save_calls_mark(one),
            self() ! hidden,
            receive hidden -> ok end,
            receive absent -> unexpected after 0 -> ok end,
            process_info(self(), last_calls)
    end,
    Parent ! {self(), Result}.

%% Record complete activation histories. Each case uses a fresh target, so the
%% first call after self-enabling is not confused with an already enabled ring.
save_calls_activation() ->
    [{external, save_calls_activation_case(external)},
     {bif, save_calls_activation_case(bif)},
     {process_info, save_calls_activation_case(process_info)},
     {light_bif, save_calls_activation_case(light_bif)},
     {send, save_calls_activation_case(send)},
     {'receive', save_calls_activation_case('receive')},
     {timeout, save_calls_activation_case(timeout)},
     {yield, save_calls_activation_case(yield)},
     {remote, save_calls_activation_case(remote)},
     {remote_bif, save_calls_activation_case(remote_bif)},
     {remote_yield, save_calls_activation_case(remote_yield)},
     {remote_apply, save_calls_activation_case(remote_apply)},
     {remote_fun, save_calls_activation_case(remote_fun)},
     {cross_crate_bif, save_calls_activation_case(cross_crate_bif)},
     {native_wrapper, save_calls_activation_case(native_wrapper)}].

save_calls_activation_case(Mode) ->
    Target = spawn(?MODULE, save_calls_activation_target, [self(), Mode]),
    receive {activation_ready, Target} -> ok end,
    case Mode of
        remote -> 0 = process_flag(Target, save_calls, 32);
        remote_bif -> 0 = process_flag(Target, save_calls, 32);
        remote_yield -> 0 = process_flag(Target, save_calls, 32);
        remote_apply -> 0 = process_flag(Target, save_calls, 32);
        remote_fun -> 0 = process_flag(Target, save_calls, 32);
        'receive' -> Target ! token;
        _ -> ok
    end,
    Target ! {start, {erlang, yield, []}, fun erlang:yield/0,
              {<<"17">>, [self()]}},
    receive {activation_result, Target, Result} -> Result end.

save_calls_activation_target(Parent, Mode) ->
    Parent ! {activation_ready, self()},
    receive {start, ApplyMfa, ApplyFun, {RuntimeBinary, RuntimeList}} -> ok end,
    case Mode of
        remote -> ok;
        remote_bif -> ok;
        remote_yield -> ok;
        remote_apply -> ok;
        remote_fun -> ok;
        _ -> 0 = process_flag(save_calls, 32)
    end,
    case Mode of
        external ->
            one = ?MODULE:save_calls_mark(one),
            two = ?MODULE:save_calls_mark(two);
        bif ->
            undefined = put(activation, enabled),
            one = ?MODULE:save_calls_mark(one);
        process_info ->
            {status, running} = process_info(self(), status),
            one = ?MODULE:save_calls_mark(one);
        light_bif ->
            true = is_list(pid_to_list(Parent)),
            one = ?MODULE:save_calls_mark(one);
        send ->
            self() ! token,
            receive token -> ok end,
            one = ?MODULE:save_calls_mark(one);
        'receive' ->
            receive token -> ok end,
            one = ?MODULE:save_calls_mark(one);
        timeout ->
            receive after 0 -> ok end,
            one = ?MODULE:save_calls_mark(one);
        yield ->
            true = erlang:yield(),
            one = ?MODULE:save_calls_mark(one);
        remote ->
            one = ?MODULE:save_calls_mark(one),
            two = ?MODULE:save_calls_mark(two);
        remote_bif ->
            undefined = put(activation, enabled),
            one = ?MODULE:save_calls_mark(one);
        remote_yield ->
            true = erlang:yield(),
            one = ?MODULE:save_calls_mark(one);
        remote_apply ->
            {Module, Function, Arguments} = ApplyMfa,
            true = apply(Module, Function, Arguments),
            one = ?MODULE:save_calls_mark(one);
        remote_fun ->
            true = ApplyFun(),
            one = ?MODULE:save_calls_mark(one);
        cross_crate_bif ->
            [Parent] = lists:reverse(RuntimeList, []),
            one = ?MODULE:save_calls_mark(one);
        native_wrapper ->
            17 = binary_to_integer(RuntimeBinary),
            one = ?MODULE:save_calls_mark(one)
    end,
    Result = process_info(self(), last_calls),
    Parent ! {activation_result, self(), Result}.

%% A real trace recipe must admit history before its event, once across the
%% source-detachment and emission service turns. The target cannot leave its
%% put/wait frontier until the tracer has inspected the complete history.
save_calls_traced_entry() ->
    Target = spawn(?MODULE, save_calls_traced_target, [self()]),
    receive {trace_ready, Target} -> ok end,
    0 = process_flag(Target, save_calls, 32),
    1 = erlang:trace(Target, true, [call]),
    1 = erlang:trace_pattern({erlang, put, 2}, true, []),
    try
        Target ! trace_go,
        receive {trace, Target, call, {erlang, put, [traced_entry, once]}} -> ok end,
        Before = process_info(Target, last_calls),
        Target ! trace_continue,
        receive {trace_result, Target, Result} -> {Before, Result} end
    after
        erlang:trace_pattern({erlang, put, 2}, false, []),
        try erlang:trace(Target, false, [call])
        catch error:badarg -> ok end
    end.

save_calls_traced_target(Parent) ->
    Parent ! {trace_ready, self()},
    receive trace_go -> ok end,
    undefined = put(traced_entry, once),
    receive trace_continue -> ok end,
    one = ?MODULE:save_calls_mark(one),
    Result = process_info(self(), last_calls),
    Parent ! {trace_result, self(), Result}.

%% The ready peer gets an ordinary execution turn after self activation and
%% heavy calls, before the first selected BEAM function returns to its caller.
%% Inspect unread mail without introducing another receive scheduling point.
save_calls_activation_progress() ->
    Parent = self(),
    Peer = spawn(fun() -> receive go -> Parent ! peer_ran end end),
    Peer ! go,
    0 = process_flag(save_calls, 32),
    undefined = put(activation_progress, enabled),
    {status, running} = process_info(self(), status),
    one = ?MODULE:save_calls_mark(one),
    {messages, [peer_ran]} = process_info(self(), messages),
    receive peer_ran -> activation_progress end.
