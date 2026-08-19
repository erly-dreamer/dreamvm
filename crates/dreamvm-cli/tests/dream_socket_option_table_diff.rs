//! Differential coverage for the modern socket's kernel option table.
//!
//! OTP keeps its plain socket options in one declarative table
//! (`optLevelSocket`, `optLevelIP`, `optLevelIPV6`, `optLevelTCP`,
//! `optLevelUDP` in `erts/emulator/nifs/common/prim_socket_nif.c`), each row
//! naming a `setsockopt(2)` level and number plus one of four value codecs:
//! `bool_opt`, `int_opt`, `uint_opt`, and `str_opt`. DREAM now does the same,
//! which is what this locks: not just that each option works, but that the
//! *shapes* agree, since the codec decides what a rejection looks like.
//!
//! The four codecs are exercised on their rejections as well as their
//! round-trips, because that is where they differ from each other. A boolean
//! takes only the atoms `true` and `false`, so `1` is `{invalid, value}` and
//! not truthiness; `{socket, debug}` is an *integer* option despite its name;
//! `{tcp, user_timeout}` is the one unsigned option, so `-1` is refused where
//! a signed option would take it; and a string reads back NUL-padded to the
//! length the kernel reported, with `{tcp, congestion}` dropping one trailing
//! NUL and `{socket, bindtodevice}` dropping none.
//!
//! Options the host refuses are included on purpose. `{ip, hdrincl}` on a
//! datagram socket, `{socket, sndlowat}` on Linux, and `{ip, transparent}`
//! without `CAP_NET_ADMIN` all fail, and both engines must fail the same way,
//! with the kernel's errno rather than a structured error. `{ip, mtu}` is the
//! opposite case: it has a getter and no setter in OTP's table, so a write is
//! `{invalid, {socket_option, _}}` before any syscall.
//!
//! `{socket, bindtodevice}` is written twice deliberately. Linux tests
//! `CAP_NET_RAW` only when the socket is *already* bound to a device
//! (`sock_bindtoindex_locked`), so an unprivileged process gets `ok` then
//! `eperm`, and that pair is stable rather than flaky.
//!
//! Two shapes are deliberately absent. A *binary* value for a string option
//! has no stable oracle: OTP measures it with `esock_strnlen(bin.data, max-1)`
//! and never reads `bin.size`, so the length depends on the bytes after the
//! binary (recorded in the upstream registers). And `{socket, peek_off}` is
//! served but reported unsupported by `prim_socket.erl` on every host, so it
//! appears here through `setopt`/`getopt` and not through the capability
//! query, which `dream_socket_module_diff` owns.

mod support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript, tempdir,
};

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell +S 2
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

p(Tag, Fun) ->
    Result = try Fun() catch Class:Reason -> {caught, Class, Reason} end,
    io:format("~s|~0p~n", [Tag, Result]).
"#;

#[test]
fn dream_socket_option_table_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("socket-option-table");
    let script = dir.join("driver.escript");
    std::fs::write(&script, DRIVER).expect("write option table driver");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let otp_lines = result_lines(&otp);
    let dream_lines = result_lines(&dream);
    assert_eq!(otp_lines.len(), 18, "OTP probe did not complete:\n{otp}");
    assert_result_lines_match(
        &dream_lines,
        &otp_lines,
        &dream,
        "modern socket kernel option table",
    );
}
