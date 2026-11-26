//! Live-OTP integration tests for the blocking EPMD client.
//!
//! Each test starts its own `epmd` daemon as a foreground child, either
//! straight from PATH (self-skipping if unavailable) or through
//! `mise exec erlang@$ERLY_OTP_VERSION` when a matrix row is required
//! (panicking if startup fails). Run with the crate's `blocking` feature:
//!   cargo test -p erly-epmd --test realotp --features blocking
//!
//! Per ADR 0008's differential policy for erly format crates (the
//! format crates carry the oracles; adapter wrappers do not duplicate
//! them), no oracle files are committed here. This live test is the
//! adapter's differential surface.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use erly_epmd::blocking::{
    AddressFamily, ConnectOptions, KillResponse, PortResponse, RegisterRequest, kill, names,
    port_please, register,
};
use erly_epmd::{NodeType, Protocol};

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

/// RAII guard owning a foreground `epmd` daemon child.
struct EpmdGuard {
    child: Child,
    port: u16,
}

impl EpmdGuard {
    fn start(port: u16) -> Option<Self> {
        // Without `-daemon`, epmd serves in the foreground of the spawned
        // process itself (`epmd.c` runs `run(g)` instead of forking a
        // detached daemon), so this guard owns the daemon process
        // directly: readiness is a TCP probe that only counts while our
        // child is alive, and cleanup is kill + wait on that child.
        //
        // `-relaxed_command_check`: EPMD refuses TCP-borne KILL_REQ when
        // any node is registered (a deliberate security guard). The test
        // daemon exists to be torn down mid-lifecycle while a registration
        // is held, so the relaxed mode is what we want. Without it,
        // `kill()` returns `Ok(Refused)` and the daemon-close path is
        // never exercised.
        let mut child = otp_command("epmd")
            .arg("-relaxed_command_check")
            .arg("-port")
            .arg(port.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        // Poll until the daemon is accepting TCP connections. A fixed sleep
        // races under workspace-parallel preflight load; a TCP probe is
        // deterministic. Budget: 3 seconds with 20ms inter-poll cadence.
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            // Owned-process readiness: if a foreign listener stole the
            // port, our child failed to bind and exited, so the probe
            // must not succeed on it.
            let ours = matches!(child.try_wait(), Ok(None));
            if ours && TcpStream::connect_timeout(&addr, Duration::from_millis(50)).is_ok() {
                return Some(Self { child, port });
            }
            if !ours || Instant::now() >= deadline {
                // The guard does not exist yet, so clean up the launcher
                // here; every startup failure path kills and reaps.
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            thread::sleep(Duration::from_millis(20));
        }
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
        // The daemon is the owned foreground child: killing it closes its
        // listen socket and every registration connection it holds.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Check that a real `epmd` is reachable. Returns `false` and prints a
/// hint if not.
///
/// A real `epmd` rejects `-version` with its usage text on stderr and a
/// non-success status (`epmd.c` `get_args` -> `usage`), so that exact
/// response is the expected proof of presence. Any other failing output
/// -- a `mise exec` launcher that cannot resolve the tool, a foreign
/// program -- counts as absence so the tests skip instead of passing on
/// a broken launcher.
fn epmd_available() -> bool {
    match otp_command("epmd").arg("-version").output() {
        Ok(out) => {
            let diagnostic = String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr);
            if out.status.success() || diagnostic.contains("usage: epmd") {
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
        None if matrix_row_required() => {
            panic!("epmd daemon failed to start for the selected OTP row");
        }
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
            // The lookup record must echo the ordinary registration
            // request: Normal node type, TCP/IPv4 protocol, the 6/6
            // distribution version range, and no extra bytes.
            assert_eq!(node_reg.node_type, NodeType::Normal);
            assert_eq!(node_reg.protocol, Protocol::TcpIpv4);
            assert_eq!(node_reg.highest_version, 6);
            assert_eq!(node_reg.lowest_version, 6);
            assert!(node_reg.extra.is_empty());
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
    // querying names() until the entry is absent is deterministic. The
    // deadline is a retry budget: each names poll runs to completion inside
    // its own socket timeouts before the deadline is re-checked.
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

    // --- kill: the daemon runs with -relaxed_command_check, which
    // honours KILL_REQ regardless of registered nodes, so this asserts
    // relaxed-profile client transport. The ordinary empty-table
    // acceptance branch is covered live by the tokio refusal fixture
    // (kill_refused_with_registered_node) once its registration is
    // gone, and by the typed-daemon unit tests. ---
    let kr = kill("127.0.0.1", &opts).expect("kill should succeed");
    assert_eq!(
        kr,
        KillResponse::Ok,
        "kill should be accepted by the relaxed daemon"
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
        None if matrix_row_required() => {
            panic!("epmd daemon failed to start for the selected OTP row");
        }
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

    // The daemon accepted the shutdown above; the guard is still alive
    // until the end of this scope and then performs its cleanup (kill +
    // wait on the owned daemon child).
}
