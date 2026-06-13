%% ranch_acceptor_model_echo.erl
%%
%% Faithful reproduction of ranch 2.2.0's TCP acceptor model, driven over plain
%% gen_tcp (ranch_tcp transport). This is the substrate the ranch echo
%% round-trip sits on; the real ranch 2.2.0 lib runs green on DREAM end-to-end
%% (see docs/process/ranch-verify-investigation.md), and this fixture pins the
%% exact BIF surface ranch exercises as a self-contained regression.
%%
%% The ranch acceptor model (ranch_acceptor.erl:loop/5):
%%   1. The acceptor process owns the listen socket and blocks in
%%      Transport:accept(LSocket, infinity)  (= gen_tcp:accept/2).
%%   2. On {ok, CSocket} it transfers the connection socket to the connections
%%      supervisor via Transport:controlling_process(CSocket, ConnsSup), then
%%      ranch_conns_sup:start_protocol spawns the protocol process and hands it
%%      the socket; the protocol process becomes the controlling process.
%%   3. The protocol process (ranch_echo_protocol) calls ranch:handshake/1 to
%%      take ownership of the socket, then loops on Transport:recv/3 +
%%      Transport:send/2 (passive {active, false} recv -- ranch_tcp default).
%%
%% This fixture collapses the supervisor tree into direct spawns (the BIF
%% surface -- accept / controlling_process handoff / passive recv+send -- is
%% identical) and asserts a full client round-trip.
%%
%% gen_tcp / inet semantics must match C BEAM (ADR 0008): verified PASS under
%% OTP 29.0.1 before committing.
-module(ranch_acceptor_model_echo).
-export([run/0]).

run() ->
    %% Acceptor owns the listen socket; ranch_tcp default is passive recv.
    {ok, LSocket} = gen_tcp:listen(0, [binary, {active, false}, {reuseaddr, true}]),
    {ok, Port} = inet:port(LSocket),
    Self = self(),

    %% The "connections supervisor" + protocol process. It is spawned first and
    %% told the socket once the acceptor has accepted + transferred ownership,
    %% mirroring ranch_conns_sup:start_protocol -> protocol:init -> handshake.
    Protocol = spawn(fun() -> protocol_init(Self) end),

    %% Acceptor loop (single accept, mirroring ranch_acceptor:loop/5).
    Acceptor = spawn(fun() ->
        case gen_tcp:accept(LSocket, 5000) of
            {ok, CSocket} ->
                %% Transfer the socket to the protocol process (the conns-sup
                %% handoff: controlling_process/2 then deliver the socket).
                ok = gen_tcp:controlling_process(CSocket, Protocol),
                Protocol ! {handshake, CSocket};
            {error, Reason} ->
                Protocol ! {accept_error, Reason}
        end
    end),

    %% Client: connect, send, assert the echo. Mirrors the probe driver.
    spawn(fun() ->
        {ok, Sock} = gen_tcp:connect("127.0.0.1", Port, [binary, {active, false}], 5000),
        ok = gen_tcp:send(Sock, <<"ping">>),
        case gen_tcp:recv(Sock, 0, 5000) of
            {ok, Echo} -> Self ! {client_echo, Echo};
            {error, E} -> Self ! {client_error, E}
        end,
        gen_tcp:close(Sock)
    end),

    Result = receive
        {client_echo, <<"ping">>} -> ok;
        {client_echo, Other}      -> error({unexpected_echo, Other});
        {client_error, E}         -> error({client_recv_error, E});
        {protocol_error, PE}      -> error({protocol_error, PE})
    after 5000 ->
        error(timeout_waiting_for_echo)
    end,

    %% Teardown (best-effort; processes are short-lived).
    _ = Acceptor,
    gen_tcp:close(LSocket),
    Result.

%% Protocol process: take the socket (handshake), echo one chunk back.
%% Mirrors ranch_echo_protocol:init/3 + loop/2 over ranch_tcp (passive recv).
protocol_init(Reply) ->
    receive
        {handshake, Socket} ->
            %% After the controlling_process handoff, the protocol process is
            %% the owner -- re-arm passive mode defensively (ranch:handshake
            %% sets the protocol opts) and run the recv/send echo loop.
            ok = inet:setopts(Socket, [{active, false}]),
            echo_loop(Socket, Reply);
        {accept_error, Reason} ->
            Reply ! {protocol_error, {accept, Reason}}
    after 5000 ->
        Reply ! {protocol_error, handshake_timeout}
    end.

echo_loop(Socket, Reply) ->
    case gen_tcp:recv(Socket, 0, 5000) of
        {ok, Data} ->
            ok = gen_tcp:send(Socket, Data),
            %% One round-trip is enough to prove the surface; close on the next
            %% recv returning {error, closed} when the client disconnects.
            case gen_tcp:recv(Socket, 0, 5000) of
                {error, _} -> gen_tcp:close(Socket);
                {ok, _More} -> gen_tcp:close(Socket)
            end,
            Reply ! done;
        {error, Reason} ->
            Reply ! {protocol_error, {recv, Reason}},
            gen_tcp:close(Socket)
    end.
