//! Concurrent multi-peer drive integration test (v0.5 C4 -- G1 blocker).
//!
//! # What this proves
//!
//! erly's `DistConnection::poll` blocks up to one tick interval
//! (`net_ticktime / tick_intensity`, ~15 s by default) on a *quiet* peer. The
//! C3 `poll_all` awaited peers SEQUENTIALLY, so one idle peer stalled the whole
//! cycle and hid traffic on every other peer for up to a tick. A live 3-node
//! cluster (G1) needs a responsive loop.
//!
//! C4 drives the peers concurrently (a short-timeout gather across all peers via
//! `join_all`, then sequential routing). This test sets up:
//!
//! - one **quiet** inbound peer that connects and never sends, and
//! - one **active** inbound peer that sends a SEND,
//!
//! and asserts that a single `poll_all` -- wrapped in an outer timeout that is
//! FAR below the tick interval -- routes the active peer's message even though
//! the quiet peer is idle. Under the C3 sequential loop, polling the quiet peer
//! first would block ~15 s and this timeout would fire; the concurrent loop
//! returns within one short read window. This both proves the fix and would
//! have caught the C3 stall.
//!
//! Uses the in-process EPMD daemon (no external `epmd` binary). Run:
//!   cargo test -p dreamvm-node --test concurrent_drive
//!
//! # OTP reference
//!
//! Net-tick read window: `lib/kernel/src/dist_util.erl` `con_loop` reads with a
//! tick-interval deadline. A responsive node must not let one quiet connection's
//! read deadline gate delivery on the others.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_distribution::apply_events_to_table;
use dreamvm_node::DreamNode;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{ProcessTable, SpawnOpts};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::DistEvent as DreamDistEvent;
use dreamvm_resources::DistInbox;
use dreamvm_term::VmIdentityDomain;
use erly_erldist_tokio::{
    AsyncAdapter, ConnectOptions, DistMessage, HandshakeIdentity, HandshakeRole, connect,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::NodeName;

use common::{EpmdGuard, initiator_dflags};
use dreamvm_test_epmd as common;

const COOKIE: &str = "c4concurrentcookie";

/// A quiet peer must NOT stall delivery on an active peer: a single `poll_all`
/// routes the active SEND well under the ~15 s tick interval.
#[tokio::test]
async fn quiet_peer_does_not_stall_active_peer_delivery() {
    let daemon = EpmdGuard::start();
    let epmd_addr = daemon.addr();

    let atom_table = Arc::new(AtomTable::default());
    let identity_domain = VmIdentityDomain::new();
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let mut proc_table =
        ProcessTable::new_in_domain(Arc::clone(&atom_table), identity_domain.clone());
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let local_target = proc_table.spawn(SpawnOpts::default());

    // DREAM hub: listening + EPMD-registered. Literal IPv4 host so initiator
    // `@host` resolution matches the 127.0.0.1 bind.
    let mut node = DreamNode::with_epmd_in_domain(
        erly_symbols::NodeName::parse("dream_c4@127.0.0.1").unwrap(),
        COOKIE,
        Arc::clone(&atom_table),
        epmd_addr,
        identity_domain.clone(),
    )
    .expect("valid node name");
    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("DREAM hub must listen + register with EPMD");
    #[cfg(feature = "term-heap-kernel-migration")]
    let local_target = identity_domain
        .mint_pid(7, 0)
        .expect("mint selected concurrent-drive destination");

    // Two inbound erly initiators discover DREAM and dial in.
    let quiet = spawn_initiator("quiet_peer@127.0.0.1", "dream_c4@127.0.0.1", epmd_addr);
    let active = spawn_initiator("active_peer@127.0.0.1", "dream_c4@127.0.0.1", epmd_addr);

    // DREAM accepts both into the unified pool.
    let accepted = node
        .accept_loop(Some(2), Some(Duration::from_secs(5)))
        .await
        .expect("accept_loop must fold both inbound peers");
    assert_eq!(accepted.len(), 2, "both inbound peers must be accepted");

    let quiet_conn = quiet.await.expect("quiet initiator task");
    let mut active_conn = active.await.expect("active initiator task");

    // The active peer sends ONE message; the quiet peer stays silent.
    active_conn
        .send(DistMessage::Send {
            to: local_target.to_erly(),
            message: EtfTerm::Integer(123),
            trace_token: None,
        })
        .await
        .expect("active initiator SEND must flush");

    // A single poll_all, wrapped in an outer timeout FAR below the ~15 s tick
    // interval. Under a sequential drive that polled the quiet peer first, this
    // would block ~15 s and the timeout would fire; the concurrent drive returns
    // within one short read window. Loop a few cycles to absorb scheduling jitter
    // (each poll_all is ~50 ms when no peer has new data), but bound the TOTAL
    // wall time well under a tick.
    //
    // Chunk-3b: poll_all pushes to inbox; drain+apply delivers to proc_table.
    let (tx, rx) = DistInbox::new_in_domain(identity_domain);
    let start = Instant::now();
    let deadline = Duration::from_secs(3);
    let mut delivered = false;
    while start.elapsed() < deadline {
        let n = tokio::time::timeout(Duration::from_secs(2), node.poll_all(&tx))
            .await
            .expect("poll_all must return promptly -- a quiet peer must not stall it")
            .expect("poll_all must not error");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            apply_events_to_table(rx.drain(), &mut proc_table, &atom_table);
            if n > 0
                && !proc_table
                    .get(&local_target)
                    .expect("local target alive")
                    .inbox
                    .message_is_empty()
            {
                delivered = true;
                break;
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let _ = n;
            while let Some(event) = rx.take_front() {
                if let DreamDistEvent::Send { to, message } = event {
                    assert_eq!(to, local_target);
                    drop(message);
                    delivered = true;
                    break;
                }
            }
            if delivered {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert!(
        delivered,
        "the active peer's message must be delivered promptly while the quiet peer is idle"
    );
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "delivery must be well under the ~15 s tick interval (took {:?})",
        start.elapsed()
    );

    // Clean teardown.
    let _ = quiet_conn.close().await;
    let _ = active_conn.close().await;
    node.disconnect(&erly_symbols::NodeName::parse("quiet_peer@127.0.0.1").unwrap())
        .await;
    node.disconnect(&erly_symbols::NodeName::parse("active_peer@127.0.0.1").unwrap())
        .await;
    node.stop_listening();
}

/// Spawn an erly initiator that discovers DREAM via EPMD and completes the
/// initiator-side handshake, returning the established connection.
fn spawn_initiator(
    node: &str,
    target: &str,
    epmd_addr: SocketAddr,
) -> tokio::task::JoinHandle<erly_erldist_tokio::DistConnection> {
    let id = {
        let name = NodeName::parse(node).expect("valid initiator node name");
        HandshakeIdentity::new(name, 1, HandshakeRole::Initiator, initiator_dflags())
    };
    let target = target.to_string();
    tokio::spawn(async move {
        let peer = NodeName::parse(&target).unwrap();
        let options = ConnectOptions {
            epmd_address: epmd_addr,
            ..ConnectOptions::default()
        };
        connect(&id, &peer, COOKIE, &options)
            .await
            .expect("initiator must discover DREAM via EPMD and handshake")
    })
}
