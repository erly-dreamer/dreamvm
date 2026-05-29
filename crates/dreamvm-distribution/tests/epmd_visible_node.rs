//! EPMD-registration / visible-node integration test (v0.5 C2).
//!
//! # What this proves
//!
//! C2 makes DREAM a *discoverable* node: `DistServer::bind` swaps C1's
//! `bind_without_epmd` for the public `bind`, which performs the EPMD
//! `ALIVE2_REQ` registration and holds it for the listener's lifetime. These
//! tests run a *real* private `epmd` daemon (from the `mise.toml`-pinned OTP)
//! and assert:
//!
//! 1. After `DistServer::bind`, a `port_please` for DREAM's name resolves the
//!    registered listen port -- i.e. a peer can now DISCOVER DREAM.
//! 2. Dropping the `DistListener` deregisters the node (the held
//!    `EpmdRegistration`'s `Drop` closes the socket; EPMD treats that as
//!    deregistration), so `port_please` then returns `NotFound`.
//! 3. A full peer-discovers-then-connects loopback: an erly initiator does the
//!    EPMD `port_please` lookup -> connects to the resolved port -> DREAM's
//!    acceptor completes the handshake. This is the "peer pings DREAM and the
//!    connection establishes" path end-to-end.
//!
//! These tests self-skip when `epmd` is absent on PATH, so headless CI without
//! the OTP toolchain never fails on them. Run directly:
//!   cargo test -p dreamvm-distribution --test epmd_visible_node
//!
//! # OTP reference
//!
//! - EPMD registration: `lib/kernel/src/erl_epmd.erl:438` (`?EPMD_ALIVE2_REQ`),
//!   `:489` (`wait_for_reg_reply`); `port_please`: `erl_epmd.erl`
//!   `?EPMD_PORT_PLEASE2_REQ`.
//! - Acceptor handshake: `lib/kernel/src/dist_util.erl:202`
//!   (`handshake_other_started/1`).

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::DistServer;
use dreamvm_process::{ProcessTable, SpawnOpts};
use erly_epmd_tokio::{EpmdClient, PortResponse};
use erly_erldist_tokio::{
    ConnectOptions, DFlag, DFlags, HandshakeIdentity, HandshakeRole, connect,
};
use erly_symbols::NodeName;

const COOKIE: &str = "epmdc2cookie";

// ---------------------------------------------------------------------------
// Private-epmd harness (mirrors erly-epmd-tokio/tests/realotp.rs)
// ---------------------------------------------------------------------------

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind 0")
        .local_addr()
        .expect("local_addr")
        .port()
}

/// Build a `Command` that runs an OTP tool through `mise exec` when an explicit
/// OTP version is pinned, falling back to a bare PATH lookup otherwise.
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

/// RAII guard that starts a private `epmd` instance and kills it on drop.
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
        // TCP-probe until the daemon accepts connections (deterministic vs sleep).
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

    fn addr(&self) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, self.port))
    }

    fn client(&self) -> EpmdClient {
        EpmdClient::new(self.addr())
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        let _ = otp_command("epmd")
            .arg("-port")
            .arg(self.port.to_string())
            .arg("-kill")
            .output();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn epmd_available() -> bool {
    match otp_command("epmd").arg("-version").output() {
        Ok(out) => out.status.success() || !out.stderr.is_empty() || !out.stdout.is_empty(),
        Err(_) => {
            eprintln!(
                "hint: `epmd` not found on PATH; install OTP via `mise install` to run \
                 the EPMD visible-node tests"
            );
            false
        }
    }
}

fn initiator_identity(node: &str) -> HandshakeIdentity {
    let name = NodeName::parse(node).expect("valid initiator node name");
    let dflags = DFlags::from_bits(
        DFlag::BigCreation.bits()
            | DFlag::Mandatory25Digest.bits()
            | DFlag::V4Nc.bits()
            | DFlag::DistHdrAtomCache.bits()
            | DFlag::ExitPayload.bits()
            | DFlag::UnlinkId.bits()
            | DFlag::SendSender.bits(),
    );
    HandshakeIdentity::new(name, 1, HandshakeRole::Initiator, dflags)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `DistServer::bind` registers with EPMD: `port_please` resolves the listen
/// port. Dropping the listener deregisters (its held `EpmdRegistration` closes).
#[tokio::test]
async fn visible_node_is_discoverable_via_port_please() {
    if !epmd_available() {
        return;
    }
    let epmd_port = free_port();
    let daemon = match EpmdGuard::start(epmd_port) {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on port {epmd_port}; skipping");
            return;
        }
    };

    let atom_table = Arc::new(AtomTable::default());
    // The short name EPMD registers is the part before '@'.
    let node_name = "dream_c2_disc@localhost";
    let short_name = "dream_c2_disc";

    let server = DistServer::with_epmd(node_name, COOKIE, atom_table, true, daemon.addr())
        .expect("valid node name");

    let listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind + EPMD registration must succeed against a live epmd");
    let registered_port = listener.epmd_registered_port();
    assert_ne!(registered_port, 0, "an ephemeral port must have been bound");

    // A peer doing port_please for DREAM's name resolves the registered port.
    let client = daemon.client();
    match client
        .port_please(short_name)
        .await
        .expect("port_please must not error")
    {
        PortResponse::Found(reg) => {
            assert_eq!(
                reg.port, registered_port,
                "port_please must return DREAM's actual registered listen port"
            );
            assert_eq!(reg.name, short_name);
        }
        PortResponse::NotFound { .. } => {
            panic!("port_please returned NotFound; DREAM must be discoverable after bind");
        }
    }

    // Drop the listener: the held EPMD registration socket closes, EPMD
    // deregisters, and port_please returns NotFound.
    drop(listener);
    // EPMD processes the close asynchronously; poll briefly for deregistration.
    let mut gone = false;
    for _ in 0..50 {
        if let Ok(PortResponse::NotFound { .. }) = client.port_please(short_name).await {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        gone,
        "dropping the DistListener must deregister DREAM from EPMD"
    );
}

/// Full peer-discovers-then-connects loopback: an erly initiator does the EPMD
/// `port_please` lookup, connects to the resolved port, and DREAM's acceptor
/// completes the handshake. This is the `net_adm:ping`-shaped path.
#[tokio::test]
async fn peer_discovers_via_epmd_then_connects() {
    if !epmd_available() {
        return;
    }
    let epmd_port = free_port();
    let daemon = match EpmdGuard::start(epmd_port) {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on port {epmd_port}; skipping");
            return;
        }
    };

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));
    let _target_pid = proc_table.spawn(SpawnOpts::default());

    // Use a literal IPv4 host so the initiator's hostname resolution of the
    // `@host` part matches the acceptor's `127.0.0.1` bind. With `@localhost`
    // the initiator resolves to `::1` (IPv6) while the acceptor binds IPv4 ->
    // ConnectionRefused. EPMD only carries the port; the host comes from the
    // node name.
    let node_name = "dream_c2_conn@127.0.0.1";

    let mut server = DistServer::with_epmd(
        node_name,
        COOKIE,
        Arc::clone(&atom_table),
        true,
        daemon.addr(),
    )
    .expect("valid node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind + EPMD registration must succeed");

    // The initiator resolves DREAM via EPMD (the discovery half), then dials.
    let initiator_epmd = daemon.addr();
    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer_c2@127.0.0.1");
        let peer = NodeName::parse("dream_c2_conn@127.0.0.1").unwrap();
        let options = ConnectOptions {
            epmd_address: initiator_epmd,
            ..ConnectOptions::default()
        };
        // `connect` does the EPMD port_please lookup internally, then handshakes.
        connect(&id, &peer, COOKIE, &options)
            .await
            .expect("initiator must discover DREAM via EPMD and complete the handshake")
    });

    let node_key = server
        .accept_one(&mut listener)
        .await
        .expect("DREAM acceptor handshake must complete");
    assert_eq!(node_key, "peer_c2@127.0.0.1");
    assert!(server.is_connected(&node_key));

    let peer_conn = initiator.await.expect("initiator task must not panic");
    let _ = peer_conn.close().await;
}
