//! Live-OTP integration tests for the tokio EPMD client.
//!
//! Each test starts its own `epmd` daemon as a foreground child, either
//! straight from PATH (self-skipping if unavailable) or through
//! `mise exec erlang@$ERLY_OTP_VERSION` when a matrix row is required
//! (panicking if startup fails). Run with the crate's `tokio` feature:
//!   cargo test -p erly-epmd --test realotp --features tokio
//!
//! The lifecycle tests mirror `blocking_realotp.rs` against this file's
//! own daemon instances: they confirm the tokio I/O wiring delivers the
//! same lifecycle outcomes as the blocking sibling. Codec correctness
//! is established by the crate's committed wire oracle.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use erly_epmd::tokio::{EpmdClient, KillResponse, PortResponse, RegisterRequest};
use erly_epmd::{NodeType, Protocol};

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

/// RAII guard owning a foreground `epmd` daemon child (started via
/// [`Self::start_relaxed`] or [`Self::start_ordinary`]).
struct EpmdGuard {
    child: Child,
    port: u16,
}

impl EpmdGuard {
    /// Start a relaxed-mode daemon for the lifecycle fixtures: KILL_REQ
    /// is honoured even while nodes are registered, so tear-down paths
    /// run mid-lifecycle.
    fn start_relaxed(port: u16) -> Option<Self> {
        Self::start_with(port, true)
    }

    /// Start an ordinary daemon (OTP's default profile: KILL_REQ is
    /// refused while nodes are registered).
    fn start_ordinary(port: u16) -> Option<Self> {
        Self::start_with(port, false)
    }

    fn start_with(port: u16, relaxed: bool) -> Option<Self> {
        // Without `-daemon`, epmd serves in the foreground of the spawned
        // process itself, so this guard owns the daemon process directly:
        // readiness is a TCP probe that only counts while our child is
        // alive, and cleanup is kill + wait on that child.
        let mut cmd = otp_command("epmd");
        if relaxed {
            cmd.arg("-relaxed_command_check");
        } else {
            // OTP also enables relaxed mode from an inherited
            // ERL_EPMD_RELAXED_COMMAND_CHECK (`epmd.c` `check_relaxed`);
            // drop it so the ordinary profile is what actually starts.
            cmd.env_remove("ERL_EPMD_RELAXED_COMMAND_CHECK");
        }
        let mut child = cmd
            .arg("-port")
            .arg(port.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        // Poll until the daemon accepts TCP connections.
        // A fixed sleep races under parallel preflight load; a TCP probe is
        // deterministic. Budget: 3 seconds with 20ms inter-poll cadence.
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            // Owned-process readiness: a foreign listener that stole the
            // port means our child failed to bind and exited.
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
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn client(&self) -> EpmdClient {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.port);
        EpmdClient::new(addr)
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
// Integration tests
// ---------------------------------------------------------------------------

/// Full lifecycle: register -> port_please -> names -> drop -> names -> kill.
///
/// Mirrors `register_port_please_names_kill_lifecycle` in
/// `blocking_realotp.rs` step for step, confirming the tokio adapter
/// produces identical results against its own live daemon instance.
#[tokio::test]
async fn register_port_please_names_kill_lifecycle() {
    if !epmd_available() {
        return;
    }

    let port = free_port();
    let daemon = match EpmdGuard::start_relaxed(port) {
        Some(d) => d,
        None if matrix_row_required() => {
            panic!("epmd daemon failed to start for the selected OTP row");
        }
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

    // Poll until the daemon has processed the socket close. The deadline
    // is a retry budget: each names poll runs to completion inside its
    // own socket timeouts before the deadline is re-checked.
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
    let daemon = match EpmdGuard::start_relaxed(port) {
        Some(d) => d,
        None if matrix_row_required() => {
            panic!("epmd daemon failed to start for the selected OTP row");
        }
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
    let daemon = match EpmdGuard::start_relaxed(port) {
        Some(d) => d,
        None if matrix_row_required() => {
            panic!("epmd daemon failed to start for the selected OTP row");
        }
        None => return,
    };

    let client = daemon.client();
    let nr = client.names().await.expect("names should succeed");
    // The empty-entry witness: the decoded 4-byte header echoes the port we
    // dialled (the client would have failed with EpmdPortMismatch otherwise),
    // and no entries follow it.
    assert_eq!(
        nr.epmd_port,
        u32::from(port),
        "fresh daemon should echo its own port in the NAMES_RESP header"
    );
    assert!(
        nr.entries.is_empty(),
        "expected empty names from fresh daemon; got: {:?}",
        nr.entries
    );
}

/// Verify `kill` returns `Refused` while a node is registered, and `Ok`
/// once the ordinary daemon's table is empty again.
///
/// EPMD rejects KILL_REQ when nodes are registered unless started with
/// `-relaxed_command_check`. This fixture starts a daemon WITHOUT that
/// flag: the first kill confirms the `Refused` path, and after the
/// registration is gone the same ordinary daemon honours the kill --
/// the empty-table acceptance branch the relaxed lifecycle fixtures
/// cannot reach.
#[tokio::test]
async fn kill_refused_with_registered_node() {
    if !epmd_available() {
        return;
    }

    let port = free_port();
    // Ordinary daemon from spawn onward: the drop guard owns the child
    // (readiness binds to its lifetime, and an assertion panic below
    // still kills and reaps it). No `-relaxed_command_check`, and no
    // inherited ERL_EPMD_RELAXED_COMMAND_CHECK either.
    let daemon = match EpmdGuard::start_ordinary(port) {
        Some(d) => d,
        None if matrix_row_required() => {
            panic!("ordinary epmd daemon failed to start for the selected OTP row");
        }
        None => {
            eprintln!("hint: could not start epmd on port {port}; skipping");
            return;
        }
    };

    let client = daemon.client();

    // Register a node to prevent KILL_REQ from being accepted.
    let req = RegisterRequest::new("kill_guard_node".to_owned(), 9999);
    let reg = client.register(&req).await;
    if reg.is_err() {
        // Daemon came up but refused register -- skip (panic under a
        // selected matrix row: a live daemon must accept a registration).
        if matrix_row_required() {
            panic!("live epmd refused a registration for the selected OTP row");
        }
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

    // With the registration gone, the ordinary (non-relaxed) daemon's
    // table is empty and the same kill is accepted: OTP honours KILL_REQ
    // only against an empty table unless started with
    // -relaxed_command_check (epmd_srv.c).
    drop(_reg);
    let empty_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let nr = client.names().await.expect("names poll should succeed");
        if nr.entries.is_empty() {
            break;
        }
        assert!(
            Instant::now() < empty_deadline,
            "kill_guard_node still registered 3s after drop"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let kr_empty = client.kill().await.expect("kill should succeed");
    assert_eq!(
        kr_empty,
        KillResponse::Ok,
        "an ordinary daemon with an empty table accepts the kill"
    );

    // The accepted kill already stopped the daemon; the guard's Drop
    // reaps the owned child at scope exit.
}
