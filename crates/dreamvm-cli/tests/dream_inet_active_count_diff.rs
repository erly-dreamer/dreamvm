//! Differential coverage for classic TCP/UDP `{active, N}` transitions.
//!
//! Numeric active values are deltas, not absolute assignments. This probe
//! covers accumulation, the immediate passive notification at zero, overflow,
//! right-to-left option application, and natural budget exhaustion.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use support::{dream_bin, otp_root, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

event({tcp, _Socket, Data}) -> {tcp, Data};
event({tcp_passive, _Socket}) -> tcp_passive;
event({udp, _Socket, _IP, _Port, Data}) -> {udp, Data};
event({udp_passive, _Socket}) -> udp_passive;
event(Other) -> Other.

next_event() ->
    receive Message -> event(Message) after 1000 -> timeout end.

drain(Acc) ->
    receive Message -> drain([event(Message) | Acc])
    after 20 -> lists:reverse(Acc)
    end.

active(Socket) ->
    {ok, [{active, Value}]} = inet:getopts(Socket, [active]),
    Value.

exercise(Label, Socket, SendTwo) ->
    ok = inet:setopts(Socket, [{active, 0}]),
    io:format("~s_zero=~p~n", [Label, {active(Socket), next_event()}]),

    %% inet_drv applies the encoded option buffer from right to left. Starting
    %% passive, -1 emits a passive notification, then +2 arms a budget of two.
    ok = inet:setopts(Socket, [{active, 2}, {active, -1}]),
    io:format("~s_reverse=~p~n", [Label, {active(Socket), drain([])}]),

    ok = inet:setopts(Socket, [{active, false}]),
    ok = inet:setopts(Socket, [{active, 1}]),
    ok = inet:setopts(Socket, [{active, 2}]),
    io:format("~s_accumulate=~p~n", [Label, active(Socket)]),

    %% Accumulate from the live remaining budget, not the count originally set.
    ok = inet:setopts(Socket, [{active, false}]),
    ok = inet:setopts(Socket, [{active, 3}]),
    ok = SendTwo(),
    LiveFirst = next_event(),
    LiveSecond = next_event(),
    ok = inet:setopts(Socket, [{active, 1}]),
    io:format("~s_live=~p~n",
              [Label, {LiveFirst, LiveSecond, active(Socket)}]),

    ok = inet:setopts(Socket, [{active, false}]),
    ok = inet:setopts(Socket, [{active, 32767}]),
    Overflow = inet:setopts(Socket, [{active, 1}]),
    io:format("~s_overflow=~p~n", [Label, {Overflow, active(Socket)}]),

    ok = inet:setopts(Socket, [{active, false}]),
    ok = inet:setopts(Socket, [{active, 2}]),
    ok = SendTwo(),
    io:format("~s_exhaust=~p~n",
              [Label, {next_event(), next_event(), next_event(), active(Socket)}]).

main(_) ->
    {ok, ZeroListener} = gen_tcp:listen(
        0, [binary, {active, 0}, {ip, {127,0,0,1}}]),
    io:format("tcp_listen_zero=~p~n", [next_event()]),
    gen_tcp:close(ZeroListener),

    {ok, ConnectListener} = gen_tcp:listen(
        0, [binary, {active, false}, {ip, {127,0,0,1}}]),
    {ok, {_, ConnectPort}} = inet:sockname(ConnectListener),
    {ok, ZeroClient} = gen_tcp:connect(
        {127,0,0,1}, ConnectPort, [binary, {active, 0}]),
    {ok, ZeroServer} = gen_tcp:accept(ConnectListener),
    io:format("tcp_connect_zero=~p~n", [next_event()]),
    gen_tcp:close(ZeroServer),
    gen_tcp:close(ZeroClient),
    gen_tcp:close(ConnectListener),

    {ok, ZeroUdp} = gen_udp:open(
        0, [binary, {active, 0}, {ip, {127,0,0,1}}]),
    io:format("udp_open_zero=~p~n", [next_event()]),
    gen_udp:close(ZeroUdp),

    {ok, Listener} = gen_tcp:listen(
        0, [binary, {packet, 4}, {active, false}, {ip, {127,0,0,1}}]),
    {ok, {_, TcpPort}} = inet:sockname(Listener),
    {ok, Client} = gen_tcp:connect(
        {127,0,0,1}, TcpPort,
        [binary, {packet, 4}, {active, false}]),
    {ok, Server} = gen_tcp:accept(Listener),
    exercise("tcp", Server,
             fun() ->
                 ok = gen_tcp:send(Client, <<1>>),
                 ok = gen_tcp:send(Client, <<2,3>>)
             end),

    {ok, Receiver} = gen_udp:open(
        0, [binary, {active, false}, {ip, {127,0,0,1}}]),
    {ok, {_, UdpPort}} = inet:sockname(Receiver),
    {ok, Sender} = gen_udp:open(
        0, [binary, {active, false}, {ip, {127,0,0,1}}]),
    exercise("udp", Receiver,
             fun() ->
                 ok = gen_udp:send(Sender, {127,0,0,1}, UdpPort, <<4>>),
                 ok = gen_udp:send(Sender, {127,0,0,1}, UdpPort, <<5,6>>)
             end),

    gen_tcp:close(Server),
    gen_tcp:close(Client),
    gen_tcp:close(Listener),
    gen_udp:close(Sender),
    gen_udp:close(Receiver),
    halt(0).
"#;

fn write_probe() -> PathBuf {
    let mut path = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    path.push(format!(
        "dream-inet-active-count-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&path, PROBE).expect("write inet active-count probe");
    path
}

fn run(command: &Path, args: &[&std::ffi::OsStr]) -> String {
    let output = Command::new(command)
        .args(args)
        .env("RUST_LOG", "off")
        .output()
        .expect("run inet active-count probe");
    assert!(
        output.status.success(),
        "inet active-count probe failed: status={:?}\nstdout={}\nstderr={}",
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
fn classic_active_count_transitions_match_otp() {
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
        "tcp_listen_zero=tcp_passive",
        "tcp_connect_zero=tcp_passive",
        "udp_open_zero=udp_passive",
        "tcp_zero={false,tcp_passive}",
        "tcp_reverse={2,[tcp_passive]}",
        "tcp_accumulate=3",
        "tcp_live={{tcp,<<1>>},{tcp,<<2,3>>},2}",
        "tcp_overflow={{error,einval},32767}",
        "tcp_exhaust={{tcp,<<1>>},{tcp,<<2,3>>},tcp_passive,false}",
        "udp_zero={false,udp_passive}",
        "udp_reverse={2,[udp_passive]}",
        "udp_accumulate=3",
        "udp_live={{udp,<<4>>},{udp,<<5,6>>},2}",
        "udp_overflow={{error,einval},32767}",
        "udp_exhaust={{udp,<<4>>},{udp,<<5,6>>},udp_passive,false}",
    ];
    assert_eq!(
        result_lines(&otp),
        expected,
        "pinned OTP active-count baseline changed:\n{otp}"
    );
    assert_eq!(
        result_lines(&dream),
        result_lines(&otp),
        "DREAM classic active-count behavior diverged from OTP:\nDREAM:\n{dream}\nOTP:\n{otp}"
    );
}
