%% Pinned-OTP future-Port default inheritance and original birth/close events.
%% tcp_inet is an actual pinned driver, without a child executable or network I/O.
-module(trace_port_lifecycle).
-export([run/0, read_probe/2, start_probe/2, early_link_close/0, early_unlinked_close/0,
         early_priority_close/0]).

run() ->
    Me = self(),
    0 = erlang:trace(new_ports, true, [ports, {tracer, Me}]),
    Default = erlang:trace_info(new_ports, flags),
    Port = erlang:open_port({spawn, "tcp_inet"}, [binary]),
    Flags = erlang:trace_info(Port, flags),
    Tracer = erlang:trace_info(Port, tracer),
    Open = receive
        {trace, Port, open, Me, tcp_inet} -> true
    after 1000 -> missing_open
    end,
    %% io.c traces the raw control reply as a binary even when the driver
    %% returns a byte list to the original caller. GETOPTS is request 8 and
    %% INET_LOPT_ACTIVE is 22 in the pinned inet_drv.c descriptor grammar.
    1 = erlang:trace(Port, true, [send]),
    Reply = erlang:port_control(Port, 16#03f1a308, [22]),
    ControlSend = receive
        {trace, Port, send, {Port, {control, TraceBytes}}, Me} ->
            is_list(Reply) andalso is_binary(TraceBytes) andalso
                TraceBytes =:= iolist_to_binary(Reply)
    after 1000 -> missing_control_send
    end,
    1 = erlang:trace(Port, false, [send]),
    true = erlang:port_close(Port),
    Closed = receive
        {trace, Port, closed, normal} -> true
    after 1000 -> missing_close
    end,
    0 = erlang:trace(new_ports, false, [ports]),
    Cleared = erlang:trace_info(new_ports, flags),
    {Default =:= {flags, [ports]}, Flags =:= {flags, [ports]},
     Tracer =:= {tracer, Me}, Open, Closed, Cleared =:= {flags, []},
     ControlSend}.

%% Each receipt covers one real pipe command and echoed output with exact bytes.
%% Mode 0 has no trace session; mode 1 adds one SEND session and validates each
%% trace before its echo. Count is command/echo receipts, not OS callback count;
%% the final port_close/1 result is checked without a separate process census.
read_probe(Count, TraceMode) when is_integer(Count), Count >= 0,
                                  (TraceMode =:= 0 orelse TraceMode =:= 1) ->
    Port = open_port({spawn_executable, "/bin/cat"}, [binary]),
    case TraceMode of
        1 -> 1 = erlang:trace(Port, true, [send, {tracer, self()}]);
        0 -> ok
    end,
    read_probe_loop(Port, Count, Count, TraceMode),
    case TraceMode of
        1 -> 1 = erlang:trace(Port, false, [send]);
        0 -> ok
    end,
    true = erlang:port_close(Port),
    Count;

%% Mode 2 traces accepted command messages. Mode 3 also traces actual Port
%% scheduling around command and read callbacks. The collector below checks
%% message identity and order while allowing trace delivery to interleave with
%% the real echoed output and to finish after that output.
read_probe(Count, TraceMode) when is_integer(Count), Count >= 0,
                                  (TraceMode =:= 2 orelse TraceMode =:= 3) ->
    Port = open_port({spawn_executable, "/bin/cat"}, [binary]),
    Flags = case TraceMode of
        2 -> ['receive'];
        3 -> ['receive', running_ports]
    end,
    1 = erlang:trace(Port, true, Flags ++ [{tracer, self()}]),
    Initial = {Count, 0, 0, 0, undefined},
    State0 = read_probe_trace_loop(Port, Count, Count, TraceMode, Initial),
    1 = erlang:trace(Port, false, Flags),
    Ref = erlang:trace_delivered(all),
    receive
        {trace_delivered, all, Ref} -> ok
    after 1000 -> erlang:error(trace_delivery_timeout)
    end,
    {ExpectedReceive, ScheduleIns, ScheduleOuts, ScheduleDepth, _OpenWhere} =
        drain_read_probe_trace(Port, TraceMode, State0),
    0 = ExpectedReceive,
    0 = ScheduleDepth,
    ScheduleIns = ScheduleOuts,
    case TraceMode of
        2 -> 0 = ScheduleIns;
        3 when Count =:= 0 -> 0 = ScheduleIns;
        3 -> true = ScheduleIns > 0
    end,
    true = erlang:port_close(Port),
    {Count, Count, ScheduleIns, ScheduleOuts}.

read_probe_trace_loop(_Port, 0, _Sequence, _TraceMode, State) -> State;
read_probe_trace_loop(Port, Remaining, Sequence, TraceMode, State) ->
    Payload = <<Sequence:32/unsigned-big>>,
    true = erlang:port_command(Port, Payload),
    State1 = collect_read_probe_echo(Port, Payload, TraceMode, State),
    read_probe_trace_loop(Port, Remaining - 1, Sequence - 1, TraceMode, State1).

collect_read_probe_echo(Port, Payload, TraceMode,
                        {ExpectedReceive, ScheduleIns, ScheduleOuts,
                         ScheduleDepth, OpenWhere} = State) ->
    receive
        {trace, Port, 'receive', {Caller, {command, TracePayload}}}
          when TraceMode =:= 2; TraceMode =:= 3 ->
            true = Caller =:= self(),
            ExpectedPayload = <<ExpectedReceive:32/unsigned-big>>,
            ExpectedPayload = TracePayload,
            collect_read_probe_echo(
              Port, Payload, TraceMode,
              {ExpectedReceive - 1, ScheduleIns, ScheduleOuts,
               ScheduleDepth, OpenWhere});
        {trace, Port, Direction, Where}
          when TraceMode =:= 3,
               (Direction =:= in orelse Direction =:= out) ->
            State1 = update_read_probe_schedule(
                       Direction, Where,
                       {ExpectedReceive, ScheduleIns, ScheduleOuts,
                        ScheduleDepth, OpenWhere}),
            collect_read_probe_echo(Port, Payload, TraceMode, State1);
        {Port, {data, Payload}} -> State;
        Other -> erlang:error({unexpected_read_probe_message, Other})
    after 1000 -> erlang:error(read_probe_echo_timeout)
    end.

update_read_probe_schedule(in, Where,
                           {ExpectedReceive, ScheduleIns, ScheduleOuts,
                            0, undefined})
  when Where =:= 0; Where =:= command ->
    {ExpectedReceive, ScheduleIns + 1, ScheduleOuts, 1, Where};
update_read_probe_schedule(out, Where,
                           {ExpectedReceive, ScheduleIns, ScheduleOuts,
                            1, Where})
  when Where =:= 0; Where =:= command ->
    {ExpectedReceive, ScheduleIns, ScheduleOuts + 1, 0, undefined};
update_read_probe_schedule(Direction, Where, State) ->
    erlang:error({unexpected_read_probe_schedule, Direction, Where, State}).

drain_read_probe_trace(Port, TraceMode, State) ->
    receive
        {trace, Port, 'receive', {Caller, {command, TracePayload}}}
          when TraceMode =:= 2; TraceMode =:= 3 ->
            {ExpectedReceive, ScheduleIns, ScheduleOuts,
             ScheduleDepth, OpenWhere} = State,
            true = Caller =:= self(),
            ExpectedPayload = <<ExpectedReceive:32/unsigned-big>>,
            ExpectedPayload = TracePayload,
            drain_read_probe_trace(
              Port, TraceMode,
              {ExpectedReceive - 1, ScheduleIns, ScheduleOuts,
               ScheduleDepth, OpenWhere});
        {trace, Port, Direction, Where}
          when TraceMode =:= 3,
               (Direction =:= in orelse Direction =:= out) ->
            drain_read_probe_trace(
              Port, TraceMode, update_read_probe_schedule(Direction, Where, State));
        Other -> erlang:error({unexpected_read_probe_tail, Other})
    after 0 -> State
    end.

read_probe_loop(_Port, 0, _Sequence, _TraceMode) -> ok;
read_probe_loop(Port, Remaining, Sequence, TraceMode) ->
    Payload = <<Sequence:32/unsigned-big>>,
    true = erlang:port_command(Port, Payload),
    Output = {Port, {data, Payload}},
    case TraceMode of
        1 ->
            ExpectedTrace = {trace, Port, send, {Port, {data, Payload}}, self()},
            ActualTrace = receive TraceEvent -> TraceEvent after 1000 -> timeout end,
            ExpectedTrace = ActualTrace;
        0 -> ok
    end,
    ActualOutput = receive OutputEvent -> OutputEvent after 1000 -> timeout end,
    Output = ActualOutput,
    read_probe_loop(Port, Remaining - 1, Sequence - 1, TraceMode).

%% The private Home proof configures tracing before spawning this real caller.
%% Its result remains live until the test supplies the original close request.
start_probe(Observer, Executable) ->
    try erlang:open_port({spawn_executable, Executable}, [binary]) of
        Port ->
            Observer ! {start_done, self(), Port},
            receive
                port_start_close -> true = erlang:port_close(Port)
            end
    catch
        error:Reason -> Observer ! {start_failed, self(), Reason}
    end.

%% The original Home test closes the live Port after this real link request
%% enters its existing ingress, before that request's callback runs.
early_link_close() -> early_link_close(true).

early_unlinked_close() -> early_link_close(false).

early_link_close(Trap) ->
    process_flag(trap_exit, Trap),
    receive
        {link, Port} ->
            Outcome = try link(Port) of
                true -> true
            catch
                error:Reason -> {error, Reason}
            end,
            Exit = receive
                {'EXIT', Port, ExitReason} -> ExitReason
            after 0 -> missing_exit
            end,
            Extra = receive
                {'EXIT', Port, _} = Duplicate -> Duplicate
            after 0 -> none
            end,
            {Outcome, Exit, Extra}
    end.

%% A priority link's original exit must overtake mail already in the caller.
%% The Home test closes after request admission and before callback execution.
early_priority_close() ->
    process_flag(trap_exit, true),
    receive
        {link, Port} ->
            self() ! ordinary,
            true = link(Port, [priority]),
            {priority_messages, false} = process_info(self(), priority_messages),
            ExitReason = receive
                First ->
                    {'EXIT', Port, Reason} = First,
                    Reason
            end,
            receive ordinary -> ok end,
            Extra = receive
                {'EXIT', Port, _} = Duplicate -> Duplicate
            after 0 -> none
            end,
            {true, ExitReason, Extra}
    end.
