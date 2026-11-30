%% subsys_tls: loopback TLS record-throughput workload for the perf rig.
%%
%% The TLS twin of subsys_socket: a client bulk-sends `PktSize` * `Count`
%% bytes over ONE TLS connection to an in-VM server, which folds a running
%% crc32 over the received plaintext. TLS record boundaries do not preserve
%% message boundaries, so the receive side is byte-count driven (loop until
%% every expected byte has arrived) rather than packet-count driven.
%%
%%   Active = passive -> ssl:recv/2 drains records synchronously;
%%          = active  -> the socket delivers {ssl, S, Data} messages.
%%
%% The TLS path rides the same gen_tcp socket, so it inherits the same
%% receive-stall cap as subsys_socket (see the subsystem-baselines run doc):
%% one connection carries a bounded byte volume. The cert + key are minted
%% OUTSIDE this module (by the rig, via openssl) and handed in as file paths,
%% so cert generation is not part of the measured path. Answer
%% {Active, TotalBytes, Crc}: a mini-differential over the decrypted stream.
-module(subsys_tls).
-export([run/5]).

run(Active, CertFile, KeyFile, PktSize, Count) ->
    _ = ssl:start(),
    Parent = self(),
    Expected = PktSize * Count,
    ActiveOpt = case Active of
                    active -> {active, true};
                    passive -> {active, false}
                end,
    {ok, LSock} = ssl:listen(0, [binary, ActiveOpt, {reuseaddr, true},
                                 {certfile, CertFile}, {keyfile, KeyFile}]),
    {ok, {_Addr, Port}} = ssl:sockname(LSock),
    Server = spawn_link(fun() -> server(Parent, LSock, Active, Expected) end),
    _Client = spawn_link(fun() -> client(Port, PktSize, Count) end),
    Result = receive
                 {Server, done, {TotalBytes, Crc}} ->
                     {Active, TotalBytes, Crc}
             end,
    ssl:close(LSock),
    Result.

server(Parent, LSock, Active, Expected) ->
    {ok, TSock} = ssl:transport_accept(LSock),
    {ok, Sock} = ssl:handshake(TSock),
    {Bytes, Crc} =
        case Active of
            passive -> recv_loop(Sock, Expected, 0, 0);
            active -> active_loop(Sock, Expected, 0, 0)
        end,
    ssl:close(Sock),
    Parent ! {self(), done, {Bytes, Crc}}.

recv_loop(_Sock, Expected, Bytes, Crc) when Bytes >= Expected ->
    {Bytes, Crc};
recv_loop(Sock, Expected, Bytes, Crc) ->
    {ok, Data} = ssl:recv(Sock, 0),
    recv_loop(Sock, Expected, Bytes + byte_size(Data),
              erlang:crc32(Crc, Data)).

active_loop(_Sock, Expected, Bytes, Crc) when Bytes >= Expected ->
    {Bytes, Crc};
active_loop(Sock, Expected, Bytes, Crc) ->
    receive
        {ssl, Sock, Data} ->
            active_loop(Sock, Expected, Bytes + byte_size(Data),
                        erlang:crc32(Crc, Data));
        {ssl_closed, Sock} ->
            error({short_receive, Expected, Bytes})
    end.

client(Port, PktSize, Count) ->
    {ok, Sock} = ssl:connect("127.0.0.1", Port,
                             [binary, {active, false}, {verify, verify_none}]),
    send_loop(Sock, PktSize, Count, 0),
    ssl:close(Sock).

send_loop(_Sock, _PktSize, 0, _I) ->
    ok;
send_loop(Sock, PktSize, Remaining, I) ->
    Payload = binary:copy(<<(I band 255)>>, PktSize),
    ok = ssl:send(Sock, Payload),
    send_loop(Sock, PktSize, Remaining - 1, I + 1).
