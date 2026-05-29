//! Loopback acceptor integration test (v0.5 C1).
//!
//! # What this proves
//!
//! A real distribution handshake round-trip over localhost where DREAM runs the
//! *receiver* side: `DistServer` binds a listener and completes the acceptor
//! handshake against an initiator (driven via the erly `connect_at` client
//! path, which is the same initiator state machine `DistClient::connect` uses,
//! minus the EPMD port lookup). After the handshake completes, a `DOP_SEND`
//! control message sent by the initiator is routed by `DistServer::poll_all`
//! into a local process mailbox -- proving an accepted peer reuses the exact
//! `router::route_message` inbound path that outbound-initiated peers use.
//!
//! This is the analogue of `live_node.rs`: instead of DREAM dialing OTP, an
//! initiator dials DREAM. Both ends are in-process; since v0.5 C2 the acceptor's
//! `bind` registers with EPMD, so a private `epmd` (from the pinned OTP) is
//! started in-test. The initiator still dials the acceptor directly via
//! `connect_at` (no EPMD lookup). The test self-skips when `epmd` is absent on
//! PATH, matching the crate's headless convention.
//!
//! # OTP reference
//!
//! The acceptor handshake mirrors `lib/kernel/src/dist_util.erl:202`
//! (`handshake_other_started/1`): recv_name -> send_status -> send_challenge ->
//! validate the reply digest against the cookie -> send_challenge_ack. A
//! cookie mismatch fails the digest check (`gen_digest`, `dist_util.erl:546`).

use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::DistServer;
use dreamvm_process::{ProcessTable, SpawnOpts};
use erly_erldist_tokio::{
    AsyncAdapter, ConnectOptions, DFlag, DistMessage, HandshakeIdentity, HandshakeRole, connect_at,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::NodeName;

const COOKIE: &str = "loopbackcookie";

// ---------------------------------------------------------------------------
// Private-epmd harness
// ---------------------------------------------------------------------------
//
// Since v0.5 C2, `DistServer::bind` registers with EPMD (the public erly
// `bind`), so even an otherwise-local acceptor needs a daemon to bind. We run a
// private `epmd` on an ephemeral port; the initiator still dials the acceptor
// directly via `connect_at` (no EPMD lookup), so the handshake + SEND routing
// assertions are unchanged from C1. The tests self-skip when `epmd` is absent
// on PATH, matching the crate's `live_node.rs` headless convention.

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
        Err(_) => false,
    }
}

/// Build the initiator-side identity used by the erly client to dial DREAM.
fn initiator_identity(node: &str) -> HandshakeIdentity {
    let name = NodeName::parse(node).expect("valid initiator node name");
    let dflags = erly_erldist_tokio::DFlags::from_bits(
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

/// Full loopback: DREAM accepts an inbound handshake, then routes a SEND.
#[tokio::test]
async fn dream_accepts_inbound_handshake_and_routes_send() {
    if !epmd_available() {
        eprintln!("hint: `epmd` not on PATH; skipping loopback acceptor test");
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

    // A live local process to receive the inbound SEND.
    let target_pid = proc_table.spawn(SpawnOpts::default());

    // DREAM acceptor: hidden node, ephemeral port, registered with the private
    // epmd (C2's `bind` performs the ALIVE2_REQ).
    let mut server = DistServer::with_epmd(
        "dream_acc@localhost",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        daemon.addr(),
    )
    .expect("valid local node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind + EPMD registration must succeed");
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.epmd_registered_port())
        .parse()
        .unwrap();

    // Drive the initiator concurrently with the acceptor handshake.
    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer@localhost");
        let peer = NodeName::parse("dream_acc@localhost").unwrap();
        connect_at(addr, &id, &peer, COOKIE, &ConnectOptions::default())
            .await
            .expect("initiator handshake must complete")
    });

    let node_key = server
        .accept_one(&mut listener)
        .await
        .expect("acceptor handshake must complete");

    assert!(
        server.is_connected(&node_key),
        "server must hold the accepted peer connection"
    );
    assert_eq!(server.connection_count(), 1);

    let mut peer_conn = initiator.await.expect("initiator task must not panic");

    // The initiator sends a SEND control message addressed to the local pid.
    peer_conn
        .send(DistMessage::Send {
            to: target_pid.clone(),
            message: EtfTerm::Integer(4242),
            trace_token: None,
        })
        .await
        .expect("initiator SEND must flush");

    // Poll the accepted peer until the SEND is routed (TCP delivery is async).
    let mut routed = 0usize;
    for _ in 0..50 {
        routed += server
            .poll_all(&mut proc_table)
            .await
            .expect("poll_all must not error");
        if routed > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(routed, 1, "the inbound SEND must route exactly once");
    let proc = proc_table
        .get(&target_pid)
        .expect("target process still alive");
    assert_eq!(
        proc.mailbox.len(),
        1,
        "the routed SEND must land in the target mailbox"
    );

    let _ = peer_conn.close().await;
}

/// A peer presenting the wrong cookie fails the acceptor-side digest check.
#[tokio::test]
async fn dream_rejects_bad_cookie_peer() {
    if !epmd_available() {
        eprintln!("hint: `epmd` not on PATH; skipping bad-cookie acceptor test");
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

    let mut server = DistServer::with_epmd(
        "dream_acc2@localhost",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        daemon.addr(),
    )
    .expect("valid local node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind + EPMD registration must succeed");
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.epmd_registered_port())
        .parse()
        .unwrap();

    // Initiator dials with a DIFFERENT cookie.
    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer2@localhost");
        let peer = NodeName::parse("dream_acc2@localhost").unwrap();
        connect_at(addr, &id, &peer, "wrongcookie", &ConnectOptions::default()).await
    });

    // The acceptor must reject the bad-cookie peer (digest validation fails)
    // rather than recording a connection.
    let result = server
        .accept_one_with_timeout(&mut listener, Duration::from_secs(5))
        .await;

    let _ = initiator.await;

    assert!(
        result.is_err(),
        "a bad-cookie peer must fail the acceptor handshake, got {result:?}"
    );
    assert_eq!(
        server.connection_count(),
        0,
        "no connection may be recorded for a rejected peer"
    );
}
