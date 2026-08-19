//! Differential coverage for the modern socket's structured `{ip, _}` options.
//!
//! Ten IPv4 options carry a value with more shape than a boolean, an integer,
//! or a string, so OTP gives each its own handler rather than a row in
//! `optLevelIP`: `add_membership`, `add_source_membership`, `block_source`,
//! `drop_membership`, `drop_source_membership`, `msfilter`, `mtu_discover`,
//! `multicast_if`, `pktoptions`, and `unblock_source`
//! (`erts/emulator/nifs/common/prim_socket_nif.c`). This locks the decoders
//! DREAM answers them with.
//!
//! The decoders are where the shapes differ, so the rejections matter as much
//! as the round-trips. A membership map that is missing a key, carries an
//! address that does not decode, or is not a map at all is
//! `{invalid, {socket_option, _, _}}` *before* any syscall, while a
//! well-formed request the kernel refuses reports its errno -- and the two are
//! easy to confuse from the outside. `esock_decode_in_addr` takes the atoms
//! `any`, `loopback`, and `broadcast` as well as a 4-tuple, which is why
//! `#{interface => any}` is a valid membership and `broadcast` reaches
//! `setsockopt(2)` and fails there rather than failing to decode.
//!
//! Four of the ten are set-only in OTP's table and one is read-only, and a
//! missing accessor is `{invalid, {socket_option, Opt}}` -- carrying no value,
//! unlike a rejected one -- so both directions are probed for every option.
//!
//! `mtu_discover` takes a known atom *or* any integer at both `ip` and `ipv6`
//! (`decode_ip_pmtudisc`, `decode_ipv6_pmtudisc`), and reads back as an atom
//! only for the modes the runtime names, which is why
//! `IP_PMTUDISC_INTERFACE` written as `4` reads back as `4`. The IPv6 level is
//! probed alongside the IPv4 one because both go through the same decoder
//! here.
//!
//! `msfilter` needs a socket that has already joined the group, otherwise the
//! kernel refuses every filter with `EINVAL`; both the joined and the unjoined
//! shapes are probed, because the unjoined one is what a caller hits first.
//!
//! `pktoptions` is `SOCK_STREAM`-only -- a datagram socket answers
//! `ENOPROTOOPT` -- and reports the ancillary data the socket's `ip` receive
//! options asked for. Its control messages render their level as the raw
//! number rather than the atom `ip`, because `esock_getopt_pktoptions` encodes
//! through `esock_encode_level`, which names only `SOL_SOCKET`, and the result
//! is not passed through `prim_socket:decode_control_messages/1` the way a
//! `recvmsg` result is.
//!
//! Maps are canonicalised before printing: DREAM orders map keys by term and
//! OTP by atom index, so the raw `~p` text differs on key order alone. `canon`
//! sorts every map into a tagged key/value list so the comparison measures the
//! values.

mod support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript, tempdir,
};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell +S 2
main(_) ->
    p("is_supported", fun is_supported/0),
    p("mtu_discover", fun mtu_discover/0),
    p("mtu_discover_v6", fun mtu_discover_v6/0),
    p("multicast_if", fun multicast_if/0),
    p("membership", fun membership/0),
    p("membership_rejects", fun membership_rejects/0),
    p("membership_on_stream", fun membership_on_stream/0),
    p("source_filters", fun source_filters/0),
    p("source_filter_rejects", fun source_filter_rejects/0),
    p("msfilter_unjoined", fun msfilter_unjoined/0),
    p("msfilter_joined", fun msfilter_joined/0),
    p("msfilter_rejects", fun msfilter_rejects/0),
    p("set_only_getters", fun set_only_getters/0),
    p("pktoptions_datagram", fun pktoptions_datagram/0),
    p("pktoptions_quiet", fun pktoptions_quiet/0),
    p("pktoptions_ancillary", fun pktoptions_ancillary/0),
    p("pktoptions_is_read_only", fun pktoptions_is_read_only/0),
    halt(0).

udp() -> {ok, S} = socket:open(inet, dgram, udp), S.
udp6() -> {ok, S} = socket:open(inet6, dgram, udp), S.
tcp() -> {ok, S} = socket:open(inet, stream, tcp), S.

group() -> {224,0,0,251}.
source_group() -> {232,0,0,1}.

roundtrip(S, Opt, Val) ->
    {Val, socket:setopt(S, Opt, Val), socket:getopt(S, Opt)}.

canon(M) when is_map(M) ->
    {'#map', [{K, canon(V)} || {K, V} <- lists:sort(maps:to_list(M))]};
canon(L) when is_list(L) -> [canon(E) || E <- L];
canon(T) when is_tuple(T) -> list_to_tuple([canon(E) || E <- tuple_to_list(T)]);
canon(X) -> X.

%% --- capability -------------------------------------------------------------

%% Every one of the ten is advertised by the pinned OTP, so a host that serves
%% them must say so; the sorted whole-level list catches an over-claim as well
%% as a gap.
is_supported() ->
    Ten = [add_membership, add_source_membership, block_source, drop_membership,
           drop_source_membership, msfilter, mtu_discover, multicast_if,
           pktoptions, unblock_source],
    {[{O, socket:is_supported(options, {ip, O})} || O <- Ten],
     lists:sort([N || {{ip, N}, true} <- socket:supports(options)])}.

%% --- mtu_discover: an atom or any integer ------------------------------------

mtu_discover() ->
    S = udp(),
    R = [roundtrip(S, {ip, mtu_discover}, V)
         || V <- [dont, do, want, probe, 0, 1, 99, bogus, "do", true, <<"do">>]],
    socket:close(S),
    R.

%% The IPv6 decoder is the same shape, and `4` is a mode neither runtime names,
%% so it must survive the round trip as an integer.
mtu_discover_v6() ->
    S = udp6(),
    R = [roundtrip(S, {ipv6, mtu_discover}, V)
         || V <- [dont, do, want, probe, 0, 4, 99, bogus, true]],
    socket:close(S),
    R.

%% --- multicast_if: an in_addr, atoms included --------------------------------

multicast_if() ->
    S = udp(),
    R = [roundtrip(S, {ip, multicast_if}, V)
         || V <- [any, loopback, {127,0,0,1}, {0,0,0,0},
                  %% Decodes, then the kernel refuses it: not a local address.
                  broadcast,
                  %% Do not decode at all.
                  {1,2,3}, {256,0,0,1}, bogus, 1, <<0,0,0,0>>]],
    socket:close(S),
    R.

%% --- memberships -------------------------------------------------------------

%% `any` and `{0,0,0,0}` name the same interface, so the second join of one
%% group is `EADDRINUSE` and the second leave is `EADDRNOTAVAIL`.
membership() ->
    S = udp(),
    R = [{Op, socket:setopt(S, {ip, Op}, #{multiaddr => group(), interface => I})}
         || Op <- [add_membership, drop_membership],
            I <- [any, {0,0,0,0}]],
    socket:close(S),
    R.

membership_rejects() ->
    S = udp(),
    R = [canon({V, socket:setopt(S, {ip, add_membership}, V)})
         || V <- [#{multiaddr => group()},
                  #{interface => any},
                  #{multiaddr => group(), interface => bogus},
                  #{multiaddr => bogus, interface => any},
                  #{multiaddr => group(), interface => any, extra => 1},
                  notamap,
                  {group(), any},
                  42]],
    socket:close(S),
    R.

%% A stream socket has no multicast membership to update.
membership_on_stream() ->
    S = tcp(),
    R = socket:setopt(S, {ip, add_membership},
                      #{multiaddr => group(), interface => any}),
    socket:close(S),
    R.

%% --- source filters ----------------------------------------------------------

%% All four share `esock_setopt_in_update_source`, so they differ only in the
%% option number; the sequence is fixed because each one's answer depends on
%% what the ones before it did.
source_filters() ->
    S = udp(),
    V = #{multiaddr => source_group(), interface => {0,0,0,0},
          sourceaddr => {10,0,0,1}},
    R = [{Op, socket:setopt(S, {ip, Op}, V)}
         || Op <- [add_source_membership, block_source, unblock_source,
                   drop_source_membership, drop_source_membership]],
    socket:close(S),
    R.

source_filter_rejects() ->
    S = udp(),
    Full = #{multiaddr => source_group(), interface => {0,0,0,0},
             sourceaddr => {10,0,0,1}},
    R = [canon({V, socket:setopt(S, {ip, block_source}, V)})
         || V <- [maps:remove(sourceaddr, Full),
                  maps:remove(interface, Full),
                  maps:remove(multiaddr, Full),
                  Full#{sourceaddr := bogus},
                  notamap,
                  42]],
    socket:close(S),
    R.

%% --- msfilter ----------------------------------------------------------------

%% Without a membership the kernel refuses every filter, which is the first
%% thing a caller meets; `null` is `NULL` with length zero and is refused for
%% being shorter than `IP_MSFILTER_SIZE(0)`.
msfilter_unjoined() ->
    S = udp(),
    R = [socket:setopt(S, {ip, msfilter}, V)
         || V <- [null,
                  #{multiaddr => source_group(), interface => {0,0,0,0},
                    mode => include, slist => [{10,0,0,1}, {10,0,0,2}]},
                  #{multiaddr => source_group(), interface => {0,0,0,0},
                    mode => exclude, slist => []}]],
    socket:close(S),
    R.

%% Joined, the same filters apply: this is what proves the struct DREAM builds
%% is the one the kernel reads, source count and all.
msfilter_joined() ->
    S = udp(),
    ok = socket:setopt(S, {socket, reuseaddr}, true),
    ok = socket:bind(S, #{family => inet, addr => any, port => 0}),
    ok = socket:setopt(S, {ip, add_membership},
                       #{multiaddr => source_group(), interface => any}),
    R = [socket:setopt(S, {ip, msfilter}, V)
         || V <- [#{multiaddr => source_group(), interface => {0,0,0,0},
                    mode => include, slist => [{10,0,0,1}]},
                  #{multiaddr => source_group(), interface => {0,0,0,0},
                    mode => include, slist => [{10,0,0,1}, {10,0,0,2}, {10,0,0,3}]},
                  #{multiaddr => source_group(), interface => {0,0,0,0},
                    mode => exclude, slist => []},
                  null]],
    socket:close(S),
    R.

msfilter_rejects() ->
    S = udp(),
    Full = #{multiaddr => source_group(), interface => {0,0,0,0},
             mode => include, slist => []},
    R = [canon({V, socket:setopt(S, {ip, msfilter}, V)})
         || V <- [Full#{mode := bogus},
                  Full#{mode := 1},
                  Full#{slist := notalist},
                  Full#{slist := [bogus]},
                  maps:remove(slist, Full),
                  maps:remove(mode, Full),
                  maps:remove(multiaddr, Full),
                  notamap,
                  42]],
    socket:close(S),
    R.

%% --- accessors OTP's table leaves out ----------------------------------------

%% The five set-only options have a `NULL` getter and `pktoptions` a `NULL`
%% setter; both report the option without a value, unlike a rejected value.
set_only_getters() ->
    S = udp(),
    R = [{O, socket:getopt(S, {ip, O})}
         || O <- [add_membership, add_source_membership, block_source,
                  drop_membership, drop_source_membership, msfilter]],
    socket:close(S),
    R.

pktoptions_is_read_only() ->
    S = tcp(),
    R = [socket:setopt(S, {ip, pktoptions}, V) || V <- [[], 1, undefined]],
    socket:close(S),
    R.

%% --- pktoptions --------------------------------------------------------------

pktoptions_datagram() ->
    S = udp(),
    R = socket:getopt(S, {ip, pktoptions}),
    socket:close(S),
    R.

%% A stream socket that asked for no ancillary data reports an empty list, not
%% an error.
pktoptions_quiet() ->
    {S, C, L} = stream_pair([]),
    R = socket:getopt(S, {ip, pktoptions}),
    [socket:close(X) || X <- [S, C, L]],
    R.

%% `pktinfo`, `recvttl`, and `recvtos` each place one control message, and the
%% kernel names them `IP_PKTINFO`, `IP_TTL`, and `IP_TOS`. `recvopts` and
%% `retopts` are enabled too: loopback traffic carries no IP options, so they
%% contribute nothing, which is itself the answer both engines must give.
pktoptions_ancillary() ->
    {S, C, L} = stream_pair([pktinfo, recvttl, recvtos, recvopts, retopts,
                             recvorigdstaddr]),
    R = canon(socket:getopt(S, {ip, pktoptions})),
    [socket:close(X) || X <- [S, C, L]],
    R.

%% A connected loopback stream pair with `Opts` enabled on the receiving end,
%% with one message already delivered so the ancillary data is present.
stream_pair(Opts) ->
    L = tcp(),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(L),
    {ok, #{port := P}} = socket:sockname(L),
    C = tcp(),
    [ok = socket:setopt(C, {ip, O}, true) || O <- Opts],
    ok = socket:connect(C, #{family => inet, addr => loopback, port => P}),
    {ok, A} = socket:accept(L),
    ok = socket:send(A, <<"hello">>),
    {ok, <<"hello">>} = socket:recv(C, 5, 5000),
    {C, A, L}.

p(Tag, Fun) ->
    Result = try Fun() catch Class:Reason -> {caught, Class, Reason} end,
    io:format("~s|~0p~n", [Tag, Result]).
"#;

#[test]
fn dream_socket_structured_ip_options_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("socket-ip-structured-opts");
    let script = dir.join("driver.escript");
    std::fs::write(&script, DRIVER).expect("write structured IP option driver");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);
    assert_eq!(otp_lines.len(), 17, "OTP probe did not complete:\n{otp}");
    assert_result_lines_match(
        &dream_lines,
        &otp_lines,
        &dream,
        "modern socket structured IPv4 options",
    );
}
