//! Differential coverage for `inet:getstat/1,2` on classic UDP sockets.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, otp_root, tempfile, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

caught(Fun) ->
    try Fun() of Value -> {returned, Value}
    catch Class:Reason:_ -> {Class, Reason}
    end.

project(Socket) ->
    {ok, Stats} = inet:getstat(Socket),
    Keys = [Key || {Key, _} <- Stats],
    ExpectedKeys = [recv_oct, recv_cnt, recv_max, recv_avg, recv_dvi,
                    send_oct, send_cnt, send_max, send_avg, send_pend],
    M = maps:from_list(Stats),
    RecvMax = maps:get(recv_max, M),
    RecvAvg = maps:get(recv_avg, M),
    RecvDvi = maps:get(recv_dvi, M),
    SendMax = maps:get(send_max, M),
    SendAvg = maps:get(send_avg, M),
    Values = {maps:get(recv_oct, M), maps:get(recv_cnt, M), RecvMax,
              is_integer(RecvAvg) andalso RecvAvg >= 0 andalso RecvAvg =< RecvMax,
              is_integer(RecvDvi) andalso RecvDvi >= 0 andalso RecvDvi =< RecvMax,
              maps:get(send_oct, M), maps:get(send_cnt, M), SendMax,
              is_integer(SendAvg) andalso SendAvg >= 0 andalso SendAvg =< SendMax,
              maps:get(send_pend, M)},
    {Keys =:= ExpectedKeys, Values}.

main(_) ->
    {ok, Receiver} = gen_udp:open(
        0, [binary, {active, false}, {ip, {127,0,0,1}}]),
    {ok, {_, Port}} = inet:sockname(Receiver),
    {ok, Sender} = gen_udp:open(
        0, [binary, {active, false}, {ip, {127,0,0,1}}]),
    ok = gen_udp:send(Sender, {127,0,0,1}, Port, <<1,2,3,4,5>>),
    {ok, {_, _, <<1,2,3,4,5>>}} = gen_udp:recv(Receiver, 0, 2000),

    io:format("sender=~p~n", [project(Sender)]),
    io:format("receiver=~p~n", [project(Receiver)]),
    io:format("selected=~p~n",
              [inet:getstat(Sender, [send_oct, recv_oct, send_oct])]),
    io:format("empty=~p~n", [inet:getstat(Sender, [])]),
    io:format("unknown=~p~n", [inet:getstat(Sender, [not_a_stat])]),
    io:format("non_atom=~p~n", [inet:getstat(Sender, [42])]),
    io:format("non_list=~p~n",
              [caught(fun() -> inet:getstat(Sender, not_a_list) end)]),

    ParserError =
        try inet:getstat(Sender, [recv_oct, send_oct | {tail, [1,2]}]) of
            Unexpected -> {returned, Unexpected}
        catch Class:Reason:Stack ->
            {Class, Reason,
             [{Module, Function, Args, Location}
              || {Module, Function, Args, Location} <- Stack,
                 Module =:= prim_inet]}
        end,
    io:format("improper=~0p~n", [ParserError]),

    gen_udp:close(Sender),
    io:format("closed=~p~n", [inet:getstat(Sender)]),
    io:format("invalid_socket=~p~n",
              [caught(fun() -> inet:getstat(not_a_socket) end)]),
    gen_udp:close(Receiver),
    halt(0).
"#;

fn write_probe() -> TempFile {
    tempfile("inet-udp-getstat", ".escript", PROBE)
}

fn run(command: &Path, args: &[&std::ffi::OsStr]) -> String {
    let output = Command::new(command)
        .args(args)
        .env("RUST_LOG", "off")
        .output()
        .expect("run UDP getstat probe");
    assert!(
        output.status.success(),
        "UDP getstat probe failed: command={} args={args:?} status={:?}\nstdout={}\nstderr={}",
        command.display(),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The probe's `name=Term` lines. Boot-time logger reports (`=ERROR REPORT====`)
/// are not probe results.
fn result_lines(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| {
            line.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
            })
        })
        .collect()
}

#[test]
fn udp_getstat_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_probe();
    let otp = run(
        tool_bin(&otp_root, "escript").as_path(),
        &[script.as_os_str()],
    );
    let dream = run(
        dream_bin().as_path(),
        &[std::ffi::OsStr::new("escript"), script.as_os_str()],
    );

    let expected = [
        "sender={true,{0,0,0,true,true,5,1,5,true,0}}",
        "receiver={true,{5,1,5,true,true,0,0,0,true,0}}",
        "selected={ok,[{send_oct,5},{recv_oct,0},{send_oct,5}]}",
        "empty={ok,[]}",
        "unknown={error,einval}",
        "non_atom={error,einval}",
        "non_list={error,function_clause}",
        "improper={error,function_clause,[{prim_inet,enc_stats,[{tail,[1,2]}],[]},{prim_inet,enc_stats,1,[]},{prim_inet,enc_stats,1,[]},{prim_inet,encode_stats,1,[]},{prim_inet,getstat,2,[]}]}",
        "closed={error,einval}",
        "invalid_socket={error,function_clause}",
    ];
    assert_eq!(
        result_lines(&otp),
        expected,
        "pinned OTP UDP getstat baseline changed:\n{otp}"
    );
    assert_eq!(
        result_lines(&dream),
        result_lines(&otp),
        "DREAM UDP getstat diverged from OTP:\nDREAM:\n{dream}\nOTP:\n{otp}"
    );
}
