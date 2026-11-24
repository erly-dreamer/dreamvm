-module(dream_socket_option_table_probe).
-export([main/1]).

main(_) ->
    p("socket_bools", fun socket_bools/0),
    p("socket_ints", fun socket_ints/0),
    p("socket_debug_is_an_integer", fun socket_debug_is_an_integer/0),
    p("socket_peek_off_is_served", fun socket_peek_off_is_served/0),
    p("socket_bindtodevice", fun socket_bindtodevice/0),
    p("ip_bools", fun ip_bools/0),
    p("ip_ints", fun ip_ints/0),
    p("ip_mtu_is_read_only", fun ip_mtu_is_read_only/0),
    p("tcp_opts", fun tcp_opts/0),
    p("tcp_congestion", fun tcp_congestion/0),
    p("udp_cork", fun udp_cork/0),
    p("bool_rejects", fun bool_rejects/0),
    p("int_rejects", fun int_rejects/0),
    p("uint_rejects", fun uint_rejects/0),
    p("str_rejects", fun str_rejects/0),
    p("migrated_bools", fun migrated_bools/0),
    p("migrated_ints", fun migrated_ints/0),
    p("unknown_names", fun unknown_names/0),
    p("native_roundtrips", fun native_roundtrips/0),
    p("native_numeric_route", fun native_numeric_route/0),
    p("native_rejects", fun native_rejects/0),
    halt(0).

udp() -> {ok, S} = socket:open(inet, dgram, udp), S.
udp6() -> {ok, S} = socket:open(inet6, dgram, udp), S.
tcp() -> {ok, S} = socket:open(inet, stream, tcp), S.

roundtrip(S, Opt, Val) ->
    {Opt, socket:setopt(S, Opt, Val), socket:getopt(S, Opt)}.

%% --- round-trips, one per codec ---------------------------------------------

socket_bools() ->
    S = udp(),
    R = [roundtrip(S, {socket, O}, true)
         || O <- [dontroute, oobinline, passcred, timestamp, timestampns]],
    socket:close(S),
    R.

socket_ints() ->
    S = udp(),
    R = [roundtrip(S, {socket, O}, V)
         || {O, V} <- [{priority, 3}, {rcvlowat, 2}, {sndlowat, 1}]],
    socket:close(S),
    R.

%% `SO_DEBUG` is `esock_setopt_int_opt` in OTP's table, not `bool_opt`.
socket_debug_is_an_integer() ->
    S = udp(),
    R = {socket:getopt(S, {socket, debug}),
         socket:setopt(S, {socket, debug}, 1),
         socket:setopt(S, {socket, debug}, true)},
    socket:close(S),
    R.

socket_peek_off_is_served() ->
    S = udp(),
    R = {roundtrip(S, {socket, peek_off}, 1),
         socket:is_supported(options, {socket, peek_off})},
    socket:close(S),
    R.

%% Charlist only: a binary value has no stable answer on the pinned OTP.
socket_bindtodevice() ->
    S = udp(),
    R = {socket:getopt(S, {socket, bindtodevice}),
         socket:setopt(S, {socket, bindtodevice}, "lo"),
         socket:setopt(S, {socket, bindtodevice}, "lo")},
    socket:close(S),
    R.

ip_bools() ->
    S = udp(),
    R = [roundtrip(S, {ip, O}, true)
         || O <- [freebind, hdrincl, multicast_all, multicast_loop, nodefrag,
                  recverr, transparent]],
    socket:close(S),
    R.

ip_ints() ->
    S = udp(),
    R = [roundtrip(S, {ip, O}, V)
         || {O, V} <- [{minttl, 4}, {multicast_ttl, 3}, {router_alert, 0}, {ttl, 7}]],
    socket:close(S),
    R.

ip_mtu_is_read_only() ->
    S = udp(),
    R = {socket:setopt(S, {ip, mtu}, 1500), socket:getopt(S, {ip, mtu})},
    socket:close(S),
    R.

tcp_opts() ->
    S = tcp(),
    R = [roundtrip(S, {tcp, O}, V)
         || {O, V} <- [{cork, true}, {keepcnt, 5}, {keepidle, 60},
                       {keepintvl, 10}, {maxseg, 1000}, {user_timeout, 3000}]],
    socket:close(S),
    R.

tcp_congestion() ->
    S = tcp(),
    R = {socket:getopt(S, {tcp, congestion}),
         socket:setopt(S, {tcp, congestion}, "reno"),
         socket:getopt(S, {tcp, congestion})},
    socket:close(S),
    R.

udp_cork() ->
    S = udp(),
    R = roundtrip(S, {udp, cork}, true),
    socket:close(S),
    R.

%% --- rejections, which are where the codecs differ ---------------------------

bool_rejects() ->
    S = udp(),
    R = [socket:setopt(S, {socket, dontroute}, V)
         || V <- [1, 0, yes, <<"true">>, "true"]],
    socket:close(S),
    R.

int_rejects() ->
    S = udp(),
    R = [socket:setopt(S, {socket, priority}, V)
         || V <- [true, <<1>>, "x", 1 bsl 40]],
    socket:close(S),
    R.

uint_rejects() ->
    S = tcp(),
    R = [socket:setopt(S, {tcp, user_timeout}, V) || V <- [-1, true, 1 bsl 40]],
    socket:close(S),
    R.

str_rejects() ->
    S = udp(),
    R = [socket:setopt(S, {socket, bindtodevice}, V) || V <- [1, true, [1 | 2]]],
    socket:close(S),
    R.

%% --- the options that moved into the table keep their old answers ------------

migrated_bools() ->
    S = udp(),
    A = [roundtrip(S, {socket, O}, true) || O <- [reuseaddr, keepalive, broadcast]],
    B = [roundtrip(S, {ip, O}, true)
         || O <- [pktinfo, recvopts, recvorigdstaddr, recvtos, recvttl, retopts]],
    socket:close(S),
    S6 = udp6(),
    C = [roundtrip(S6, {ipv6, O}, true)
         || O <- [v6only, authhdr, dstopts, hopopts, recverr, rthdr, recvtclass,
                  recvhoplimit, recvpktinfo, flowinfo, multicast_loop]],
    socket:close(S6),
    T = tcp(),
    D = roundtrip(T, {tcp, nodelay}, true),
    E = socket:getopt(T, {socket, acceptconn}),
    socket:close(T),
    {A, B, C, D, E}.

migrated_ints() ->
    S = udp(),
    %% Linux doubles a requested SO_RCVBUF/SO_SNDBUF, so assert the direction
    %% rather than the value; both engines issue the same syscall.
    A = [begin
             Set = socket:setopt(S, {socket, O}, V),
             {ok, G} = socket:getopt(S, {socket, O}),
             {O, Set, G >= V}
         end || {O, V} <- [{rcvbuf, 8192}, {sndbuf, 8192}]],
    socket:close(S),
    S6 = udp6(),
    B = [roundtrip(S6, {ipv6, O}, V)
         || {O, V} <- [{tclass, 8}, {multicast_if, 0}, {router_alert, 0}]],
    socket:close(S6),
    {A, B}.

unknown_names() ->
    S = udp(),
    R = [{socket:setopt(S, O, 1), socket:getopt(S, O)}
         || O <- [{socket, dream_bogus}, {udp, dream_bogus}, {dream_level, x}]],
    socket:close(S),
    R.

native_roundtrips() ->
    S = udp(),
    Opt = {socket, reuseaddr},
    A = socket:setopt_native(S, Opt, 1),
    B = socket:getopt_native(S, Opt, integer),
    C = socket:setopt_native(S, Opt, false),
    D = socket:getopt_native(S, Opt, boolean),
    Value = <<1:32/native-signed>>,
    E = socket:setopt_native(S, Opt, Value),
    F = native_binary_result(socket:getopt_native(S, Opt, 4), Value),
    G = native_binary_result(socket:getopt_native(S, Opt, <<255:64>>), Value),
    H = socket:setopt_native(S, Opt,
                            [binary:part(Value, 0, 2),
                             [binary:part(Value, 2, 1) | binary:part(Value, 3, 1)]]),
    I = socket:getopt_native(S, Opt, integer),
    socket:close(S),
    {A, B, C, D, E, F, G, H, I}.

native_binary_result({ok, Binary}, Expected) -> {ok, Binary =:= Expected};
native_binary_result(Other, _) -> Other.

native_numeric_route() ->
    case os:type() of
        {unix, linux} ->
            %% Linux SOL_SOCKET and SO_REUSEADDR from asm-generic/socket.h.
            S = udp(),
            A = socket:setopt_native(S, {socket, reuseaddr}, true),
            B = socket:getopt_native(S, {1, 2}, integer),
            socket:close(S),
            {A, B};
        _ -> {skip, unsupported_platform}
    end.

native_rejects() ->
    S = udp(),
    Opt = {socket, reuseaddr},
    A = socket:setopt_native(S, Opt, #{}),
    B = socket:getopt_native(S, Opt, bogus),
    C = socket:getopt_native(S, Opt, []),
    socket:close(S),
    {A, B, C}.

p(Tag, Fun) ->
    Result = try Fun() catch Class:Reason -> {caught, Class, Reason} end,
    io:format("~s|~0p~n", [Tag, Result]).
