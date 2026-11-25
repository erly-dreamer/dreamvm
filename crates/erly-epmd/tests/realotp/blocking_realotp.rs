//! Real-OTP integration tests for the blocking client.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p erly-epmd --test realotp --features blocking
//!
//! Requires `epmd` on PATH (from the `mise.toml`-pinned OTP toolchain).
//! If the binary is absent the test prints a hint and returns without failing.
//!
//! Per ADR 0008's adapter-crate carve-out: adapters do not commit oracle
//! files. The live-differential surface is this test.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use erly_epmd::blocking::{
    AddressFamily, ConnectOptions, KillResponse, PortResponse, RegisterRequest, kill, names,
    port_please, register,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Find a free port by binding to port 0 and noting the OS assignment.
///
/// Racy but acceptable under parallel `cargo test` (TOCTOU between drop and re-bind).
fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind 0");
    l.local_addr().expect("local_addr").port()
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

/// RAII guard that kills `epmd` when dropped.
struct EpmdGuard {
    child: Child,
    port: u16,
}

impl EpmdGuard {
    fn start(port: u16) -> Option<Self> {
        // epmd -daemon -port <port> forks and exits immediately; the daemon
        // runs in the background. We keep a `Child` for the launcher process.
        //
        // `-relaxed_command_check`: EPMD refuses TCP-borne KILL_REQ when any
        // node is registered (a deliberate security guard). The test daemon
        // exists to be torn down mid-lifecycle while a registration is held,
        // so the relaxed mode is what we want. Without it, `kill()` returns
        // `Ok(Refused)` and the daemon-close path is never exercised.
        let child = otp_command("epmd")
            .arg("-daemon")
            .arg("-relaxed_command_check")
            .arg("-port")
            .arg(port.to_string())
            .spawn()
            .ok()?;
        // Poll until the daemon is accepting TCP connections. A fixed sleep
        // races under workspace-parallel preflight load; a TCP probe is
        // deterministic. Budget: 3 seconds with 20ms inter-poll cadence.
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_ok() {
                break;
            }
            if Instant::now() >= deadline {
                return None; // daemon never came up; caller skips the test
            }
            thread::sleep(Duration::from_millis(20));
        }
        Some(Self { child, port })
    }

    fn opts(&self) -> ConnectOptions {
        ConnectOptions {
            port: self.port,
            address: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            address_family: AddressFamily::V4,
            connect_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(5),
        }
    }

    fn opts_loopback(&self) -> ConnectOptions {
        ConnectOptions {
            port: self.port,
            address: None,
            address_family: AddressFamily::V4,
            connect_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(5),
        }
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        // Try a graceful kill first, then hard-kill the launcher child.
        // The daemon process itself is separate; we kill it via `epmd -kill`.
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
// Integration test
// ---------------------------------------------------------------------------

/// Full lifecycle: register -> port_please -> names -> drop -> names -> kill.
#[test]
fn register_port_please_names_kill_lifecycle() {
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

    let opts = daemon.opts();
    let loop_opts = daemon.opts_loopback();

    // --- register ---
    let req = RegisterRequest::new("erly_test".to_owned(), 12345);
    let reg = register(&req, &loop_opts).expect("register should succeed against real epmd");
    // The EPMD distribution protocol assigns a non-zero creation
    // at registration time. Creation=0 is reserved for local-
    // encoding fast paths (see ADR 0012) and never appears in an
    // EPMD response.
    assert!(
        reg.creation() > 0,
        "real EPMD must assign non-zero creation; got {}",
        reg.creation()
    );
    assert_eq!(reg.name(), "erly_test");
    assert_eq!(reg.listen_port(), 12345);

    // --- port_please: found ---
    let pr = port_please("erly_test", "127.0.0.1", &opts).expect("port_please should succeed");
    match pr {
        PortResponse::Found(node_reg) => {
            assert_eq!(node_reg.port, 12345);
            assert_eq!(node_reg.name, "erly_test");
        }
        PortResponse::NotFound { .. } => {
            panic!("port_please returned NotFound; expected Found for erly_test");
        }
    }

    // --- names: node is listed ---
    let nr = names("127.0.0.1", &opts).expect("names should succeed");
    let found = nr.entries.iter().any(|e| e.name == "erly_test");
    assert!(found, "expected erly_test in names; got: {:?}", nr.entries);

    // --- Drop registration: daemon unregisters the node ---
    drop(reg);

    // Poll until the daemon has processed the socket close and removed the
    // node from the registry. A fixed 100ms sleep raced under parallel load;
    // querying names() until the entry is absent is deterministic.
    // Budget: 3 seconds with 50ms inter-poll cadence.
    let unregister_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let nr_poll = names("127.0.0.1", &opts).expect("names poll should succeed");
        if !nr_poll.entries.iter().any(|e| e.name == "erly_test") {
            break;
        }
        assert!(
            Instant::now() < unregister_deadline,
            "erly_test still present in names 3s after drop"
        );
        thread::sleep(Duration::from_millis(50));
    }

    // --- names: node is gone ---
    let nr2 = names("127.0.0.1", &opts).expect("names after drop should succeed");
    let still_present = nr2.entries.iter().any(|e| e.name == "erly_test");
    assert!(
        !still_present,
        "erly_test should be gone after Drop; entries: {:?}",
        nr2.entries
    );

    // --- port_please: not found after drop ---
    let pr2 = port_please("erly_test", "127.0.0.1", &opts)
        .expect("port_please after drop should not error");
    assert!(
        matches!(pr2, PortResponse::NotFound { .. }),
        "expected NotFound after Drop; got {pr2:?}"
    );

    // --- kill: no nodes registered, should be accepted ---
    let kr = kill("127.0.0.1", &opts).expect("kill should succeed");
    assert_eq!(
        kr,
        KillResponse::Ok,
        "kill should be accepted with no nodes"
    );

    // EpmdGuard::drop cleans up.
}

/// Verify that `poll_alive` detects daemon-side closure.
#[test]
fn poll_alive_detects_daemon_close() {
    if !epmd_available() {
        return;
    }

    let port = free_port();
    let daemon = match EpmdGuard::start(port) {
        Some(d) => d,
        None => return,
    };

    let loop_opts = daemon.opts_loopback();
    let opts = daemon.opts();

    let req = RegisterRequest::new("poll_node".to_owned(), 22222);
    let mut reg = register(&req, &loop_opts).expect("register");

    // Should be alive right after registration.
    assert!(reg.poll_alive().expect("poll_alive"), "should report alive");

    // Kill the daemon; the registration socket will close. The OS may take
    // a variable time to deliver the FIN under parallel test load -- a fixed
    // sleep was previously a flake source. Poll until the close is observable
    // or a 3-second deadline expires.
    let kr = kill("127.0.0.1", &opts).expect("kill request transport");
    assert_eq!(
        kr,
        erly_epmd::blocking::KillResponse::Ok,
        "EPMD must honor KILL_REQ (daemon was started with -relaxed_command_check)",
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut alive = true;
    while std::time::Instant::now() < deadline {
        alive = reg.poll_alive().expect("poll_alive after kill");
        if !alive {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(!alive, "should report dead after daemon exit within budget");

    // Drop guard already called; no double-kill issue because EpmdGuard::drop
    // will attempt kill again and ignore the error.
}
