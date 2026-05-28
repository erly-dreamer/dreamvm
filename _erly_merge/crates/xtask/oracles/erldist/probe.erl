#!/usr/bin/env escript
%%! -noshell
%% erldist_probe.erl -- Erlang side of the erly-erldist differential oracle.
%%
%% Architecture: this probe is the TCP ACCEPTOR.  For each scenario it:
%%   1. Starts a fresh epmd on port 14369 (shared across all scenarios).
%%   2. Opens a TCP listen socket on an ephemeral port.
%%   3. Pre-registers 'fake_node' with epmd (hand-emitting ALIVE2_REQ) so
%%      OTP's net_kernel can discover it.  Registration socket stays open.
%%   4. Launches an 'erl' subprocess as the INITIATOR that:
%%        - Starts a named node with -setcookie.
%%        - Calls net_kernel:connect_node('fake_node@<HOST>').
%%        - For post_send: sends {erly_test_name, FakeNode} ! hello.
%%        - For post_monitor: monitors a remote registered name (MONITOR_P).
%%        - For post_link: links to a fabricated fake_node Pid (LINK frame).
%%        - Calls init:stop().
%%   5. Accepts the TCP connection and plays the ACCEPTOR side of the OTP
%%      distribution handshake by hand-encoding the wire bytes.
%%   6. Records all bytes flowing in both directions.
%%   7. Emits one output line per scenario:
%%        <description>\t<to_peer_hex>\t<from_peer_hex>
%%
%% Wire-format references:
%%   erts/doc/guides/erl_dist_protocol.md  -- canonical spec
%%   lib/kernel/src/dist_util.erl          -- OTP handshake driver
%%   erts/emulator/beam/dist.h             -- DFLAG_* values
%%
%% See ADR 0008 for the oracle discipline.

-define(EPMD_PORT, 14369).

%% Fixed acceptor challenge so the oracle TOML is reproducible and the
%% erly oracle test can replay captured bytes through
%% Handshake::with_accept_challenge with this exact value.
-define(ACCEPTOR_CHALLENGE, 16#11223344).

%% EPMD tag constants (from erts/epmd/src/epmd.h and erl_epmd.erl).
-define(TAG_ALIVE2_REQ, 120).    %% 'x'
-define(NODE_TYPE_NORMAL, 77).   %% 'M'

%% Handshake tag bytes (from dist_util.erl / erl_dist_protocol.md).
-define(TAG_SEND_NAME,       78).  %% 'N'  -- shared tag for send_name and send_challenge
-define(TAG_STATUS,         115).  %% 's'
-define(TAG_CHALLENGE_REPLY, 114). %% 'r'
-define(TAG_CHALLENGE_ACK,    97). %% 'a'

%% Distribution flags advertised by the probe (acceptor).
%%
%% The probe must advertise all OTP mandatory flags (DFLAG_DIST_MANDATORY_25
%% and DFLAG_DIST_MANDATORY_26) so that OTP's check_dflags accepts our
%% send_challenge.  We add SEND_SENDER and EXIT_PAYLOAD for the post-handshake
%% message tests, and omit DIST_HDR_ATOM_CACHE and FRAGMENTS (rejectable;
%% erly-erldist v0.1 explicitly rejects these).
%%
%% Bit values from dist.h -- DFLAG_DIST_MANDATORY_25:
%%   DFLAG_EXTENDED_REFERENCES   = 16#0000_0004
%%   DFLAG_FUN_TAGS              = 16#0000_0010
%%   DFLAG_EXTENDED_PIDS_PORTS   = 16#0000_0100
%%   DFLAG_EXPORT_PTR_TAG        = 16#0000_0200
%%   DFLAG_BIT_BINARIES          = 16#0000_0400
%%   DFLAG_NEW_FLOATS             = 16#0000_0800
%%   DFLAG_UTF8_ATOMS             = 16#0001_0000
%%   DFLAG_MAP_TAG                = 16#0002_0000
%%   DFLAG_NEW_FUN_TAGS           = 16#0000_0080
%%   DFLAG_BIG_CREATION           = 16#0004_0000
%%   DFLAG_HANDSHAKE_23           = 16#0100_0000
%% DFLAG_DIST_MANDATORY_26:
%%   DFLAG_V4_NC                  = 16#4_0000_0000 (bit 34)
%%   DFLAG_UNLINK_ID              = 16#0200_0000
%% Additional flags the probe sets:
%%   DFLAG_PUBLISHED              = 16#0000_0001
%%   DFLAG_SEND_SENDER            = 16#0008_0000
%%   DFLAG_EXIT_PAYLOAD           = 16#0040_0000
%%   DFLAG_MANDATORY_25_DIGEST    = 16#0400_0000
%%
%% NOT set in PROBE_FLAGS (out of scope / rejectable for baseline scenarios):
%%   DFLAG_FRAGMENTS              = 16#0080_0000
%% DFLAG_DIST_HDR_ATOM_CACHE (16#0000_2000) is included in
%% PROBE_FLAGS_WITH_ATOM_CACHE for the atom-cache scenarios.
%%
%% DFLAG_V4_NC = ((Uint64)0x4) << 32 = 0x0000000400000000
%% In Erlang hex: 16#400000000  (9 hex digits, ~34 bits)
-define(DFLAG_V4_NC, 16#400000000).

%% DFLAG_SPAWN = (1 << 32) = 0x0000000100000000
%% Reference: erts/emulator/beam/dist.h:64
-define(DFLAG_SPAWN, 16#100000000).

%% DFLAG_NATIVE_RECORDS = ((Uint64)0x40) << 32 = 0x0000004000000000
%% Reference: erts/emulator/beam/dist.h:70
-define(DFLAG_NATIVE_RECORDS, 16#4000000000).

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
     ?DFLAG_SPAWN bor  %% Spawn
     ?DFLAG_NATIVE_RECORDS bor %% NativeRecords
     ?DFLAG_V4_NC)     %% V4Nc                (mandatory-26)
).

%% Same as PROBE_FLAGS but with DFLAG_DIST_HDR_ATOM_CACHE added.
%% Used for atom-cache oracle scenarios so OTP and the probe both
%% advertise the flag and OTP's outgoing frames use the 'D' header.
-define(PROBE_FLAGS_WITH_ATOM_CACHE,
    (?PROBE_FLAGS bor 16#0000_2000)  %% DistHdrAtomCache
).

%% Fixed creation value for the probe (acceptor).
-define(PROBE_CREATION, 1).

%% Handshake recv timeout.
-define(HS_TIMEOUT_MS, 5000).
%% Post-handshake frame recv timeout.
-define(FRAME_TIMEOUT_MS, 3000).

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
    "localhost".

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
            Cookie = maps:get("cookie", Params),
            AcceptorCookie = maps:get("acceptor_cookie", Params, Cookie),
            {ToPeer, FromPeer} =
                run_scenario(ScenarioOp, Desc, Host, Cookie, AcceptorCookie),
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

%% handshake_ok: complete handshake; close cleanly.
run_scenario("handshake_ok", Desc, Host, Cookie, Cookie) ->
    with_listener(Desc, Host, Cookie, "timer:sleep(500)", fun(Sock) ->
        do_handshake(Sock, Cookie)
    end);

%% handshake_bad_cookie: OTP uses OtpCookie; probe expects AcceptorCookie.
%% The digest will mismatch; the probe does not send challenge_ack.
run_scenario("handshake_bad_cookie", Desc, Host, OtpCookie, AcceptorCookie) ->
    with_listener(Desc, Host, OtpCookie, "timer:sleep(500)", fun(Sock) ->
        do_handshake(Sock, AcceptorCookie)
    end);

%% post_send: handshake + capture one REG_SEND frame.
%% OTP client sends {erly_test_name, FakeNode} ! hello after connecting.
run_scenario("post_send", Desc, Host, Cookie, _AcceptorCookie) ->
    FakeNode = "fake_node@" ++ Host,
    SendEval = "timer:sleep(200),"
               " {erly_test_name, '" ++ FakeNode ++ "'} ! hello,"
               " timer:sleep(300)",
    with_listener(Desc, Host, Cookie, SendEval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake(Sock, Cookie),
        {_, FromPeer1} = recv_dist_frame(Sock),
        {ToPeer0, <<FromPeer0/binary, FromPeer1/binary>>}
    end);

%% post_tick: handshake + probe sends a tick frame, captures from_peer tick reply.
run_scenario("post_tick", Desc, Host, Cookie, _AcceptorCookie) ->
    with_listener(Desc, Host, Cookie, "timer:sleep(1000)", fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake(Sock, Cookie),
        TickBytes = <<0:32>>,
        ok = gen_tcp:send(Sock, TickBytes),
        {_, FromPeer1} = recv_dist_frame_timeout(Sock, ?FRAME_TIMEOUT_MS),
        {<<ToPeer0/binary, TickBytes/binary>>,
         <<FromPeer0/binary, FromPeer1/binary>>}
    end);

%% post_monitor: handshake + OTP monitors a remote registered name.
%% OTP sends a MONITOR_P dist frame ({19, FromPid, ToProc, Ref}) to the probe.
%%
%% The OTP eval calls erlang:monitor(process, {Name, FakeNode}).  OTP
%% translates the registered-name monitor into a MONITOR_P dist message.
run_scenario("post_monitor", Desc, Host, Cookie, _AcceptorCookie) ->
    FakeNode = "fake_node@" ++ Host,
    MonitorEval = "timer:sleep(200),"
                  " erlang:monitor(process, {erly_test_name, '" ++ FakeNode ++ "'}),"
                  " timer:sleep(500)",
    with_listener(Desc, Host, Cookie, MonitorEval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake(Sock, Cookie),
        %% Expect one MONITOR_P dist frame (monitor to registered name).
        {_, FromPeer1} = recv_dist_frame(Sock),
        {ToPeer0, <<FromPeer0/binary, FromPeer1/binary>>}
    end);

%% post_link: handshake + OTP links to a fabricated fake_node Pid.
%% OTP sends a LINK dist frame ({1, FromPid, ToPid}) to the probe.
%%
%% We construct a fake_node Pid at runtime using NEW_PID_EXT binary encoding
%% (tag 88: node-atom-term + ID:32 + Serial:32 + Creation:32).  The OTP process
%% calls erlang:link/1 on the fabricated Pid; OTP sends LINK over the dist
%% connection to fake_node.  We capture one frame and close.
run_scenario("post_link", Desc, Host, Cookie, _AcceptorCookie) ->
    FakeNode = "fake_node@" ++ Host,
    %% Build a remote fake_node Pid via binary_to_term.
    %% NEW_PID_EXT (tag 88): <<131, 88, NodeAtomTermBytes/binary, 0:32, 0:32, 1:32>>
    %% where NodeAtomTermBytes is the encoding of the atom without the 131 tag.
    LinkEval = "(fun() ->"
               " FN = '" ++ FakeNode ++ "',"
               " <<131, NB/binary>> = term_to_binary(FN),"
               " FakePid = binary_to_term(<<131, 88, NB/binary, 0:32, 0:32, 1:32>>),"
               " erlang:link(FakePid),"
               " timer:sleep(500)"
               " end)()",
    with_listener(Desc, Host, Cookie, LinkEval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake(Sock, Cookie),
        %% Expect one LINK dist frame ({1, FromPid, ToPid}).
        {_, FromPeer1} = recv_dist_frame(Sock),
        {ToPeer0, <<FromPeer0/binary, FromPeer1/binary>>}
    end);

%% atom_cache_cold: single REG_SEND after handshake with DFLAG_DIST_HDR_ATOM_CACHE.
%% OTP uses the 'D' header for this and all subsequent messages; on a cold
%% cache every atom in the control tuple is a new entry (NewCacheEntryFlag=1).
run_scenario("atom_cache_cold", Desc, Host, Cookie, _AcceptorCookie) ->
    FakeNode = "fake_node@" ++ Host,
    SendEval = "timer:sleep(200),"
               " {erly_test_name, '" ++ FakeNode ++ "'} ! hello,"
               " timer:sleep(300)",
    with_listener(Desc, Host, Cookie, SendEval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake_with_atom_cache(Sock, Cookie),
        %% OTP emits a features_request REG_SEND at startup plus our hello.
        %% Drain until timeout to capture all frames.
        {_, FromPeer1} = recv_dist_frame(Sock),
        {_, FromPeer2} = recv_dist_frame_timeout(Sock, ?FRAME_TIMEOUT_MS),
        {ToPeer0, <<FromPeer0/binary, FromPeer1/binary, FromPeer2/binary>>}
    end);

%% atom_cache_warm: three consecutive REG_SENDs with the same atom set.
%% Message 1 populates the cache (new entries); messages 2 and 3 reuse cached
%% atoms (NewCacheEntryFlag=0) so the header entries shrink to index-only.
run_scenario("atom_cache_warm", Desc, Host, Cookie, _AcceptorCookie) ->
    FakeNode = "fake_node@" ++ Host,
    %% Send the same message three times with a brief delay between each.
    SendEval = "timer:sleep(200),"
               " {erly_test_name, '" ++ FakeNode ++ "'} ! hello,"
               " timer:sleep(50),"
               " {erly_test_name, '" ++ FakeNode ++ "'} ! hello,"
               " timer:sleep(50),"
               " {erly_test_name, '" ++ FakeNode ++ "'} ! hello,"
               " timer:sleep(300)",
    with_listener(Desc, Host, Cookie, SendEval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake_with_atom_cache(Sock, Cookie),
        %% features_request REG_SEND at startup + three hello frames.
        {_, F1} = recv_dist_frame(Sock),
        {_, F2} = recv_dist_frame(Sock),
        {_, F3} = recv_dist_frame(Sock),
        {_, F4} = recv_dist_frame_timeout(Sock, ?FRAME_TIMEOUT_MS),
        {ToPeer0, <<FromPeer0/binary, F1/binary, F2/binary, F3/binary, F4/binary>>}
    end);

%% atom_cache_full: single REG_SEND carrying 255 distinct atoms.
%% A large tuple of distinct atoms hits the per-message cache-entry cap
%% (ERTS_MAX_INTERNAL_ATOM_CACHE_ENTRIES = 255).
run_scenario("atom_cache_full", Desc, Host, Cookie, _AcceptorCookie) ->
    FakeNode = "fake_node@" ++ Host,
    %% Build a 255-atom tuple in the eval string.
    %% erlang:list_to_atom(integer_to_list(N)) yields 'N' as atom for each N.
    AtomListStr = "lists:map(fun(N) -> list_to_atom(\"erly_ac_\" ++ integer_to_list(N)) end,"
                  " lists:seq(1, 254))",
    SendEval = "timer:sleep(200),"
               " Atoms = " ++ AtomListStr ++ ","
               " Msg = list_to_tuple([hello | Atoms]),"
               " {erly_test_name, '" ++ FakeNode ++ "'} ! Msg,"
               " timer:sleep(300)",
    with_listener(Desc, Host, Cookie, SendEval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake_with_atom_cache(Sock, Cookie),
        {_, F1} = recv_dist_frame(Sock),
        {_, F2} = recv_dist_frame_timeout(Sock, ?FRAME_TIMEOUT_MS),
        {ToPeer0, <<FromPeer0/binary, F1/binary, F2/binary>>}
    end);

%% spawn_request_basic: handshake (with DFLAG_SPAWN) + one SPAWN_REQUEST frame.
%% OTP also emits a features_request REG_SEND at distribution startup, so we
%% drain two frames after the handshake.  Occasionally a third frame arrives;
%% recv_dist_frame_timeout handles the timeout gracefully with an empty binary.
run_scenario("spawn_request_basic", Desc, Host, Cookie, _AcceptorCookie) ->
    FakeNode = "fake_node@" ++ Host,
    SendEval = "timer:sleep(200),"
               " erlang:spawn_request('" ++ FakeNode ++ "',"
               " erlang, abs, [1], []),"
               " timer:sleep(500)",
    with_listener(Desc, Host, Cookie, SendEval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake(Sock, Cookie),
        {_, F1} = recv_dist_frame(Sock),
        {_, F2} = recv_dist_frame_timeout(Sock, ?FRAME_TIMEOUT_MS),
        {_, F3} = recv_dist_frame_timeout(Sock, ?FRAME_TIMEOUT_MS),
        {ToPeer0, <<FromPeer0/binary, F1/binary, F2/binary, F3/binary>>}
    end);

%% spawn_request_with_options: like spawn_request_basic but with a non-empty
%% Opts list (link, monitor, {priority, normal}) so the SpawnOption variants
%% are exercised in the decoder.
run_scenario("spawn_request_with_options", Desc, Host, Cookie, _AcceptorCookie) ->
    FakeNode = "fake_node@" ++ Host,
    SendEval = "timer:sleep(200),"
               " erlang:spawn_request('" ++ FakeNode ++ "',"
               " erlang, abs, [1],"
               " [link, monitor, {priority, normal}]),"
               " timer:sleep(500)",
    with_listener(Desc, Host, Cookie, SendEval, fun(Sock) ->
        {ToPeer0, FromPeer0} = do_handshake(Sock, Cookie),
        {_, F1} = recv_dist_frame(Sock),
        {_, F2} = recv_dist_frame_timeout(Sock, ?FRAME_TIMEOUT_MS),
        {_, F3} = recv_dist_frame_timeout(Sock, ?FRAME_TIMEOUT_MS),
        {ToPeer0, <<FromPeer0/binary, F1/binary, F2/binary, F3/binary>>}
    end);

run_scenario(Other, _Desc, _Host, _Cookie, _AcceptorCookie) ->
    io:format(standard_error, "ERROR: unknown scenario_op: ~s~n", [Other]),
    halt(1).

%% ---------------------------------------------------------------------------
%% with_listener/5
%%
%% Manages the full lifecycle: listen socket, EPMD registration, OTP
%% subprocess, TCP accept, body execution, cleanup.
%%
%% with_listener(Desc, Host, OtpCookie, OtpEval, BodyFun) -> {ToPeer, FromPeer}
%%
%% Desc is the scenario description string; it is used as the OTP node
%% sname suffix so names are stable across runs (Layer 1 determinism fix).
%% OtpEval is the Erlang expression the spawned OTP node evaluates
%% AFTER net_kernel:connect_node/1.
%% ---------------------------------------------------------------------------

with_listener(Desc, Host, OtpCookie, OtpEval, Body) ->
    {ok, LSock} = gen_tcp:listen(0, [binary, {active, false}, {packet, 0},
                                     {reuseaddr, true}]),
    {ok, ListenerPort} = inet:port(LSock),

    RegSock = epmd_register("fake_node", ListenerPort),

    FakeNode = "fake_node@" ++ Host,
    Pid = spawn_otp_initiator(Desc, FakeNode, OtpCookie, OtpEval),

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

    %% send_challenge. Use a fixed challenge so the erly oracle test can
    %% replay the captured bytes deterministically (the captured peer's
    %% challenge_reply digest is computed against THIS challenge).
    OurChallenge = ?ACCEPTOR_CHALLENGE,
    FakeNodeFull = "fake_node@" ++ get_short_hostname(),
    ChallengeBytes = encode_send_challenge(?PROBE_FLAGS, OurChallenge,
                                           ?PROBE_CREATION, FakeNodeFull),
    ok = gen_tcp:send(Sock, ChallengeBytes),

    %% recv_challenge_reply.
    {ReplyBody, FromReply} = recv_hs_frame(Sock),

    ToPeer0  = <<StatusBytes/binary, ChallengeBytes/binary>>,
    FromPeer0 = <<FromName/binary, FromReply/binary>>,

    case try_send_ack(Sock, ReplyBody, OurChallenge, Cookie) of
        {ok, AckBytes} ->
            {<<ToPeer0/binary, AckBytes/binary>>, FromPeer0};
        auth_fail ->
            %% Bad digest: do not ack. Drain until OTP closes.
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

%% Variant of do_handshake/2 that advertises DFLAG_DIST_HDR_ATOM_CACHE in
%% the send_challenge so OTP will use the 'D' distribution header for its
%% outgoing frames after the handshake completes.
do_handshake_with_atom_cache(Sock, Cookie) ->
    {_NameBody, FromName} = recv_hs_frame(Sock),

    StatusBytes = encode_hs_frame(<<$s, "ok">>),
    ok = gen_tcp:send(Sock, StatusBytes),

    OurChallenge = ?ACCEPTOR_CHALLENGE,
    FakeNodeFull = "fake_node@" ++ get_short_hostname(),
    ChallengeBytes = encode_send_challenge(?PROBE_FLAGS_WITH_ATOM_CACHE, OurChallenge,
                                           ?PROBE_CREATION, FakeNodeFull),
    ok = gen_tcp:send(Sock, ChallengeBytes),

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

%% ---------------------------------------------------------------------------
%% Frame I/O helpers
%% ---------------------------------------------------------------------------

%% Read one 2-byte-prefixed handshake frame.
%% Returns {BodyBytes, RawWireBytes} where RawWireBytes includes the 2-byte len prefix.
recv_hs_frame(Sock) ->
    {ok, <<Len:16>>} = gen_tcp:recv(Sock, 2, ?HS_TIMEOUT_MS),
    {ok, Body}       = gen_tcp:recv(Sock, Len, ?HS_TIMEOUT_MS),
    {Body, <<Len:16, Body/binary>>}.

%% Encode a 2-byte-prefixed handshake frame.
encode_hs_frame(Body) ->
    Len = byte_size(Body),
    <<Len:16, Body/binary>>.

%% Encode a send_challenge frame (acceptor -> initiator).
%% Wire: [Len:u16]['N'][Flags:u64][Challenge:u32][Creation:u32][NameLen:u16][Name]
encode_send_challenge(Flags, Challenge, Creation, Name) ->
    NameBytes = list_to_binary(Name),
    NameLen = byte_size(NameBytes),
    Body = <<$N, Flags:64, Challenge:32, Creation:32, NameLen:16, NameBytes/binary>>,
    encode_hs_frame(Body).

%% Read one 4-byte-prefixed distribution frame.
%% Returns {<<>>, RawWireBytes} -- probe sends nothing for passive recv.
%%
%% This is the "required" variant: the frame MUST arrive within the
%% timeout. Halt loudly with a clear error if it does not, rather than
%% returning empty bytes that the caller appends to FromPeer silently
%% (which makes the rust-side oracle test fail later with a confusing
%% "frame not found" panic rather than naming the probe-side cause).
%% See `capture_check/3` in `oracles/rpc/probe.erl` for the parallel
%% pattern that gates predicate-based recv loops.
%%
%% Use recv_dist_frame_timeout/2 directly when the recv is genuinely
%% optional (post-handshake trailing-frame captures that may legitimately
%% time out).
recv_dist_frame(Sock) ->
    case recv_dist_frame_timeout(Sock, ?FRAME_TIMEOUT_MS) of
        {<<>>, <<>>} ->
            io:format(
                standard_error,
                "ERROR: probe required-frame recv timed out after ~p ms. "
                "The frame the current scenario expects did not arrive. "
                "Bytes written would be incomplete; halting to surface "
                "the probe-side cause rather than let the rust-side "
                "oracle test panic with a vague \"frame not found\".~n",
                [?FRAME_TIMEOUT_MS]
            ),
            halt(3);
        Frame ->
            Frame
    end.

recv_dist_frame_timeout(Sock, Timeout) ->
    case gen_tcp:recv(Sock, 4, Timeout) of
        {ok, <<Len:32>>} ->
            if Len =:= 0 ->
                {<<>>, <<0:32>>};
            true ->
                case gen_tcp:recv(Sock, Len, Timeout) of
                    {ok, Body} -> {<<>>, <<Len:32, Body/binary>>};
                    {error, _} -> {<<>>, <<Len:32>>}
                end
            end;
        {error, _} ->
            {<<>>, <<>>}
    end.

%% Read all bytes until EOF (for bad-cookie scenario).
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
%% Reference: dist_util.erl gen_digest/2 line 546.
%% ---------------------------------------------------------------------------

gen_digest(Challenge, Cookie) when is_list(Cookie) ->
    erlang:md5(Cookie ++ integer_to_list(Challenge));
gen_digest(Challenge, Cookie) when is_binary(Cookie) ->
    gen_digest(Challenge, binary_to_list(Cookie)).

%% ---------------------------------------------------------------------------
%% OTP subprocess management
%% ---------------------------------------------------------------------------

%% Sanitize a scenario description for use as an OTP sname.
%% OTP snames must be alphanumeric + hyphen; underscores are also accepted.
%% Replace any other character with an underscore and truncate to 40 chars
%% (leaving room for the "erly_" prefix within the 63-char sname limit).
sanitize_sname(Desc) ->
    Sanitized = lists:map(fun(C) ->
        if C >= $a, C =< $z -> C;
           C >= $A, C =< $Z -> C;
           C >= $0, C =< $9 -> C;
           C =:= $_          -> C;
           true              -> $_
        end
    end, Desc),
    lists:sublist(Sanitized, 40).

spawn_otp_initiator(Desc, FakeNode, Cookie, Eval) ->
    %% Use the scenario description as the sname suffix so the OTP node name
    %% is stable across runs (Layer 1 determinism: replaces unique_integer).
    SName = "erly_" ++ sanitize_sname(Desc) ++ "@" ++ get_short_hostname(),
    %% Seed rand so any OTP-internal rand callers are deterministic.
    %% (Does not affect crypto:strong_rand_bytes -- that is handled by
    %% Layer 2 post-processing canonicalization in xtask.)
    SeedEval = "rand:seed(exsss, {1, 2, 3}),",
    %% The eval: connect to FakeNode then run the scenario-specific code.
    FullEval = SeedEval ++
               "net_kernel:connect_node('" ++ FakeNode ++ "')," ++
               Eval,
    %% ERL_EPMD_PORT tells erl_epmd which daemon to contact.
    Cmd = "ERL_EPMD_PORT=" ++ integer_to_list(?EPMD_PORT) ++
          " erl -noshell -sname " ++ SName ++
          " -setcookie " ++ Cookie ++
          " -eval \"" ++ FullEval ++ "\"" ++
          " -s init stop",
    spawn(fun() -> os:cmd(Cmd) end).

stop_otp_process(_Pid) ->
    %% erl calls init:stop() itself after the eval; just give it time.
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

%% Register a node with epmd by hand-emitting ALIVE2_REQ.
%% Keeps the socket open (closing it unregisters the node).
%% Returns the open socket.
epmd_register(Name, Port) ->
    {ok, Sock} = gen_tcp:connect({127,0,0,1}, ?EPMD_PORT,
                                 [binary, {active, false}, {packet, 0}], 2000),
    Req = encode_alive2_req(Name, Port),
    ok  = gen_tcp:send(Sock, Req),
    {ok, _Resp} = gen_tcp:recv(Sock, 6, 2000),  %% 6-byte ALIVE2_X_RESP
    Sock.

%% Encode an ALIVE2_REQ frame.
%% Reference: erl_epmd.erl:437-447.
encode_alive2_req(Name, Port) ->
    NameBytes = list_to_binary(Name),
    Nlen = byte_size(NameBytes),
    %% body_len = tag(1)+port(2)+type(1)+proto(1)+hi(2)+lo(2)+nlen(2)+name+elen(2)
    BodyLen = 1 + 2 + 1 + 1 + 2 + 2 + 2 + Nlen + 2,
    <<BodyLen:16, ?TAG_ALIVE2_REQ:8,
      Port:16,
      ?NODE_TYPE_NORMAL:8,
      0:8,       %% protocol = TcpIpv4
      6:16,      %% highest_version
      6:16,      %% lowest_version
      Nlen:16,
      NameBytes/binary,
      0:16>>.    %% extra_len = 0

%% ---------------------------------------------------------------------------
%% Hex helper
%% ---------------------------------------------------------------------------

bin_to_hex(Bin) when is_binary(Bin) ->
    lists:flatten([io_lib:format("~2.16.0B", [B]) || <<B>> <= Bin]);
bin_to_hex(List) when is_list(List) ->
    bin_to_hex(list_to_binary(List)).
