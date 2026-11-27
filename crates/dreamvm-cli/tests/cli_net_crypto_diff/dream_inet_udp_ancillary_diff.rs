//! Differential coverage for classic UDP ancillary send and receive values.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    io:format("v4_passive=~0p~n", [v4_passive()]),
    io:format("v4_active=~0p~n", [v4_active()]),
    io:format("v4_active_toggle=~0p~n", [v4_active_toggle()]),
    io:format("v4_toggle=~0p~n", [v4_toggle()]),
    io:format("v6_passive=~0p~n", [v6_passive()]),
    io:format("errors=~0p~n", [errors()]),
    halt(0).

v4_passive() ->
    {ok, R} = gen_udp:open(
        0, [inet, binary, {active, false}, {ip, {127,0,0,1}},
            {recvtos, true}, {recvttl, true}]),
    {ok, P} = inet:port(R),
    {ok, S} = gen_udp:open(0, [inet, binary, {active, false}]),
    Send = gen_udp:send(S, {127,0,0,1}, P,
                        [{tos, 40}, {ttl, 42}], <<1,2,3>>),
    Receive = case gen_udp:recv(R, 0, 2000) of
        {ok, {IP, _Port, Ancillary, Data}} -> {ok, IP, Ancillary, Data};
        Other -> Other
    end,
    Opts = inet:getopts(R, [recvtos, recvttl]),
    gen_udp:close(S),
    gen_udp:close(R),
    {Send, Receive, Opts}.

v4_active() ->
    {ok, R} = gen_udp:open(
        0, [inet, binary, {active, true}, {ip, {127,0,0,1}},
            {recvtos, true}, {recvttl, true}]),
    {ok, P} = inet:port(R),
    {ok, S} = gen_udp:open(0, [inet, binary, {active, false}]),
    ok = gen_udp:send(S, {127,0,0,1}, P,
                      [{tos, 32}, {ttl, 41}], <<4>>),
    Result = receive
        {udp, R, IP, _Port, Ancillary, Data} -> {IP, Ancillary, Data}
    after 2000 -> timeout
    end,
    gen_udp:close(S),
    gen_udp:close(R),
    Result.

v4_active_toggle() ->
    {ok, R} = gen_udp:open(
        0, [inet, binary, {active, true}, {ip, {127,0,0,1}}]),
    {ok, P} = inet:port(R),
    {ok, S} = gen_udp:open(0, [inet, binary, {active, false}]),
    ok = inet:setopts(R, [{recvtos, true}, {recvttl, true}]),
    ok = gen_udp:send(S, {127,0,0,1}, P,
                      [{tos, 24}, {ttl, 40}], <<6>>),
    Result = receive
        {udp, R, IP, _Port, Ancillary, Data} -> {IP, Ancillary, Data}
    after 2000 -> timeout
    end,
    gen_udp:close(S),
    gen_udp:close(R),
    Result.

v4_toggle() ->
    {ok, R} = gen_udp:open(
        0, [inet, binary, {active, false}, {ip, {127,0,0,1}}]),
    A = inet:setopts(R, [{recvtos, true}, {recvttl, true}]),
    B = inet:setopts(R, [{recvtos, false}]),
    C = inet:getopts(R, [recvtos, recvttl]),
    gen_udp:close(R),
    {A, B, C}.

v6_passive() ->
    Loopback = {0,0,0,0,0,0,0,1},
    {ok, R} = gen_udp:open(
        0, [inet6, binary, {active, false}, {ip, Loopback},
            {recvtclass, true}]),
    {ok, P} = inet:port(R),
    {ok, S} = gen_udp:open(0, [inet6, binary, {active, false}]),
    Send = gen_udp:send(S, Loopback, P, [{tclass, 44}], <<5>>),
    Receive = case gen_udp:recv(R, 0, 2000) of
        {ok, {IP, _Port, Ancillary, Data}} -> {ok, IP, Ancillary, Data};
        Other -> Other
    end,
    Opts = inet:getopts(R, [recvtclass]),
    gen_udp:close(S),
    gen_udp:close(R),
    {Send, Receive, Opts}.

errors() ->
    {ok, S} = gen_udp:open(0, [inet, binary, {active, false}]),
    BadValue = gen_udp:send(S, {127,0,0,1}, 1, [{tos, 256}], <<>>),
    BadItem = gen_udp:send(S, {127,0,0,1}, 1, [unknown], <<>>),
    gen_udp:close(S),
    WrongFamily = gen_udp:open(
        0, [inet, binary, {active, false}, {recvtclass, true}]),
    {BadValue, BadItem, WrongFamily}.
"#;

fn write_probe() -> TempFile {
    executable_tempfile("inet-udp-ancillary", ".escript", PROBE)
}

fn run(command: &Path, prefix: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let output = Command::new(command)
        .args(prefix)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("run UDP ancillary probe");
    assert!(
        output.status.success(),
        "UDP ancillary probe failed: status={:?}\nstdout={}\nstderr={}",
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
#[cfg(any(target_os = "linux", target_os = "android"))]
fn classic_udp_ancillary_data_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let probe = write_probe();
    let otp = run(&tool_bin(&otp_root, "escript"), &[], &probe, &otp_root);
    let expected = [
        "v4_passive={ok,{ok,{127,0,0,1},[{ttl,42},{tos,40}],<<1,2,3>>},{ok,[{recvtos,true},{recvttl,true}]}}",
        "v4_active={{127,0,0,1},[{ttl,41},{tos,32}],<<4>>}",
        "v4_active_toggle={{127,0,0,1},[{ttl,40},{tos,24}],<<6>>}",
        "v4_toggle={ok,ok,{ok,[{recvtos,false},{recvttl,true}]}}",
        "v6_passive={ok,{ok,{0,0,0,0,0,0,0,1},[{tclass,44}],<<5>>},{ok,[{recvtclass,true}]}}",
        "errors={{error,einval},{error,einval},{error,einval}}",
    ];
    assert_eq!(otp, expected, "pinned OTP UDP ancillary baseline changed");

    let dream = run(&dream_bin(), &["escript"], &probe, &otp_root);
    assert_eq!(dream, otp, "DREAM UDP ancillary behavior diverged from OTP");
}
