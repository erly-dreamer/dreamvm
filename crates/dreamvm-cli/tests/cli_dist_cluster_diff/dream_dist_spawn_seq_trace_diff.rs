//! Full sequence-trace streams for distributed spawn acceptance and refusal,
//! with and without a token timestamp.
//! Each engine talks to the same OTP peer. The committed helper compares each
//! tracer's ordered stream separately and retains exact known identity roles.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};
use support::{otp_root, tempdir, tool_bin};

struct Peer(Child);

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run(
    otp: &Path,
    directory: &Path,
    epmd: u16,
    peer: &str,
    direction: &str,
    dream: bool,
    deadline: Instant,
) -> Output {
    let remaining = deadline.saturating_duration_since(Instant::now());
    assert!(
        !remaining.is_zero(),
        "original spawn trace leg deadline expired"
    );
    let mut command = if dream {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dreamvm"));
        command.arg("erl");
        command
    } else {
        Command::new(tool_bin(otp, "erl"))
    };
    command
        .env("ERL_EPMD_PORT", epmd.to_string())
        .env("DREAMVM_OTP_ROOT", otp)
        .args([
            "+S",
            "2",
            "-noshell",
            "-setcookie",
            "spawn_seq_cookie",
            "-sname",
        ])
        .arg(if dream {
            "seq_subject_dream"
        } else {
            "seq_subject_stock"
        })
        .arg("-pa")
        .arg(directory)
        .arg("-eval")
        .arg(format!(
            "dist_spawn_seq_probe:main(['{peer}',{direction}])."
        ));
    support::output_bounded(&mut command, remaining)
}

fn rows(output: &Output, who: &str) -> Vec<String> {
    assert!(
        output.status.success(),
        "{who} exited {:?}\nstdout:{}\nstderr:{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    let text = String::from_utf8(output.stdout.clone()).expect("probe emits UTF-8");
    let rows = text
        .lines()
        .filter_map(|line| line.strip_prefix("SPAWN_SEQ="))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(
        rows.len(),
        6,
        "{who} must retain every original case, the stamped case and the \
         graph-label control: {text}"
    );
    rows
}

fn check(direction: &str) {
    let Some(otp) = otp_root() else {
        eprintln!("pinned OTP unavailable; distributed spawn trace excluded precisely");
        return;
    };
    let directory = tempdir("dist-spawn-seq-trace");
    std::fs::write(
        directory.join("dist_spawn_seq_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("dist_spawn_seq_probe"),
    )
    .expect("write only original trace fixture");
    let port = free_port();
    let _epmd = SpawnedEpmd::start(&otp, port).expect("start private pinned EPMD");
    let hostname = support::output_bounded(
        Command::new(tool_bin(&otp, "erl")).args([
            "+S",
            "2",
            "-noshell",
            "-eval",
            "{ok,H}=inet:gethostname(),io:format(\"~s\",[H]),halt().",
        ]),
        Duration::from_secs(5),
    );
    assert!(hostname.status.success());
    let host = String::from_utf8(hostname.stdout).expect("hostname UTF-8");
    let peer_short = format!("seq_peer_{direction}");
    let peer_name = format!("{peer_short}@{host}");
    let ready = directory.join("peer-ready");
    let peer_errors = directory.join("peer-stderr");
    let stock_deadline = Instant::now() + Duration::from_secs(30);
    let mut peer = Peer(
        Command::new(tool_bin(&otp, "erl"))
            .env("ERL_EPMD_PORT", port.to_string())
            .args([
                "+S",
                "2",
                "-noshell",
                "-setcookie",
                "spawn_seq_cookie",
                "-sname",
            ])
            .arg(&peer_short)
            .arg("-pa")
            .arg(&directory)
            .arg("-eval")
            .arg(format!(
                "ok=file:write_file(\"{}\",<<\"ready\">>),receive stop -> ok end.",
                ready.display(),
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&peer_errors).expect("peer diagnostic file"))
            .spawn()
            .expect("start the constant OTP peer"),
    );
    while !matches!(std::fs::read(&ready).as_deref(), Ok(b"ready")) {
        assert!(
            peer.0.try_wait().expect("poll original peer").is_none()
                && Instant::now() < stock_deadline,
            "original peer did not finish startup: {}",
            std::fs::read_to_string(&peer_errors).unwrap_or_default(),
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let stock_output = run(
        &otp,
        &directory,
        port,
        &peer_name,
        direction,
        false,
        stock_deadline,
    );
    let stock = rows(&stock_output, "pinned OTP");
    assert!(
        stock.iter().all(|row| !row.contains("caught")),
        "original full-stream arithmetic must pass: {stock:?}"
    );
    let dream_output = run(
        &otp,
        &directory,
        port,
        &peer_name,
        direction,
        true,
        Instant::now() + Duration::from_secs(30),
    );
    let dream = rows(&dream_output, "DREAM");
    assert_eq!(
        dream,
        stock,
        "full ordered per-node trace streams differ\nDREAM stderr:{}",
        String::from_utf8_lossy(&dream_output.stderr)
    );
}

#[test]
fn outgoing_distributed_spawn_trace_matches_otp() {
    check("outgoing");
}

#[test]
fn incoming_distributed_spawn_trace_matches_otp() {
    check("incoming");
}
