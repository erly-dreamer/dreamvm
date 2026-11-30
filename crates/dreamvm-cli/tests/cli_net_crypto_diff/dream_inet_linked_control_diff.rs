//! Differential: direct `prim_inet` linked-driver control protocol parity vs the pinned OTP.
//!
//! Covers:
//! - TCP UNRECV (`0x03f1_a32b`) on connected TCP pushing data, active & passive
//!   delivery; `enotconn` on unconnected/listener, `exbadport` on UDP.
//! - `SETNAME` (`0x03f1_a313`) & `SETPEER` (`0x03f1_a314`) alias overrides:
//!   - IPv4, IPv6, Unix path, clear with empty data, validation errors `einval`/`eafnosupport`.
//!   - `PEER` returning `enotconn` if unconnected (even if `SETPEER` was set).
//!   - Preservation across connect promotion.
//! - Empty UDP CONNECT (`0x03f1_a302` and `0x03f1_a303` with `b""`) disconnect:
//!   - Status clearing `INET_F_ACTIVE`.
//!   - Subsequent `PEER` returning `enotconn`.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

const WALL: Duration = Duration::from_secs(45);

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    p("tcp_unrecv_unconnected", fun tcp_unrecv_unconnected/0),
    p("tcp_unrecv_listener", fun tcp_unrecv_listener/0),
    p("udp_unrecv", fun udp_unrecv/0),
    p("tcp_unrecv_passive", fun tcp_unrecv_passive/0),
    p("tcp_unrecv_order", fun tcp_unrecv_order/0),
    p("tcp_unrecv_prefix", fun tcp_unrecv_prefix/0),
    p("tcp_unrecv_active", fun tcp_unrecv_active/0),
    p("setname_setpeer_unconnected", fun setname_setpeer_unconnected/0),
    p("setname_validation", fun setname_validation/0),
    p("setname_setpeer_connected", fun setname_setpeer_connected/0),
    p("setname_ipv6_connected", fun setname_ipv6_connected/0),
    p("setname_setpeer_promotion", fun setname_setpeer_promotion/0),
    p("udp_empty_disconnect", fun udp_empty_disconnect/0),
    halt(0).

p(Tag, F) ->
    R = try F() catch Cl:E -> {caught, Cl, E} end,
    io:format("~s|~0p~n", [Tag, R]).

pair() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, P} = inet:port(L),
    {ok, C} = gen_tcp:connect({127,0,0,1}, P, [binary, {active, false}]),
    {ok, A} = gen_tcp:accept(L),
    gen_tcp:close(L),
    {C, A}.

tcp_unrecv_unconnected() ->
    {ok, S} = prim_inet:open(tcp, inet, stream),
    Res = prim_inet:unrecv(S, <<"hello">>),
    prim_inet:close(S),
    Res.

tcp_unrecv_listener() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    Res = prim_inet:unrecv(L, <<"hello">>),
    gen_tcp:close(L),
    Res.

udp_unrecv() ->
    {ok, U} = gen_udp:open(0, [binary, {active, false}]),
    Res = prim_inet:unrecv(U, <<"hello">>),
    gen_udp:close(U),
    Res.

tcp_unrecv_passive() ->
    {C, A} = pair(),
    ok = prim_inet:unrecv(A, <<"hello">>),
    Res = gen_tcp:recv(A, 0, 1000),
    gen_tcp:close(C), gen_tcp:close(A),
    Res.

tcp_unrecv_order() ->
    {C, A} = pair(),
    ok = prim_inet:unrecv(A, <<"world">>),
    ok = prim_inet:unrecv(A, <<"hello ">>),
    {ok, R1} = gen_tcp:recv(A, 6, 1000),
    {ok, R2} = gen_tcp:recv(A, 5, 1000),
    gen_tcp:close(C), gen_tcp:close(A),
    {R1, R2}.

tcp_unrecv_prefix() ->
    {C, A} = pair(),
    ok = gen_tcp:send(C, <<"stream_bytes">>),
    timer:sleep(20),
    ok = prim_inet:unrecv(A, <<"prefix_">>),
    {ok, R1} = gen_tcp:recv(A, 0, 1000),
    {ok, R2} = gen_tcp:recv(A, 0, 1000),
    gen_tcp:close(C), gen_tcp:close(A),
    {R1, R2}.

tcp_unrecv_active() ->
    {C, A} = pair(),
    ok = inet:setopts(A, [{active, true}]),
    ok = prim_inet:unrecv(A, <<"active_bytes">>),
    Res = receive
        {tcp, A, Bin} -> {ok, Bin}
    after 1000 ->
        timeout
    end,
    gen_tcp:close(C), gen_tcp:close(A),
    Res.

setname_setpeer_unconnected() ->
    {ok, S} = prim_inet:open(tcp, inet, stream),
    ok = prim_inet:setsockname(S, {{10,0,0,1}, 1234}),
    N1 = prim_inet:sockname(S),
    ok = prim_inet:setpeername(S, {{10,0,0,2}, 5678}),
    P1 = prim_inet:peername(S),
    ok = prim_inet:setsockname(S, undefined),
    N2 = prim_inet:sockname(S),
    prim_inet:close(S),
    {N1, P1, N2}.

setname_validation() ->
    {ok, S} = prim_inet:open(tcp, inet, stream),
    BadFam = erlang:port_control(S, 16#03f1a313, <<99, 1, 2>>),
    Trunc = erlang:port_control(S, 16#03f1a313, <<1, 1>>),
    Empty = erlang:port_control(S, 16#03f1a313, <<>>),
    prim_inet:close(S),
    {BadFam, Trunc, Empty}.

setname_setpeer_connected() ->
    {C, A} = pair(),
    RealName = prim_inet:sockname(A),
    RealPeer = prim_inet:peername(A),
    ok = prim_inet:setsockname(A, {{1,2,3,4}, 1234}),
    ok = prim_inet:setpeername(A, {{5,6,7,8}, 5678}),
    OverName = prim_inet:sockname(A),
    OverPeer = prim_inet:peername(A),
    ok = prim_inet:setsockname(A, undefined),
    ok = prim_inet:setpeername(A, undefined),
    RestName = prim_inet:sockname(A),
    RestPeer = prim_inet:peername(A),
    gen_tcp:close(C), gen_tcp:close(A),
    {RealName =:= RestName, RealPeer =:= RestPeer, OverName, OverPeer}.

setname_ipv6_connected() ->
    {C, A} = pair(),
    ok = prim_inet:setsockname(A, {{0,0,0,0,0,0,0,1}, 4321}),
    OverName = prim_inet:sockname(A),
    ok = prim_inet:setsockname(A, undefined),
    gen_tcp:close(C), gen_tcp:close(A),
    OverName.

setname_setpeer_promotion() ->
    {ok, L} = gen_tcp:listen(0, [binary, {active, false}]),
    {ok, P} = inet:port(L),
    {ok, S} = prim_inet:open(tcp, inet, stream),
    ok = prim_inet:setsockname(S, {{192,168,1,100}, 5555}),
    ok = prim_inet:setpeername(S, {{192,168,1,200}, 6666}),
    ok = prim_inet:connect(S, {127,0,0,1}, P),
    {ok, A} = gen_tcp:accept(L),
    gen_tcp:close(L),
    PromName = prim_inet:sockname(S),
    PromPeer = prim_inet:peername(S),
    ok = prim_inet:setsockname(S, undefined),
    ok = prim_inet:setpeername(S, undefined),
    RestName = prim_inet:sockname(S),
    RestPeer = prim_inet:peername(S),
    gen_tcp:close(S), gen_tcp:close(A),
    {PromName, PromPeer, is_tuple(RestName), is_tuple(RestPeer)}.

udp_empty_disconnect() ->
    {ok, U1} = gen_udp:open(0, [binary, {active, false}]),
    {ok, U2} = gen_udp:open(0, [binary, {active, false}]),
    {ok, P2} = inet:port(U2),
    Stat0 = prim_inet:getstatus(U1),
    Peer0 = prim_inet:peername(U1),
    ok = prim_inet:connect(U1, {127,0,0,1}, P2),
    Stat1 = prim_inet:getstatus(U1),
    Peer1 = prim_inet:peername(U1),
    [1] = erlang:port_control(U1, 16#03f1a303, <<>>),
    Stat2 = prim_inet:getstatus(U1),
    Peer2 = prim_inet:peername(U1),
    ok = prim_inet:connect(U1, {127,0,0,1}, P2),
    Stat3 = prim_inet:getstatus(U1),
    Peer3 = prim_inet:peername(U1),
    [1] = erlang:port_control(U1, 16#03f1a302, <<>>),
    Stat4 = prim_inet:getstatus(U1),
    Peer4 = prim_inet:peername(U1),
    gen_udp:close(U1), gen_udp:close(U2),
    {
        lists:member(connected, element(2, Stat0)),
        Peer0,
        lists:member(connected, element(2, Stat1)),
        Peer1 =:= {ok, {{127,0,0,1}, P2}},
        lists:member(connected, element(2, Stat2)),
        Peer2,
        lists:member(connected, element(2, Stat3)),
        Peer3 =:= {ok, {{127,0,0,1}, P2}},
        lists:member(connected, element(2, Stat4)),
        Peer4
    }.
"#;

fn write_driver() -> TempFile {
    executable_tempfile("inet-linked-control", ".escript", DRIVER)
}

fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let mut cmd = Command::new(bin);
    cmd.args(prefix_args)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .env("DREAMVM_LOG", "off")
        .env("LANG", "C.UTF-8");
    let run = support::run_bounded(cmd, WALL);
    assert!(
        !run.timed_out,
        "probe timed out after {WALL:?} under {}:\n{}",
        bin.display(),
        run.combined()
    );
    assert!(
        run.status.success(),
        "probe failed under {}:\n{}",
        bin.display(),
        run.combined()
    );
    run.stdout
        .lines()
        .filter(|l| l.contains('|'))
        .map(|l| l.to_string())
        .collect()
}

const PROBE_LINES: usize = 13;

#[test]
fn dream_inet_linked_control_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        PROBE_LINES,
        "sanity: pinned OTP driver emitted {} lines (want {PROBE_LINES}); output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines,
        otp_lines,
        "DREAM linked inet control protocol diverged from the pinned OTP:\n\
         === DREAM ===\n{}\n=== OTP ===\n{}",
        dream_lines.join("\n"),
        otp_lines.join("\n")
    );
}
