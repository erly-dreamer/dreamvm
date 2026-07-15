//! Differential coverage for classic `inet:info/1` metadata.
//!
//! The public handles differ (`Port` on OTP, `Resource` on DREAM), so this
//! probe compares stable semantic fields: lifecycle state, controlling-process
//! ownership/linkage, per-socket wire counters, and the closed shape.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use support::{dream_bin, otp_root, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

counter_tuple(Info) ->
    C = maps:get(counters, Info),
    {maps:get(recv_oct, C), maps:get(recv_cnt, C),
     maps:get(recv_max, C), maps:get(recv_avg, C),
     maps:get(recv_dvi, C), maps:get(send_oct, C),
     maps:get(send_cnt, C), maps:get(send_max, C),
     maps:get(send_avg, C), maps:get(send_pend, C)}.

project(Label, Socket) ->
    Info = inet:info(Socket),
    Owner = maps:get(owner, Info),
    Links = maps:get(links, Info),
    io:format("~s=~p~n",
              [Label, {maps:get(states, Info),
                       Owner =:= self(),
                       lists:member(Owner, Links),
                       counter_tuple(Info)}]).

main(_) ->
    {ok, Listener} = gen_tcp:listen(
        0, [binary, {active, false}, {ip, {127,0,0,1}}]),
    {ok, {_, TcpPort}} = inet:sockname(Listener),
    {ok, Client} = gen_tcp:connect(
        {127,0,0,1}, TcpPort, [binary, {active, false}]),
    {ok, Server} = gen_tcp:accept(Listener),

    {ok, UdpReceiver} = gen_udp:open(
        0, [binary, {active, false}, {ip, {127,0,0,1}}]),
    {ok, {_, UdpPort}} = inet:sockname(UdpReceiver),
    {ok, UdpSender} = gen_udp:open(
        0, [binary, {active, false}, {ip, {127,0,0,1}}]),

    project("listener", Listener),
    ok = gen_tcp:send(Client, <<1,2,3,4>>),
    {ok, <<1,2,3,4>>} = gen_tcp:recv(Server, 4),
    project("tcp_sender", Client),
    project("tcp_receiver", Server),

    ok = gen_udp:send(UdpSender, {127,0,0,1}, UdpPort, <<5,6,7,8>>),
    {ok, {_, _, <<5,6,7,8>>}} = gen_udp:recv(UdpReceiver, 0, 2000),
    project("udp_sender", UdpSender),
    project("udp_receiver", UdpReceiver),

    gen_tcp:close(Client),
    io:format("closed=~p~n", [inet:info(Client)]),
    gen_tcp:close(Server),
    gen_tcp:close(Listener),
    gen_udp:close(UdpSender),
    gen_udp:close(UdpReceiver),
    halt(0).
"#;

fn write_probe() -> PathBuf {
    let mut path = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    path.push(format!(
        "dream-inet-info-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&path, PROBE).expect("write inet info probe");
    path
}

fn run(command: &Path, args: &[&std::ffi::OsStr]) -> String {
    let output = Command::new(command)
        .args(args)
        .env("RUST_LOG", "off")
        .output()
        .expect("run inet info probe");
    assert!(
        output.status.success(),
        "inet info probe failed: status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn result_lines(output: &str) -> Vec<&str> {
    output.lines().filter(|line| line.contains('=')).collect()
}

#[test]
fn classic_inet_info_metadata_matches_otp() {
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
    let _ = std::fs::remove_file(&script);

    let expected = [
        "listener={[listen,open],true,true,{0,0,0,0,0,0,0,0,0,0}}",
        "tcp_sender={[connected,open],true,true,{0,0,0,0,0,4,1,4,4,0}}",
        "tcp_receiver={[connected,open],true,true,{4,1,4,4,0,0,0,0,0,0}}",
        "udp_sender={[open],true,true,{0,0,0,0,0,4,1,4,4,0}}",
        "udp_receiver={[open],true,true,{4,1,4,4,0,0,0,0,0,0}}",
        "closed=#{states => [closed]}",
    ];
    assert_eq!(
        result_lines(&otp),
        expected,
        "pinned OTP inet info baseline changed:\n{otp}"
    );
    assert_eq!(
        result_lines(&dream),
        result_lines(&otp),
        "DREAM classic inet info metadata diverged from OTP:\nDREAM:\n{dream}\nOTP:\n{otp}"
    );
}
