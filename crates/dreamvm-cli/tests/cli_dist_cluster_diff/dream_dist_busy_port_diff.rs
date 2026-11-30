//! Two-node differential: a busy distribution connection, against the pinned
//! OTP.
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

use dreamvm_test::toolchain::{OtpInstallation, SpawnedEpmd};

#[allow(unused_imports)]
use crate::support;
use support::OwnedChild;

const MESSAGES: u32 = 256;

// Phase caps, set from what the sender program itself waits for: its `busy_dist_port` wait is
// 20s, and the drain and report waits are 30s each. Every wait in one leg also draws on that
// leg's single budget, so a slow phase leaves less for the next and two legs plus EPMD startup
// stay inside the nextest override for this test.
const LEG: Duration = Duration::from_secs(140);
const SINK_UP: Duration = Duration::from_secs(20);
const HOSTNAME: Duration = Duration::from_secs(20);
const SENDER_READY: Duration = Duration::from_secs(25);
const SENDER_BUSY: Duration = Duration::from_secs(30);
const SENDER_DRAINED: Duration = Duration::from_secs(70);
const SENDER_EXIT: Duration = Duration::from_secs(15);

/// The time one leg has left across all its waits.
struct Budget(Instant);

impl Budget {
    fn new() -> Self {
        Self(Instant::now() + LEG)
    }

    /// `cap`, or what remains of the leg if that is less.
    fn within(&self, cap: Duration) -> Duration {
        let left = self.0.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "the leg's {LEG:?} budget is spent");
        cap.min(left)
    }
}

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

/// Waits up to `wall` for a line starting with `prefix`, keeping every line seen.
fn await_line(
    rx: &mpsc::Receiver<String>,
    prefix: &str,
    wall: Duration,
    seen: &mut Vec<String>,
) -> String {
    let deadline = Instant::now() + wall;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = rx
            .recv_timeout(left)
            .unwrap_or_else(|_| panic!("no {prefix} line within {wall:?}; saw {seen:?}"));
        seen.push(line.clone());
        if line.starts_with(prefix) {
            return line;
        }
    }
}

/// A SIGSTOPped process that is continued when this drops, so a failed wait
/// never leaves the sink frozen.
struct Paused(rustix::process::Pid);

impl Paused {
    fn stop(pid: u32) -> Self {
        let pid = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
            .expect("the sink pid is a valid pid");
        rustix::process::kill_process(pid, rustix::process::Signal::STOP)
            .unwrap_or_else(|error| panic!("stop the sink: {error}"));
        Self(pid)
    }
}

impl Drop for Paused {
    fn drop(&mut self) {
        let _ = rustix::process::kill_process(self.0, rustix::process::Signal::CONT);
    }
}

fn run(otp: &Path, dream: bool, label: &str) -> Vec<String> {
    let (_epmd, epmd_port) = SpawnedEpmd::start_on_free_port(
        &OtpInstallation::from_root(otp).expect("the pinned OTP root"),
        5,
    )
    .expect("private EPMD");
    let budget = Budget::new();
    let cookie = "busy_dist_cookie";
    let sink_name = format!("busy_sink_{label}");
    let mut sink = OwnedChild::spawn(
        Command::new(otp.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args(["-noshell", "-sname", &sink_name, "-setcookie", cookie])
            .args(["-eval", SINK])
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    );
    let sink_lines = line_channel(sink.take_stdout());
    let mut sink_seen = Vec::new();
    let announced = await_line(&sink_lines, "RPID=", budget.within(SINK_UP), &mut sink_seen);
    assert_eq!(
        announced["RPID=".len()..],
        sink.id().to_string(),
        "the sink's announced OS pid is not the process this test owns"
    );
    let hostname = support::output_bounded(
        Command::new(otp.join("bin/erl")).args([
            "-noshell",
            "-eval",
            "io:format(\"HOST|~s~n\",[element(2,inet:gethostname())]), halt().",
        ]),
        budget.within(HOSTNAME),
    );
    assert!(hostname.status.success(), "host name probe: {hostname:?}");
    // Exactly one HOST row: other output, such as a flag-supplied eval, is not the name.
    let stdout = String::from_utf8_lossy(&hostname.stdout);
    let rows: Vec<&str> = stdout
        .lines()
        .filter_map(|line| line.trim().strip_prefix("HOST|"))
        .collect();
    let [host] = rows[..] else {
        panic!("expected one HOST row, got {rows:?} in {stdout:?}");
    };
    let host = host.trim().to_owned();
    assert!(
        !host.is_empty() && !host.contains(char::is_whitespace),
        "unusable host name {host:?}"
    );

    let mut command = if dream {
        let mut command = Command::new(support::dream_bin());
        command.arg("erl");
        command
    } else {
        Command::new(otp.join("bin/erl"))
    };
    let mut sender = OwnedChild::spawn(
        command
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
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    );
    let lines = line_channel(sender.take_stdout());
    let mut seen = Vec::new();
    await_line(&lines, "READY", budget.within(SENDER_READY), &mut seen);
    let paused = Paused::stop(sink.id());
    await_line(&lines, "BUSY_SEEN", budget.within(SENDER_BUSY), &mut seen);
    drop(paused);
    await_line(
        &lines,
        "CONNECTED=",
        budget.within(SENDER_DRAINED),
        &mut seen,
    );
    let status = sender.wait_within(budget.within(SENDER_EXIT), "the sender");
    assert!(
        status.success(),
        "the sender ended with {status:?}; saw {seen:?}"
    );
    seen.into_iter()
        .filter(|l| l.contains('=') && !l.starts_with("RPID="))
        .collect()
}

#[test]
fn a_busy_connection_suspends_and_resumes_its_sender_like_otp() {
    let otp = support::otp_root().expect("requires the mise-pinned OTP");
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
