//! `monitor/2,3` must deliver exactly one DOWN for every local target, however
//! the target's exit races the monitor, against pinned OTP 29.0.5.
//!
//! Four shapes over thousands of iterations: a live target released after the
//! monitor, a self-exiting target monitored immediately (the exit races the
//! monitor), and a target that is already dead when monitored (`noproc`).
//! OTP never loses a DOWN. With more than one scheduler DREAM can lose one when
//! the target is exiting or exited, so the observer's `receive` times out.

#![cfg(unix)]

mod support;

use std::process::Command;

use support::{dream_bin, otp_root};

const ITERATIONS: u32 = 4000;

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell +S 4:4
main([N0]) ->
    N = list_to_integer(N0),
    process_flag(trap_exit, true),
    Lost = [{live, count(N, fun live/0)},
            {racing, count(N, fun racing/0)},
            {dead, count(N, fun dead/0)},
            {tagged, count(N, fun tagged/0)},
            {linked, count(N, fun linked/0)}],
    io:format("LOST=~w~n", [Lost]).

count(N, Shape) ->
    lists:foldl(fun(_, Acc) -> Acc + Shape() end, 0, lists:seq(1, N)).

live() ->
    P = spawn(fun() -> receive go -> ok end end),
    monitor(process, P),
    P ! go,
    await().

racing() ->
    P = spawn(fun() -> ok end),
    monitor(process, P),
    await().

dead() ->
    P = spawn(fun() -> ok end),
    timer:sleep(1),
    monitor(process, P),
    await().

tagged() ->
    P = spawn(fun() -> ok end),
    monitor(process, P, [{tag, {c, 1}}]),
    await().

%% A link to an exiting or dead pid must still answer with an EXIT message
%% (reason normal or noproc) for a trapping linker.
linked() ->
    P = spawn(fun() -> ok end),
    link(P),
    receive {'EXIT', P, _} -> 0
    after 500 -> 1
    end.

await() ->
    receive {_, _, process, _, _} -> 0
    after 500 -> 1
    end.
"#;

fn lost_line(output: &std::process::Output, who: &str) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{who} failed; status={:?} stdout={stdout} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
        .lines()
        .find(|line| line.starts_with("LOST="))
        .unwrap_or_else(|| panic!("{who} printed no LOST= line; got {stdout:?}"))
        .to_string()
}

#[test]
fn every_local_monitor_delivers_its_down_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("monitor-down", ".escript", DRIVER);
    let n = ITERATIONS.to_string();

    let otp = Command::new(otp_root.join("bin/escript"))
        .arg(&script)
        .arg(&n)
        .output()
        .expect("run OTP escript");
    let dream = Command::new(dream_bin())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .arg("escript")
        .arg(&script)
        .arg(&n)
        .output()
        .expect("run DREAM escript");

    let none = "LOST=[{live,0},{racing,0},{dead,0},{tagged,0},{linked,0}]";
    assert_eq!(lost_line(&otp, "OTP"), none, "OTP never loses a DOWN");
    assert_eq!(
        lost_line(&dream, "DREAM"),
        none,
        "a monitor on a local pid must always deliver its DOWN, including when \
         the target is exiting or already dead"
    );
}
