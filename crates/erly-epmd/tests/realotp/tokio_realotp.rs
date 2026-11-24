//! Real-OTP integration tests for `erly-epmd-tokio`.
//!
//! Tests self-skip when `epmd` is absent on PATH. Run directly:
//!   cargo test -p erly-epmd-tokio --test realotp
//!
//! Requires `epmd` on PATH (from the `mise.toml`-pinned OTP toolchain).
//! If the binary is absent the tests print a hint and return without failing.
//!
//! Per ADR 0016's adapter-crate carve-out: adapter crates do not commit
//! oracle files. The live-differential surface is this test. The tokio
//! adapter drives the same `erly-epmd` sans-io state machine as
//! `erly-epmd-blocking`; correctness of the codec is established by
//! `erly-epmd`'s own oracle. This file confirms that the tokio I/O wiring
//! delivers the same lifecycle outcomes as the blocking sibling.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use erly_epmd::tokio::{EpmdClient, KillResponse, PortResponse, RegisterRequest};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind 0")
        .local_addr()
        .expect("local_addr")
        .port()
}

fn otp_command(program: &str) -> Command {
    match std::env::var("ERLY_OTP_VERSION") {
        Ok(version) if !version.trim().is_empty() => {
            let mut cmd = Command::new("mise");
            cmd.arg("exec")
                .arg(format!("erlang@{}", version.trim()))
                .arg("--")
                .arg(program);
            cmd
        }
        _ => Command::new(program),
    }
}

fn matrix_row_required() -> bool {
    std::env::var("ERLY_OTP_VERSION")
        .ok()
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
}

/// RAII guard that starts a private `epmd` instance and kills it on drop.
///
/// Started with `-relaxed_command_check` so `KILL_REQ` is honoured even when
/// nodes are registered; needed for lifecycle tear-down paths in tests.
struct EpmdGuard {
    child: Child,
    port: u16,
}

impl EpmdGuard {
    fn start(port: u16) -> Option<Self> {
        let child = otp_command("epmd")
            .arg("-daemon")
            .arg("-relaxed_command_check")
            .arg("-port")
            .arg(port.to_string())
            .spawn()
            .ok()?;
        // Poll until the daemon accepts TCP connections.
        // A fixed sleep races under parallel preflight load; a TCP probe is
        // deterministic. Budget: 3 seconds with 20ms inter-poll cadence.
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_ok() {
                break;
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Some(Self { child, port })
    }

    fn client(&self) -> EpmdClient {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.port);
        EpmdClient::new(addr)
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        // Best-effort: send KILL_REQ, then hard-kill the launcher pid.
        let _ = otp_command("epmd")
            .arg("-port")
            .arg(self.port.to_string())
            .arg("-kill")
            .output();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Check that `epmd` is on PATH. Returns `false` and prints a hint if not.
fn epmd_available() -> bool {
    match otp_command("epmd").arg("-version").output() {
        Ok(out) => {
            if out.status.success() || !out.stderr.is_empty() || !out.stdout.is_empty() {
                true
            } else {
                if matrix_row_required() {
                    panic!("epmd returned unexpected output for selected OTP row");
                }
                eprintln!("hint: epmd is on PATH but returned unexpected output; skipping");
                false
            }
        }
        Err(_) => {
            if matrix_row_required() {
                panic!("epmd unavailable for selected OTP row");
            }
            eprintln!(
                "hint: `epmd` not found on PATH; install OTP via `mise install` and \
                 ensure the OTP bin directory is in your PATH to run these tests"
            );
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Integration tests
// ---------------------------------------------------------------------------

/// Full lifecycle: register -> port_please -> names -> drop -> names -> kill.
///
/// Mirrors `register_port_please_names_kill_lifecycle` in
/// `erly-epmd-blocking/tests/realotp.rs`, confirming the tokio adapter
/// produces identical results against the same live daemon.
#[tokio::test]
async fn register_port_please_names_kill_lifecycle() {
    if !epmd_available() {
        return;
    }

    let port = free_port();
    let daemon = match EpmdGuard::start(port) {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on port {port}; skipping");
            return;
        }
    };

    let client = daemon.client();

    // --- register ---
    let req = RegisterRequest::new("erly_tokio_test".to_owned(), 12345);
    let reg = client
        .register(&req)
        .await
        .expect("register should succeed against real epmd");
    // Real EPMD always assigns non-zero creation; creation=0 is reserved for
    // local-encoding fast paths (ADR 0012) and never appears in an EPMD reply.
    assert!(
        reg.creation() > 0,
        "real EPMD must assign non-zero creation; got {}",
        reg.creation()
    );
    assert_eq!(reg.name(), "erly_tokio_test");
    assert_eq!(reg.listen_port(), 12345);

    // --- port_please: found ---
    let pr = client
        .port_please("erly_tokio_test")
        .await
        .expect("port_please should succeed");
    match pr {
        PortResponse::Found(node_reg) => {
            assert_eq!(node_reg.port, 12345);
            assert_eq!(node_reg.name, "erly_tokio_test");
        }
        PortResponse::NotFound { .. } => {
            panic!("port_please returned NotFound; expected Found for erly_tokio_test");
        }
    }

    // --- names: node is listed ---
    let nr = client.names().await.expect("names should succeed");
    let found = nr.entries.iter().any(|e| e.name == "erly_tokio_test");
    assert!(
        found,
        "expected erly_tokio_test in names; got: {:?}",
        nr.entries
    );

    // --- Drop registration: daemon unregisters the node ---
    drop(reg);

    // Poll until the daemon has processed the socket close.
    // Budget: 3 seconds with 50ms inter-poll cadence.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let nr_poll = client.names().await.expect("names poll should succeed");
        if !nr_poll.entries.iter().any(|e| e.name == "erly_tokio_test") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "erly_tokio_test still present in names 3s after drop"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // --- names: node is gone ---
    let nr2 = client
        .names()
        .await
        .expect("names after drop should succeed");
    let still_present = nr2.entries.iter().any(|e| e.name == "erly_tokio_test");
    assert!(
        !still_present,
        "erly_tokio_test should be gone after drop; entries: {:?}",
        nr2.entries
    );

    // --- port_please: not found after drop ---
    let pr2 = client
        .port_please("erly_tokio_test")
        .await
        .expect("port_please after drop should not error");
    assert!(
        matches!(pr2, PortResponse::NotFound { .. }),
        "expected NotFound after drop; got {pr2:?}"
    );

    // --- kill: no nodes registered, should be accepted ---
    let kr = client.kill().await.expect("kill should succeed");
    assert_eq!(
        kr,
        KillResponse::Ok,
        "kill should be accepted with no nodes"
    );

    // EpmdGuard::drop cleans up.
}

/// Verify `port_please` returns `NotFound` for a name that was never registered.
#[tokio::test]
async fn port_please_not_found_real_epmd() {
    if !epmd_available() {
        return;
    }

    let port = free_port();
    let daemon = match EpmdGuard::start(port) {
        Some(d) => d,
        None => return,
    };

    let client = daemon.client();
    let pr = client
        .port_please("no_such_node_xyz")
        .await
        .expect("port_please should not error for an unregistered node");
    assert!(
        matches!(pr, PortResponse::NotFound { .. }),
        "expected NotFound; got {pr:?}"
    );
}

/// Verify `names` returns an empty list against a freshly started daemon.
#[tokio::test]
async fn names_empty_real_epmd() {
    if !epmd_available() {
        return;
    }

    let port = free_port();
    let daemon = match EpmdGuard::start(port) {
        Some(d) => d,
        None => return,
    };

    let client = daemon.client();
    let nr = client.names().await.expect("names should succeed");
    assert!(
        nr.entries.is_empty(),
        "expected empty names from fresh daemon; got: {:?}",
        nr.entries
    );
}

/// Verify `kill` returns `Refused` when a node is registered (default mode).
///
/// EPMD rejects KILL_REQ when nodes are registered unless started with
/// `-relaxed_command_check`. This test uses a daemon started WITHOUT that
/// flag to confirm the `Refused` path surfaces correctly.
#[tokio::test]
async fn kill_refused_with_registered_node() {
    if !epmd_available() {
        return;
    }

    let port = free_port();
    // Start WITHOUT -relaxed_command_check so KILL_REQ with nodes registered
    // returns "NO".
    let child = otp_command("epmd")
        .arg("-daemon")
        .arg("-port")
        .arg(port.to_string())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(_) => return,
    };

    // Wait for daemon to be ready.
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_ok() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let client = EpmdClient::new(addr);

    // Register a node to prevent KILL_REQ from being accepted.
    let req = RegisterRequest::new("kill_guard_node".to_owned(), 9999);
    let reg = client.register(&req).await;
    if reg.is_err() {
        // Daemon came up but refused register -- skip.
        let _ = child.kill();
        return;
    }
    let _reg = reg.unwrap(); // keep registration alive

    let kr = client
        .kill()
        .await
        .expect("kill request should not I/O error");
    assert_eq!(
        kr,
        KillResponse::Refused,
        "kill should be refused while a node is registered"
    );

    // Clean up: drop registration, then kill daemon.
    drop(_reg);
    let _ = otp_command("epmd")
        .arg("-port")
        .arg(port.to_string())
        .arg("-kill")
        .output();
    let _ = child.kill();
    let _ = child.wait();
}
