%% Pinned-OTP future-Port default inheritance and original birth/close events.
%% tcp_inet is an actual pinned driver, without a child executable or network I/O.
-module(trace_port_lifecycle).
-export([run/0, start_probe/2, early_link_close/0, early_unlinked_close/0,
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
