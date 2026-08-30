//! `statistics(io)`: distribution wire bytes feed `io_accounting`.
//!
//! # What this proves
//!
//! In C BEAM a distribution connection is an `inet_drv` socket, so every byte
//! the dist controller reads/writes flows through the port I/O layer and counts
//! toward `erlang:statistics(io)`. A live OTP 29 oracle confirms it: routing a
//! message carrying a 1000-byte binary to a peer advances the `{output, _}`
//! total by ~1273 -- the ETF-encoded term plus the distribution-header framing
//! and the 4-byte length prefix, i.e. the full wire frame, not the raw payload.
//!
//! DREAM's dist wire I/O lives inside erly, not inet's `SocketInner`, so those
//! bytes would be invisible to `statistics(io)` without an explicit hook. Every
//! `DistTransport` installs a `TrafficObserver` (see `transport.rs`) that feeds
//! each decoded/encoded wire frame into the node-wide
//! `dreamvm_resources::io_accounting` aggregate. This test drives a real
//! loopback handshake where DREAM is the acceptor, has the initiator send a SEND
//! carrying a 1000-byte binary, and asserts the accepted peer's INBOUND frame
//! advanced the `statistics(io)` input total by at least the payload size --
//! proving the wire bytes are counted rather than bypassed.
//!
//! The counter is process-global and asserted as a monotone lower bound
//! (`>= payload`), robust to any incidental tick traffic (which only inflates
//! the delta). The handshake completes *before* the snapshot, so the small
//! fixed handshake overhead (written by erly before a `Connection` exists, and
//! thus not observed) does not enter the measured delta.
//!
//! # OTP reference
//!
//! `erl_bif_info.c::statistics_1` (`am_io` arm) reads the global `erts_bytes_in`
//! / `erts_bytes_out`; `inet_drv.c` bumps them for every socket read/write,
//! including the distribution socket driven by `dist.c`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::DistServer;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{ProcessTable, SpawnOpts};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::{DistEvent as DreamDistEvent, DistInbox};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{NodeIdentityReservation, VmIdentityDomain};
use erly_erldist_tokio::{AsyncAdapter, ConnectOptions, DistMessage, connect_at};
use erly_etf::Term as EtfTerm;
use erly_symbols::NodeName;

use common::{EpmdGuard, initiator_identity};
use dreamvm_test_epmd as common;

const COOKIE: &str = "statiocookie";

/// A routed inbound SEND must advance the node-wide `statistics(io)` input total
/// by at least the payload size (the encoded wire frame is larger still).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[tokio::test]
async fn inbound_dist_send_feeds_statistics_io() {
    let daemon = EpmdGuard::start();

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));
    let io_accounting = Arc::new(dreamvm_resources::io_accounting::IoAccounting::new());

    // A live local process to receive the inbound SEND.
    let target_pid = proc_table.spawn(SpawnOpts::default());

    // DREAM acceptor: hidden node, ephemeral port, registered with the private
    // epmd. `accept_one` funnels the accepted connection through
    // `DistListenerHandle::accept` -> `DistTransport::from`, which installs the
    // `statistics(io)` traffic observer.
    let mut server = DistServer::with_epmd(
        "dream_statio@localhost",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        daemon.addr(),
    )
    .expect("valid local node name")
    .with_io_accounting(Arc::clone(&io_accounting));
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind + EPMD registration must succeed");
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.epmd_registered_port())
        .parse()
        .unwrap();

    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer_statio@localhost");
        let peer = NodeName::parse("dream_statio@localhost").unwrap();
        connect_at(addr, &id, &peer, COOKIE, &ConnectOptions::default())
            .await
            .expect("initiator handshake must complete")
    });

    let node_key = server
        .accept_one(&mut listener)
        .await
        .expect("acceptor handshake must complete");
    assert!(server.is_connected(&node_key));

    let mut peer_conn = initiator.await.expect("initiator task must not panic");

    // Snapshot AFTER the handshake so only the message frame enters the delta.
    let (in0, _out0) = io_accounting.totals();

    // A 1000-byte binary payload: the encoded wire frame (ETF term + dist header
    // + length prefix) is strictly larger, so the input delta must exceed 1000.
    let payload = vec![b'y'; 1000];
    peer_conn
        .send(DistMessage::Send {
            to: target_pid.to_erly(),
            message: EtfTerm::Binary(payload.clone()),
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

    let (in1, _out1) = io_accounting.totals();
    let in_delta = in1 - in0;

    assert!(
        in_delta >= payload.len() as u64,
        "the routed inbound dist SEND must advance statistics(io) input by at \
         least the {}-byte payload (the wire frame is larger); got {in_delta}",
        payload.len()
    );

    let _ = peer_conn.close().await;
}

/// The selected acceptor accounts the same real socket bytes while retaining
/// the payload as an ETF recipe in its typed FIFO.
#[cfg(feature = "term-heap-kernel-migration")]
#[tokio::test]
async fn inbound_dist_send_feeds_statistics_io() {
    let daemon = EpmdGuard::start();
    let atom_table = Arc::new(AtomTable::default());
    let io_accounting = Arc::new(dreamvm_resources::io_accounting::IoAccounting::new());
    let local_node = "dream_statio@localhost";

    let mut server = DistServer::with_epmd(
        local_node,
        COOKIE,
        Arc::clone(&atom_table),
        false,
        daemon.addr(),
    )
    .expect("valid local node name")
    .with_io_accounting(Arc::clone(&io_accounting));
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind + EPMD registration must succeed");
    let creation = listener.creation();
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.epmd_registered_port())
        .parse()
        .unwrap();

    let domain = VmIdentityDomain::new();
    let owner = domain
        .begin_distribution_incarnation()
        .expect("fresh selected statistics domain");
    let mut reservation =
        NodeIdentityReservation::exact(NodeName::parse(local_node).unwrap(), creation)
            .expect("selected statistics identity is unique");
    domain
        .activate_distribution(&owner, &mut reservation)
        .expect("activate selected statistics identity");
    let (inbox, receiver) = DistInbox::new_in_domain(domain);
    let target_pid = inbox
        .identity_domain()
        .mint_pid(7, 0)
        .expect("mint selected statistics destination");

    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer_statio@localhost");
        let peer = NodeName::parse(local_node).unwrap();
        connect_at(addr, &id, &peer, COOKIE, &ConnectOptions::default())
            .await
            .expect("initiator handshake must complete")
    });
    let (_peer_node, mut accepted) = server
        .accept_peer(&mut listener)
        .await
        .expect("acceptor handshake must complete");
    let mut peer_conn = initiator.await.expect("initiator task must not panic");

    let (in0, _out0) = io_accounting.totals();
    let payload = vec![b'y'; 1000];
    peer_conn
        .send(DistMessage::Send {
            to: target_pid.to_erly(),
            message: EtfTerm::Binary(payload.clone()),
            trace_token: None,
        })
        .await
        .expect("initiator SEND must flush");

    let mut routed = 0usize;
    for _ in 0..50 {
        let events = accepted
            .poll_events(Duration::from_millis(20))
            .await
            .expect("poll accepted statistics peer");
        let outcome = accepted
            .route_events_to_inbox(events, &inbox, &atom_table)
            .await
            .expect("route selected statistics event");
        assert!(
            outcome.closed.is_none(),
            "statistics peer remains connected"
        );
        routed += outcome.routed;
        if routed > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(routed, 1, "the inbound SEND must route exactly once");
    let DreamDistEvent::Send { to, message } = receiver
        .take_front()
        .expect("selected statistics SEND reaches the FIFO")
    else {
        panic!("selected statistics head must be SEND")
    };
    assert_eq!(to.to_erly(), target_pid.to_erly());
    drop(message);

    let (in1, _out1) = io_accounting.totals();
    let in_delta = in1 - in0;
    assert!(
        in_delta >= payload.len() as u64,
        "the routed inbound dist SEND must advance statistics(io) input by at \
         least the {}-byte payload (the wire frame is larger); got {in_delta}",
        payload.len()
    );

    let _ = peer_conn.close().await;
}
