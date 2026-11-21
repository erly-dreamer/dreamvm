%% The same socket-option differential driver runs under both escript engines.
-module(dream_inet_socket_opts_probe).
-export([main/1, run_home/0, sibling_home/1, tcp_outputv_trace/1, snapshot_retry/0]).

main(_) ->
    tcp_connected(),
    p("tcp_outputv_geometry", fun tcp_outputv_geometry/0),
    udp(),
    tcp_listen(),
    p("classic_original_home", fun run_home/0),
    halt(0).

tcp_connected() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port,
                              [binary, {active, false}, {priority, 3}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    p("tcp_open_priority_raw", fun() -> raw_priority(C) end),
    raw_encoding(C),
    requested_snapshot_shapes("tcp", C),
    %% buffer default (driver default 9216, independent of kernel)
    p("tcp_buffer_default", fun() -> inet:getopts(C, [buffer]) end),
    %% recbuf round-trip: set N, read back kernel-adjusted value + buffer tracking
    p("tcp_set_recbuf", fun() -> inet:setopts(C, [{recbuf, 65536}]) end),
    p("tcp_get_recbuf_buffer", fun() -> inet:getopts(C, [recbuf, buffer]) end),
    p("tcp_set_sndbuf", fun() -> inet:setopts(C, [{sndbuf, 65536}]) end),
    p("tcp_get_sndbuf_buffer", fun() -> inet:getopts(C, [sndbuf, buffer]) end),
    %% explicit buffer set pins it (recbuf no longer bumps it)
    p("tcp_set_buffer", fun() -> inet:setopts(C, [{buffer, 8192}]) end),
    p("tcp_get_buffer", fun() -> inet:getopts(C, [buffer]) end),
    %% priority / tos round-trip (previously dropped)
    p("tcp_set_priority", fun() -> inet:setopts(C, [{priority, 6}]) end),
    p("tcp_get_priority", fun() -> inet:getopts(C, [priority]) end),
    p("tcp_priority_raw", fun() -> raw_priority(C) end),
    p("tcp_set_tos", fun() -> inet:setopts(C, [{tos, 8}]) end),
    p("tcp_get_tos", fun() -> inet:getopts(C, [tos]) end),
    p("tcp_priority_after_tos", fun() -> raw_priority(C) end),
    p("tcp_reject_negative_priority", fun() -> inet:setopts(C, [{priority, -1}]) end),
    p("tcp_priority_after_reject",
      fun() -> {inet:getopts(C, [priority]), raw_priority(C)} end),
    %% accept/reject set: unknown name rejects; valid-but-unmodelled accepts
    p("tcp_set_bogus", fun() -> inet:setopts(C, [{some_bogus_opt, 1}]) end),
    p("tcp_set_reuseaddr", fun() -> inet:setopts(C, [{reuseaddr, true}]) end),
    p("tcp_raw_driver_words", fun() -> raw_driver_words(C) end),
    %% No ordinary output has been accepted on C. Exercise the real private
    %% control byte protocol and duplicate zero-quantity subscriptions.
    p("tcp_prim_close_controls", fun() ->
        Live = {prim_inet:getopts(C, [linger]),
                erlang:port_control(C, 16#03f1a318, [1, 1])},
        Notice = receive {empty_out_q, C} -> unexpected after 0 -> none end,
        ok = gen_tcp:close(C),
        {Live, Notice, prim_inet:getopts(C, [linger]),
         (try erlang:port_control(C, 16#03f1a318, [1])
          catch Class:Reason -> {caught, Class, Reason} end)}
    end),
    p("tcp_empty_closed", fun() -> inet:getopts(C, []) end),
    catch gen_tcp:close(C),
    catch gen_tcp:close(A),
    catch gen_tcp:close(L),
    ok.

tcp_outputv_geometry() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port,
                              [binary, {active, false}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    try
        %% Runtime backing exceeds the heap-binary limit. Keep both an
        %% aligned slice and a byte-sized slice with an original bit offset.
        Backing = binary:copy(<<16#5a>>, 1024),
        Aligned = binary:part(Backing, 7, 300),
        Shifted = <<1:1, Backing/binary, 0:7>>,
        <<_:1, Unaligned:300/binary, _/bitstring>> = Shifted,
        Small = binary:part(Backing, 19, 80),
        %% The first command stays below SMALL_WRITE_VEC; the second crosses
        %% it and includes small leased leaves eligible for driver packing.
        Short = [1, <<2,3>>, Aligned, Unaligned, 4],
        Packed = lists:duplicate(20, [5, Small, <<6>>, <<>>]),
        Expected = iolist_to_binary([Short, Packed]),
        ok = gen_tcp:send(C, Short),
        ok = gen_tcp:send(C, Packed),
        {ok, Received} = gen_tcp:recv(A, byte_size(Expected), 2000),
        {Received =:= Expected, byte_size(Received)}
    after
        gen_tcp:close(C),
        gen_tcp:close(A),
        gen_tcp:close(L)
    end.

%% Test-only entry for the existing private Home RECEIVE association proof.
%% Socket birth and command wrappers remain genuine loaded BEAM operations.
tcp_outputv_trace(Controller) ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port,
                              [binary, {active, false}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    try
        Backing = binary:copy(<<16#5a>>, 1024),
        Aligned = binary:part(Backing, 7, 300),
        Shifted = <<1:1, Backing/binary, 0:7>>,
        <<_:1, Unaligned:300/binary, _/bitstring>> = Shifted,
        Small = binary:part(Backing, 19, 80),
        %% The first command stays below SMALL_WRITE_VEC; the second crosses
        %% it and includes small leased leaves eligible for driver packing.
        Short = [1, <<2,3>>, Aligned, Unaligned, 4],
        Packed = lists:duplicate(20, [5, Small, <<6>>, <<>>]),
        %% Construct inputs before test trace admission pins code publication.
        %% Actual callbacks still begin only after the controller's go signal.
        Controller ! {tcp_outputv_ready, C},
        receive tcp_outputv_go -> ok after 2000 -> error(trace_admission_timeout) end,
        ok = gen_tcp:send(C, Short),
        ok = gen_tcp:send(C, Packed),
        Expected = iolist_to_binary([Short, Packed]),
        {ok, Expected} = gen_tcp:recv(A, byte_size(Expected), 2000),
        Controller ! tcp_outputv_done,
        receive tcp_outputv_stop -> ok after 2000 -> error(trace_observation_timeout) end
    after
        gen_tcp:close(C),
        gen_tcp:close(A),
        gen_tcp:close(L)
    end.

udp() ->
    {ok, U} = gen_udp:open(0, [binary, {active, false}, {priority, 2}]),
    requested_snapshot_shapes("udp", U),
    p("udp_open_priority_raw", fun() -> raw_priority(U) end),
    p("udp_buffer_default", fun() -> inet:getopts(U, [buffer]) end),
    p("udp_set_recbuf", fun() -> inet:setopts(U, [{recbuf, 65536}]) end),
    p("udp_get_recbuf_buffer", fun() -> inet:getopts(U, [recbuf, buffer]) end),
    p("udp_set_sndbuf", fun() -> inet:setopts(U, [{sndbuf, 65536}]) end),
    p("udp_get_sndbuf", fun() -> inet:getopts(U, [sndbuf]) end),
    p("udp_set_priority", fun() -> inet:setopts(U, [{priority, 3}]) end),
    p("udp_get_priority", fun() -> inet:getopts(U, [priority]) end),
    p("udp_priority_raw", fun() -> raw_priority(U) end),
    p("udp_set_tos", fun() -> inet:setopts(U, [{tos, 4}]) end),
    p("udp_get_tos", fun() -> inet:getopts(U, [tos]) end),
    p("udp_priority_after_tos", fun() -> raw_priority(U) end),
    p("udp_reject_negative_priority", fun() -> inet:setopts(U, [{priority, -1}]) end),
    p("udp_priority_after_reject",
      fun() -> {inet:getopts(U, [priority]), raw_priority(U)} end),
    p("udp_raw_caller_tags", fun() -> udp_raw_caller_tags(U) end),
    catch gen_udp:close(U),
    ok.

%% inet_drv frames caller bytes with a uint16 length. The driver accepts an
%% arbitrary external term and ignores bytes after its first decoded term.
%% Invalid external terms suppress the reply without cancelling the datagram.
%% A float, a bignum, a map holding a bit string, and an external fun come back
%% as tags equal to the ones sent; a local fun comes back as a fun that still
%% returns what it closed over.
udp_raw_caller_tags(U) ->
    {ok, Port} = inet:port(U),
    Tag = {udp_tag, self(), [1,2]},
    External = term_to_binary(Tag),
    Direct = erlang:port_command(U, udp_raw_command(Port, External, <<1>>)),
    First = {Direct, udp_raw_reply(U, Tag), udp_raw_payload(U)},
    Trailing = <<External/binary, 255>>,
    Message = {self(), {command, udp_raw_command(Port, Trailing, <<2>>)}},
    Bang = (U ! Message) =:= Message,
    Second = {Bang, udp_raw_reply(U, Tag), udp_raw_payload(U)},
    Empty = erlang:port_command(U, udp_raw_command(Port, <<>>, <<3>>)),
    Third = {Empty, udp_raw_payload(U), udp_raw_no_reply(U)},
    Invalid = erlang:port_command(U, udp_raw_command(Port, <<131,255>>, <<4>>)),
    Fourth = {Invalid, udp_raw_payload(U), udp_raw_no_reply(U)},
    Shapes = [udp_raw_tagged(U, Port, T, <<N>>)
              || {N, T} <- [{5, 1.5}, {6, 1 bsl 70}, {7, #{tag => [1.5, <<7:3>>]}},
                            {8, fun erlang:node/0}]],
    Fun = fun() -> Tag end,
    true = erlang:port_command(U, udp_raw_command(Port, term_to_binary(Fun), <<9>>)),
    Local = receive
                {inet_reply, U, Reply, Echo} when is_function(Echo, 0) ->
                    {Reply, Echo() =:= Tag}
            after 2000 -> reply_timeout
            end,
    LocalFun = {Local, udp_raw_payload(U)},
    {First, Second, Third, Fourth, Shapes, LocalFun, erlang:port_info(U) =/= undefined}.

udp_raw_tagged(U, Port, Tag, Data) ->
    Sent = erlang:port_command(U, udp_raw_command(Port, term_to_binary(Tag), Data)),
    {Sent, udp_raw_reply(U, Tag), udp_raw_payload(U)}.

udp_raw_command(Port, Tag, Data) ->
    [<<(byte_size(Tag)):16>>, Tag, <<1, Port:16, 127,0,0,1, 0:32>>, Data].

udp_raw_reply(U, Tag) ->
    receive {inet_reply, U, Reply, Tag} -> Reply
    after 2000 -> reply_timeout
    end.

udp_raw_payload(U) ->
    case gen_udp:recv(U, 0, 2000) of
        {ok, {_, _, Data}} -> Data;
        Other -> Other
    end.

udp_raw_no_reply(U) ->
    receive {inet_reply, U, _, _} -> unexpected_reply
    after 20 -> none
    end.

tcp_listen() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false},
                                 {recbuf, 65536}, {sndbuf, 65536},
                                 {nodelay, true}, {keepalive, true},
                                 {reuseaddr, true}, {priority, 5}]),
    requested_snapshot_shapes("listen", L),
    %% listen-time kernel opts read back live (previously stale defaults)
    p("listen_kernel_opts",
      fun() -> inet:getopts(L, [recbuf, sndbuf, buffer, nodelay, keepalive,
                                reuseaddr, priority]) end),
    p("listen_priority_raw", fun() -> raw_priority(L) end),
    p("listen_set_recbuf", fun() -> inet:setopts(L, [{recbuf, 131072}]) end),
    p("listen_get_recbuf", fun() -> inet:getopts(L, [recbuf]) end),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port, [binary, {active, false}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    %% accepted socket inherits the listen-time kernel opts
    p("accepted_inherited",
      fun() -> inet:getopts(A, [nodelay, keepalive, reuseaddr, priority]) end),
    p("accepted_priority_raw", fun() -> raw_priority(A) end),
    catch gen_tcp:close(C),
    catch gen_tcp:close(A),
    catch gen_tcp:close(L),
    ok.

%% Exercise encoding before the raw driver's size check. Preserve the exact
%% source-defined exception prefix while omitting the driver script callers.
raw_encoding(S) ->
    case os:type() of
        {unix, linux} ->
            Large = <<0:(65537*8)>>,
            p("raw_binary_query", fun() -> inet:getopts(S, [{raw, 1, 3, <<0:32>>}]) end),
            p("raw_uint_overflow", fun() -> inet:getopts(S, [{raw, 1, 3, (1 bsl 32)+4}]) end),
            p("raw_large_uint", fun() -> inet:getopts(S, [{raw, 1, 3, 65537}]) end),
            p("raw_large_binary", fun() -> inet:getopts(S, [{raw, 1, 3, Large}]) end),
            p("raw_large_uint_tail", fun() -> getopts_frames(S, [{raw, 1, 3, 65537}|bad_tail]) end),
            p("raw_large_binary_tail", fun() -> getopts_frames(S, [{raw, 1, 3, Large}|bad_tail]) end),
            p("raw_invalid_socket_guard", fun() -> getopts_frames(invalid_socket, bad_tail) end);
        _ -> ok
    end.

getopts_frames(S, Options) ->
    try inet:getopts(S, Options)
    catch Class:Reason:Stack ->
        {caught, Class, Reason,
         [Frame || Frame = {Module, _, _, _} <- Stack,
                   Module =:= prim_inet orelse Module =:= inet]}
    end.

%% These accepted raw words bypass the public option guards. Query both
%% their exact driver bytes and the pinned decoder's unknown-enum result.
%% Restore the same saved records before the existing close-control row.
raw_driver_words(S) ->
    Keys = [20,22,23,24,25,26,27,28,35,36,37],
    <<1, Saved/binary>> = raw_control(S, 8, Keys),
    try
        Set = raw_control(S, 7, raw_words([{20,-1}, {27,-1}, {28,5},
                                         {24,-1}, {25,-1}, {23,-1}, {22,-1},
                                         {26,-1}, {35,-1},
                                         {36,-2}, {37,-2}, {33,-1}])),
        Wire = raw_control(S, 8, Keys),
        Decoded = prim_inet:getopts(S, [mode,deliver,packet,active,buffer,
                                       high_watermark,low_watermark,exit_on_close,
                                       send_timeout_close,high_msgq_watermark,low_msgq_watermark]),
        %% A refused field preserves the effects of its accepted prefix.
        Refused = raw_control(S, 7, raw_words([{20,16}, {37,0}, {20,32}])),
        Prefix = raw_control(S, 8, [20]),
        %% inet_set_opts accepts an incomplete ordinary trailing record.
        Tail = raw_control(S, 7, [raw_words([{20,2}]), 1]),
        TailValue = raw_control(S, 8, [20]),
        {Set, Wire, Decoded, Refused, Prefix, Tail, TailValue}
    after
        raw_control(S, 7, Saved)
    end.

%% Query the same real descriptors through both the selected API and original
%% driver's byte control. Supplied raw bytes intentionally resemble option IDs;
%% they are raw input, never subsequent named requests. No host read may move
%% after the raw SO_ERROR request merely because its reply comes first.
requested_snapshot_shapes(Tag, S) ->
    All = [recbuf,sndbuf,nodelay,keepalive,reuseaddr,linger,tos,priority,
           reuseport,broadcast,dontroute,ttl,recvtos,recvttl,keepidle,keepintvl,
           keepcnt,ipv6_v6only,recvtclass,tclass,multicast_ttl,
           multicast_loop],
    %% The shared IPv4/IPv6 multicast_if getter returns uninitialized bytes
    %% in pinned OTP29 inet_drv (documented upstream-issues multicast-if-read).
    %% Never freeze those bytes. Qualify its real descriptor through raw below.
    Ids = [7,6,10,1,0,3,9,8,17,4,2,46,43,47,52,53,51,16,44,41,12,13],
    p(Tag ++ "_requested_shapes", fun() ->
        {inet:getopts(S, []), inet:getopts(S, [active,mode,packet]),
         inet:getopts(S, [recbuf,mode,recbuf]), inet:getopts(S, All)}
    end),
    p(Tag ++ "_raw_requested_shapes", fun() ->
        {raw_control(S, 8, []), raw_control(S, 8, [22,24,23]),
         raw_control(S, 8, [7,24,7]), raw_control(S, 8, Ids)}
    end),
    case os:type() of
        {unix, linux} ->
            Error = <<34, 1:32, 4:32, 0, 4:32>>,
            Supplied = <<34, 1:32, 4:32, 1, 4:32, 0,10,7,11>>,
            p(Tag ++ "_raw_mixed_queries", fun() ->
                {inet:getopts(S, [{raw,0,32,4}]),
                 raw_control(S, 8, [<<34, 0:32, 32:32, 0, 4:32>>]),
                 raw_control(S, 8, [Error,7]),
                 raw_control(S, 8, [Supplied,6]),
                 raw_control(S, 8, [Error,255,7]),
                 raw_control(S, 8, [7,34,0])}
            end);
        _ -> ok
    end.

raw_words(Options) ->
    [<<Id:8, Value:32/signed-big>> || {Id,Value} <- Options].

raw_control(S, Operation, Data) ->
    iolist_to_binary(erlang:port_control(S, 16#03f1a300 + Operation, Data)).

raw_priority(S) ->
    case os:type() of
        {unix, linux} -> inet:getopts(S, [{raw, 1, 12, 4}]);
        _ -> not_linux
    end.

p(Tag, F) ->
    R = try F() catch C:E -> {caught, C, E} end,
    io:format("~s|~0p~n", [Tag, R]).

%% The scheduler-side consumer pins this caller to home zero and uses the
%% explicit scheduler option below for the sibling. The differential executes
%% these same committed bytes and compares only identity-free output.
run_home() ->
    %% The accepted hint belongs to the original Port, independently of the
    %% caller Home or whether a synchronous callback can run immediately.
    lists:foreach(fun(Hint) ->
        HintPort = erlang:open_port({spawn, "ram_file_drv"},
                                   [binary, {parallelism, Hint}]),
        {parallelism, Hint} = erlang:port_info(HintPort, parallelism),
        true = erlang:port_close(HintPort)
    end, [false, true]),
    {true, 2244} = tcp_outputv_geometry(),
    {ok, Socket} = gen_udp:open(0, [binary, {active, false}]),
    {ok, Receiver} = gen_udp:open(0, [binary, {active, false}]),
    {ok, ReceiverPort} = inet:port(Receiver),
    {ok, ExitSocket} = gen_udp:open(0, [binary, {active, false}]),
    true = is_port(Socket),
    true = is_port(ExitSocket),
    Ref = erlang:monitor(port, ExitSocket),
    Request = erts_internal:spawn_request(?MODULE, sibling_home, [self()],
                                        [monitor, {scheduler, 2}]),
    Child = receive
        {spawn_reply, Request, ok, Pid} -> Pid
    after 5000 -> erlang:error(no_home_spawn_reply)
    end,
    ok = gen_udp:controlling_process(ExitSocket, Child),
    Child ! {ports, Socket, ExitSocket, ReceiverPort},
    receive
        {checked, Child, true} -> ok
    after 5000 -> erlang:error(no_home_callback_reply)
    end,
    {ok, {{127,0,0,1}, _, <<1>>}} = gen_udp:recv(Receiver, 1, 2000),
    receive
        {'DOWN', Request, process, Child, normal} -> ok
    after 5000 -> erlang:error(no_home_child_down)
    end,
    receive
        {'DOWN', Ref, port, ExitSocket, normal} -> ok
    after 5000 -> erlang:error(no_home_port_down)
    end,
    {undefined, undefined} = {erlang:port_info(Socket), erlang:port_info(ExitSocket)},
    ok = gen_udp:close(Receiver),
    original_home_retired.

sibling_home(Parent) ->
    receive {ports, Socket, ExitSocket, ReceiverPort} ->
        %% The caller may be on a sibling while the Port stays on its Home.
        true = erlang:register(dream_original_home_port, Socket),
        Socket = erlang:whereis(dream_original_home_port),
        {registered_name, dream_original_home_port} =
            erlang:port_info(Socket, registered_name),
        true = erlang:unregister(dream_original_home_port),
        undefined = erlang:whereis(dream_original_home_port),
        {ok, [{active, false}]} = prim_inet:getopts(Socket, [active]),
        ok = gen_udp:send(Socket, {127,0,0,1}, ReceiverPort, <<1>>),
        ActiveRef = erlang:monitor(port, Socket),
        true = erlang:demonitor(ActiveRef, [info]),
        false = erlang:demonitor(ActiveRef, [info]),
        ClosedRef = erlang:monitor(port, Socket),
        true = erlang:port_close(Socket),
        %% The target's DOWN may have crossed before this call. Its info
        %% value is intentionally not used as a scheduling oracle. Flush
        %% must finish behind accepted DOWNs on the original Home FIFO.
        WasActive = erlang:demonitor(ClosedRef, [flush, info]),
        true = is_boolean(WasActive),
        false = erlang:demonitor(ClosedRef, [info]),
        receive
            {'DOWN', ClosedRef, port, _, _} -> erlang:error(unflushed_home_down)
        after 0 -> ok
        end,
        {connected, Self} = erlang:port_info(ExitSocket, connected),
        Self = self(),
        true = erlang:port_connect(ExitSocket, Self),
        ExitSocket ! {Self, {connect, Self}},
        receive
            {ExitSocket, connected} -> ok
        after 5000 -> erlang:error(no_home_connected_ack)
        end,
        {connected, Self} = erlang:port_info(ExitSocket, connected),
        Parent ! {checked, self(), true}
    after 5000 -> erlang:error(no_home_ports)
    end.

%% Private scheduler component-provider test; main/1 never calls this alias.
%% The test directly retries the same selected Query after one refusal.
snapshot_retry() ->
    {ok, U} = dream_inet_snapshot_native:open(0,
        [binary, {active, false}, {reuseaddr, false}]),
    {ok, [{reuseaddr, false}, {mode, binary}, {reuseaddr, false}]} =
        dream_inet_snapshot_native:getopts(U, [reuseaddr, mode, reuseaddr]),
    snapshot_retained.
