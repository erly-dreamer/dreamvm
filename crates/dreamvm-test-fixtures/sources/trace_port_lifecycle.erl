%% Pinned-OTP future-Port default inheritance and original birth/close events.
%% tcp_inet is an actual pinned driver, without a child executable or network I/O.
-module(trace_port_lifecycle).
-export([run/0]).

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
    true = erlang:port_close(Port),
    Closed = receive
        {trace, Port, closed, normal} -> true
    after 1000 -> missing_close
    end,
    0 = erlang:trace(new_ports, false, [ports]),
    Cleared = erlang:trace_info(new_ports, flags),
    {Default =:= {flags, [ports]}, Flags =:= {flags, [ports]},
     Tracer =:= {tracer, Me}, Open, Closed, Cleared =:= {flags, []}}.
