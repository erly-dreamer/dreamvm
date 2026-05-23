#!/usr/bin/env escript
%%! -noshell
%% rpc_probe.erl -- Erlang side of the rizer-rpc differential oracle.
%%
%% Architecture: this probe is the TCP ACCEPTOR.  For each scenario it:
%%   1. Starts a fresh epmd on port 14369 (shared across all scenarios).
%%   2. Opens a TCP listen socket on an ephemeral port.
%%   3. Pre-registers 'fake_node' with epmd (hand-emitting ALIVE2_REQ) so
%%      OTP's net_kernel can discover it.  Registration socket stays open.
%%   4. Launches an 'erl' subprocess as the INITIATOR that:
%%        - Starts a named node with -setcookie.
%%        - Calls rpc:call or rpc:cast against fake_node.
%%        - Calls init:stop().
%%   5. Accepts the TCP connection and plays the ACCEPTOR side of the OTP
%%      distribution handshake by hand-encoding the wire bytes.
%%   6. After handshake completes, reads exactly one 4-byte-prefixed dist
%%      frame (the REG_SEND carrying the gen_call or gen_cast envelope).
%%   7. Records all bytes flowing in both directions.
%%   8. Emits one output line per scenario:
%%        <description>\t<to_peer_hex>\t<from_peer_hex>
%%
%% The handshake machinery is copied verbatim from
%% crates/xtask/oracles/erldist/probe.erl so both probes share the same
%% wire-level constants (challenge, cookie, flags, creation).
%%
%% Wire-format references:
%%   erts/doc/guides/erl_dist_protocol.md  -- canonical spec
%%   lib/kernel/src/dist_util.erl          -- OTP handshake driver
%%   lib/kernel/src/rpc.erl               -- rex server handle_call/handle_cast
%%   lib/stdlib/src/gen.erl               -- gen_server:call wire shape
%%
%% See ADR 0008 for the oracle discipline.

-define(EPMD_PORT, 14369).

%% Fixed acceptor challenge so the oracle TOML is reproducible and the
%% rizer oracle test can replay captured bytes through
%% Handshake::with_accept_challenge with this exact value.
-define(ACCEPTOR_CHALLENGE, 16#11223344).

%% EPMD tag constants.
-define(TAG_ALIVE2_REQ, 120).    %% 'x'
-define(NODE_TYPE_NORMAL, 77).   %% 'M'

%% Handshake tag bytes.
-define(TAG_SEND_NAME,       78).  %% 'N'
-define(TAG_STATUS,         115).  %% 's'
-define(TAG_CHALLENGE_REPLY, 114). %% 'r'
-define(TAG_CHALLENGE_ACK,    97). %% 'a'

%% Distribution flags (copied from erldist probe for consistency).
-define(DFLAG_V4_NC,  16#400000000).
-define(DFLAG_SPAWN,  16#100000000).

-define(PROBE_FLAGS,
    (16#0000_0001 bor  %% Published
     16#0000_0004 bor  %% ExtendedReferences  (mandatory-25)
     16#0000_0010 bor  %% FunTags             (mandatory-25)
     16#0000_0080 bor  %% NewFunTags          (mandatory-25)
     16#0000_0100 bor  %% ExtendedPidsPorts   (mandatory-25)
     16#0000_0200 bor  %% ExportPtrTag        (mandatory-25)
     16#0000_0400 bor  %% BitBinaries         (mandatory-25)
     16#0000_0800 bor  %% NewFloats           (mandatory-25)
     16#0001_0000 bor  %% Utf8Atoms           (mandatory-25)
     16#0002_0000 bor  %% MapTag              (mandatory-25)
     16#0004_0000 bor  %% BigCreation         (mandatory-25)
     16#0008_0000 bor  %% SendSender
     16#0040_0000 bor  %% ExitPayload
     16#0100_0000 bor  %% Handshake23         (mandatory-25)
     16#0200_0000 bor  %% UnlinkId            (mandatory-26)
     16#0400_0000 bor  %% Mandatory25Digest
     ?DFLAG_SPAWN  bor %% Spawn               (enables SpawnRequest/SpawnReply)
     ?DFLAG_V4_NC)     %% V4Nc                (mandatory-26)
).

%% Fixed creation value for the probe (acceptor).
-define(PROBE_CREATION, 1).

%% Handshake recv timeout.
-define(HS_TIMEOUT_MS, 5000).
%% Post-handshake frame recv timeout.
-define(FRAME_TIMEOUT_MS, 5000).

%% ---------------------------------------------------------------------------
%% Entry point
%% ---------------------------------------------------------------------------

main(_) ->
    Lines = read_lines(),
    Host = get_short_hostname(),
    kill_epmd(),
    timer:sleep(100),
    start_epmd(),
    timer:sleep(200),
    lists:foreach(fun(Line) -> process_scenario(Line, Host) end, Lines),
    kill_epmd().

get_short_hostname() ->
    {ok, FullHost} = inet:gethostname(),
    hd(string:split(FullHost, ".", all)).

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

%% ---------------------------------------------------------------------------
%% Scenario dispatcher
%% ---------------------------------------------------------------------------

process_scenario(Line, Host) ->
    Parts = string:split(Line, "\t", all),
    case Parts of
        [Desc | Rest] ->
            Params = parse_params(Rest),
            ScenarioOp = maps:get("scenario_op", Params),
            Cookie     = maps:get("cookie", Params),
            Module     = maps:get("module", Params, "erlang"),
            Function   = maps:get("function", Params, "node"),
            Args       = maps:get("args", Params, "[]"),
            {ToPeer, FromPeer} =
                run_scenario(ScenarioOp, Host, Cookie, Module, Function, Args),
            io:format("~s\t~s\t~s~n",
                      [Desc, bin_to_hex(ToPeer), bin_to_hex(FromPeer)]);
        _ ->
            io:format(standard_error, "ERROR: malformed line: ~s~n", [Line]),
            halt(1)
    end.

parse_params(Tokens) ->
    lists:foldl(fun(Token, Acc) ->
        case string:split(Token, "=") of
            [Key, Val] -> maps:put(Key, Val, Acc);
            _          -> Acc
        end
    end, #{}, Tokens).

%% ---------------------------------------------------------------------------
%% Scenario runners
%% ---------------------------------------------------------------------------

%% rpc_call: connect + drive handshake + capture post-handshake dist frames up
%% to and including the REG_SEND with the gen_call envelope to rex.
%%
%% IMPORTANT: OTP >= 23 rpc:call/4,5 delegates internally to erpc:call, which
%% uses SPAWN_REQUEST/SPAWN_REPLY opcodes (not gen_server:call to rex). To
%% capture the legacy rex gen_call wire shape that rizer-rpc encodes, the probe
%% drives gen_server:call({rex, FakeNode}, {call, M, F, A, group_leader()}, T)
%% directly -- this is identical to what do_srv_call/3 in rpc.erl does and to
%% what rizer-rpc's Rpc::call encodes on the wire.
%%
%% The call times out with 100ms because the fake node (us) never replies.
%% `catch` swallows the timeout error so init:stop() fires cleanly.
run_scenario("rpc_call", Host, Cookie, Module, Function, Args) ->
    FakeNode = "fake_node@" ++ Host,
    %% Use gen_server:call directly to force the gen_call-to-rex wire shape.
    %% This is equivalent to rpc:block_call / do_srv_call -- the legacy rex
    %% path. rpc:call/5 on OTP >= 23 goes through erpc instead.
    Eval = "timer:sleep(200),"
           " catch gen_server:call({rex, '" ++ FakeNode ++ "'},"
           " {call, " ++ Module ++ ", " ++ Function ++ ", " ++ Args ++ ", group_leader()}, 100),"
           " timer:sleep(500)",
    with_listener(Host, Cookie, Eval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake(Sock, Cookie),
        {AllFrames, Found} = recv_until_rex(Sock, <<>>, 10),
        capture_check(Found, "rpc_call", "REG_SEND to rex"),
        {ToPeer0, <<FromPeer0/binary, AllFrames/binary>>}
    end);

%% rpc_block_call: capture the REG_SEND that OTP sends when block_call is driven
%% directly via gen_server:call({rex, FakeNode}, {block_call, M, F, A, GL}, T).
%%
%% rpc:block_call/4,5 uses `do_srv_call/3` which calls gen_server:call to rex
%% with the `{block_call, Mod, Fun, Args, Gleader}` request tuple
%% (rpc.erl:535: `do_srv_call(N, {block_call,M,F,A,group_leader()}, Timeout)`).
%% The wire shape is identical to rpc_call except the request tag atom is
%% `block_call` instead of `call`. The probe drives gen_server:call directly
%% to bypass OTP's routing decisions and capture the bare rex gen_call envelope
%% with the block_call request tag. The call times out (probe never replies).
run_scenario("rpc_block_call", Host, Cookie, Module, Function, Args) ->
    FakeNode = "fake_node@" ++ Host,
    Eval = "timer:sleep(200),"
           " catch gen_server:call({rex, '" ++ FakeNode ++ "'},"
           " {block_call, " ++ Module ++ ", " ++ Function ++ ", " ++ Args ++ ", group_leader()}, 100),"
           " timer:sleep(500)",
    with_listener(Host, Cookie, Eval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake(Sock, Cookie),
        {AllFrames, Found} = recv_until_rex(Sock, <<>>, 10),
        capture_check(Found, "rpc_block_call", "REG_SEND to rex (block_call envelope)"),
        {ToPeer0, <<FromPeer0/binary, AllFrames/binary>>}
    end);

%% rpc_cast: same approach. rpc:cast in OTP 28 still uses
%% gen_server:cast({rex, Node}, ...) for the legacy cast path, but to be safe
%% and explicit we drive gen_server:cast directly.
%%
%% Note: gen_server:cast generates a SEND (not REG_SEND). However, OTP's
%% rpc:cast calls gen_server:cast({rex, Node}, ...) which sends a REG_SEND to
%% rex. Let's check: gen_server:cast sends `{gen_cast, Msg}` via `!`. For a
%% registered name on a remote node it is actually a REG_SEND. So rpc:cast
%% sending `cast({rex, Node}, ...)` does produce a REG_SEND to rex.
%%
%% Actually in OTP 28, rpc:cast dispatches via erpc:cast, not gen_server.
%% Use gen_server:cast({rex, FakeNode}, ...) directly to force the wire shape.
run_scenario("rpc_cast", Host, Cookie, Module, Function, Args) ->
    FakeNode = "fake_node@" ++ Host,
    Eval = "timer:sleep(200),"
           " gen_server:cast({rex, '" ++ FakeNode ++ "'},"
           " {cast, " ++ Module ++ ", " ++ Function ++ ", " ++ Args ++ ", group_leader()}),"
           " timer:sleep(500)",
    with_listener(Host, Cookie, Eval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake(Sock, Cookie),
        {AllFrames, Found} = recv_until_rex(Sock, <<>>, 10),
        capture_check(Found, "rpc_cast", "REG_SEND to rex (gen_cast envelope)"),
        {ToPeer0, <<FromPeer0/binary, AllFrames/binary>>}
    end);

%% rpc_server_call: capture the RegSend that OTP sends when calling
%% rpc:server_call(FakeNode, my_server, my_tag, {hello, 1}).
%%
%% rpc:server_call sends `{Name, Node} ! {self(), Msg}` on the wire,
%% which is a REG_SEND to the registered name (not rex) with a 2-tuple
%% message. The probe captures all frames until it sees the RegSend to
%% 'my_server'. The call times out because the probe never replies.
run_scenario("rpc_server_call", Host, Cookie, Module, _Function, Args) ->
    FakeNode = "fake_node@" ++ Host,
    %% Module field carries the server name; Args carries the message arg.
    ServerName = Module,
    Eval = "timer:sleep(200),"
           " catch rpc:server_call('" ++ FakeNode ++ "', " ++ ServerName ++ ", my_tag, " ++ Args ++ "),"
           " timer:sleep(500)",
    with_listener(Host, Cookie, Eval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake(Sock, Cookie),
        {AllFrames, Found} = recv_until_server_call(Sock, <<>>, 15, ServerName),
        capture_check(
            Found, "rpc_server_call",
            "REG_SEND to '" ++ ServerName ++ "' with 2-tuple {Pid, Msg}"
        ),
        {ToPeer0, <<FromPeer0/binary, AllFrames/binary>>}
    end);

%% erpc_call: capture the SpawnRequest that OTP sends when calling
%% erpc:call(FakeNode, erlang, node, []).
%%
%% erpc uses SPAWN_REQUEST (op 29) rather than REG_SEND to rex. The probe
%% captures frames until it sees a SpawnRequest, then stops. No reply is
%% sent; the erpc:call times out after 100ms. This captures the encode side
%% of the erpc wire shape for oracle validation.
%%
%% Note: the decode side (MonitorPExit handling) is covered by unit tests
%% rather than a full round-trip oracle, because synthesising a valid
%% PAYLOAD_MONITOR_P_EXIT frame in the probe requires ETF-level encoding of
%% the result tuple, which would add substantial probe complexity for minimal
%% additional oracle value beyond the unit test coverage.
run_scenario("erpc_call", Host, Cookie, Module, Function, Args) ->
    FakeNode = "fake_node@" ++ Host,
    Eval = "timer:sleep(200),"
           " catch erpc:call('" ++ FakeNode ++ "', " ++ Module ++ ", " ++ Function ++ ", " ++ Args ++ ", 100),"
           " timer:sleep(500)",
    with_listener(Host, Cookie, Eval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake(Sock, Cookie),
        {AllFrames, Found} = recv_until_spawn_request(Sock, <<>>, 15),
        capture_check(Found, "erpc_call", "SPAWN_REQUEST (op 29 or 30)"),
        {ToPeer0, <<FromPeer0/binary, AllFrames/binary>>}
    end);

%% erpc_call_with_group_leader: capture the SpawnRequest that OTP sends when
%% the caller process has had its group_leader overridden via
%% group_leader/2. Pins OTP's behaviour: the override flows ONLY through the
%% dedicated control-tuple `group_leader` field (filled from the caller's
%% group_leader/0 at `dist.c:6128-6130`), NEVER as a `{group_leader, _}`
%% 2-tuple in the opts list. `erts_parse_spawn_opts`
%% (erl_process.c:12222-12434) does not recognise `group_leader` as a valid
%% option key; any such 2-tuple sets result=-1 (the badopt rail at line
%% 12418), `dist.c:2931-2935` maps it to am_badopt, and the peer sends
%% SpawnReply{error, badopt}. This scenario lets the differential test
%% confirm OTP's wire shape directly, and that rizer-rpc matches it.
run_scenario("erpc_call_with_group_leader", Host, Cookie, Module, Function, Args) ->
    FakeNode = "fake_node@" ++ Host,
    %% Spawn a side process to serve as the alternate group_leader.
    %% group_leader/2 requires a real local pid; using self() would mean
    %% no change from the default. The override pid never receives I/O
    %% in this scenario -- we just need it to be non-default so the
    %% control-tuple field carries a distinct value.
    Eval = "GL = spawn(fun() -> receive _ -> ok after 60000 -> ok end end),"
           " true = group_leader(GL, self()),"
           " timer:sleep(200),"
           " catch erpc:call('" ++ FakeNode ++ "', " ++ Module ++ ", " ++ Function ++ ", " ++ Args ++ ", 100),"
           " timer:sleep(500)",
    with_listener(Host, Cookie, Eval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake(Sock, Cookie),
        {AllFrames, Found} = recv_until_spawn_request(Sock, <<>>, 15),
        capture_check(Found, "erpc_call_with_group_leader", "SPAWN_REQUEST (op 29 or 30)"),
        {ToPeer0, <<FromPeer0/binary, AllFrames/binary>>}
    end);

%% erpc_cast: capture the SpawnRequest that OTP sends when calling
%% erpc:cast(FakeNode, erlang, garbage_collect, []).
%%
%% erpc:cast(M, F, A) uses SPAWN_REQUEST driving erpc:execute_cast/3 with
%% the `[{reply, no}]` option per `erpc.erl:1247-1248` (the cast variant
%% suppresses both the success SpawnReply and the worker exit). No reply
%% is matched on the caller side -- the cast returns immediately. Probe
%% captures the SpawnRequest frame and disconnects.
run_scenario("erpc_cast", Host, Cookie, Module, Function, Args) ->
    FakeNode = "fake_node@" ++ Host,
    Eval = "timer:sleep(200),"
           " catch erpc:cast('" ++ FakeNode ++ "', " ++ Module ++ ", " ++ Function ++ ", " ++ Args ++ "),"
           " timer:sleep(500)",
    with_listener(Host, Cookie, Eval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake(Sock, Cookie),
        {AllFrames, Found} = recv_until_spawn_request(Sock, <<>>, 15),
        capture_check(Found, "erpc_cast", "SPAWN_REQUEST driving erpc:execute_cast/3"),
        {ToPeer0, <<FromPeer0/binary, AllFrames/binary>>}
    end);

run_scenario(Other, _Host, _Cookie, _Module, _Function, _Args) ->
    io:format(standard_error, "ERROR: unknown scenario_op: ~s~n", [Other]),
    halt(1).

%% Capture-side defense in depth. Each scenario specifies what op / frame
%% shape it expects to see before the recv loop returns. If the recv loop
%% exhausts its frame budget without finding the target (peer died, timeout
%% before the target frame arrived, OTP version drift changed the wire op),
%% the captured bytes are partial / wrong; writing them silently would let
%% the rust-side oracle test fail with a confusing "no such DistMessage in
%% events" panic rather than naming the probe-side cause. Halt loudly
%% instead, so the oracle regeneration fails with a clear pointer to which
%% scenario didn't capture what.
capture_check(true, _Scenario, _Expected) ->
    ok;
capture_check(false, Scenario, Expected) ->
    io:format(
        standard_error,
        "ERROR: probe scenario '~s' exhausted its frame budget without "
        "capturing the expected frame: ~s. Bytes written would be "
        "incomplete; halting to surface the probe-side cause rather than "
        "let the rust-side oracle test panic with a vague \"frame not "
        "found\".~n",
        [Scenario, Expected]
    ),
    halt(2).

%% ---------------------------------------------------------------------------
%% with_listener/4
%%
%% Manages the full lifecycle: listen socket, EPMD registration, OTP
%% subprocess, TCP accept, body execution, cleanup.
%%
%% with_listener(Host, OtpCookie, OtpEval, BodyFun) -> {ToPeer, FromPeer}
%%
%% OtpEval is the Erlang expression the spawned OTP node evaluates.
%% ---------------------------------------------------------------------------

with_listener(Host, OtpCookie, OtpEval, Body) ->
    {ok, LSock} = gen_tcp:listen(0, [binary, {active, false}, {packet, 0},
                                     {reuseaddr, true}]),
    {ok, ListenerPort} = inet:port(LSock),

    RegSock = epmd_register("fake_node", ListenerPort),

    FakeNode = "fake_node@" ++ Host,
    Pid = spawn_otp_initiator(FakeNode, OtpCookie, OtpEval),

    Sock = case gen_tcp:accept(LSock, ?HS_TIMEOUT_MS) of
        {ok, S}         -> S;
        {error, Reason} ->
            gen_tcp:close(LSock),
            gen_tcp:close(RegSock),
            error({accept_failed, Reason})
    end,

    try
        Body(Sock)
    after
        gen_tcp:close(Sock),
        gen_tcp:close(LSock),
        gen_tcp:close(RegSock),
        stop_otp_process(Pid),
        timer:sleep(100)
    end.

%% ---------------------------------------------------------------------------
%% Acceptor-side handshake
%%
%% Returns {ToPeerBytes, FromPeerBytes} where:
%%   ToPeerBytes   = bytes probe sent (status + challenge + [ack])
%%   FromPeerBytes = bytes probe received (send_name + challenge_reply)
%% ---------------------------------------------------------------------------

do_handshake(Sock, Cookie) ->
    %% recv_name: OTP sends 'N' packet with flags/creation/name.
    {_NameBody, FromName} = recv_hs_frame(Sock),

    %% send_status("ok").
    StatusBytes = encode_hs_frame(<<$s, "ok">>),
    ok = gen_tcp:send(Sock, StatusBytes),

    %% send_challenge. Use a fixed challenge so the rizer oracle test can
    %% replay the captured bytes deterministically.
    OurChallenge = ?ACCEPTOR_CHALLENGE,
    FakeNodeFull = "fake_node@" ++ get_short_hostname(),
    ChallengeBytes = encode_send_challenge(?PROBE_FLAGS, OurChallenge,
                                           ?PROBE_CREATION, FakeNodeFull),
    ok = gen_tcp:send(Sock, ChallengeBytes),

    %% recv_challenge_reply.
    {ReplyBody, FromReply} = recv_hs_frame(Sock),

    ToPeer0   = <<StatusBytes/binary, ChallengeBytes/binary>>,
    FromPeer0 = <<FromName/binary, FromReply/binary>>,

    case try_send_ack(Sock, ReplyBody, OurChallenge, Cookie) of
        {ok, AckBytes} ->
            {<<ToPeer0/binary, AckBytes/binary>>, FromPeer0};
        auth_fail ->
            Leftover = drain_until_closed(Sock),
            {ToPeer0, <<FromPeer0/binary, Leftover/binary>>}
    end.

%% Validate the challenge reply and conditionally send challenge_ack.
try_send_ack(Sock, ReplyBody, OurChallenge, Cookie) ->
    case ReplyBody of
        <<$r, PeerChallenge:32, ReceivedDigest:16/binary, _/binary>> ->
            ExpectedDigest = gen_digest(OurChallenge, Cookie),
            if ReceivedDigest =:= ExpectedDigest ->
                AckDigest = gen_digest(PeerChallenge, Cookie),
                AckBytes  = encode_hs_frame(<<$a, AckDigest/binary>>),
                ok = gen_tcp:send(Sock, AckBytes),
                {ok, AckBytes};
            true ->
                auth_fail
            end;
        _ ->
            auth_fail
    end.

%% ---------------------------------------------------------------------------
%% Frame I/O helpers
%% ---------------------------------------------------------------------------

%% Read one 2-byte-prefixed handshake frame.
recv_hs_frame(Sock) ->
    {ok, <<Len:16>>} = gen_tcp:recv(Sock, 2, ?HS_TIMEOUT_MS),
    {ok, Body}       = gen_tcp:recv(Sock, Len, ?HS_TIMEOUT_MS),
    {Body, <<Len:16, Body/binary>>}.

%% Encode a 2-byte-prefixed handshake frame.
encode_hs_frame(Body) ->
    Len = byte_size(Body),
    <<Len:16, Body/binary>>.

%% Encode a send_challenge frame (acceptor -> initiator).
encode_send_challenge(Flags, Challenge, Creation, Name) ->
    NameBytes = list_to_binary(Name),
    NameLen = byte_size(NameBytes),
    Body = <<$N, Flags:64, Challenge:32, Creation:32, NameLen:16, NameBytes/binary>>,
    encode_hs_frame(Body).

%% Read dist frames until we see a REG_SEND (OP=6) whose to_name is 'rex',
%% or until we have read MaxFrames frames (safety bound). Accumulates all
%% frame bytes (including non-rex frames) so the oracle captures the full
%% byte stream in order.
%%
%% Returns {AccBytes, FoundRex} where FoundRex indicates whether the rex
%% frame was found.
recv_until_rex(_Sock, Acc, 0) ->
    {Acc, false};
recv_until_rex(Sock, Acc, Remaining) ->
    case recv_dist_frame_raw(Sock) of
        {ok, RawFrame} ->
            NewAcc = <<Acc/binary, RawFrame/binary>>,
            case is_rex_reg_send(RawFrame) of
                true  -> {NewAcc, true};
                false -> recv_until_rex(Sock, NewAcc, Remaining - 1)
            end;
        {error, _} ->
            {Acc, false}
    end.

%% Read dist frames until we see a REG_SEND (OP=6) whose to_name is the given
%% server name (not rex), with a 2-tuple message {Pid, Msg}. Accumulates all
%% frame bytes. Returns {AccBytes, Found} like recv_until_rex.
recv_until_server_call(_Sock, Acc, 0, _ServerName) ->
    {Acc, false};
recv_until_server_call(Sock, Acc, Remaining, ServerName) ->
    case recv_dist_frame_raw(Sock) of
        {ok, RawFrame} ->
            NewAcc = <<Acc/binary, RawFrame/binary>>,
            case is_server_call_reg_send(RawFrame, ServerName) of
                true  -> {NewAcc, true};
                false -> recv_until_server_call(Sock, NewAcc, Remaining - 1, ServerName)
            end;
        {error, _} ->
            {Acc, false}
    end.

%% Read dist frames until we see a SPAWN_REQUEST (OP=29 or 30) frame.
%% Returns {AccBytes, Found}.
recv_until_spawn_request(_Sock, Acc, 0) ->
    {Acc, false};
recv_until_spawn_request(Sock, Acc, Remaining) ->
    case recv_dist_frame_raw(Sock) of
        {ok, RawFrame} ->
            NewAcc = <<Acc/binary, RawFrame/binary>>,
            case is_spawn_request(RawFrame) of
                true  -> {NewAcc, true};
                false -> recv_until_spawn_request(Sock, NewAcc, Remaining - 1)
            end;
        {error, _} ->
            {Acc, false}
    end.

%% Read one 4-byte-prefixed dist frame and return the raw bytes
%% (length prefix + body). Returns {ok, Bytes} or {error, Reason}.
recv_dist_frame_raw(Sock) ->
    case gen_tcp:recv(Sock, 4, ?FRAME_TIMEOUT_MS) of
        {ok, <<Len:32>> = LenBytes} ->
            if Len =:= 0 ->
                {ok, LenBytes};
            true ->
                case gen_tcp:recv(Sock, Len, ?FRAME_TIMEOUT_MS) of
                    {ok, Body} -> {ok, <<LenBytes/binary, Body/binary>>};
                    {error, R} -> {error, R}
                end
            end;
        {error, R} ->
            {error, R}
    end.

%% Return true if RawFrame is a PASS_THROUGH REG_SEND (OP=6) to the given
%% ServerName (as a string) with a 2-tuple {Pid, Msg} message -- the shape
%% that rpc:server_call produces (rpc.erl:627-641).
%%
%% We match on the to_name atom length and bytes rather than trying to fully
%% decode the message; the 2-tuple check is loose (we just confirm op=6 and
%% that the to_name matches our server name atom).
is_server_call_reg_send(<<_Len:32, 112, 131, 104, Arity, 97, 6, Rest/binary>>, ServerName)
        when Arity =:= 4 ->
    case skip_new_pid(Rest) of
        {ok, AfterPid} ->
            case skip_small_atom_utf8(AfterPid) of
                {ok, AfterUnused} ->
                    NameBin = list_to_binary(ServerName),
                    NameLen = byte_size(NameBin),
                    case AfterUnused of
                        <<119, NameLen, NameBin:NameLen/binary, _/binary>> ->
                            true;
                        _ ->
                            false
                    end;
                _ -> false
            end;
        _ -> false
    end;
is_server_call_reg_send(_, _) ->
    false.

%% Return true if RawFrame is a PASS_THROUGH SPAWN_REQUEST (OP=29).
%% Wire shape (op 29, no TT): <<Len:32, 112, 131, {29, ...}>> + payload.
%% The control tuple starts with small integer 29.
is_spawn_request(<<_Len:32, 112, 131, 104, _Arity, 97, 29, _/binary>>) ->
    true;
%% Also match SPAWN_REQUEST_TT (OP=30).
is_spawn_request(<<_Len:32, 112, 131, 104, _Arity, 97, 30, _/binary>>) ->
    true;
is_spawn_request(_) ->
    false.

%% Return true if RawFrame is a PASS_THROUGH REG_SEND (OP=6) to 'rex' whose
%% message is a gen_call (`{'$gen_call', ...}`) or gen_cast (`{'$gen_cast', ...}`)
%% envelope -- NOT a features_request (`{Pid, {features_request}}`) which OTP
%% also sends to rex at dist startup.
%%
%% Frame layout: <<Len:32, 112, 131, control_term, 131, message_term>>
%%   112 = PASS_THROUGH, 131 = ETF version, 104 = SMALL_TUPLE_EXT,
%%   97 = SMALL_INTEGER_EXT, 88 = NEW_PID_EXT, 119 = SMALL_ATOM_UTF8_EXT.
%%
%% Note: the SMALL_ATOM_UTF8_EXT tag (119) is the only atom tag this
%% pattern accepts. That is safe given the OTP pin in `mise.toml`
%% (OTP 26+ negotiates DFLAG_UTF8_ATOMS and emits SMALL_ATOM_UTF8_EXT
%% for short atoms on the wire); older OTP releases that produced
%% SMALL_ATOM_EXT (115) are out of the supported range.
is_rex_reg_send(<<_Len:32, 112, 131, 104, Arity, 97, 6, Rest/binary>>) when Arity =:= 4 ->
    %% Skip FromPid (NEW_PID_EXT = 88): tag + atom + id(4) + serial(4) + creation(4)
    case skip_new_pid(Rest) of
        {ok, AfterPid} ->
            %% Skip unused atom (usually empty SMALL_ATOM_UTF8_EXT = 119)
            case skip_small_atom_utf8(AfterPid) of
                {ok, AfterUnused} ->
                    %% ToName atom: 119 = SMALL_ATOM_UTF8_EXT
                    case AfterUnused of
                        <<119, 3, "rex", 131, Rest2/binary>> ->
                            %% It's to rex; check if message is gen_call or gen_cast
                            %% (not the features_request which is a {Pid, {features_request}} 2-tuple)
                            is_gen_call_or_cast(Rest2);
                        _ ->
                            false
                    end;
                _ -> false
            end;
        _ -> false
    end;
is_rex_reg_send(_) ->
    false.

%% Return true if the ETF term (after the version byte 131) is a tuple
%% whose first element is the atom '$gen_call' or '$gen_cast'.
%%
%% gen_call: {104, 3, 119, 9, "$gen_call", ...}  -- 3-tuple
%% gen_cast: {104, 2, 119, 9, "$gen_cast", ...}  -- 2-tuple
%% features_request: {104, 2, 88, ...}           -- 2-tuple starting with Pid
is_gen_call_or_cast(<<104, _Arity, 119, Len, Name:Len/binary, _/binary>>) ->
    Name =:= <<"$gen_call">> orelse Name =:= <<"$gen_cast">>;
is_gen_call_or_cast(_) ->
    false.

%% Skip a NEW_PID_EXT (tag=88) followed by a SMALL_ATOM_UTF8_EXT node name.
skip_new_pid(<<88, 119, NLen, _Node:NLen/binary, _Id:32, _Serial:32, _Creation:32, Rest/binary>>) ->
    {ok, Rest};
skip_new_pid(_) ->
    error.

%% Skip a SMALL_ATOM_UTF8_EXT (tag=119).
skip_small_atom_utf8(<<119, Len, _Name:Len/binary, Rest/binary>>) ->
    {ok, Rest};
skip_small_atom_utf8(_) ->
    error.

%% Read all bytes until EOF.
drain_until_closed(Sock) ->
    drain_until_closed(Sock, <<>>).

drain_until_closed(Sock, Acc) ->
    case gen_tcp:recv(Sock, 0, 1000) of
        {ok, Data} -> drain_until_closed(Sock, <<Acc/binary, Data/binary>>);
        {error, _} -> Acc
    end.

%% ---------------------------------------------------------------------------
%% MD5 cookie digest
%%
%% OTP formula: md5(cookie_atom_as_list ++ integer_to_list(challenge))
%% Reference: dist_util.erl gen_digest/2.
%% ---------------------------------------------------------------------------

gen_digest(Challenge, Cookie) when is_list(Cookie) ->
    erlang:md5(Cookie ++ integer_to_list(Challenge));
gen_digest(Challenge, Cookie) when is_binary(Cookie) ->
    gen_digest(Challenge, binary_to_list(Cookie)).

%% ---------------------------------------------------------------------------
%% OTP subprocess management
%% ---------------------------------------------------------------------------

spawn_otp_initiator(FakeNode, Cookie, Eval) ->
    Seq = integer_to_list(erlang:unique_integer([positive])),
    SName = "rizer_rpc_probe_client_" ++ Seq,
    FullEval = "net_kernel:connect_node('" ++ FakeNode ++ "')," ++ Eval,
    Cmd = "ERL_EPMD_PORT=" ++ integer_to_list(?EPMD_PORT) ++
          " erl -noshell -sname " ++ SName ++
          " -setcookie " ++ Cookie ++
          " -eval \"" ++ FullEval ++ "\"" ++
          " -s init stop",
    spawn(fun() -> os:cmd(Cmd) end).

stop_otp_process(_Pid) ->
    timer:sleep(300).

%% ---------------------------------------------------------------------------
%% EPMD helpers
%% ---------------------------------------------------------------------------

kill_epmd() ->
    os:cmd("ERL_EPMD_PORT=" ++ integer_to_list(?EPMD_PORT) ++
           " epmd -kill 2>/dev/null"),
    timer:sleep(50).

start_epmd() ->
    os:cmd("ERL_EPMD_PORT=" ++ integer_to_list(?EPMD_PORT) ++
           " epmd -daemon").

epmd_register(Name, Port) ->
    {ok, Sock} = gen_tcp:connect({127,0,0,1}, ?EPMD_PORT,
                                 [binary, {active, false}, {packet, 0}], 2000),
    Req = encode_alive2_req(Name, Port),
    ok  = gen_tcp:send(Sock, Req),
    {ok, _Resp} = gen_tcp:recv(Sock, 6, 2000),
    Sock.

encode_alive2_req(Name, Port) ->
    NameBytes = list_to_binary(Name),
    Nlen = byte_size(NameBytes),
    BodyLen = 1 + 2 + 1 + 1 + 2 + 2 + 2 + Nlen + 2,
    <<BodyLen:16, ?TAG_ALIVE2_REQ:8,
      Port:16,
      ?NODE_TYPE_NORMAL:8,
      0:8,
      6:16,
      6:16,
      Nlen:16,
      NameBytes/binary,
      0:16>>.

%% ---------------------------------------------------------------------------
%% Hex helper
%% ---------------------------------------------------------------------------

bin_to_hex(Bin) when is_binary(Bin) ->
    lists:flatten([io_lib:format("~2.16.0B", [B]) || <<B>> <= Bin]);
bin_to_hex(List) when is_list(List) ->
    bin_to_hex(list_to_binary(List)).
