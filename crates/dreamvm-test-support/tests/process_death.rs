//! Linux child lifetimes: these tests start epmd, and the fixture pair starts erl.

#![cfg(feature = "otp-harness")]
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use dreamvm_test_support::otp_harness::{EpmdGuard, OtpFixture, OtpNodeSpec, free_port};

#[test]
fn epmd_outlives_the_thread_that_started_it() {
    if !dreamvm_test_support::otp_harness::epmd_available() {
        return;
    }
    let epmd = thread::spawn(|| EpmdGuard::start(free_port().unwrap()).expect("start epmd"))
        .join()
        .unwrap();
    thread::sleep(Duration::from_millis(200));
    let opts = erly_epmd::blocking::ConnectOptions {
        port: epmd.port(),
        ..Default::default()
    };
    erly_epmd::blocking::port_please("_thread_probe_", "127.0.0.1", &opts)
        .expect("epmd outlives caller thread");
}

fn helper(name: &str) -> (Child, Vec<u16>) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--ignored", "--nocapture"])
        .env("ERLY_HARNESS_HELPER", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    for line in BufReader::new(stdout).lines() {
        let line = line.unwrap();
        if let Some((_, ports)) = line.split_once("HARNESS_PORTS=") {
            return (
                child,
                ports
                    .split_whitespace()
                    .map(|port| port.parse().unwrap())
                    .collect(),
            );
        }
    }
    child.kill().ok();
    child.wait().unwrap();
    panic!("helper exited without reporting HARNESS_PORTS");
}

fn kill_and_expect_closed(mut child: Child, ports: &[u16], timeout: Duration) {
    // The helper process is killed and reaped here. The observation is its
    // reported listener ports refusing connections, not a handle on the
    // processes that own them.
    child.kill().unwrap();
    child.wait().unwrap();
    let deadline = Instant::now() + timeout;
    loop {
        if ports.iter().all(|port| {
            TcpStream::connect(("127.0.0.1", *port))
                .is_err_and(|error| error.kind() == std::io::ErrorKind::ConnectionRefused)
        }) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "helper children still listen on {ports:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn epmd_listener_closes_once_its_helper_process_is_killed() {
    if !dreamvm_test_support::otp_harness::epmd_available() {
        return;
    }
    let (child, ports) = helper("hold_epmd");
    kill_and_expect_closed(child, &ports, Duration::from_secs(2));
}

#[test]
fn fixture_listeners_close_once_their_helper_process_is_killed() {
    if !dreamvm_test_support::otp_harness::epmd_available()
        || !dreamvm_test_support::otp_harness::erl_available()
    {
        return;
    }
    let (child, ports) = helper("hold_fixture");
    kill_and_expect_closed(child, &ports, Duration::from_secs(5));
}

#[test]
#[ignore = "re-exec helper for process death test"]
fn hold_epmd() {
    if std::env::var("ERLY_HARNESS_HELPER").as_deref() != Ok("1") {
        return;
    }
    if !dreamvm_test_support::otp_harness::epmd_available() {
        return;
    }
    let epmd = EpmdGuard::start(free_port().unwrap()).expect("start helper epmd");
    println!("HARNESS_PORTS={}", epmd.port());
    std::io::stdout().flush().unwrap();
    std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink()).unwrap();
}

#[test]
#[ignore = "re-exec helper for process death test"]
fn hold_fixture() {
    if std::env::var("ERLY_HARNESS_HELPER").as_deref() != Ok("1") {
        return;
    }
    if !dreamvm_test_support::otp_harness::epmd_available()
        || !dreamvm_test_support::otp_harness::erl_available()
    {
        return;
    }
    let fixture = OtpFixture::start(&OtpNodeSpec::new("death_helper").with_owned_epmd())
        .expect("start helper fixture");
    let opts = erly_epmd::blocking::ConnectOptions {
        port: fixture.epmd_port(),
        ..Default::default()
    };
    let erly_epmd::blocking::PortResponse::Found(node) =
        erly_epmd::blocking::port_please("death_helper", "127.0.0.1", &opts).unwrap()
    else {
        panic!("helper node not registered")
    };
    println!("HARNESS_PORTS={} {}", fixture.epmd_port(), node.port);
    std::io::stdout().flush().unwrap();
    std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink()).unwrap();
}
