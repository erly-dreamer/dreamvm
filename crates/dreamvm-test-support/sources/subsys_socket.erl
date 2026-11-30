%% subsys_socket: loopback TCP receive workload for the perf subsystem rig.
%%
%% A client process streams `Count` packets of `PktSize` bytes, framed with
%% `{packet, PktN}`, to an in-VM server over 127.0.0.1; the server folds a
%% running crc32 over every received packet. Two axes are exercised:
%%
%%   Active = passive -> the server pulls with gen_tcp:recv/2 (the passive
%%                       "allocate a fresh buffer per recv" path);
%%          = active  -> the socket delivers {tcp, S, Data} messages (the
%%                       active-reader framing path).
%%   Repr   = binary  -> payloads arrive as binaries;
%%          = list    -> payloads arrive as charlists (one cons per byte).
%%
%% NOTE ON SIZING: this is ONE connection carrying a bounded number of
%% packets. DREAM's passive receiver stalls once a fast sender pipelines a few
%% dozen frames ahead of the drain (see the subsystem-baselines run doc's
%% networking parity finding), and repeated sequential connections stall too,
%% so the per-connection volume cannot be pushed far above the boot floor. The
%% answer {Active, Repr, Count, TotalBytes, Crc} is byte-count + checksum, so
%% each run is a mini-differential against C BEAM (crc32/2 folds binary and
%% list payloads identically).
-module(subsys_socket).
-export([run/5]).

run(Active, Repr, PktN, PktSize, Count) ->
    Parent = self(),
    ActiveOpt = case Active of
                    active -> {active, true};
                    passive -> {active, false}
                end,
    {ok, LSock} = gen_tcp:listen(0, [Repr, ActiveOpt, {packet, PktN},
                                     {reuseaddr, true}]),
    {ok, Port} = inet:port(LSock),
    Server = spawn_link(fun() -> server(Parent, LSock, Active, Count) end),
    _Client = spawn_link(fun() -> client(Port, Repr, PktN, PktSize, Count) end),
    Result = receive
                 {Server, done, {TotalBytes, Crc}} ->
                     {Active, Repr, Count, TotalBytes, Crc}
             end,
    gen_tcp:close(LSock),
    Result.

server(Parent, LSock, Active, Count) ->
    {ok, Sock} = gen_tcp:accept(LSock),
    {Bytes, Crc} =
        case Active of
            passive -> recv_loop(Sock, Count, 0, 0);
            active -> active_loop(Sock, Count, 0, 0)
        end,
    gen_tcp:close(Sock),
    Parent ! {self(), done, {Bytes, Crc}}.

recv_loop(_Sock, 0, Bytes, Crc) ->
    {Bytes, Crc};
recv_loop(Sock, Remaining, Bytes, Crc) ->
    {ok, Data} = gen_tcp:recv(Sock, 0),
    recv_loop(Sock, Remaining - 1, Bytes + iolist_size(Data),
              erlang:crc32(Crc, Data)).

active_loop(_Sock, 0, Bytes, Crc) ->
    {Bytes, Crc};
active_loop(Sock, Remaining, Bytes, Crc) ->
    receive
        {tcp, Sock, Data} ->
            active_loop(Sock, Remaining - 1, Bytes + iolist_size(Data),
                        erlang:crc32(Crc, Data));
        {tcp_closed, Sock} ->
            error({short_receive, Remaining, Bytes})
    end.

client(Port, Repr, PktN, PktSize, Count) ->
    {ok, Sock} = gen_tcp:connect("127.0.0.1", Port,
                                 [Repr, {active, false}, {packet, PktN}]),
    send_loop(Sock, PktSize, Count, 0),
    gen_tcp:close(Sock).

send_loop(_Sock, _PktSize, 0, _I) ->
    ok;
send_loop(Sock, PktSize, Remaining, I) ->
    Payload = binary:copy(<<(I band 255)>>, PktSize),
    ok = gen_tcp:send(Sock, Payload),
    send_loop(Sock, PktSize, Remaining - 1, I + 1).
