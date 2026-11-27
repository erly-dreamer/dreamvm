//! Two-node differential: a busy distribution connection, against pinned OTP
//! 29.0.5.
//!
//! # What it proves
//!
//! With `+zdbbl 1` and the receiving node stopped (`SIGSTOP`), a sender that
//! keeps sending fills the connection's output queue. As in OTP
//! (`erts_dsig_send`), the sender then suspends and each `busy_dist_port`
//! system monitor hears of it, `erlang:send/3` with `nosuspend` refuses, and
//! `erlang:system_info(dist_buf_busy_limit)` reports the limit. Once the
//! receiver continues, the sender resumes and every message arrives in order
//! over the same connection.
//!
//! OTP's event names the connection's controller port; a DREAM connection has
//! none, so the comparison records only that the event names the suspended
//! sender. The sender's status is sampled a second after that event, once the
//! socket buffers have stopped absorbing output and the sender stays suspended.
//!
//! # Topology
//!
//! A private EPMD, an OTP sink node `R`, and the node under test (OTP `erl`,
//! then `dreamvm erl`). The test stops and continues `R`, paced by the node
//! under test's stdout.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};

#[allow(unused_imports)]
use crate::support;

const MESSAGES: u32 = 256;

const SINK: &str = "register(sink, self()), \
    io:format(\"RPID=~s~n\", [os:getpid()]), \
    Loop = fun L(Next, Ordered) -> \
        receive \
            {I, Bin} when is_integer(I), is_binary(Bin) -> L(Next + 1, Ordered andalso I =:= Next); \
            {report, From} -> From ! {sunk, Next - 1, Ordered}, L(Next, Ordered); \
            _ -> L(Next, Ordered) \
        after 90000 -> ok \
        end \
    end, \
    Loop(1, true), \
    halt().";

fn sender_eval(sink: &str) -> String {
    format!(
        "R = '{sink}', pong = net_adm:ping(R), Self = self(), \
         io:format(\"LIMIT=~p~n\", [erlang:system_info(dist_buf_busy_limit)]), \
         spawn(fun() -> erlang:system_monitor(self(), [busy_dist_port]), Self ! mon_ready, \
                        receive {{monitor, P, busy_dist_port, _}} -> Self ! {{busy, P}} end end), \
         receive mon_ready -> ok end, \
         io:format(\"READY~n\"), \
         timer:sleep(1500), \
         Bin = binary:copy(<<7>>, 262144), \
         Sender = spawn(fun() -> [{{sink, R}} ! {{I, Bin}} || I <- lists:seq(1, {MESSAGES})], \
                                 Self ! sender_done end), \
         Busy = receive {{busy, P}} -> P =:= Sender after 20000 -> none end, \
         io:format(\"BUSY_EVENT_NAMES_SENDER=~p~n\", [Busy]), \
         timer:sleep(1000), \
         io:format(\"SENDER_STATUS=~p~n\", [element(2, process_info(Sender, status))]), \
         io:format(\"NOSUSPEND=~p~n\", [erlang:send({{sink, R}}, probe, [nosuspend])]), \
         io:format(\"BUSY_SEEN~n\"), \
         receive sender_done -> io:format(\"SENDER=done~n\") \
         after 30000 -> io:format(\"SENDER=stuck~n\") end, \
         {{sink, R}} ! {{report, self()}}, \
         receive {{sunk, N, Ordered}} -> io:format(\"SUNK=~p/~p~n\", [N, Ordered]) \
         after 30000 -> io:format(\"SUNK=timeout~n\") end, \
         io:format(\"CONNECTED=~p~n\", [lists:member(R, nodes())]), \
         halt()."
    )
}

fn signal(pid: &str, sig: &str) {
    let status = Command::new("kill")
        .args([sig, pid])
        .status()
        .expect("signal the sink");
    assert!(status.success(), "kill {sig} {pid} failed");
}

/// Reads `child`'s stdout lines into a channel.
fn line_channel(stdout: std::process::ChildStdout) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line.trim().to_owned()).is_err() {
                break;
            }
        }
    });
    rx
}

fn await_line(rx: &mpsc::Receiver<String>, prefix: &str, seen: &mut Vec<String>) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = rx
            .recv_timeout(left)
            .unwrap_or_else(|_| panic!("no {prefix} line; saw {seen:?}"));
        seen.push(line.clone());
        if line.starts_with(prefix) {
            return line;
        }
    }
}

fn run(otp: &Path, dream: bool, label: &str) -> Vec<String> {
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(otp, epmd_port).expect("private EPMD");
    let cookie = "busy_dist_cookie";
    let sink_name = format!("busy_sink_{label}");
    let mut sink = Command::new(otp.join("bin/erl"))
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .args(["-noshell", "-sname", &sink_name, "-setcookie", cookie])
        .args(["-eval", SINK])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the sink");
    let sink_lines = line_channel(sink.stdout.take().expect("sink stdout"));
    let mut sink_seen = Vec::new();
    let sink_pid = await_line(&sink_lines, "RPID=", &mut sink_seen)["RPID=".len()..].to_owned();
    let host = String::from_utf8_lossy(
        &Command::new(otp.join("bin/erl"))
            .args([
                "-noshell",
                "-eval",
                "io:format(\"~s\",[element(2,inet:gethostname())]), halt().",
            ])
            .stdin(Stdio::null())
            .output()
            .expect("resolve the host name")
            .stdout,
    )
    .trim()
    .to_owned();

    let mut command = if dream {
        let mut command = Command::new(support::dream_bin());
        command.arg("erl");
        command
    } else {
        Command::new(otp.join("bin/erl"))
    };
    let mut sender = command
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAMVM_OTP_ROOT", otp)
        .env("RUST_LOG", "off")
        .args([
            "+zdbbl",
            "1",
            "-noshell",
            "-sname",
            &format!("busy_sender_{label}"),
        ])
        .args(["-setcookie", cookie])
        .args(["-eval", &sender_eval(&format!("{sink_name}@{host}"))])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the node under test");
    let lines = line_channel(sender.stdout.take().expect("sender stdout"));
    let mut seen = Vec::new();
    await_line(&lines, "READY", &mut seen);
    signal(&sink_pid, "-STOP");
    let busy = await_line(&lines, "BUSY_SEEN", &mut seen);
    signal(&sink_pid, "-CONT");
    drop(busy);
    await_line(&lines, "CONNECTED=", &mut seen);
    let _ = sender.wait();
    let _ = sink.kill();
    let _ = sink.wait();
    seen.into_iter()
        .filter(|l| l.contains('=') && !l.starts_with("RPID="))
        .collect()
}

#[test]
fn a_busy_connection_suspends_and_resumes_its_sender_like_otp() {
    let otp = support::otp_root().expect("requires the mise-pinned OTP 29.0.5");
    let oracle = run(&otp, false, "otp");
    assert_eq!(
        oracle,
        [
            "LIMIT=1024".to_owned(),
            "BUSY_EVENT_NAMES_SENDER=true".to_owned(),
            "SENDER_STATUS=suspended".to_owned(),
            "NOSUSPEND=nosuspend".to_owned(),
            "SENDER=done".to_owned(),
            format!("SUNK={MESSAGES}/true"),
            "CONNECTED=true".to_owned(),
        ],
        "the pinned oracle must suspend the sender on a busy connection"
    );
    assert_eq!(
        run(&otp, true, "dream"),
        oracle,
        "DREAM must suspend and resume a busy connection's sender as OTP does"
    );
}
