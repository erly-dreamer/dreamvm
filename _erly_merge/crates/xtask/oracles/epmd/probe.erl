#!/usr/bin/env escript
%%! -noshell
%% epmd_probe.erl -- Erlang side of the rizer-epmd differential oracle.
%%
%% Reads scenario lines from stdin. Each line is a TSV record:
%%
%%   <description>\t<op>\t<key=value>...\t<preregister:<name>:<port>,...>
%%
%% where <key=value> tokens cover op-specific parameters and the final
%% preregister token lists nodes to register before the operation (empty
%% list is "preregister:").
%%
%% For each scenario the probe:
%%   1. Kills any stale epmd on port 14369 (ignore failure).
%%   2. Starts a fresh epmd on port 14369.
%%   3. Waits 50ms for the daemon to be ready.
%%   4. Pre-registers any nodes declared in preregister (keeping sockets
%%      open, since closing unregisters).
%%   5. Encodes the operation's request bytes by hand (mirroring the OTP
%%      client shapes from erl_epmd.erl:438-447).
%%   6. Opens a fresh TCP socket, sends the request, reads the response.
%%   7. Emits one output line: <description>\t<req_hex>\t<resp_hex>
%%   8. Closes all open sockets, kills the epmd subprocess.
%%
%% The req_hex includes the 2-byte length prefix (the complete frame as
%% written to the wire), consistent with the rizer-epmd encoder output.
%%
%% See ADR 0008 for the oracle discipline.

-define(EPMD_PORT, 14369).

%% Tag constants -- from erts/epmd/src/epmd.h and erl_epmd.erl.
-define(TAG_ALIVE2_REQ,  120).   %% 'x'
-define(TAG_PORT2_REQ,   122).   %% 'z'
-define(TAG_NAMES_REQ,   110).   %% 'n'
-define(TAG_KILL_REQ,    107).   %% 'k'

%% NodeType wire values from dist.hrl.
-define(NODE_TYPE_NORMAL, 77).   %% 'M'
-define(NODE_TYPE_HIDDEN, 72).   %% 'H'

main(_) ->
    Lines = read_lines(),
    lists:foreach(fun process_scenario/1, Lines).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        Line ->
            Trimmed = string:trim(Line, trailing, "\r\n"),
            case Trimmed of
                "" -> read_lines();
                _  -> [Trimmed | read_lines()]
            end
    end.

process_scenario(Line) ->
    Parts = string:split(Line, "\t", all),
    case Parts of
        [Desc | Rest] ->
            Params = parse_params(Rest),
            Op = maps:get("op", Params),
            PreReg = maps:get("preregister", Params, []),
            %% Fresh epmd for each scenario.
            kill_epmd(),
            start_epmd(),
            timer:sleep(100),
            %% Pre-register any declared nodes; keep sockets open.
            RegSockets = preregister_nodes(PreReg),
            %% Run the operation.
            {ReqBytes, RespBytes} = run_op(Op, Params),
            %% Clean up: close pre-reg sockets then kill epmd.
            lists:foreach(fun gen_tcp:close/1, RegSockets),
            kill_epmd(),
            %% Emit output line.
            io:format("~s\t~s\t~s~n",
                      [Desc, bin_to_hex(ReqBytes), bin_to_hex(RespBytes)]);
        _ ->
            io:format("ERROR: malformed input line: ~s~n", [Line]),
            halt(1)
    end.

%% Parse the remaining TSV tokens into a map of string keys -> values.
%% The preregister token has the form "preregister:<name>:<port>,..."
%% which we decode into a list of {Name, Port} pairs.
parse_params(Tokens) ->
    lists:foldl(fun(Token, Acc) ->
        case string:split(Token, "=") of
            [Key, Val] ->
                maps:put(Key, Val, Acc);
            _ ->
                %% Could be "preregister:<name>:<port>,..."
                case string:prefix(Token, "preregister:") of
                    nomatch -> Acc;
                    Rest ->
                        Nodes = parse_preregister(Rest),
                        maps:put("preregister", Nodes, Acc)
                end
        end
    end, #{}, Tokens).

%% Parse "name1:port1,name2:port2,..." into [{Name,Port}] pairs.
%% An empty string returns [].
parse_preregister("") -> [];
parse_preregister(Str) ->
    Entries = string:split(Str, ",", all),
    lists:filtermap(fun(E) ->
        case string:split(E, ":") of
            [Name, PortStr] ->
                Port = list_to_integer(PortStr),
                {true, {Name, Port}};
            _ -> false
        end
    end, Entries).

%% ---------------------------------------------------------------------------
%% EPMD lifecycle helpers
%% ---------------------------------------------------------------------------

kill_epmd() ->
    os:cmd("epmd -port " ++ integer_to_list(?EPMD_PORT) ++ " -kill 2>/dev/null"),
    timer:sleep(50).

start_epmd() ->
    os:cmd("epmd -daemon -port " ++ integer_to_list(?EPMD_PORT)).

%% ---------------------------------------------------------------------------
%% Pre-registration: open a socket to epmd, send ALIVE2_REQ for each
%% declared node, read the ALIVE2_X_RESP (6 bytes, socket stays open).
%% Returns the list of open sockets so the caller can close them later.
%% ---------------------------------------------------------------------------

preregister_nodes(Nodes) ->
    lists:map(fun({Name, Port}) ->
        Sock = tcp_connect(),
        Req = encode_alive2_req(Name, Port, ?NODE_TYPE_NORMAL),
        ok = gen_tcp:send(Sock, Req),
        %% Read the 6-byte ALIVE2_X_RESP (tag=118, result=1byte, creation=4bytes).
        {ok, _Resp} = gen_tcp:recv(Sock, 6, 2000),
        Sock
    end, Nodes).

%% ---------------------------------------------------------------------------
%% Operation dispatch
%% ---------------------------------------------------------------------------

run_op("register", Params) ->
    Name      = maps:get("name",             Params),
    Port      = list_to_integer(maps:get("port", Params)),
    TypeStr   = maps:get("node_type",        Params, "Normal"),
    NodeType  = case TypeStr of
                    "Hidden" -> ?NODE_TYPE_HIDDEN;
                    _        -> ?NODE_TYPE_NORMAL
                end,
    ExtraHex  = maps:get("extra_hex",        Params, ""),
    Extra     = hex_to_bin(ExtraHex),
    HiVsn     = list_to_integer(maps:get("highest_version", Params, "6")),
    LoVsn     = list_to_integer(maps:get("lowest_version",  Params, "6")),
    Req = encode_alive2_req_full(Name, Port, NodeType, HiVsn, LoVsn, Extra),
    Sock = tcp_connect(),
    ok = gen_tcp:send(Sock, Req),
    %% ALIVE2_X_RESP is 6 bytes; socket stays open (do not close).
    {ok, Resp} = gen_tcp:recv(Sock, 6, 2000),
    gen_tcp:close(Sock),
    {Req, Resp};

run_op("port_please", Params) ->
    Target = maps:get("target", Params),
    Req = encode_port_please(Target),
    Sock = tcp_connect(),
    ok = gen_tcp:send(Sock, Req),
    Resp = recv_until_close(Sock),
    gen_tcp:close(Sock),
    {Req, Resp};

run_op("names", _Params) ->
    Req = encode_names(),
    Sock = tcp_connect(),
    ok = gen_tcp:send(Sock, Req),
    Resp = recv_until_close(Sock),
    gen_tcp:close(Sock),
    {Req, Resp};

run_op("kill", _Params) ->
    Req = encode_kill(),
    Sock = tcp_connect(),
    ok = gen_tcp:send(Sock, Req),
    Resp = recv_until_close(Sock),
    gen_tcp:close(Sock),
    {Req, Resp}.

%% ---------------------------------------------------------------------------
%% EPMD request encoders (mirror erl_epmd.erl shapes exactly)
%% ---------------------------------------------------------------------------

%% encode_alive2_req/3 -- Normal node, default dist versions, empty extra.
%% Used by preregister_nodes where we only need to get a node registered.
encode_alive2_req(Name, Port, NodeType) ->
    encode_alive2_req_full(Name, Port, NodeType, 6, 6, <<>>).

%% encode_alive2_req_full/6 -- Full control over all fields.
%% Reference: erl_epmd.erl:437-447.
encode_alive2_req_full(Name, Port, NodeType, HiVsn, LoVsn, Extra) ->
    NameBytes = list_to_binary(Name),
    Nlen = byte_size(NameBytes),
    Elen = byte_size(Extra),
    %% body_len = tag(1) + port(2) + type(1) + proto(1) + hi(2) + lo(2)
    %%            + nlen(2) + name + elen(2) + extra
    BodyLen = 1 + 2 + 1 + 1 + 2 + 2 + 2 + Nlen + 2 + Elen,
    <<BodyLen:16, ?TAG_ALIVE2_REQ:8,
      Port:16,
      NodeType:8,
      0:8,               %% protocol = TcpIpv4
      HiVsn:16,
      LoVsn:16,
      Nlen:16,
      NameBytes/binary,
      Elen:16,
      Extra/binary>>.

%% encode_port_please/1 -- PORT_PLEASE2_REQ.
%% Reference: erl_epmd.erl:528; epmd_srv.c:845-872.
encode_port_please(Name) ->
    NameBytes = list_to_binary(Name),
    Nlen = byte_size(NameBytes),
    BodyLen = 1 + Nlen,
    <<BodyLen:16, ?TAG_PORT2_REQ:8, NameBytes/binary>>.

%% encode_names/0 -- NAMES_REQ.
%% Frame: [0x00, 0x01, 110] -- 2-byte big-endian length (1) + tag byte.
%% Reference: erl_epmd.erl:660-661.
encode_names() ->
    <<0:8, 1:8, ?TAG_NAMES_REQ:8>>.

%% encode_kill/0 -- KILL_REQ.
%% Frame: [0x00, 0x01, 107] -- 2-byte big-endian length (1) + tag byte.
%% Reference: epmd.h:37.
encode_kill() ->
    <<0:8, 1:8, ?TAG_KILL_REQ:8>>.

%% ---------------------------------------------------------------------------
%% TCP helpers
%% ---------------------------------------------------------------------------

tcp_connect() ->
    {ok, Sock} = gen_tcp:connect({127,0,0,1}, ?EPMD_PORT,
                                 [binary, {active, false}, {packet, 0}], 2000),
    Sock.

%% Read all bytes until the peer closes the connection.
recv_until_close(Sock) ->
    recv_until_close(Sock, <<>>).

recv_until_close(Sock, Acc) ->
    case gen_tcp:recv(Sock, 0, 2000) of
        {ok, Data} ->
            recv_until_close(Sock, <<Acc/binary, Data/binary>>);
        {error, closed} ->
            Acc;
        {error, _Reason} ->
            Acc
    end.

%% ---------------------------------------------------------------------------
%% Hex helpers
%% ---------------------------------------------------------------------------

bin_to_hex(Bin) when is_binary(Bin) ->
    lists:flatten([io_lib:format("~2.16.0B", [B]) || <<B>> <= Bin]);
bin_to_hex(List) when is_list(List) ->
    bin_to_hex(list_to_binary(List)).

hex_to_bin("") -> <<>>;
hex_to_bin(Hex) ->
    Pairs = [{Hi, Lo} || <<Hi:8, Lo:8>> <= list_to_binary(Hex)],
    list_to_binary([list_to_integer([Hi, Lo], 16) || {Hi, Lo} <- Pairs]).
