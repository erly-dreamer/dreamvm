//! Differential coverage for connected classic UDP receive and argument errors.

mod support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    io:format("connected=~0p~n", [connected_receive()]),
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
        .env("DREAM_OTP_ROOT", otp_root)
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
        "invalid=[{error,einval},{caught,error,function_clause},{error,einval},{error,einval},{error,einval},{error,einval},{error,einval}]",
    ];
    assert_eq!(otp, expected, "pinned OTP connected UDP baseline changed");

    let dream = run(&dream_bin(), &["escript"], &probe, &otp_root);
    assert_eq!(dream, otp, "DREAM connected UDP behavior diverged from OTP");
}
