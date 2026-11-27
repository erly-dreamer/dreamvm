//! A distribution round trip between DREAM and a pinned-OTP peer must cost
//! scheduler turns, not wall-clock waits.
//!
//! One synchronous `{echo, Peer} ! {self(), I}` / `receive I` round trip is
//! timed 200 times in each direction against the pinned OTP 29.0.5 on a private
//! EPMD:
//!
//! * DREAM client, OTP echo peer;
//! * OTP client, DREAM echo peer started with `erl -noshell -eval` (the
//!   boot-eval executor);
//! * OTP client, DREAM echo peer started with `dreamvm daemon` (the serve
//!   loop).
//!
//! The pinned OTP node runs the same probe as a reference row. The assertion is
//! an absolute bound on the DREAM average rather than parity with OTP, which
//! answers in tens of microseconds.
//!
//! # What it guards
//!
//! A reply queued while the previous outbound head was still in flight used to
//! wait for the next drive call, and that call saw an idle node and blocked a
//! full 50 ms quiet-peer read window before serving it. Every round trip paid
//! that window once, so the average sat near 80 ms.
//!
//! A fourth row streams 64 KiB messages from a statically named DREAM node to
//! an OTP sink. The serve loop's fast path for an outbound head ran out after 64
//! turns and never refilled while heads kept arriving, so every later head
//! waited on a 10 ms park; the stream averaged several milliseconds a message.

#[allow(unused_imports)]
use crate::support;

use dreamvm_test::toolchain::{OtpInstallation, SpawnedEpmd};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use support::{dream_bin, otp_root, scaled, tool_bin, toolchain_path};

const ROUND_TRIPS: u32 = 200;
const COOKIE: &str = "dist_round_trip_latency_cookie";

/// Largest average round trip DREAM may take. It is not passed through
/// [`scaled`]: the cost being bounded is waiting, which does not grow with the
/// build profile, and a scaled bound would hide exactly that.
const MAX_AVERAGE_ROUND_TRIP: Duration = Duration::from_millis(20);

const BULK_MESSAGES: u32 = 200;

/// Largest average cost of one 64 KiB message streamed to a peer. The stream is
/// bounded by the sender's turns, so a wait per message shows up here at a
/// fraction of its pre-fix cost of several milliseconds.
const MAX_AVERAGE_BULK_MESSAGE: Duration = Duration::from_millis(2);

const SINK_EVAL: &str = "register(sink, spawn(fun Loop() -> receive \
                         {P, ready} -> P ! ready, Loop(); \
                         {P, done} -> P ! done, Loop(); \
                         _ -> Loop() end end)), receive after infinity -> ok end.";

const ECHO_EVAL: &str = "register(echo, spawn(fun Loop() -> receive {P, M} -> P ! M, Loop() end end)), \
                         receive after infinity -> ok end.";

struct NodeGuard {
    child: Child,
}

impl NodeGuard {
    fn start(command: &mut Command, epmd_port: u16) -> Self {
        let child = command
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_LOG", "off")
            .env("RUST_LOG", "off")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the echo peer");
        Self { child }
    }
}

impl Drop for NodeGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn otp_peer(otp_root: &Path, epmd_port: u16, short_name: &str, eval: &str) -> NodeGuard {
    let mut command = Command::new(tool_bin(otp_root, "erl"));
    command
        .env("PATH", toolchain_path(otp_root))
        .args(["-noshell", "-sname", short_name, "-setcookie", COOKIE])
        .args(["-eval", eval]);
    NodeGuard::start(&mut command, epmd_port)
}

fn otp_echo_peer(otp_root: &Path, epmd_port: u16, short_name: &str) -> NodeGuard {
    let mut command = Command::new(tool_bin(otp_root, "erl"));
    command
        .env("PATH", toolchain_path(otp_root))
        .args(["-noshell", "-sname", short_name, "-setcookie", COOKIE])
        .args(["-eval", ECHO_EVAL]);
    NodeGuard::start(&mut command, epmd_port)
}

fn dream_echo_peer(otp_root: &Path, epmd_port: u16, short_name: &str) -> NodeGuard {
    let mut command = Command::new(dream_bin());
    command
        .env("PATH", toolchain_path(otp_root))
        .env("DREAMVM_OTP_ROOT", otp_root)
        .args([
            "erl",
            "-noshell",
            "-sname",
            short_name,
            "-setcookie",
            COOKIE,
        ])
        .args(["-eval", ECHO_EVAL]);
    NodeGuard::start(&mut command, epmd_port)
}

fn dream_daemon_echo_peer(otp_root: &Path, epmd_port: u16, short_name: &str) -> NodeGuard {
    let mut command = Command::new(dream_bin());
    command
        .env("PATH", toolchain_path(otp_root))
        .env("DREAMVM_OTP_ROOT", otp_root)
        .args([
            "daemon",
            "--vm-args",
            "/dev/null",
            "--start",
            "kernel",
            "--",
        ])
        .args(["-sname", short_name, "-setcookie", COOKIE, "-noshell"])
        .args(["-eval", ECHO_EVAL]);
    NodeGuard::start(&mut command, epmd_port)
}

/// Waits for the peer's `echo` to answer, then times `ROUND_TRIPS` round trips
/// and prints the average in microseconds as `RT=<float>`.
fn client_eval(node_name: &str, peer_short_name: &str) -> String {
    format!(
        r#"
{{ok,_}} = net_kernel:start(['{node_name}', shortnames]),
true = erlang:set_cookie(node(), '{COOKIE}'),
{{ok, Host}} = inet:gethostname(),
Peer = list_to_atom("{peer_short_name}@" ++ Host),
Ready = fun Wait(0) -> timeout;
            Wait(N) -> {{echo, Peer}} ! {{self(), ready}},
                       receive ready -> ok after 500 -> Wait(N - 1) end
        end,
ok = Ready(240),
RT = fun(I) -> {{echo, Peer}} ! {{self(), I}}, receive I -> ok end end,
lists:foreach(RT, lists:seq(1, 20)),
T0 = erlang:monotonic_time(microsecond),
lists:foreach(RT, lists:seq(1, {ROUND_TRIPS})),
T1 = erlang:monotonic_time(microsecond),
io:format("RT=~p~n", [(T1 - T0) / {ROUND_TRIPS}]),
halt(0).
"#
    )
}

/// A compiled client for the bulk row, run on a statically named node so the
/// steady-state serve loop carries the stream. The same loop written as a shell
/// expression is interpreted by erl_eval, which carries the 64 KiB binary
/// through its bindings on every iteration and measures that instead of
/// distribution.
const BULK_CLIENT_SRC: &str = r#"
-module(rt_bulk_client).
-export([run/2]).

run(PeerShortName, Count) ->
    {ok, Host} = inet:gethostname(),
    Peer = list_to_atom(atom_to_list(PeerShortName) ++ "@" ++ Host),
    ok = ready(Peer, 240),
    Bin = binary:copy(<<1>>, 65536),
    T0 = erlang:monotonic_time(microsecond),
    stream(Peer, Bin, Count),
    {sink, Peer} ! {self(), done},
    receive done -> ok end,
    T1 = erlang:monotonic_time(microsecond),
    io:format("RT=~p~n", [(T1 - T0) / Count]),
    halt(0).

ready(_Peer, 0) -> timeout;
ready(Peer, N) ->
    {sink, Peer} ! {self(), ready},
    receive ready -> ok after 500 -> ready(Peer, N - 1) end.

stream(_Peer, _Bin, 0) -> ok;
stream(Peer, Bin, N) ->
    {sink, Peer} ! {msg, Bin},
    stream(Peer, Bin, N - 1).
"#;

fn average_micros(label: &str, run: &support::Run) -> f64 {
    assert!(
        !run.timed_out,
        "{label} exceeded its wall bound after {:?}:\nstdout:\n{}\nstderr:\n{}",
        run.elapsed, run.stdout, run.stderr
    );
    assert!(
        run.status.success(),
        "{label} exited with {}:\nstdout:\n{}\nstderr:\n{}",
        run.status,
        run.stdout,
        run.stderr
    );
    run.stdout
        .lines()
        .find_map(|line| line.strip_prefix("RT="))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or_else(|| panic!("{label} printed no RT line:\n{}", run.stdout))
}

fn assert_within_bound(label: &str, average_us: f64) {
    let bound = MAX_AVERAGE_ROUND_TRIP.as_secs_f64() * 1_000_000.0;
    assert!(
        average_us <= bound,
        "{label}: average round trip {average_us:.0} us exceeds {bound:.0} us"
    );
}

fn run_otp_client(otp_root: &Path, epmd_port: u16, node: &str, peer: &str) -> f64 {
    let mut command = Command::new(tool_bin(otp_root, "erl"));
    command
        .env("PATH", toolchain_path(otp_root))
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .args(["-noshell", "-setcookie", COOKIE])
        .args(["-eval", &client_eval(node, peer)]);
    let run = support::run_bounded(command, Duration::from_secs(30));
    average_micros("pinned OTP client", &run)
}

fn run_dream_client(otp_root: &Path, epmd_port: u16, node: &str, peer: &str) -> f64 {
    run_dream_client_eval(otp_root, epmd_port, &client_eval(node, peer))
}

fn run_dream_client_eval(otp_root: &Path, epmd_port: u16, eval: &str) -> f64 {
    let mut command = Command::new(dream_bin());
    command
        .env("PATH", toolchain_path(otp_root))
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .args(["erl", "-noshell", "-setcookie", COOKIE])
        .args(["-eval", eval]);
    let run = support::run_bounded(command, scaled(Duration::from_secs(12)));
    average_micros("DREAM client", &run)
}

#[test]
fn dream_round_trips_with_an_otp_echo_peer_are_not_wall_clock_bound() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let installation = OtpInstallation::from_root(&otp_root)
        .expect("support::otp_root returned an incomplete OTP installation");
    let (_epmd, epmd_port) =
        SpawnedEpmd::start_on_free_port(&installation, 8).expect("start a private pinned-OTP EPMD");
    let _peer = otp_echo_peer(&otp_root, epmd_port, "rtotppeer");

    let oracle = run_otp_client(&otp_root, epmd_port, "rtotpclient", "rtotppeer");
    let dream = run_dream_client(&otp_root, epmd_port, "rtdreamclient", "rtotppeer");
    eprintln!("DREAM client -> OTP echo: OTP {oracle:.0} us, DREAM {dream:.0} us per round trip");
    assert_within_bound("DREAM client, OTP echo", dream);
}

#[test]
fn otp_round_trips_with_a_dream_echo_peer_are_not_wall_clock_bound() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let installation = OtpInstallation::from_root(&otp_root)
        .expect("support::otp_root returned an incomplete OTP installation");
    let (_epmd, epmd_port) =
        SpawnedEpmd::start_on_free_port(&installation, 8).expect("start a private pinned-OTP EPMD");
    let _peer = dream_echo_peer(&otp_root, epmd_port, "rtdreampeer");

    let dream = run_otp_client(&otp_root, epmd_port, "rtotpclient2", "rtdreampeer");
    eprintln!("OTP client -> DREAM echo: {dream:.0} us per round trip");
    assert_within_bound("OTP client, DREAM echo", dream);
}

#[test]
fn otp_round_trips_with_a_dream_daemon_echo_peer_are_not_wall_clock_bound() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let installation = OtpInstallation::from_root(&otp_root)
        .expect("support::otp_root returned an incomplete OTP installation");
    let (_epmd, epmd_port) =
        SpawnedEpmd::start_on_free_port(&installation, 8).expect("start a private pinned-OTP EPMD");
    let _peer = dream_daemon_echo_peer(&otp_root, epmd_port, "rtdaemonpeer");

    let dream = run_otp_client(&otp_root, epmd_port, "rtotpclient3", "rtdaemonpeer");
    eprintln!("OTP client -> DREAM daemon echo: {dream:.0} us per round trip");
    assert_within_bound("OTP client, DREAM daemon echo", dream);
}

#[test]
fn dream_streams_large_messages_to_an_otp_sink_without_a_wait_per_message() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let installation = OtpInstallation::from_root(&otp_root)
        .expect("support::otp_root returned an incomplete OTP installation");
    let (_epmd, epmd_port) =
        SpawnedEpmd::start_on_free_port(&installation, 8).expect("start a private pinned-OTP EPMD");
    let _peer = otp_peer(&otp_root, epmd_port, "rtbulksink", SINK_EVAL);

    let dir = tempfile::tempdir().expect("scratch directory for the bulk client");
    support::erlc(
        &tool_bin(&otp_root, "erlc"),
        dir.path(),
        &[("rt_bulk_client", BULK_CLIENT_SRC)],
    );
    let mut command = Command::new(dream_bin());
    command
        .env("PATH", toolchain_path(&otp_root))
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .args([
            "erl",
            "-noshell",
            "-sname",
            "rtbulkclient",
            "-setcookie",
            COOKIE,
        ])
        .arg("-pa")
        .arg(dir.path())
        .args([
            "-eval",
            &format!("rt_bulk_client:run(rtbulksink, {BULK_MESSAGES})."),
        ]);
    let run = support::run_bounded(command, scaled(Duration::from_secs(15)));
    let average_us = average_micros("DREAM bulk client", &run);
    eprintln!("DREAM client -> OTP sink: {average_us:.0} us per 64 KiB message");
    let bound = MAX_AVERAGE_BULK_MESSAGE.as_secs_f64() * 1_000_000.0;
    assert!(
        average_us <= bound,
        "average bulk message {average_us:.0} us exceeds {bound:.0} us"
    );
}
