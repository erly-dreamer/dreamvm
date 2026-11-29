//! `dreamvm cluster` probes.

#[allow(unused_imports)]
use crate::support;

use predicates::prelude::*;
use support::cli::dreamvm_cli;

// ---------------------------------------------------------------------------
// `cluster` subcommand (v0.5 Z1)
// ---------------------------------------------------------------------------

#[test]
fn cluster_ping_unreachable_peer_reports_pang() {
    // No peer is listening, so the dial fails: `cluster ping` prints `pang`
    // (the net_adm:ping value) and uses the unreachable exit class, never a
    // panic. Self-contained: it does not require EPMD to be running because the
    // EPMD lookup itself failing is a connect failure -> pang.
    dreamvm_cli()
        .args([
            "cluster",
            "ping",
            "definitely_not_running@127.0.0.1",
            "--cookie",
            "x",
        ])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("pang"));
}

#[test]
fn cluster_probes_validate_epmd_address() {
    for subcommand in ["ping", "nodes", "status"] {
        dreamvm_cli()
            .args([
                "cluster",
                subcommand,
                "peer@127.0.0.1",
                "--cookie",
                "x",
                "--epmd-address",
                "not-a-socket-address",
            ])
            .assert()
            .code(2)
            .stderr(predicate::str::contains("--epmd-address must be"));
    }
}

#[test]
fn cluster_rpc_prints_the_reply_in_erlang_term_syntax() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let otp_root = support::otp_root().expect("pinned OTP peer");
    let epmd_port = dreamvm_test::toolchain::free_port();
    let epmd = dreamvm_test::toolchain::SpawnedEpmd::start(&otp_root, epmd_port)
        .expect("private EPMD");
    let peer_name = format!("rpc_print_{}@127.0.0.1", std::process::id());
    let mut peer = Command::new(otp_root.join("bin/erl"))
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .args(["-noshell", "-name", &peer_name, "-setcookie", "rpc-print"])
        .args(["-eval", "receive after 30000 -> halt() end."])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start OTP peer");
    let epmd_address = format!("127.0.0.1:{epmd_port}");
    let rpc = |args: &[&str]| {
        let mut command = Command::new(support::dream_bin());
        command
            .args(["cluster", "rpc", &peer_name])
            .args(args)
            .args(["--cookie", "rpc-print", "--epmd-address", &epmd_address]);
        support::output_bounded(&mut command, Duration::from_secs(10))
    };
    // The peer registers with EPMD shortly after it starts.
    let deadline = Instant::now() + Duration::from_secs(15);
    let reply = loop {
        let output = rpc(&["erlang", "make_tuple", "--arg", "2", "--arg", "ok"]);
        if output.status.success() || Instant::now() >= deadline {
            break output;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let node = rpc(&["erlang", "node"]);
    let _ = peer.kill();
    let _ = peer.wait();
    drop(epmd);
    assert!(
        reply.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&reply.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&reply.stdout), "{ok, ok}\n");
    assert_eq!(
        String::from_utf8_lossy(&node.stdout),
        format!("'{peer_name}'\n")
    );
}
