//! Differential coverage for the classic `inet:info/1` `monitors` field.
//!
//! OTP's field describes processes monitored *by* the inet port. It is not the
//! `monitored_by` list of processes that called `inet:monitor/1`.

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use support::{dream_bin, otp_root, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

show(Label, Socket) ->
    io:format("~s=~p~n", [Label, maps:get(monitors, inet:info(Socket))]).

main(_) ->
    {ok, Socket} = gen_udp:open(0, [binary, {active, false}]),
    show("initial", Socket),

    Ref1 = inet:monitor(Socket),
    show("one_watcher", Socket),
    Ref2 = inet:monitor(Socket),
    show("two_watches", Socket),
    io:format("cancel_one=~p~n", [inet:cancel_monitor(Ref1)]),
    show("after_cancel", Socket),

    Parent = self(),
    Child = spawn(fun() ->
        ChildRef = inet:monitor(Socket),
        Parent ! {child_ready, self(), ChildRef},
        receive stop -> ok end
    end),
    ChildMon = erlang:monitor(process, Child),
    receive {child_ready, Child, ChildRef} ->
        show("with_child_watcher", Socket),
        Child ! stop,
        receive {'DOWN', ChildMon, process, Child, normal} -> ok end,
        show("after_child_exit", Socket),
        io:format("cancel_dead_child_ref=~p~n",
                  [inet:cancel_monitor(ChildRef)])
    end,

    spawn(fun() -> Parent ! {foreign_cancel, inet:cancel_monitor(Ref2)} end),
    receive {foreign_cancel, Value} ->
        io:format("foreign_cancel=~p~n", [Value])
    end,
    show("after_foreign_cancel", Socket),
    io:format("owner_cancel_after_foreign=~p~n",
              [inet:cancel_monitor(Ref2)]),
    show("after_owner_cancel_attempt", Socket),

    gen_udp:close(Socket),
    io:format("closed=~p~n", [inet:info(Socket)]),
    halt(0).
"#;

fn write_probe() -> PathBuf {
    let mut path = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    path.push(format!(
        "dream-inet-info-monitors-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&path, PROBE).expect("write inet info monitor probe");
    path
}

fn run(command: &Path, args: &[&std::ffi::OsStr]) -> String {
    let output = Command::new(command)
        .args(args)
        .env("RUST_LOG", "off")
        .output()
        .expect("run inet info monitor probe");
    assert!(
        output.status.success(),
        "inet info monitor probe failed: status={:?}\nstdout={}\nstderr={}",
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
fn classic_inet_info_monitor_metadata_matches_otp() {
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
        "initial=[]",
        "one_watcher=[]",
        "two_watches=[]",
        "cancel_one=true",
        "after_cancel=[]",
        "with_child_watcher=[]",
        "after_child_exit=[]",
        "cancel_dead_child_ref=false",
        "foreign_cancel=false",
        "after_foreign_cancel=[]",
        "owner_cancel_after_foreign=false",
        "after_owner_cancel_attempt=[]",
        "closed=#{states => [closed]}",
    ];
    assert_eq!(
        result_lines(&otp),
        expected,
        "pinned OTP inet info monitor baseline changed:\n{otp}"
    );
    assert_eq!(
        result_lines(&dream),
        result_lines(&otp),
        "DREAM inet info monitor metadata diverged from OTP:\nDREAM:\n{dream}\nOTP:\n{otp}"
    );
}
