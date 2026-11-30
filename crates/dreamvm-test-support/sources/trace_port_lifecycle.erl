%% Pinned-OTP future-Port default inheritance and original birth/close events.
%% tcp_inet is an actual pinned driver, without a child executable or network I/O.
-module(trace_port_lifecycle).
-export([run/0, read_probe/2, read_probe_setup_failure/0, start_probe/2, early_link_close/0, early_unlinked_close/0,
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
    %% An open-but-unconnected socket answers a tagged command with a traced
    %% `inet_reply`: inet_drv.c's not-connected branch (`tcp_inet_commandv`)
    %% replies `{error, enotconn}` to the command's caller and traces the send.
    %% The tag is a real local reference, as `prim_inet:send/2` builds it.
    1 = erlang:trace(Port, true, [send]),
    Mref = erlang:make_ref(),
    MrefBin = term_to_binary(Mref, [local]),
    true = erlang:port_command(Port, [<<(byte_size(MrefBin)):16>>, MrefBin, <<"x">>]),
    CommandReplyTrace = receive
        {trace, Port, send, {inet_reply, Port, {error, enotconn}, Mref}, Me} -> true
    after 1000 -> missing_reply_trace
    end,
    CommandReply = receive
        {inet_reply, Port, {error, enotconn}, Mref} -> true
    after 1000 -> missing_reply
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
     ControlSend, CommandReplyTrace, CommandReply}.

%% Each receipt covers one real pipe command and echoed output with exact bytes.
%% Mode 0 has no trace session; mode 1 adds one SEND session and validates each
%% trace before its echo. Count is command/echo receipts, not OS callback count;
%% the final port_close/1 result is checked without a separate process census.
read_probe(Count, TraceMode) when is_integer(Count), Count >= 0,
                                  (TraceMode =:= 0 orelse TraceMode =:= 1) ->
    Port = open_port({spawn_executable, "/bin/cat"}, [binary]),
    try
        case TraceMode of
            1 -> 1 = erlang:trace(Port, true, [send, {tracer, self()}]);
            0 -> ok
        end,
        read_probe_loop(Port, Count, Count, TraceMode),
        case TraceMode of
            1 -> 1 = erlang:trace(Port, false, [send]);
            0 -> ok
        end
    catch Class:Reason:Stack ->
        %% Keep the original failure; a failed disable or close adds nothing.
        _ = catch erlang:trace(Port, false, [send]),
        _ = catch erlang:port_close(Port),
        erlang:raise(Class, Reason, Stack)
    end,
    true = erlang:port_close(Port),
    Count.

%% Control: a probe whose trace setup fails (the new-port tracer already owns
%% the send flag) raises and leaves no port behind.
read_probe_setup_failure() ->
    Before = length(erlang:ports()),
    Other = spawn(fun() -> receive stop -> ok end end),
    0 = erlang:trace(new_ports, true, [send, {tracer, Other}]),
    Outcome = try read_probe(0, 1) of
        Count -> {returned, Count}
    catch Class:Reason -> {Class, Reason}
    end,
    0 = erlang:trace(new_ports, false, [send]),
    Other ! stop,
    io:format("PORT_SETUP=~w~n", [{Outcome, length(erlang:ports()) - Before}]).

read_probe_loop(_Port, 0, _Sequence, _TraceMode) -> ok;
read_probe_loop(Port, Remaining, Sequence, TraceMode) ->
    Payload = <<Sequence:32/unsigned-big>>,
    true = erlang:port_command(Port, Payload),
    Output = {Port, {data, Payload}},
    case TraceMode of
        1 ->
            %% Only this port's events are consumed, so unrelated mail stays
            %% in the mailbox; its echo may not overtake its trace.
            ExpectedTrace = {trace, Port, send, {Port, {data, Payload}}, self()},
            ActualTrace = receive
                {trace, Port, _, _, _} = TraceEvent -> TraceEvent;
                {Port, {data, _}} = Early -> error({output_before_trace, Early})
            after 1000 -> error(missing_trace)
            end,
            ExpectedTrace = ActualTrace;
        0 -> ok
    end,
    ActualOutput = receive
        {Port, {data, _}} = OutputEvent -> OutputEvent
    after 1000 -> error(missing_output)
    end,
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
