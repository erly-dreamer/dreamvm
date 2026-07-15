//! Differential coverage for classic `inet:monitor/1` and
//! `inet:cancel_monitor/1`.
//!
//! DREAM represents classic TCP and UDP sockets as resources rather than C
//! BEAM ports, so it supplies the equivalent monitor lifecycle natively. This
//! probe compares the public behavior against the pinned OTP runtime: active
//! cancellation, explicit close, already-closed handles, invalid inputs, and
//! owner death with both normal and abnormal reasons.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use support::{dream_bin, otp_root, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

down(Ref, Socket) ->
    receive
        {'DOWN', Ref, Type, Object, Reason} -> {Type, Object =:= Socket, Reason}
    after 2000 ->
        timeout
    end.

no_down(Ref) ->
    receive
        {'DOWN', Ref, _, _, _} -> unexpected_down
    after 100 ->
        none
    end.

caught(Fun) ->
    try Fun() of Value -> {returned, Value}
    catch Class:Reason:_ -> {Class, Reason}
    end.

main(_) ->
    {ok, CancelSocket} = gen_udp:open(0, [binary]),
    CancelRef = inet:monitor(CancelSocket),
    io:format("cancel_active=~p~n", [inet:cancel_monitor(CancelRef)]),
    io:format("cancel_second=~p~n", [inet:cancel_monitor(CancelRef)]),
    gen_udp:close(CancelSocket),
    io:format("cancel_suppresses_down=~p~n", [no_down(CancelRef)]),

    {ok, Udp} = gen_udp:open(0, [binary]),
    UdpRef = inet:monitor(Udp),
    gen_udp:close(Udp),
    io:format("udp_close=~p~n", [down(UdpRef, Udp)]),
    io:format("cancel_after_down=~p~n", [inet:cancel_monitor(UdpRef)]),
    ClosedRef = inet:monitor(Udp),
    io:format("already_closed=~p~n", [down(ClosedRef, Udp)]),

    {ok, CrossSocket} = gen_udp:open(0, [binary]),
    CrossRef = inet:monitor(CrossSocket),
    CrossParent = self(),
    spawn(fun() -> CrossParent ! {foreign_cancel, inet:cancel_monitor(CrossRef)} end),
    receive {foreign_cancel, ForeignCancel} ->
        io:format("foreign_cancel=~p~n", [ForeignCancel])
    end,
    io:format("owner_cancel_after_foreign=~p~n", [inet:cancel_monitor(CrossRef)]),
    gen_udp:close(CrossSocket),
    io:format("foreign_cancel_keeps_down=~p~n", [down(CrossRef, CrossSocket)]),

    {ok, Listener} = gen_tcp:listen(0, [binary, {active, false}]),
    ListenerRef = inet:monitor(Listener),
    gen_tcp:close(Listener),
    io:format("listener_close=~p~n", [down(ListenerRef, Listener)]),

    Parent = self(),
    NormalOwner = spawn(fun() ->
        {ok, S} = gen_udp:open(0, [binary]),
        Parent ! {normal_socket, self(), S},
        receive stop -> ok end
    end),
    receive
        {normal_socket, NormalOwner, NormalSocket} ->
            NormalRef = inet:monitor(NormalSocket),
            NormalOwner ! stop,
            io:format("owner_normal=~p~n", [down(NormalRef, NormalSocket)])
    end,

    KillOwner = spawn(fun() ->
        {ok, S} = gen_udp:open(0, [binary]),
        Parent ! {kill_socket, self(), S},
        receive stop -> ok end
    end),
    receive
        {kill_socket, KillOwner, KillSocket} ->
            KillRef = inet:monitor(KillSocket),
            exit(KillOwner, kill),
            io:format("owner_kill=~p~n", [down(KillRef, KillSocket)])
    end,

    io:format("unknown_ref=~p~n", [inet:cancel_monitor(make_ref())]),
    io:format("invalid_monitor=~p~n", [caught(fun() -> inet:monitor(not_a_socket) end)]),
    io:format("invalid_cancel=~p~n", [caught(fun() -> inet:cancel_monitor(not_a_ref) end)]),
    halt(0).
"#;

fn write_probe() -> PathBuf {
    let mut path = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    path.push(format!(
        "dream-inet-monitor-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&path, PROBE).expect("write inet monitor probe");
    path
}

fn run(command: &Path, args: &[&std::ffi::OsStr]) -> String {
    let output = Command::new(command)
        .args(args)
        .env("RUST_LOG", "off")
        .output()
        .expect("run inet monitor probe");
    assert!(
        output.status.success(),
        "inet monitor probe failed: status={:?}\nstdout={}\nstderr={}",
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
fn classic_inet_monitor_lifecycle_matches_otp() {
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
        "cancel_active=true",
        "cancel_second=false",
        "cancel_suppresses_down=none",
        "udp_close={port,true,normal}",
        "cancel_after_down=false",
        "already_closed={port,true,noproc}",
        "foreign_cancel=false",
        "owner_cancel_after_foreign=false",
        "foreign_cancel_keeps_down={port,true,normal}",
        "listener_close={port,true,normal}",
        "owner_normal={port,true,normal}",
        "owner_kill={port,true,killed}",
        "unknown_ref=false",
        "invalid_monitor={error,badarg}",
        "invalid_cancel={error,badarg}",
    ];
    assert_eq!(
        result_lines(&otp),
        expected,
        "pinned OTP inet monitor baseline changed:\n{otp}"
    );
    assert_eq!(
        result_lines(&dream),
        result_lines(&otp),
        "DREAM classic inet monitor behavior diverged from OTP:\nDREAM:\n{dream}\nOTP:\n{otp}"
    );
}
