#!/usr/bin/env escript
%%! -sname dbg_ipport_client -setcookie c -hidden
%%
%% Follow-up to experiment_final.erl. The earlier run covered
%%   A) dbg:tracer/0           (default tracer process)
%%   B) dbg:tracer(process, _) (custom handler in a tracer process)
%%   C) anchor pattern         (long-lived process on Target calls dbg:tracer/0)
%%
%% This experiment exercises the path erly-trace-blocking actually plans to use:
%%   D) dbg:tracer(port, dbg:trace_port(ip, 0))
%%
%% Question 1: does naive RPC + Drop-time dbg:stop_clear() give equivalent
%%             cleanup semantics on the ip-port tracer path?
%% Question 2: what happens when the client TCP socket closes (mimicking
%%             kill -9 on the consumer) without dbg:stop_clear()?

%% `catch rpc:call(..., dbg, stop_clear, ...)` below is a deliberate
%% best-effort cleanup; OTP 29 deprecates the bare `catch` form and
%% escript prints the deprecation warning to stdout. Silence it so the
%% warning does not interleave with this experiment's diagnostic output;
%% the bare catch is exactly the fire-and-forget shape intended.
-compile(nowarn_deprecated_catch).

main(_) ->
    Seq      = integer_to_list(erlang:unique_integer([positive])),
    TargetSn = "dbg_ip_target_" ++ Seq,
    {ok, ShortHost} = inet:gethostname(),
    Host     = hd(string:split(ShortHost, ".", all)),
    Target   = list_to_atom(TargetSn ++ "@" ++ Host),

    Cmd = "erl -sname " ++ TargetSn ++ " -setcookie c"
          " -noinput -detached"
          " -kernel prevent_overlapping_partitions false",
    os:cmd(Cmd),
    timer:sleep(800),
    true = net_kernel:connect_node(Target),

    try
        run_pattern_d(Target),
        io:format("---- D done ----~n")
    after
        catch rpc:call(Target, dbg, stop_clear, []),
        timer:sleep(200),
        rpc:call(Target, init, stop, [])
    end.

%% ---------------------------------------------------------------------------
%% Pattern D: dbg:tracer(port, dbg:trace_port(ip, 0)) over naive RPC
%% ---------------------------------------------------------------------------

run_pattern_d(Target) ->
    %% Reset state.
    catch rpc:call(Target, dbg, stop_clear, []),
    timer:sleep(200),

    io:format("=== Phase 1: start ip-port tracer over naive RPC ===~n"),
    %% PortFun is a fun/0 that, when invoked on Target, opens the port.
    %% dbg:tracer/2 calls PortFun in the dbg server, not in the RPC worker.
    PortFun = rpc:call(Target, dbg, trace_port, [ip, 0]),
    io:format("D.port_fun=~p~n", [PortFun]),

    {ok, _DbgPid} = rpc:call(Target, dbg, tracer, [port, PortFun]),

    %% Discover the actual TCP port the driver is listening on.
    %% trace_port_control/2 takes the node where the trace port lives.
    %% We invoke it via RPC on Target so it inspects Target's local port.
    {ok, IpPort} = rpc:call(Target, dbg, trace_port_control,
                            [Target, get_listen_port]),
    io:format("D.listen_port=~p~n", [IpPort]),

    %% Set a trace pattern and a process flag, both via naive RPC.
    rpc:call(Target, dbg, tp, [lists, seq, 2, x]),
    rpc:call(Target, dbg, p, [all, c]),

    %% Settle: any DOWN/EXIT from the RPC worker exiting would have fired by now.
    timer:sleep(2000),

    Whereis1 = rpc:call(Target, erlang, whereis, [dbg]),
    io:format("D.phase1.whereis_dbg=~p~n", [Whereis1]),

    %% On OTP 28+, dbg uses its own trace session (see `trace:session_info/1`),
    %% so erlang:trace_info/2 against the legacy session reports {traced,false}
    %% even when dbg has the MFA traced. Cross-check via dbg:get_tracer/0 and
    %% the dbg session's own trace:info.
    TraceInfo1Legacy = rpc:call(Target, erlang, trace_info,
                                [{lists, seq, 2}, traced]),
    io:format("D.phase1.legacy_trace_info=~p~n", [TraceInfo1Legacy]),
    Sessions1 = rpc:call(Target, trace, session_info, [all]),
    io:format("D.phase1.sessions=~p~n", [Sessions1]),
    GetTracer1 = rpc:call(Target, dbg, get_tracer, []),
    io:format("D.phase1.dbg_get_tracer=~p~n", [GetTracer1]),

    DbgPorts1 = ip_drv_ports(Target),
    io:format("D.phase1.trace_ip_drv_ports=~p~n", [DbgPorts1]),

    io:format("=== Phase 2: connect TCP, trigger a call, verify events flow ===~n"),
    {ok, ShortHost} = inet:gethostname(),
    Host = hd(string:split(ShortHost, ".", all)),
    {ok, Sock} = gen_tcp:connect(Host, IpPort,
                                 [binary, {packet, 0}, {active, false}]),
    io:format("D.phase2.tcp_connected=~p~n", [Sock]),

    %% Trigger trace events on the target.
    _ = rpc:call(Target, lists, seq, [1, 5]),
    _ = rpc:call(Target, lists, seq, [10, 13]),
    timer:sleep(300),

    %% Drain bytes from the TCP socket. Use a short recv timeout.
    Bytes = recv_some(Sock, 1500),
    io:format("D.phase2.bytes_received=~p~n", [byte_size(Bytes)]),
    %% Quick sanity peek: dbg ip protocol frames each event with an op byte
    %% (0=binary, 1=drop) and 4-byte length. Just show first 32 bytes.
    Peek = case byte_size(Bytes) of
               N when N > 32 -> binary:part(Bytes, 0, 32);
               _ -> Bytes
           end,
    io:format("D.phase2.bytes_peek=~p~n", [Peek]),

    io:format("=== Phase 3: close TCP socket without dbg:stop_clear() ===~n"),
    ok = gen_tcp:close(Sock),
    %% Generate more trace events with no consumer attached.
    _ = rpc:call(Target, lists, seq, [100, 105]),
    _ = rpc:call(Target, lists, seq, [200, 205]),
    timer:sleep(2000),

    Whereis2 = rpc:call(Target, erlang, whereis, [dbg]),
    io:format("D.phase3.whereis_dbg=~p~n", [Whereis2]),

    Sessions2 = rpc:call(Target, trace, session_info, [all]),
    io:format("D.phase3.sessions=~p~n", [Sessions2]),
    GetTracer2 = rpc:call(Target, dbg, get_tracer, []),
    io:format("D.phase3.dbg_get_tracer=~p~n", [GetTracer2]),

    DbgPorts2 = ip_drv_ports(Target),
    io:format("D.phase3.trace_ip_drv_ports=~p~n", [DbgPorts2]),

    %% Probe: can a *new* client still connect to the listen socket?
    case gen_tcp:connect(Host, IpPort,
                         [binary, {packet, 0}, {active, false}],
                         500) of
        {ok, Sock2} ->
            io:format("D.phase3.reconnect=ok~n"),
            _ = rpc:call(Target, lists, seq, [300, 303]),
            timer:sleep(200),
            Bytes2 = recv_some(Sock2, 800),
            io:format("D.phase3.reconnect_bytes=~p~n", [byte_size(Bytes2)]),
            gen_tcp:close(Sock2);
        Err ->
            io:format("D.phase3.reconnect_failed=~p~n", [Err])
    end,

    io:format("=== Phase 4: explicit dbg:stop_clear() teardown ===~n"),
    R = rpc:call(Target, dbg, stop_clear, []),
    io:format("D.phase4.stop_clear=~p~n", [R]),
    timer:sleep(300),

    Whereis3 = rpc:call(Target, erlang, whereis, [dbg]),
    io:format("D.phase4.whereis_dbg=~p~n", [Whereis3]),
    Sessions3 = rpc:call(Target, trace, session_info, [all]),
    io:format("D.phase4.sessions=~p~n", [Sessions3]),
    DbgPorts3 = ip_drv_ports(Target),
    io:format("D.phase4.trace_ip_drv_ports=~p~n", [DbgPorts3]),
    ok.

%% ---------------------------------------------------------------------------
%% Helpers
%% ---------------------------------------------------------------------------

%% Return [{Port, Connected, Links, IO}] for ports whose driver-spawn name
%% starts with "trace_ip_drv" (the dbg ip-tracer driver). The full name
%% encodes the spawn args, e.g. "trace_ip_drv 0 200 2".
ip_drv_ports(Target) ->
    Ports = rpc:call(Target, erlang, ports, []),
    lists:filtermap(
      fun(P) ->
          case rpc:call(Target, erlang, port_info, [P, name]) of
              {name, Name} ->
                  case string:prefix(Name, "trace_ip_drv") of
                      nomatch -> false;
                      _ ->
                          Conn = rpc:call(Target, erlang, port_info, [P, connected]),
                          Links = rpc:call(Target, erlang, port_info, [P, links]),
                          In = rpc:call(Target, erlang, port_info, [P, input]),
                          Out = rpc:call(Target, erlang, port_info, [P, output]),
                          {true, {P, Name, Conn, Links, In, Out}}
                  end;
              _ ->
                  false
          end
      end, Ports).

recv_some(Sock, TotalMs) ->
    recv_some(Sock, TotalMs, <<>>).
recv_some(_Sock, TotalMs, Acc) when TotalMs =< 0 -> Acc;
recv_some(Sock, TotalMs, Acc) ->
    Step = min(200, TotalMs),
    case gen_tcp:recv(Sock, 0, Step) of
        {ok, Data} ->
            recv_some(Sock, TotalMs - Step, <<Acc/binary, Data/binary>>);
        {error, timeout} ->
            recv_some(Sock, TotalMs - Step, Acc);
        {error, _} = E ->
            io:format("recv_some.error=~p~n", [E]),
            Acc
    end.
