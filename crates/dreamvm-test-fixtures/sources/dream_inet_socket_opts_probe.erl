%% The same socket-option differential driver runs under both escript engines.
-module(dream_inet_socket_opts_probe).
-export([main/1]).

main(_) ->
    tcp_connected(),
    udp(),
    tcp_listen(),
    halt(0).

tcp_connected() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, Port} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, Port,
                              [binary, {active, false}, {priority, 3}], 2000),
    {ok, A} = gen_tcp:accept(L, 2000),
    p("tcp_open_priority_raw", fun() -> raw_priority(C) end),
    raw_encoding(C),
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
    catch gen_tcp:close(C),
    catch gen_tcp:close(A),
    catch gen_tcp:close(L),
    ok.

udp() ->
    {ok, U} = gen_udp:open(0, [binary, {active, false}, {priority, 2}]),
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
    {First, Second, Third, Fourth, erlang:port_info(U) =/= undefined}.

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

raw_priority(S) ->
    case os:type() of
        {unix, linux} -> inet:getopts(S, [{raw, 1, 12, 4}]);
        _ -> not_linux
    end.

p(Tag, F) ->
    R = try F() catch C:E -> {caught, C, E} end,
    io:format("~s|~0p~n", [Tag, R]).
