//! Differential coverage for classic `inet:info/1` metadata.
//!
//! The public handles differ (`Port` on OTP, `Resource` on DREAM), so this
//! probe compares stable semantic fields: lifecycle state, controlling-process
//! ownership/linkage, per-socket wire counters, and the closed shape.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, otp_root, tempfile, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

counter_tuple(Info) ->
    C = maps:get(counters, Info),
    RecvMax = maps:get(recv_max, C),
    RecvAvg = maps:get(recv_avg, C),
    RecvDvi = maps:get(recv_dvi, C),
    SendMax = maps:get(send_max, C),
    SendAvg = maps:get(send_avg, C),
    {maps:get(recv_oct, C), maps:get(recv_cnt, C), RecvMax,
     is_integer(RecvAvg) andalso RecvAvg >= 0 andalso RecvAvg =< RecvMax,
     is_integer(RecvDvi) andalso RecvDvi >= 0 andalso RecvDvi =< RecvMax,
     maps:get(send_oct, C), maps:get(send_cnt, C), SendMax,
     is_integer(SendAvg) andalso SendAvg >= 0 andalso SendAvg =< SendMax,
     maps:get(send_pend, C)}.

project(Label, Socket) ->
    Info = inet:info(Socket),
    Owner = maps:get(owner, Info),
    Links = maps:get(links, Info),
    io:format("~s=~p~n",
              [Label, {maps:get(states, Info),
                       Owner =:= self(),
                       lists:member(Owner, Links),
                       counter_tuple(Info)}]).

status(Socket) ->
    [1,A,B,C,D] = erlang:port_control(Socket, 16#03f1a310, []),
    (A bsl 24) bor (B bsl 16) bor (C bsl 8) bor D.

await_status(Socket, Expected, Remaining) ->
    case status(Socket) of
        Expected -> Expected;
        _Actual when Remaining > 0 ->
            timer:sleep(5),
            await_status(Socket, Expected, Remaining - 1);
        Actual -> erlang:error({accept_status, Expected, Actual})
    end.

stop_acceptor(Pid, Ref) ->
    exit(Pid, kill),
    receive {'DOWN', Ref, process, Pid, killed} -> ok
    after 1000 -> erlang:error(acceptor_not_stopped)
    end.

accept_status_rows(Listener) ->
    {First, FirstRef} = spawn_monitor(fun() -> gen_tcp:accept(Listener) end),
    io:format("accept_pending=~p~n", [await_status(Listener, 41, 200)]),
    {Second, SecondRef} = spawn_monitor(fun() -> gen_tcp:accept(Listener) end),
    io:format("accept_multi=~p~n", [await_status(Listener, 297, 200)]),
    stop_acceptor(First, FirstRef),
    %% inet_drv keeps MULTI_CLIENT until the original cohort empties.
    io:format("accept_multi_remaining=~p~n", [await_status(Listener, 297, 200)]),
    stop_acceptor(Second, SecondRef),
    io:format("accept_empty=~p~n", [await_status(Listener, 9, 200)]).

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
    accept_status_rows(Listener),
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

fn write_probe() -> TempFile {
    tempfile("inet-info", ".escript", PROBE)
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

    let expected = [
        "listener={[listen,open],true,true,{0,0,0,true,true,0,0,0,true,0}}",
        "accept_pending=41",
        "accept_multi=297",
        "accept_multi_remaining=297",
        "accept_empty=9",
        "tcp_sender={[connected,open],true,true,{0,0,0,true,true,4,1,4,true,0}}",
        "tcp_receiver={[connected,open],true,true,{4,1,4,true,true,0,0,0,true,0}}",
        "udp_sender={[open],true,true,{0,0,0,true,true,4,1,4,true,0}}",
        "udp_receiver={[open],true,true,{4,1,4,true,true,0,0,0,true,0}}",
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
