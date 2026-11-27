//! Differential coverage for connected classic UDP receive and argument errors.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    io:format("connected=~0p~n", [connected_receive()]),
    io:format("reconnect=~0p~n", [reconnect_across_routes()]),
    io:format("failed_reconnect=~0p~n", [failed_broadcast_reconnect()]),
    io:format("invalid=~0p~n", [invalid_receive_arguments()]),
    halt(0).

connected_receive() ->
    {ok, R} = gen_udp:open(
        0, [inet, binary, {active, false}, {ip, {127,0,0,1}}]),
    {ok, A} = gen_udp:open(
        0, [inet, binary, {active, false}, {ip, {127,0,0,1}}]),
    {ok, B} = gen_udp:open(
        0, [inet, binary, {active, false}, {ip, {127,0,0,1}}]),
    {ok, RP} = inet:port(R),
    {ok, AP} = inet:port(A),
    ok = gen_udp:connect(R, {127,0,0,1}, AP),

    ok = gen_udp:send(B, {127,0,0,1}, RP, <<"wrong-passive">>),
    ok = gen_udp:send(A, {127,0,0,1}, RP, <<"right-passive">>),
    Passive = normalize_receive(gen_udp:recv(R, 0, 2000)),

    ok = inet:setopts(R, [{active, once}]),
    ok = gen_udp:send(B, {127,0,0,1}, RP, <<"wrong-active">>),
    ok = gen_udp:send(A, {127,0,0,1}, RP, <<"right-active">>),
    Active = receive
        {udp, R, IP, Port, Data} -> {ok, IP, Port =:= AP, Data}
    after 2000 -> timeout
    end,

    gen_udp:close(B),
    gen_udp:close(A),
    gen_udp:close(R),
    {Passive, Active}.

normalize_receive({ok, {IP, _Port, Data}}) -> {ok, IP, Data};
normalize_receive(Other) -> Other.

reconnect_across_routes() ->
    External = {8,8,8,8},
    case route_available(External) of
        false ->
            route_unavailable;
        true ->
            {ok, S, P} = open_fixed_port(),
            Local = {127,0,0,1},
            ok = gen_udp:connect(S, Local, 53),
            {ok, {Local, 53}} = inet:peername(S),
            {ok, {LocalAddr, P}} = inet:sockname(S),
            Result = case gen_udp:connect(S, External, 53) of
                ok ->
                    {ok, {External, 53}} = inet:peername(S),
                    {ok, {ExternalAddr, ExternalPort}} = inet:sockname(S),
                    ok = gen_udp:connect(S, Local, 53),
                    {ok, {Local, 53}} = inet:peername(S),
                    {ok, {LocalAgain, LocalPort}} = inet:sockname(S),
                    {ok,
                     ExternalAddr =/= LocalAddr,
                     ExternalPort =:= P,
                     LocalAgain =:= LocalAddr,
                     LocalPort =:= P};
                {error, Reason} ->
                    {error, Reason}
            end,
            gen_udp:close(S),
            Result
    end.

route_available(Address) ->
    {ok, S} = gen_udp:open(0, [inet, binary, {active, false}]),
    Result = gen_udp:connect(S, Address, 53),
    gen_udp:close(S),
    Result =:= ok.

open_fixed_port() ->
    open_fixed_port(10).

open_fixed_port(0) ->
    error(no_fixed_udp_port);
open_fixed_port(Attempts) ->
    {ok, Probe} = gen_udp:open(0, [inet, binary, {active, false}]),
    {ok, P} = inet:port(Probe),
    gen_udp:close(Probe),
    case gen_udp:open(P, [inet, binary, {active, false}]) of
        {ok, S} -> {ok, S, P};
        {error, eaddrinuse} -> open_fixed_port(Attempts - 1)
    end.

failed_broadcast_reconnect() ->
    {ok, S, P} = open_fixed_port(),
    ok = gen_udp:connect(S, {127,0,0,1}, 53),
    Failed = gen_udp:connect(S, {255,255,255,255}, 53),
    Peer = inet:peername(S),
    Sock = case inet:sockname(S) of
        {ok, {{0,0,0,0}, P}} -> wildcard_same_port;
        Other -> Other
    end,
    Send = gen_udp:send(S, <<"after-failed-reconnect">>),
    gen_udp:close(S),
    {Failed, Peer, Sock, Send}.

invalid_receive_arguments() ->
    {ok, S} = gen_udp:open(0, [inet, binary, {active, false}]),
    Results = [
        attempt(fun() -> gen_udp:recv(S, -1) end),
        attempt(fun() -> gen_udp:recv(S, nope) end),
        attempt(fun() -> gen_udp:recv(S, -1, 0) end),
        attempt(fun() -> gen_udp:recv(S, nope, 0) end),
        attempt(fun() -> gen_udp:recv(S, 4294967296, 0) end),
        attempt(fun() -> gen_udp:recv(S, 0, -1) end),
        attempt(fun() -> gen_udp:recv(S, 0, nope) end)
    ],
    gen_udp:close(S),
    Results.

attempt(Fun) ->
    try Fun()
    catch
        error:function_clause -> {caught, error, function_clause};
        Class:Reason -> {caught, Class, Reason}
    end.
"#;

fn write_probe() -> TempFile {
    executable_tempfile("inet-udp-connect-recv", ".escript", PROBE)
}

fn run(command: &Path, prefix: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let output = Command::new(command)
        .args(prefix)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("run connected UDP receive probe");
    assert!(
        output.status.success(),
        "connected UDP receive probe failed: status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains('='))
        .map(str::to_owned)
        .collect()
}

#[test]
fn connected_udp_receive_and_argument_errors_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let probe = write_probe();
    let otp = run(&tool_bin(&otp_root, "escript"), &[], &probe, &otp_root);
    let expected = [
        "connected={{ok,{127,0,0,1},<<\"right-passive\">>},{ok,{127,0,0,1},true,<<\"right-active\">>}}",
        "reconnect={ok,true,true,true,true}",
        "failed_reconnect={{error,eacces},{error,enotconn},wildcard_same_port,{error,einval}}",
        "invalid=[{error,einval},{caught,error,function_clause},{error,einval},{error,einval},{error,einval},{error,einval},{error,einval}]",
    ];
    if otp[1] != "reconnect=route_unavailable" {
        assert_eq!(otp[1], expected[1], "pinned OTP reconnect baseline changed");
    }
    assert_eq!(
        otp[0], expected[0],
        "pinned OTP connected UDP baseline changed"
    );
    assert_eq!(otp[2..], expected[2..], "pinned OTP UDP baselines changed");

    let dream = run(&dream_bin(), &["escript"], &probe, &otp_root);
    assert_eq!(dream, otp, "DREAM connected UDP behavior diverged from OTP");
}
