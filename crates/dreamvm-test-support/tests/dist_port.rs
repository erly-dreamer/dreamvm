//! Live evidence that pinning a released port can lose a bind race.

#![cfg(feature = "otp-harness")]
use std::net::TcpListener;
use std::process::Stdio;
use std::time::{Duration, Instant};

use dreamvm_test_support::otp_harness::{EpmdGuard, free_port, otp_command};

#[test]
fn a_node_pinned_to_a_port_another_process_holds_does_not_start() {
    if !dreamvm_test_support::otp_harness::epmd_available()
        || !dreamvm_test_support::otp_harness::erl_available()
    {
        return;
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let epmd = EpmdGuard::start(free_port().unwrap()).expect("start epmd");
    let mut child = otp_command("erl")
        .args([
            "-name",
            "pinned_held@127.0.0.1",
            "-noshell",
            "-noinput",
            "-start_epmd",
            "false",
            "-kernel",
            "inet_dist_listen_min",
            &port,
            "-kernel",
            "inet_dist_listen_max",
            &port,
            "-eval",
            "timer:sleep(infinity).",
        ])
        .env("ERL_EPMD_PORT", epmd.port().to_string())
        .env("ERL_CRASH_DUMP_SECONDS", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let exited = child.try_wait().unwrap().is_some();
    if !exited {
        child.kill().unwrap();
    }
    let output = child.wait_with_output().unwrap();
    assert!(exited, "pinned node did not exit within 10 s");
    assert!(
        !output.status.success(),
        "pinned node exited successfully; a failed dist bind must fail the VM"
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("eaddrinuse")
            || String::from_utf8_lossy(&output.stderr).contains("eaddrinuse")
    );
    let opts = erly_epmd::blocking::ConnectOptions {
        port: epmd.port(),
        ..Default::default()
    };
    assert!(matches!(
        erly_epmd::blocking::port_please("pinned_held", "127.0.0.1", &opts).unwrap(),
        erly_epmd::blocking::PortResponse::NotFound { .. }
    ));
}
