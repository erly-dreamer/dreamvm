%% Selected process BIF evidence keeps VM-local identities inside real BEAM.
-module(process_bifs_selected).
-export([group/1, external_group/1, timer/1, display/1, info/1, gc/1, flush/1, io_case/1, abandon/1, abandon_apply/1]).

group(unset) -> group_leader() =:= self();
group(set) ->
    Original = group_leader(),
    Leader = spawn(fun() -> receive stop -> ok end end),
    try
        true = group_leader(Leader, self()),
        group_leader() =:= Leader
    after
        true = group_leader(Original, self()),
        exit(Leader, kill)
    end;
group(success) ->
    Leader = spawn(fun() -> receive stop -> ok end end),
    Target = spawn(fun() ->
        receive {inspect, Caller} -> Caller ! {observed_leader, self(), group_leader()} end
    end),
    try
        true = group_leader(Leader, Target),
        Target ! {inspect, self()},
        receive {observed_leader, Target, Observed} -> Observed =:= Leader end
    after
        exit(Target, kill),
        exit(Leader, kill)
    end;
group(non_pid_leader) -> group_leader(42, self());
group(non_pid_target) -> group_leader(self(), 42);
group(dead_target) ->
    {Pid, Ref} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', Ref, process, Pid, normal} -> ok end,
    group_leader(self(), Pid).

external_group(Leader) ->
    Target = spawn(fun() ->
        receive {inspect, Caller} -> Caller ! {observed_leader, self(), group_leader()} end
    end),
    try
        true = group_leader(Leader, Target),
        Target ! {inspect, self()},
        receive {observed_leader, Target, Observed} -> Observed end
    after exit(Target, kill) end.

display(peer) ->
    Parent = self(),
    {Target, Ref} = spawn_monitor(fun() ->
        Parent ! {ready, self()},
        receive stop -> ok end
    end),
    receive {ready, Target} -> ok end,
    try
        Result = erts_internal:process_display(Target, backtrace),
        Target ! stop,
        receive {'DOWN', Ref, process, Target, normal} -> Result end
    after exit(Target, kill) end;
display(self) -> erts_internal:process_display(self(), backtrace);
display(unknown_type) -> erts_internal:process_display(self(), not_backtrace);
display(non_pid) -> erts_internal:process_display(not_a_pid, backtrace);
display(dead_pid) ->
    {Pid, Ref} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', Ref, process, Pid, normal} -> ok end,
    erts_internal:process_display(Pid, backtrace).

%% erl_hl_timer.c::parse_timeout_pos uses an inclusive monotonic end.
%% The fixed boundary belongs to the pinned OTP build used by the old tests.
timer(start_relative_over_end) -> erlang:start_timer(8646911283000 + 1000000, self(), x);
timer(send_relative_over_end) -> erlang:send_after(8646911283000 + 1000000, self(), x);
timer(start_absolute_over_end) -> erlang:start_timer(8646911283001, self(), x, [{abs,true}]);
timer(send_absolute_over_end) -> erlang:send_after(8646911283001, self(), x, [{abs,true}]);
timer(at_end) ->
    Ref = erlang:start_timer(8646911283000, self(), x, [{abs,true}]),
    Remaining = erlang:cancel_timer(Ref),
    {is_reference(Ref), is_integer(Remaining)};
timer(short) ->
    Ref = erlang:start_timer(50, self(), x),
    _ = erlang:cancel_timer(Ref),
    is_reference(Ref);
timer(cancel_twice) ->
    Ref = erlang:start_timer(10000, self(), x),
    Remaining = erlang:cancel_timer(Ref),
    {is_integer(Remaining) andalso Remaining >= 0 andalso Remaining =< 10000,
     erlang:cancel_timer(Ref)};
timer(read_then_cancel) ->
    Ref = erlang:start_timer(10000, self(), x),
    First = erlang:read_timer(Ref),
    Second = erlang:read_timer(Ref),
    _ = erlang:cancel_timer(Ref),
    {is_integer(First), is_integer(Second), erlang:read_timer(Ref)};
timer(async_info) ->
    Ref = erlang:start_timer(10000, self(), z),
    ok = erlang:cancel_timer(Ref, [{async,true},{info,true}]),
    Result = receive
        {cancel_timer, ReplyRef, Remaining} -> {ReplyRef =:= Ref, is_integer(Remaining)}
    end,
    receive _ -> {unexpected_message, Result} after 0 -> Result end;
timer(async_no_info) ->
    Ref = erlang:start_timer(10000, self(), q),
    ok = erlang:cancel_timer(Ref, [{async,true},{info,false}]),
    receive _ -> unexpected_message after 0 -> ok end;
timer(sync_no_info) ->
    Ref = erlang:start_timer(10000, self(), w),
    erlang:cancel_timer(Ref, [{info,false}]);
timer(cancel_bad_value) ->
    Ref = erlang:start_timer(10000, self(), opt),
    erlang:cancel_timer(Ref, [{info,notbool}]);
timer(cancel_unknown_option) ->
    Ref = erlang:start_timer(10000, self(), opt),
    erlang:cancel_timer(Ref, [{bogus,true}]);
timer(cancel_improper_options) ->
    Ref = erlang:start_timer(10000, self(), opt),
    erlang:cancel_timer(Ref, [{async,true}|bad]);
timer(wrapped) ->
    Ref = erlang:start_timer(10, self(), hello),
    receive {timeout, DeliveredRef, hello} ->
        DeliveredRef =:= Ref andalso mailbox_empty()
    end;
timer(bare) ->
    _ = erlang:send_after(10, self(), bare_msg),
    receive Message -> Message =:= bare_msg andalso mailbox_empty() end;
timer(abs_future) ->
    Deadline = erlang:monotonic_time(millisecond) + 10,
    Ref = erlang:start_timer(Deadline, self(), abs_hi, [{abs,true}]),
    receive {timeout, DeliveredRef, abs_hi} ->
        DeliveredRef =:= Ref andalso mailbox_empty()
    end;
timer(abs_past) ->
    Deadline = erlang:monotonic_time(millisecond) - 1,
    _ = erlang:send_after(Deadline, self(), abs_now, [{abs,true}]),
    receive Message -> Message =:= abs_now andalso mailbox_empty() end;
timer(abs_zero) ->
    Ref = erlang:send_after(0, self(), abs_now, [{abs,true}]),
    _ = erlang:cancel_timer(Ref),
    is_reference(Ref);
timer(relative_zero) ->
    _ = erlang:send_after(0, self(), zero),
    receive Message -> Message =:= zero andalso mailbox_empty() end;
timer(negative_absolute_start) ->
    Ref = erlang:start_timer(-1, self(), m, [{abs,true}]),
    _ = erlang:cancel_timer(Ref),
    is_reference(Ref);
timer(negative_absolute_send) ->
    Ref = erlang:send_after(-1, self(), m, [{abs,true}]),
    _ = erlang:cancel_timer(Ref),
    is_reference(Ref);
timer(negative_relative) -> erlang:start_timer(-1, self(), m);
timer(unknown_start_option) -> erlang:start_timer(10, self(), m, [{bogus,true}]);
timer(cancel_non_ref) -> erlang:cancel_timer(foo);
timer(late_name) ->
    Parent = self(),
    Target = spawn(fun() ->
        receive Message ->
            Parent ! {delivered, self(), Message, mailbox_empty()}
        end
    end),
    Ref = erlang:start_timer(10, late_name, hi),
    try
        true = register(late_name, Target),
        receive {delivered, Target, {timeout, DeliveredRef, hi}, Empty} ->
            DeliveredRef =:= Ref andalso Empty andalso mailbox_empty()
        end
    after exit(Target, kill) end;
timer(unknown_ref) ->
    Ref = make_ref(),
    {erlang:cancel_timer(Ref), erlang:read_timer(Ref)}.

info(Key) -> process_info(self(), Key).

gc(return) -> erlang:garbage_collect();
gc(collection) ->
    {Before, _, _} = erlang:statistics(garbage_collection),
    true = erlang:garbage_collect(),
    {After, _, _} = erlang:statistics(garbage_collection),
    After > Before.

%% Match the pinned erts_internal receive protocol using VM-local references.
flush(single) ->
    Ref = make_ref(),
    self() ! {'DOWN', Ref, process, self(), normal},
    Reply = erts_internal:flush_monitor_messages(Ref, false, ok),
    {Reply, receive _ -> false after 0 -> true end};
flush(empty) ->
    Reply = erts_internal:flush_monitor_messages(make_ref(), false, ok),
    {Reply, receive _ -> false after 0 -> true end};
flush(multi) ->
    Ref = make_ref(),
    OtherRef = make_ref(),
    Other = {'DOWN', OtherRef, process, self(), normal},
    self() ! {'DOWN', Ref, process, self(), normal},
    self() ! {'DOWN', Ref, process, self(), normal},
    self() ! Other,
    Reply = erts_internal:flush_monitor_messages(Ref, true, ok),
    Remaining = receive Message -> Message =:= Other after 0 -> false end,
    Empty = receive _ -> false after 0 -> true end,
    {Reply, Remaining andalso Empty}.

mailbox_empty() -> receive _ -> false after 0 -> true end.

io_case(self) ->
    true = group_leader(self(), self()),
    io:put_chars(<<"x">>);
io_case(Case) ->
    Caller = self(),
    Original = group_leader(),
    Server = spawn(fun() ->
        receive {io_request, From, ReplyRef, Request} ->
            Valid = From =:= Caller andalso is_reference(ReplyRef) andalso mailbox_empty(),
            From ! {io_reply, ReplyRef, ok},
            Caller ! {observed_io, self(), Valid, Request},
            receive stop -> ok end
        end
    end),
    try
        Result = case Case of
            named ->
                true = register(ct_default_gl, Server),
                io:format(ct_default_gl, <<"~ts~n">>, [<<"block">>]);
            chars ->
                true = group_leader(Server, self()),
                io:put_chars("hi");
            empty ->
                true = group_leader(Server, self()),
                io:put_chars([])
        end,
        receive {observed_io, Server, Valid, Request} ->
            {Result, Valid andalso mailbox_empty(), Request}
        end
    after
        true = group_leader(Original, self()),
        exit(Server, kill)
    end.

%% Keep the caller alive so the scheduler can install an exact pending request.
abandon(Parent) ->
    Parent ! {ready, self()},
    receive
        {request, Ref} -> Parent ! {abandoned, spawn_request_abandon(Ref)}
    end,
    receive stop -> ok end.

abandon_apply(Parent) ->
    Parent ! {ready, self()},
    receive
        {request, Ref} ->
            Parent ! {abandoned, apply(erlang, spawn_request_abandon, [Ref])}
    end,
    receive stop -> ok end.
