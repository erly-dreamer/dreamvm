-module(dream_socket_sockaddr_ctype_probe).
-export([main/1]).

main(_) ->
    p("ctype_normal", fun ctype_normal/0),
    p("ctype_accepted", fun ctype_accepted/0),
    p("ctype_fromfd_dup", fun ctype_fromfd_dup/0),
    p("ctype_fromfd_nodup", fun ctype_fromfd_nodup/0),
    p("ctype_after_close", fun ctype_after_close/0),
    p("bind_no_family", fun bind_no_family/0),
    p("bind_family_only", fun bind_family_only/0),
    p("bind_no_addr", fun bind_no_addr/0),
    p("bind_inet_extra_key", fun bind_inet_extra_key/0),
    p("bind_inet_two_extra_keys", fun bind_inet_two_extra_keys/0),
    p("bind_inet_flowinfo", fun bind_inet_flowinfo/0),
    p("bind_inet6_legal_keys", fun bind_inet6_legal_keys/0),
    p("bind_inet6_extra_key", fun bind_inet6_extra_key/0),
    p("bind_local_extra_key", fun bind_local_extra_key/0),
    p("bind_native_extra_key", fun bind_native_extra_key/0),
    p("bind_unspec_extra_key", fun bind_unspec_extra_key/0),
    p("bind_unknown_family", fun bind_unknown_family/0),
    p("bind_keys_beat_bad_addr", fun bind_keys_beat_bad_addr/0),
    p("bind_tuple", fun bind_tuple/0),
    p("bind_binary", fun bind_binary/0),
    p("connect_not_a_map", fun connect_not_a_map/0),
    p("connect_atom", fun connect_atom/0),
    p("connect_no_family", fun connect_no_family/0),
    p("connect_extra_key", fun connect_extra_key/0),
    p("sendto_not_a_map", fun sendto_not_a_map/0),
    p("sendto_no_family", fun sendto_no_family/0),
    p("sendto_extra_key", fun sendto_extra_key/0),
    p("sendto_unknown_family", fun sendto_unknown_family/0),
    p("sendto_bad_addr", fun sendto_bad_addr/0),
    p("sendto_udp_delivery", fun() -> sendto_delivery(inet) end),
    p("sendto_native_delivery", fun sendto_native_delivery/0),
    p("sendmsg_no_family", fun sendmsg_no_family/0),
    p("sendmsg_extra_key", fun sendmsg_extra_key/0),
    p("sendmsg_local_extra_key", fun sendmsg_local_extra_key/0),
    p("sendmsg_unknown_family", fun sendmsg_unknown_family/0),
    p("sendmsg_bad_addr", fun sendmsg_bad_addr/0),
    p("sendmsg_not_a_map", fun sendmsg_not_a_map/0),
    p("sendmsg_udp_delivery", fun() -> sendmsg_delivery([]) end),
    p("sendmsg_control_delivery", fun() ->
        sendmsg_delivery([#{level => ip, type => tos,
                           data => [<<40:32/native-signed>>, []]}])
    end),
    p("sendmsg_rights_delivery", fun sendmsg_rights_delivery/0),
    p("sendmmsg_no_family", fun sendmmsg_no_family/0),
    p("sendmmsg_extra_key", fun sendmmsg_extra_key/0),
    halt(0).

%% DREAM orders map keys by term and OTP by atom-table index, so a printed map
%% is not a stable oracle. Rewrite every map as a sorted key/value list, which
%% keeps every value and every key while dropping only the order.
canon(M) when is_map(M) ->
    {'#map', [{K, canon(V)} || {K, V} <- lists:sort(maps:to_list(M))]};
canon(L) when is_list(L) -> [canon(E) || E <- L];
canon(T) when is_tuple(T) -> list_to_tuple([canon(E) || E <- tuple_to_list(T)]);
canon(X) -> X.

udp() -> {ok, S} = socket:open(inet, dgram, udp), S.

bind(Addr) ->
    S = udp(),
    R = socket:bind(S, Addr),
    socket:close(S),
    canon(R).

bind6(Addr) ->
    {ok, S} = socket:open(inet6, dgram, udp),
    R = socket:bind(S, Addr),
    socket:close(S),
    canon(R).

connect(Addr) ->
    {ok, S} = socket:open(inet, stream, tcp),
    R = socket:connect(S, Addr, 500),
    socket:close(S),
    canon(R).

sendto(Addr) ->
    S = udp(),
    R = socket:sendto(S, <<"x">>, Addr),
    socket:close(S),
    canon(R).

sendmsg(Addr) ->
    S = udp(),
    R = socket:sendmsg(S, #{addr => Addr, iov => [<<"x">>]}, 1000),
    socket:close(S),
    canon(R).

sendmmsg(Addr) ->
    S = udp(),
    R = socket:sendmmsg(S, [#{addr => Addr, iov => [<<"x">>]}], [], 1000),
    socket:close(S),
    canon(R).

%% --- ctype -----------------------------------------------------------------

ctype_normal() ->
    S = udp(),
    #{ctype := C} = socket:info(S),
    socket:close(S),
    C.

ctype_accepted() ->
    {ok, L} = socket:open(inet, stream, tcp),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(L),
    {ok, #{port := Port}} = socket:sockname(L),
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:connect(C, #{family => inet, addr => loopback, port => Port}),
    {ok, A} = socket:accept(L, 2000),
    #{ctype := Ctype} = socket:info(A),
    socket:close(A), socket:close(C), socket:close(L),
    Ctype.

%% The descriptor number differs between engines, so report whether `ctype`
%% names the *original* descriptor rather than the number itself.
ctype_fromfd_dup() ->
    S = udp(),
    {ok, FD} = socket:getopt(S, {otp, fd}),
    {ok, S2} = socket:open(FD, #{}),
    #{ctype := C} = socket:info(S2),
    socket:close(S2), socket:close(S),
    case C of
        {fromfd, FD} -> {fromfd, original_descriptor};
        Other -> Other
    end.

ctype_fromfd_nodup() ->
    S = udp(),
    {ok, FD} = socket:getopt(S, {otp, fd}),
    {ok, S2} = socket:open(FD, #{dup => false}),
    #{ctype := C} = socket:info(S2),
    {ok, FD} = socket:getopt(S2, {otp, fd}),
    {ok, S3} = socket:open(FD, #{dup => false}),
    ok = socket:close(S3),
    {ok, _} = socket:sockname(S),
    ok = socket:close(S),
    Endpoint = socket:sockname(S2),
    Receive = socket:recv(S2, 1, 0),
    ok = socket:close(S2),
    {C, original_survives_close, Endpoint, Receive}.

ctype_after_close() ->
    S = udp(),
    {ok, FD} = socket:getopt(S, {otp, fd}),
    {ok, S2} = socket:open(FD, #{}),
    ok = socket:close(S2),
    #{ctype := C} = socket:info(S2),
    socket:close(S),
    case C of
        {fromfd, FD} -> {fromfd, original_descriptor};
        Other -> Other
    end.

%% --- address validation ----------------------------------------------------

bind_no_family() -> bind(#{addr => loopback, port => 0}).
bind_family_only() -> bind(#{family => inet}).

bind_no_addr() ->
    S = udp(),
    R = socket:bind(S, #{family => inet, port => 0}),
    N = case socket:sockname(S) of
            {ok, #{addr := A}} -> A;
            Other -> canon(Other)
        end,
    socket:close(S),
    {canon(R), N}.

bind_inet_extra_key() ->
    bind(#{family => inet, addr => loopback, port => 0, bogus => 1}).
bind_inet_two_extra_keys() ->
    bind(#{family => inet, addr => loopback, aaa => 1, zzz => 2}).
bind_inet_flowinfo() ->
    bind(#{family => inet, addr => loopback, port => 0, flowinfo => 0}).
bind_inet6_legal_keys() ->
    bind6(#{family => inet6, addr => loopback, port => 0, flowinfo => 0, scope_id => 0}).
bind_inet6_extra_key() ->
    bind6(#{family => inet6, addr => loopback, port => 0, path => <<"x">>}).

bind_local_extra_key() ->
    {ok, S} = socket:open(local, dgram, default),
    R = socket:bind(S, #{family => local, path => <<"/tmp/dream-sockaddr-probe">>, port => 1}),
    socket:close(S),
    canon(R).

bind_native_extra_key() -> bind(#{family => 2, addr => <<>>, port => 1}).
bind_unspec_extra_key() -> bind(#{family => unspec, addr => <<>>, port => 1}).
bind_unknown_family() -> bind(#{family => wibble, addr => loopback}).
bind_keys_beat_bad_addr() -> bind(#{family => inet, addr => not_an_addr, bogus => 1}).
bind_tuple() -> bind({1, 2, 3}).
bind_binary() -> bind(<<"x">>).

connect_not_a_map() -> connect({1, 2, 3}).
connect_atom() -> connect(notamap).
connect_no_family() -> connect(#{addr => loopback, port => 9}).
connect_extra_key() -> connect(#{family => inet, addr => loopback, port => 1, bogus => 1}).

sendto_not_a_map() -> sendto({1, 2, 3}).
sendto_no_family() -> sendto(#{addr => loopback, port => 9}).
sendto_extra_key() -> sendto(#{family => inet, addr => loopback, port => 9, bogus => 1}).
sendto_unknown_family() -> sendto(#{family => wibble, addr => loopback}).
sendto_bad_addr() -> sendto(#{family => inet, addr => not_an_addr, port => 9}).

sendto_native_delivery() ->
    case os:type() of
        {unix, linux} -> sendto_delivery(native);
        _ -> {skip, non_linux}
    end.

sendto_delivery(Family) ->
    {ok, Receiver} = gen_udp:open(
        0, [binary, {active, false}, {ip, {127,0,0,1}}]),
    try
        {ok, {_, Port}} = inet:sockname(Receiver),
        Sender = udp(),
        try
            ok = socket:bind(Sender, #{family => inet, addr => loopback, port => 0}),
            {ok, #{port := SenderPort}} = socket:sockname(Sender),
            Address = case Family of
                inet -> #{family => inet, addr => loopback, port => Port};
                native -> #{family => 2,
                            addr => [<<Port:16/big>>, <<127,0,0,1>>, <<0:64>>]}
            end,
            Sent = socket:sendto(Sender, [<<1,2>>, [3], <<4>>], Address, [], 1000),
            Receipt = gen_udp:recv(Receiver, 0, 2000),
            {Sent, Receipt =:= {ok, {{127,0,0,1}, SenderPort, <<1,2,3,4>>}}}
        after
            socket:close(Sender)
        end
    after
        gen_udp:close(Receiver)
    end.

sendmsg_no_family() -> sendmsg(#{addr => loopback, port => 9}).
sendmsg_extra_key() -> sendmsg(#{family => inet, addr => loopback, port => 9, bogus => 1}).
sendmsg_local_extra_key() -> sendmsg(#{family => local, path => <<"/tmp/nope">>, port => 1}).
sendmsg_unknown_family() -> sendmsg(#{family => wibble, addr => loopback}).
sendmsg_bad_addr() -> sendmsg(#{family => inet, addr => not_an_addr, port => 9}).
sendmsg_not_a_map() -> sendmsg({1, 2, 3}).

sendmsg_rights_delivery() ->
    case os:type() of
        {unix, linux} -> sendmsg_rights_linux();
        _ -> {skip, non_linux}
    end.

sendmsg_rights_linux() ->
    {ok, Receiver} = socket:open(local, dgram, default),
    try
        Address = #{family => local, path => <<0,"dream-scm-rights-probe">>},
        ok = socket:bind(Receiver, Address),
        {ok, Sender} = socket:open(local, dgram, default),
        try
            Original = udp(),
            try
                ok = socket:bind(Original, #{family => inet, addr => loopback, port => 0}),
                {ok, Endpoint} = socket:sockname(Original),
                {ok, FD} = socket:getopt(Original, {otp, fd}),
                ok = socket:sendmsg(Sender, #{addr => Address, iov => [<<"rights">>],
                    ctrl => [#{level => 1, type => 1, data => <<FD:32/native-signed>>}]}, [], 1000),
                {ok, #{iov := [<<"rights">>], ctrl := Controls}} =
                    socket:recvmsg(Receiver, 16, 64, [], 1000),
                [#{level := socket, type := rights,
                   data := <<ReceivedFD:32/native-signed>>}] = Controls,
                {ok, Transferred} = socket:open(ReceivedFD, #{dup => false}),
                Result = try
                    {ok, Endpoint} = socket:sockname(Transferred),
                    {ok, Peer} = gen_udp:open(0, [binary, {active, false}, {ip, {127,0,0,1}}]),
                    try
                        {ok, {{127,0,0,1}, Port}} = inet:sockname(Peer),
                        ok = socket:sendto(Transferred, <<"live">>,
                            #{family => inet, addr => loopback, port => Port}, [], 1000),
                        {ok, {{127,0,0,1}, SourcePort, <<"live">>}} = gen_udp:recv(Peer, 0, 1000),
                        #{port := SourcePort} = Endpoint,
                        {ok, true}
                    after gen_udp:close(Peer) end
                after socket:close(Transferred) end,
                {ok, Endpoint} = socket:sockname(Original),
                Result
            after socket:close(Original) end
        after socket:close(Sender) end
    after socket:close(Receiver) end.

sendmsg_delivery(Controls) ->
    {ok, Receiver} = gen_udp:open(
        0, [binary, {active, false}, {ip, {127,0,0,1}}, {recvtos, true}]),
    try
        {ok, {_, Port}} = inet:sockname(Receiver),
        Sender = udp(),
        try
            ok = socket:bind(Sender, #{family => inet, addr => loopback, port => 0}),
            {ok, #{port := SenderPort}} = socket:sockname(Sender),
            Message = #{addr => #{family => inet, addr => loopback, port => Port},
                        iov => [<<5,6>>, <<7,8>>], ctrl => Controls},
            Sent = socket:sendmsg(Sender, Message, [], 1000),
            Receipt = case gen_udp:recv(Receiver, 0, 2000) of
                {ok, {{127,0,0,1}, SenderPort, Ancillary, <<5,6,7,8>>}} ->
                    ExpectedTos = case Controls of [] -> 0; _ -> 40 end,
                    lists:member({tos, ExpectedTos}, Ancillary);
                _ -> false
            end,
            {Sent, Receipt}
        after
            socket:close(Sender)
        end
    after
        gen_udp:close(Receiver)
    end.

sendmmsg_no_family() -> sendmmsg(#{addr => loopback, port => 9}).
sendmmsg_extra_key() -> sendmmsg(#{family => inet, addr => loopback, port => 9, bogus => 1}).

p(Tag, Fun) ->
    Result = try Fun() catch Class:Reason -> {caught, Class, canon(Reason)} end,
    io:format("~s|~0p~n", [Tag, Result]).
