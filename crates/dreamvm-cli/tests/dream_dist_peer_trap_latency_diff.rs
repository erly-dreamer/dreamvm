//! A quiet distribution peer must not become a per-iteration scheduler park.
//!
//! The pinned OTP 29.0.5 reference and DREAM run the same probe against one
//! constant C BEAM peer on a private EPMD. Each node measures trapping file
//! operations and a one-millisecond receive timer before and after connecting
//! the peer. A pure-computation row controls for unrelated whole-VM slowdown.
//!
//! The assertion is on the latency added by the connection, not absolute
//! parity with C BEAM. DREAM's file layer has different baseline cost, while a
//! fixed 50 ms quiet-peer read is a distinct regime on both the file-trap and
//! timer rows.

mod support;

use dreamvm_test_toolchain::{OtpInstallation, SpawnedEpmd};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use support::{dream_bin, otp_root, scaled, tempfile, tool_bin, toolchain_path};

const MAX_QUIET_PEER_DELTA_US: f64 = 20_000.0;
const TIMED_ROWS: [&str; 3] = ["file_info", "file_open", "after_1ms"];

struct PeerGuard {
    child: Child,
}

impl PeerGuard {
    fn start(otp_root: &Path, epmd_port: u16, short_name: &str, cookie: &str) -> Self {
        let child = Command::new(tool_bin(otp_root, "erl"))
            .env("PATH", toolchain_path(otp_root))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-sname",
                short_name,
                "-setcookie",
                cookie,
                "-eval",
                "receive after infinity -> ok end.",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the constant pinned-OTP peer");
        Self { child }
    }
}

impl Drop for PeerGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Run {
    status: ExitStatus,
    stdout: String,
    stderr: String,
    elapsed: Duration,
    timed_out: bool,
}

fn run_bounded(mut command: Command, wall: Duration) -> Run {
    let started = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded quiet-peer probe");
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll bounded quiet-peer probe") {
            Some(_) => break,
            None if started.elapsed() >= wall => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(25)),
        }
    }
    let output = child
        .wait_with_output()
        .expect("collect bounded quiet-peer probe");
    Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        elapsed: started.elapsed(),
        timed_out,
    }
}

fn assert_completed(label: &str, run: &Run) {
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
}

#[derive(Debug)]
struct Sample {
    phase: String,
    row: String,
    micros: f64,
}

fn samples(output: &str) -> Vec<Sample> {
    output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("QL="))
        .map(|line| {
            let mut fields = line.split('|');
            let phase = fields.next().expect("timing phase").to_owned();
            let row = fields.next().expect("timing row").to_owned();
            let micros = fields
                .next()
                .expect("timing value")
                .parse::<f64>()
                .expect("numeric timing value");
            assert!(fields.next().is_none(), "unexpected timing fields: {line}");
            Sample { phase, row, micros }
        })
        .collect()
}

fn lookup(rows: &[Sample], phase: &str, row: &str) -> f64 {
    rows.iter()
        .find(|sample| sample.phase == phase && sample.row == row)
        .map(|sample| sample.micros)
        .unwrap_or_else(|| panic!("missing {phase}/{row} timing row: {rows:#?}"))
}

fn assert_no_quiet_peer_park(label: &str, run: &Run) -> Vec<(String, f64)> {
    assert_completed(label, run);
    let rows = samples(&run.stdout);
    assert_eq!(
        rows.len(),
        8,
        "{label} must report both phases for every row:\n{}",
        run.stdout
    );

    let control_before = lookup(&rows, "before", "pure_compute");
    let control_after = lookup(&rows, "after", "pure_compute");
    assert!(
        control_after < control_before.max(1.0) * 10.0 + 5_000.0,
        "{label}'s pure-computation control moved from {control_before:.0} us to \
         {control_after:.0} us after connect, so this run does not isolate the \
         quiet-peer wait:\n{}",
        run.stdout
    );

    TIMED_ROWS
        .iter()
        .map(|row| {
            let before = lookup(&rows, "before", row);
            let after = lookup(&rows, "after", row);
            let added = (after - before).max(0.0);
            assert!(
                added < MAX_QUIET_PEER_DELTA_US,
                "{label} added {added:.0} us per {row} after one quiet peer \
                 connected ({before:.0} us before, {after:.0} us after). A \
                 fixed 50 ms peer read is being paid by scheduler work:\n{}",
                run.stdout
            );
            ((*row).to_owned(), added)
        })
        .collect()
}

fn probe_eval(node_name: &str, peer_short_name: &str, cookie: &str, probe_file: &Path) -> String {
    let probe_file = probe_file
        .to_str()
        .expect("temporary probe-file path is UTF-8")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!(
        r#"
{{ok,_}} = net_kernel:start(['{node_name}', shortnames]),
true = erlang:set_cookie(node(), '{cookie}'),
{{ok, Host}} = inet:gethostname(),
Peer = list_to_atom("{peer_short_name}@" ++ Host),
ProbeFile = "{probe_file}",
N = 30,
Time = fun(Fun, Count) ->
    T0 = erlang:monotonic_time(microsecond),
    lists:foreach(fun(_) -> Fun() end, lists:seq(1, Count)),
    T1 = erlang:monotonic_time(microsecond),
    (T1 - T0) / Count
end,
Rows = [
  {{file_info, fun() -> {{ok,_}} = file:read_file_info(ProbeFile), ok end}},
  {{file_open, fun() -> {{ok,H}} = file:open(ProbeFile, [read,raw]),
                         ok = file:close(H) end}},
  {{after_1ms, fun() -> receive after 1 -> ok end end}},
  {{pure_compute, fun() -> lists:sum(lists:seq(1, 2000)), ok end}}
],
Phase = fun(Tag) ->
    lists:foreach(fun({{_, F}}) -> Time(F, 3) end, Rows),
    lists:foreach(fun({{Name, F}}) ->
        io:format("QL=~s|~s|~.1f~n", [Tag, Name, Time(F, N)])
    end, Rows)
end,
Phase("before"),
Ping = fun Again(0) -> pang;
           Again(Attempts) ->
               case net_adm:ping(Peer) of
                   pong -> pong;
                   pang -> timer:sleep(100), Again(Attempts - 1)
               end
       end,
pong = Ping(50),
true = lists:member(Peer, nodes()),
timer:sleep(100),
Phase("after"),
halt(0).
"#
    )
}

#[test]
fn quiet_peer_does_not_park_traps_or_receive_timers() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let installation = OtpInstallation::from_root(&otp_root)
        .expect("support::otp_root returned an incomplete OTP installation");
    let (_epmd, epmd_port) = SpawnedEpmd::start_on_free_port(&installation, 8, false)
        .expect("start a private pinned-OTP EPMD");
    let cookie = "quiet_peer_latency_cookie";
    let peer_short_name = "quietpeer";
    let _peer = PeerGuard::start(&otp_root, epmd_port, peer_short_name, cookie);
    let probe_file = tempfile(
        "quiet-peer-latency",
        ".txt",
        b"same test-owned file for pinned OTP and DREAM\n",
    );

    let mut oracle = Command::new(tool_bin(&otp_root, "erl"));
    oracle
        .env("PATH", toolchain_path(&otp_root))
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .args([
            "-noshell",
            "-setcookie",
            cookie,
            "-eval",
            &probe_eval("quietref", peer_short_name, cookie, &probe_file),
        ]);
    let oracle = run_bounded(oracle, Duration::from_secs(30));
    let oracle_deltas = assert_no_quiet_peer_park("pinned OTP 29.0.5", &oracle);

    let mut dream = Command::new(dream_bin());
    dream
        .env("PATH", toolchain_path(&otp_root))
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .args([
            "erl",
            "-noshell",
            "-setcookie",
            cookie,
            "-eval",
            &probe_eval("quietdream", peer_short_name, cookie, &probe_file),
        ]);
    let dream = run_bounded(dream, scaled(Duration::from_secs(12)));
    let dream_deltas = assert_no_quiet_peer_park("DREAM", &dream);

    eprintln!("quiet-peer added latency (us): OTP {oracle_deltas:?}; DREAM {dream_deltas:?}");
}
