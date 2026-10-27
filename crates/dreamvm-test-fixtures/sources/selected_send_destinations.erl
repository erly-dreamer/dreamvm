-module(selected_send_destinations).

-export([
    remote_send_gc/1,
    bang/2,
    bang_wait/2,
    call_send/2,
    call_send_nontail/2,
    call_send3/3,
    call_send3_nontail/3,
    receive_one/0,
    link_and_wait/1,
    receive_two/0,
    mailbox_mode_target/1,
    off_vm_alias_owner/2,
    bang_after_receive/2,
    bang_pair_after_receive/3,
    send3_badopt_then_live_after_receive/2,
    send3_noconnect_then_live_after_receive/2,
    send3_matrix/0,
    send3_matrix/1,
    magic_ref_bang/1,
    port_tuple_bang/3,
    port_tuple_send3/4,
    seq_serial/2,
    otp_matrix/0,
    otp_seq_matrix/0,
    otp_seq_event_matrix/0,
    otp_invalid_trace_matrix/0
]).

bang(Target, Message) ->
    Target ! Message.

bang_wait(Target, Message) ->
    Result = Target ! Message,
    receive
        stop -> Result
    end.

call_send(Target, Message) ->
    erlang:send(Target, Message).

call_send_nontail(Target, Message) ->
    Result = erlang:send(Target, Message),
    {returned, Result}.

call_send3(Target, Message, Options) ->
    erlang:send(Target, Message, Options).

call_send3_nontail(Target, Message, Options) ->
    Result = erlang:send(Target, Message, Options),
    {returned, Result}.

link_and_wait(Peer) ->
    true = link(Peer),
    receive stop -> ok end.

receive_one() ->
    receive
        Message -> Message
    end.

receive_two() ->
    receive
        First ->
            receive
                Second -> {First, Second}
            end
    end.

%% Keep an on-heap self-message and two sibling arrivals unread while the
%% target changes mode twice before returning to off_heap. The observer sees
%% the actual receiver's values, rather than a process_info mailbox copy.
mailbox_mode_target(Observer) ->
    Big = mailbox_mode_list(2048, []),
    self() ! {local, Big, Big, Big, Big},
    Observer ! {mode_ready, self()},
    receive mode_go -> ok end,
    A = process_flag(message_queue_data, off_heap),
    B = process_flag(message_queue_data, on_heap),
    erlang:yield(),
    C = process_flag(message_queue_data, off_heap),
    Observer ! {mode_changed, A, B, C},
    receive mode_inspect -> ok end,
    {local, First, Second, Third, Fourth} = receive Local -> Local end,
    [1 | _] = First,
    2048 = length(First),
    true = First =:= Second,
    true = First =:= Third,
    true = First =:= Fourth,
    One = receive Msg1 -> Msg1 end,
    Two = receive Msg2 -> Msg2 end,
    Observer ! {mode_messages, One, Two},
    receive stop -> ok end.

mailbox_mode_list(0, Acc) -> Acc;
mailbox_mode_list(N, Acc) -> mailbox_mode_list(N - 1, [N | Acc]).

bang_after_receive(Target, Message) ->
    receive
        selected_send_go -> Target ! Message
    end.

bang_pair_after_receive(FirstTarget, FirstMessage, SecondTarget) ->
    receive
        selected_send_go ->
            FirstResult = FirstTarget ! FirstMessage,
            SecondResult = SecondTarget ! selected_send_final,
            {FirstResult, SecondResult}
    end.

send3_badopt_then_live_after_receive(Target, BadOptions) ->
    receive
        selected_send_go ->
            Bad = catch erlang:send(Target, invalid_send3, BadOptions),
            Live = Target ! live_after_badopt,
            {normalize_exit(Bad), Live}
    end.

send3_noconnect_then_live_after_receive(RemoteTarget, LiveTarget) ->
    receive
        selected_send_go ->
            Remote = erlang:send(RemoteTarget, remote_noconnect, [noconnect]),
            Live = LiveTarget ! live_after_noconnect,
            {Remote, Live}
    end.

send3_matrix() ->
    PriorityAlias = alias([priority]),
    send3_matrix(PriorityAlias).

send3_matrix(PriorityAlias) ->
    Self = self(),
    EmptyResult = erlang:send(Self, empty_options, []),
    EmptyReceived = receive empty_options -> empty_options end,

    DuplicateResult = erlang:send(
        Self,
        duplicate_options,
        [noconnect, noconnect, nosuspend, nosuspend, priority, priority]
    ),
    DuplicateReceived = receive duplicate_options -> duplicate_options end,

    BadOption = catch erlang:send(Self, invalid_options, [bogus]),
    Improper = catch erlang:send(Self, improper_options, [noconnect | tail]),
    RemoteNoconnect = erlang:send(
        {selected_send3_remote, 'selected_send3_peer@127.0.0.1'},
        remote_noconnect,
        [noconnect]
    ),

    Self ! ordinary_before,
    PriorityResult = erlang:send(PriorityAlias, priority_message, [priority]),
    Self ! ordinary_after,
    PriorityFirst = receive First -> First end,
    PrioritySecond = receive Second -> Second end,
    PriorityThird = receive Third -> Third end,

    {
        EmptyResult,
        EmptyReceived,
        DuplicateResult,
        DuplicateReceived,
        normalize_exit(BadOption),
        normalize_exit(Improper),
        RemoteNoconnect,
        PriorityResult,
        [PriorityFirst, PrioritySecond, PriorityThird]
    }.

magic_ref_bang(Message) ->
    Counters = counters:new(1, []),
    {_, MagicRef} = Counters,
    MagicRef ! Message.

port_tuple_bang(Name, Node, Data) ->
    {Name, Node} ! {self(), {command, Data}}.

port_tuple_send3(Name, Node, Data, Options) ->
    erlang:send({Name, Node}, {self(), {command, Data}}, Options).

seq_serial(Target, Message) ->
    _ = erlang:seq_trace(label, send_destination),
    _ = erlang:seq_trace(send, true),
    {serial, Before} = erlang:seq_trace_info(serial),
    Result = Target ! Message,
    {serial, After} = erlang:seq_trace_info(serial),
    _ = erlang:seq_trace(sequential_trace_token, []),
    {Before, After, Result}.

otp_seq_matrix() ->
    Dead = spawn(fun() -> ok end),
    DeadMonitor = erlang:monitor(process, Dead),
    receive
        {'DOWN', DeadMonitor, process, Dead, _} -> ok
    end,
    Alias = alias(),
    true = unalias(Alias),
    {
        seq_serial(Dead, dead_seq),
        seq_serial(Alias, alias_seq),
        seq_serial({selected_send_tuple_missing, node()}, tuple_seq)
    }.

otp_seq_event_matrix() ->
    _ = seq_trace:set_system_tracer(self()),
    ActiveAlias = alias(),
    ExpiredAlias = alias(),
    true = unalias(ExpiredAlias),
    Parent = self(),
    {Sender, Monitor} = spawn_monitor(fun() ->
        receive
            selected_send_go ->
                ActiveAlias ! active_alias,
                ExpiredAlias ! expired_alias,
                Parent ! live_message,
                exit({sender_serial, seq_trace:get_token(serial)})
        end
    end),
    _ = seq_trace:set_token(label, send_destination),
    _ = seq_trace:set_token(send, true),
    Sender ! selected_send_go,
    ParentSerial = seq_trace:get_token(serial),
    _ = seq_trace:set_token(sequential_trace_token, []),
    Result = otp_seq_event_collect(
        ActiveAlias,
        ExpiredAlias,
        Parent,
        Sender,
        Monitor,
        ParentSerial,
        [],
        undefined
    ),
    _ = seq_trace:set_system_tracer(false),
    true = unalias(ActiveAlias),
    Result.

otp_seq_event_collect(
    _ActiveAlias,
    _ExpiredAlias,
    _Parent,
    _Sender,
    _Monitor,
    ParentSerial,
    [_, _, _] = Events,
    {serial, _} = SenderSerial
) ->
    {ParentSerial, SenderSerial, lists:reverse(Events)};
otp_seq_event_collect(
    ActiveAlias,
    ExpiredAlias,
    Parent,
    Sender,
    Monitor,
    ParentSerial,
    Events,
    SenderSerial
) ->
    receive
        {seq_trace, send_destination, {send, Serial, Sender, ActiveAlias, active_alias}} ->
            otp_seq_event_collect(
                ActiveAlias,
                ExpiredAlias,
                Parent,
                Sender,
                Monitor,
                ParentSerial,
                [{active_alias, Serial} | Events],
                SenderSerial
            );
        {seq_trace, send_destination, {send, Serial, Sender, ExpiredAlias, expired_alias}} ->
            otp_seq_event_collect(
                ActiveAlias,
                ExpiredAlias,
                Parent,
                Sender,
                Monitor,
                ParentSerial,
                [{expired_alias, Serial} | Events],
                SenderSerial
            );
        {seq_trace, send_destination, {send, Serial, Sender, Parent, live_message}} ->
            otp_seq_event_collect(
                ActiveAlias,
                ExpiredAlias,
                Parent,
                Sender,
                Monitor,
                ParentSerial,
                [{live_pid, Serial} | Events],
                SenderSerial
            );
        {'DOWN', Monitor, process, Sender, {sender_serial, SerialState}} ->
            otp_seq_event_collect(
                ActiveAlias,
                ExpiredAlias,
                Parent,
                Sender,
                Monitor,
                ParentSerial,
                Events,
                SerialState
            );
        active_alias ->
            otp_seq_event_collect(
                ActiveAlias,
                ExpiredAlias,
                Parent,
                Sender,
                Monitor,
                ParentSerial,
                Events,
                SenderSerial
            );
        live_message ->
            otp_seq_event_collect(
                ActiveAlias,
                ExpiredAlias,
                Parent,
                Sender,
                Monitor,
                ParentSerial,
                Events,
                SenderSerial
            )
    end.

otp_invalid_trace_matrix() ->
    Tracer = spawn(fun() -> invalid_trace_collector([]) end),
    1 = erlang:trace(self(), true, [{tracer, Tracer}, send]),

    Missing = catch selected_send_trace_missing_atom ! missing_atom,
    Malformed = catch {selected_send_bad_tuple, 7} ! malformed_tuple,
    Unsupported = catch 17 ! unsupported_integer,
    1 = erlang:trace(self(), false, [send]),
    Tracer ! {collect, self()},
    Traces = receive
        {invalid_traces, Events} -> Events
    end,
    {
        normalize_exit(Missing),
        normalize_exit(Malformed),
        normalize_exit(Unsupported),
        Traces
    }.

invalid_trace_collector(Events) ->
    receive
        {trace, _, send, Message, Target} ->
            invalid_trace_collector(Events ++ [{send, Message, Target}]);
        {collect, Parent} ->
            Parent ! {invalid_traces, Events}
    end.

otp_matrix() ->
    Parent = self(),
    Live = spawn(fun() ->
        receive
            Message -> Parent ! {live_received, Message}
        end
    end),
    LiveResult = Live ! live_message,
    LiveReceived = receive
        {live_received, Message1} -> Message1
    end,

    Dead = spawn(fun() -> ok end),
    DeadMonitor = erlang:monitor(process, Dead),
    receive
        {'DOWN', DeadMonitor, process, Dead, _} -> ok
    end,
    DeadResult = Dead ! dead_message,

    Alias = alias(),
    ActiveAliasResult = Alias ! active_alias_message,
    ActiveAliasReceived = receive
        active_alias_message -> active_alias_message
    end,
    true = unalias(Alias),
    ExpiredAliasResult = Alias ! expired_alias_message,
    ExpiredAliasReceived = receive
        expired_alias_message -> unexpected
    after 0 ->
        empty
    end,

    Counter = counters:new(1, []),
    MagicRef = element(2, Counter),
    MagicResult = MagicRef ! magic_message,

    BareName = selected_send_bare_name,
    BareReceiver = spawn(fun() ->
        receive
            Message2 -> Parent ! {bare_received, Message2}
        end
    end),
    true = register(BareName, BareReceiver),
    BareResult = BareName ! bare_message,
    BareReceived = receive
        {bare_received, Message3} -> Message3
    end,
    BareMissing = catch selected_send_missing_name ! bare_missing,

    TupleName = selected_send_tuple_name,
    TupleReceiver = spawn(fun() ->
        receive
            Message4 -> Parent ! {tuple_received, Message4}
        end
    end),
    true = register(TupleName, TupleReceiver),
    TupleResult = {TupleName, node()} ! tuple_message,
    TupleReceived = receive
        {tuple_received, Message5} -> Message5
    end,
    TupleMissing = {selected_send_tuple_missing, node()} ! tuple_missing,
    RemoteTuple = {selected_send_remote, 'selected_send_peer@127.0.0.1'} ! remote_message,
    MalformedTuple = catch {selected_send_bad_tuple, 7} ! malformed_tuple,
    Unsupported = catch 17 ! unsupported,

    {
        LiveResult,
        LiveReceived,
        DeadResult,
        ActiveAliasResult,
        ActiveAliasReceived,
        ExpiredAliasResult,
        ExpiredAliasReceived,
        MagicResult,
        BareResult,
        BareReceived,
        normalize_exit(BareMissing),
        TupleResult,
        TupleReceived,
        TupleMissing,
        RemoteTuple,
        normalize_exit(MalformedTuple),
        normalize_exit(Unsupported)
    }.

normalize_exit({'EXIT', {badarg, _}}) -> badarg;
normalize_exit(Value) -> Value.

%% Publish the production alias to an off-VM observer, then expose message
%% admission order. A reply alias drops the second authored alias message.
off_vm_alias_owner(Observer, Options) ->
    Alias = alias(Options),
    Observer ! Alias,
    receive
        First ->
            receive
                Next -> {First, Next}
            end
    end.

%% The detached distribution envelope remains queued through sender collection.
remote_send_gc(Remote) ->
    erlang:send(Remote, [42]),
    erlang:garbage_collect(),
    ok.
