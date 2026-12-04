//! Differential coverage for classic TCP/UDP `{active, N}` transitions.
//!
//! Numeric active values are deltas, not absolute assignments. This probe
//! covers accumulation, the immediate passive notification at zero, overflow,
//! right-to-left option application, and natural budget exhaustion.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, otp_root, tagged_lines, tempfile, tool_bin};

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

const RAW_ACTIVE_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

event({tcp, _Socket, Data}) -> {tcp, Data};
event({tcp_passive, _Socket}) -> tcp_passive;
event(Other) -> Other.

next_event() ->
    receive Message -> event(Message) after 1000 -> timeout end.

active(Socket) ->
    {ok, [{active, Value}]} = inet:getopts(Socket, [active]),
    Value.

main(_) ->
    {ok, Listener} = gen_tcp:listen(
        0, [binary, {packet, raw}, {active, false}, {ip, {127,0,0,1}}]),
    {ok, {_, Port}} = inet:sockname(Listener),
    {ok, Client} = gen_tcp:connect(
        {127,0,0,1}, Port, [binary, {packet, raw}, {active, false}]),
    {ok, Server} = gen_tcp:accept(Listener),
    ok = inet:setopts(Server, [{active, 2}]),
    ok = gen_tcp:send(Client, <<1>>),
    First = next_event(),
    ok = gen_tcp:send(Client, <<2,3>>),
    Second = next_event(),
    Passive = next_event(),
    io:format("raw_exhaust=~p~n",
              [{First, Second, Passive, active(Server)}]),
    gen_tcp:close(Server),
    gen_tcp:close(Client),
    gen_tcp:close(Listener),
    halt(0).
"#;

const LIST_ACTIVE_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

event({tcp, _Socket, Data}) when is_list(Data) ->
    {tcp_list, list_to_binary(Data)};
event({tcp, _Socket, Data}) -> {tcp_nonlist, Data};
event({tcp_passive, _Socket}) -> tcp_passive;
event(Other) -> Other.

next_event() ->
    receive Message -> event(Message) after 1000 -> timeout end.

active(Socket) ->
    {ok, [{active, Value}]} = inet:getopts(Socket, [active]),
    Value.

main(_) ->
    {ok, Listener} = gen_tcp:listen(
        0, [{packet, line}, {active, false}, {ip, {127,0,0,1}}]),
    {ok, {_, Port}} = inet:sockname(Listener),
    {ok, Client} = gen_tcp:connect(
        {127,0,0,1}, Port, [binary, {packet, raw}, {active, false}]),
    {ok, Server} = gen_tcp:accept(Listener),
    ok = inet:setopts(Server, [{active, 2}]),
    ok = gen_tcp:send(Client, <<"one\n">>),
    First = next_event(),
    ok = gen_tcp:send(Client, <<"two\n">>),
    Second = next_event(),
    Passive = next_event(),
    io:format("list_exhaust=~p~n",
              [{First, Second, Passive, active(Server)}]),
    gen_tcp:close(Server),
    gen_tcp:close(Client),
    gen_tcp:close(Listener),
    halt(0).
"#;

const FRAMED_BINARY_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

split([], Prefix) ->
    {proper, list_to_binary(lists:reverse(Prefix))};
split(Tail, Prefix) when is_binary(Tail) ->
    {improper, list_to_binary(lists:reverse(Prefix)), Tail};
split([Head | Tail], Prefix) ->
    split(Tail, [Head | Prefix]).

shape(Payload) when is_binary(Payload) -> {binary, Payload};
shape(Payload) -> split(Payload, []).

next_data(Socket) ->
    receive {tcp, Socket, Payload} -> Payload after 1000 -> timeout end.

main(_) ->
    {ok, Listener} = gen_tcp:listen(
        0, [binary, {packet, line}, {active, false}, {ip, {127,0,0,1}}]),
    {ok, {_, Port}} = inet:sockname(Listener),
    {ok, Client} = gen_tcp:connect(
        {127,0,0,1}, Port, [binary, {packet, raw}, {active, false}]),
    {ok, Server} = gen_tcp:accept(Listener),

    ok = inet:setopts(Server, [{header, 0}, {active, 3}]),
    ok = gen_tcp:send(Client, <<"plain\n">>),
    Plain = next_data(Server),

    ok = inet:setopts(Server, [{header, 3}]),
    ok = gen_tcp:send(Client, <<"eight\n">>),
    Improper = next_data(Server),

    ok = inet:setopts(Server, [{header, 10}]),
    ok = gen_tcp:send(Client, <<"ok\n">>),
    Proper = next_data(Server),
    Passive = receive {tcp_passive, Server} -> tcp_passive
              after 1000 -> timeout
              end,

    io:format("framed_binary=~0p~n",
              [{shape(Plain), shape(Improper), shape(Proper), Passive}]),
    gen_tcp:close(Server),
    gen_tcp:close(Client),
    gen_tcp:close(Listener),
    halt(0).
"#;

fn write_probe() -> TempFile {
    tempfile("inet-active-count", ".escript", PROBE)
}

fn write_raw_active_probe() -> TempFile {
    tempfile("inet-active-raw", ".escript", RAW_ACTIVE_PROBE)
}

fn write_list_active_probe() -> TempFile {
    tempfile("inet-active-list", ".escript", LIST_ACTIVE_PROBE)
}

fn write_framed_binary_probe() -> TempFile {
    tempfile("inet-active-framed-binary", ".escript", FRAMED_BINARY_PROBE)
}

/// The probe's captured stdout plus stderr, so a verdict comparison can report
/// diagnostics from a successful child too, not only from a failed one.
struct Run {
    stdout: String,
    stderr: String,
}

fn run(command: &Path, args: &[&std::ffi::OsStr]) -> Run {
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
    Run {
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// Keep only the probe's `tag=value` verdict lines, with the tag validated by
/// the shared projection so an incidental stdout diagnostic carrying an equals
/// sign cannot enter the inventory comparison.
fn result_lines(run: &Run) -> Vec<String> {
    tagged_lines(&run.stdout, '=')
}

impl Run {
    /// Captured output for a failure message: stdout, then stderr when the
    /// child wrote any, so diagnostics from a successful leg are not dropped.
    fn report(&self) -> String {
        if self.stderr.trim().is_empty() {
            self.stdout.clone()
        } else {
            format!("{}\n--- stderr ---\n{}", self.stdout, self.stderr)
        }
    }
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
        "pinned OTP active-count baseline changed:\n{}",
        otp.report()
    );
    assert_eq!(
        result_lines(&dream),
        result_lines(&otp),
        "DREAM classic active-count behavior diverged from OTP:\nDREAM:\n{}\nOTP:\n{}",
        dream.report(),
        otp.report()
    );
}

#[test]
fn raw_tcp_active_two_fifo_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_raw_active_probe();
    let otp = run(
        tool_bin(&otp_root, "escript").as_path(),
        &[script.as_os_str()],
    );
    let dream = run(
        dream_bin().as_path(),
        &[std::ffi::OsStr::new("escript"), script.as_os_str()],
    );

    assert_eq!(
        result_lines(&otp),
        ["raw_exhaust={{tcp,<<1>>},{tcp,<<2,3>>},tcp_passive,false}"],
        "pinned OTP raw active-count baseline changed:\n{}",
        otp.report(),
    );
    assert_eq!(
        result_lines(&dream),
        result_lines(&otp),
        "DREAM raw active-count FIFO diverged from OTP:\nDREAM:\n{}\nOTP:\n{}",
        dream.report(),
        otp.report(),
    );
}

#[test]
fn packet_line_list_active_two_fifo_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_list_active_probe();
    let otp = run(
        tool_bin(&otp_root, "escript").as_path(),
        &[script.as_os_str()],
    );
    let dream = run(
        dream_bin().as_path(),
        &[std::ffi::OsStr::new("escript"), script.as_os_str()],
    );

    assert_eq!(
        result_lines(&otp),
        ["list_exhaust={{tcp_list,<<\"one\\n\">>},{tcp_list,<<\"two\\n\">>},tcp_passive,false}"],
        "pinned OTP line/list active-count baseline changed:\n{}",
        otp.report(),
    );
    assert_eq!(
        result_lines(&dream),
        result_lines(&otp),
        "DREAM line/list active-count FIFO diverged from OTP:\nDREAM:\n{}\nOTP:\n{}",
        dream.report(),
        otp.report(),
    );
}

#[test]
fn packet_line_binary_header_shapes_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_framed_binary_probe();
    let otp = run(
        tool_bin(&otp_root, "escript").as_path(),
        &[script.as_os_str()],
    );
    let dream = run(
        dream_bin().as_path(),
        &[std::ffi::OsStr::new("escript"), script.as_os_str()],
    );

    assert_eq!(
        result_lines(&otp),
        [
            "framed_binary={{binary,<<\"plain\\n\">>},{improper,<<\"eig\">>,<<\"ht\\n\">>},{proper,<<\"ok\\n\">>},tcp_passive}"
        ],
        "pinned OTP framed binary header baseline changed:\n{}",
        otp.report(),
    );
    assert_eq!(
        result_lines(&dream),
        result_lines(&otp),
        "DREAM framed binary header behavior diverged from OTP:\nDREAM:\n{}\nOTP:\n{}",
        dream.report(),
        otp.report(),
    );
}
