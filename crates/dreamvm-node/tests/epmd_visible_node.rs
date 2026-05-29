//! Visible-node EPMD integration test for the node coordinator (v0.5 C2).
//!
//! # What this proves
//!
//! `DreamNode::listen` makes DREAM discoverable: it binds a distribution
//! listener via a `DistServer` acceptor and registers the node name with EPMD
//! (`ALIVE2_REQ`), holding the registration for the node's lifetime. Against a
//! real private `epmd` (from the `mise.toml`-pinned OTP) this asserts:
//!
//! 1. After `listen`, a `port_please` for DREAM's name resolves the registered
//!    listen port (peer discovery works), and `is_published` reflects the
//!    configured visibility.
//! 2. A full peer-discovers-then-connects round-trip: an erly initiator does the
//!    EPMD lookup, connects, and `DreamNode::accept_one` completes the acceptor
//!    handshake -- the coordinator-level "peer pings DREAM and connects" path.
//! 3. `stop_listening` deregisters the node (the held registration drops).
//!
//! Self-skips when `epmd` is absent on PATH. Run directly:
//!   cargo test -p dreamvm-node --test epmd_visible_node
//!
//! # OTP reference
//!
//! EPMD registration: `lib/kernel/src/erl_epmd.erl:438` (`?EPMD_ALIVE2_REQ`).
//! Acceptor handshake: `lib/kernel/src/dist_util.erl:202`.

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_node::DreamNode;
use erly_epmd_tokio::{EpmdClient, PortResponse};
use erly_erldist_tokio::{
    ConnectOptions, DFlag, DFlags, HandshakeIdentity, HandshakeRole, connect,
};
use erly_symbols::NodeName;

const COOKIE: &str = "nodeepmdc2";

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
                 the visible-node tests"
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

/// `DreamNode::listen` registers a visible node with EPMD; `port_please`
/// resolves the registered port, and `stop_listening` deregisters it.
#[tokio::test]
async fn listen_registers_visible_node_and_stop_deregisters() {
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
    let node_name = "dream_node_c2@localhost";
    let short_name = "dream_node_c2";

    let mut node = DreamNode::with_epmd(node_name, COOKIE, atom_table, daemon.addr())
        .expect("valid node name")
        .with_visibility(true);
    assert!(
        node.is_published(),
        "with_visibility(true) must set published"
    );
    assert!(!node.is_listening(), "no listener before listen()");

    let port = node
        .listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("listen + EPMD registration must succeed");
    assert!(node.is_listening());
    assert_eq!(node.listen_port(), Some(port));

    let client = daemon.client();
    match client
        .port_please(short_name)
        .await
        .expect("port_please must not error")
    {
        PortResponse::Found(reg) => {
            assert_eq!(
                reg.port, port,
                "EPMD must return the registered listen port"
            );
            assert_eq!(reg.name, short_name);
        }
        PortResponse::NotFound { .. } => {
            panic!("DREAM must be discoverable via port_please after listen()");
        }
    }

    // stop_listening drops the held registration -> EPMD deregisters.
    node.stop_listening();
    assert!(!node.is_listening());
    let mut gone = false;
    for _ in 0..50 {
        if let Ok(PortResponse::NotFound { .. }) = client.port_please(short_name).await {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(gone, "stop_listening must deregister DREAM from EPMD");
}

/// Full round-trip: a peer discovers DREAM via EPMD, connects, and the
/// coordinator's `accept_one` completes the acceptor handshake.
#[tokio::test]
async fn peer_discovers_and_node_accepts() {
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
    // Literal IPv4 host so the initiator's `@host` resolution matches the
    // acceptor's `127.0.0.1` bind (see the distribution test for the IPv6 gotcha).
    let node_name = "dream_node_acc@127.0.0.1";

    let mut node = DreamNode::with_epmd(node_name, COOKIE, atom_table, daemon.addr())
        .expect("valid node name")
        .with_visibility(true);
    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("listen must succeed");

    let initiator_epmd = daemon.addr();
    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer_node_c2@127.0.0.1");
        let peer = NodeName::parse("dream_node_acc@127.0.0.1").unwrap();
        let options = ConnectOptions {
            epmd_address: initiator_epmd,
            ..ConnectOptions::default()
        };
        connect(&id, &peer, COOKIE, &options)
            .await
            .expect("initiator must discover DREAM via EPMD and handshake")
    });

    let node_key = node
        .accept_one()
        .await
        .expect("coordinator accept_one must complete the handshake");
    assert_eq!(node_key, "peer_node_c2@127.0.0.1");

    let peer_conn = initiator.await.expect("initiator task must not panic");
    let _ = peer_conn.close().await;
}
