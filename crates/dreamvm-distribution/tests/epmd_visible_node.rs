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

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::DistServer;
use dreamvm_process::{ProcessTable, SpawnOpts};
use erly_epmd_tokio::PortResponse;
use erly_erldist_tokio::{ConnectOptions, connect};
use erly_symbols::NodeName;

mod common;
use common::{EpmdGuard, epmd_available, free_port, initiator_identity};

const COOKIE: &str = "epmdc2cookie";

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
