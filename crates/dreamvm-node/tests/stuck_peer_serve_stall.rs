//! A single never-reading dist peer must NOT wedge the SHARED serve loop and
//! stall a healthy peer's traffic (v0.7 #187 -- the busy_dist follow-up).
//!
//! # What this proves (the no-surprises question)
//!
//! DREAM's plaintext send path is already non-blocking: `send_term` `enqueue`s a
//! frame and drains it with a NON-BLOCKING `try_flush`, so a never-reading peer
//! leaves the residual queued (its sender is suspended via `busy_dist`) instead
//! of blocking the sender. BUT the SERVE loop's read step (`poll_all`) drives
//! every peer's `poll_events` concurrently through `futures::join_all`, and
//! erly's `poll_inner` -- BEFORE it reads -- flushes any residual write buffer.
//! If that residual flush is a BLOCKING `write_all`, a never-reading peer's
//! `poll_events` future never completes, and because `join_all` yields only when
//! EVERY peer's future is ready, the whole `poll_all` wedges: a HEALTHY peer's
//! inbound message, though already gathered, is never routed.
//!
//! OTP does not let one dead/slow peer wedge all distribution -- each connection
//! backpressures only itself (`erts/emulator/beam/dist.c`: a busy `dep`'s senders
//! suspend on that `dep`; other connections are independent). So a healthy peer
//! stalling behind a stuck one is a real robustness / no-surprises GAP.
//!
//! This test builds exactly that shape:
//!
//! - one **stuck** inbound peer that handshakes and then NEVER reads its socket,
//! - one **healthy** inbound peer that repeatedly sends to a local target,
//!
//! saturates DREAM's outbound buffer to the stuck peer (so a residual write
//! buffer is genuinely queued -- confirmed via `dist_peer_queue_size`), and
//! asserts that `poll_all` -- wrapped in an outer timeout FAR below the ~15 s
//! tick interval -- still routes the healthy peer's message. Under a blocking
//! residual flush the stuck peer wedges `poll_all` and the timeout fires; under
//! the non-blocking flush the stuck peer backpressures only itself.
//!
//! Uses the in-process EPMD daemon (no external `epmd`). Run:
//!   cargo test -p dreamvm-node --test stuck_peer_serve_stall

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::apply_events_to_table;
use dreamvm_node::DreamNode;
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_resources::DistInbox;
use dreamvm_term::{Pid as DreamPid, Term, VmIdentityDomain};
use erly_erldist_tokio::{
    AsyncAdapter, ConnectOptions, DistMessage, HandshakeIdentity, HandshakeRole, connect,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::{NodeName, Pid as ErlPid};

use common::{EpmdGuard, initiator_dflags};
use dreamvm_test_epmd as common;

const COOKIE: &str = "stuckpeerstallcookie";

/// A never-reading peer must not wedge the shared serve loop: a healthy peer's
/// message is routed within the outer timeout even while the stuck peer holds a
/// saturated, undrained outbound buffer.
#[tokio::test]
async fn stuck_peer_does_not_wedge_healthy_peer_delivery() {
    let daemon = EpmdGuard::start();
    let epmd_addr = daemon.addr();

    let atom_table = Arc::new(AtomTable::default());
    let identity_domain = VmIdentityDomain::new();
    let mut proc_table =
        ProcessTable::new_in_domain(Arc::clone(&atom_table), identity_domain.clone());
    let local_target = proc_table.spawn(SpawnOpts::default());

    // DREAM hub: listening + EPMD-registered.
    let mut node = DreamNode::with_epmd_in_domain(
        erly_symbols::NodeName::parse("dream_stall@127.0.0.1").unwrap(),
        COOKIE,
        Arc::clone(&atom_table),
        epmd_addr,
        identity_domain.clone(),
    )
    .expect("valid node name");
    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("DREAM hub must listen + register with EPMD");

    // Two inbound erly initiators dial in.
    let stuck = spawn_initiator("stuck_peer@127.0.0.1", "dream_stall@127.0.0.1", epmd_addr);
    let healthy = spawn_initiator("healthy_peer@127.0.0.1", "dream_stall@127.0.0.1", epmd_addr);

    let accepted = node
        .accept_loop(Some(2), Some(Duration::from_secs(5)))
        .await
        .expect("accept_loop must fold both inbound peers");
    assert_eq!(accepted.len(), 2, "both inbound peers must be accepted");

    // The stuck peer's connection is HELD but never polled -> it never reads, so
    // DREAM's writes to it back up in the socket and then in the write buffer.
    let stuck_conn = stuck.await.expect("stuck initiator task");
    let mut healthy_conn = healthy.await.expect("healthy initiator task");

    // Saturate DREAM's outbound buffer to the stuck peer. `node.send` enqueues +
    // NON-BLOCKING try_flushes; a never-reading peer fills the socket and leaves
    // the bulk queued. 1 MiB frames; stop once residual is comfortably queued or
    // a send is rejected (the 16 MiB write-buffer cap).
    let stuck_pid = DreamPid::external(ErlPid::new(
        "stuck_peer@127.0.0.1".parse().expect("valid node atom"),
        100,
        0,
        0,
    ));
    let big = Term::binary(vec![0x5Au8; 1024 * 1024]);
    let big = dreamvm_term::OffHeapTerm::detach(&big);
    let mut queued = 0u64;
    for _ in 0..40 {
        if node.send(&stuck_pid, &big, None, None).await.is_err() {
            // Write-buffer cap reached: residual is unambiguously present.
            queued = node
                .dist_peer_queue_size(
                    &erly_symbols::NodeName::parse("stuck_peer@127.0.0.1").unwrap(),
                )
                .unwrap_or(0);
            break;
        }
        queued = node
            .dist_peer_queue_size(&erly_symbols::NodeName::parse("stuck_peer@127.0.0.1").unwrap())
            .unwrap_or(0);
        if queued > 2 * 1024 * 1024 {
            break;
        }
    }
    assert!(
        queued > 0,
        "the stuck peer must hold a residual outbound queue (socket saturated) for this test to \
         exercise the serve-loop residual flush; got {queued} bytes"
    );

    // The healthy peer sends to the local target REPEATEDLY on a background task,
    // so delivery does not hinge on a single frame's timing (a wedged `poll_all`
    // is cancelled by the outer timeout, discarding whatever it had gathered).
    let target_for_send = local_target.clone();
    let healthy_sender = tokio::spawn(async move {
        for _ in 0..300 {
            if healthy_conn
                .send(DistMessage::Send {
                    to: target_for_send.to_erly(),
                    message: EtfTerm::Integer(4242),
                    trace_token: None,
                })
                .await
                .is_err()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        healthy_conn
    });

    // Drive the serve loop's read step. Each `poll_all` is wrapped in an outer
    // timeout FAR below the ~15 s tick interval. Under a BLOCKING residual flush
    // the stuck peer's `poll_events` never completes and `join_all` wedges, so
    // this timeout fires (the healthy message is never routed). Under the
    // non-blocking flush the stuck peer yields its empty slice promptly and the
    // healthy message is routed.
    let (tx, rx) = DistInbox::new_in_domain(identity_domain);
    let start = Instant::now();
    let deadline = Duration::from_secs(4);
    let mut delivered = false;
    while start.elapsed() < deadline {
        tokio::time::timeout(Duration::from_secs(2), node.poll_all(&tx))
            .await
            .expect("poll_all must return promptly -- a stuck (never-reading) peer must NOT wedge the shared serve loop")
            .expect("poll_all must not error");
        apply_events_to_table(rx.drain(), &mut proc_table, &atom_table);
        if !proc_table
            .get(&local_target)
            .expect("local target alive")
            .inbox
            .message_is_empty()
        {
            delivered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert!(
        delivered,
        "the healthy peer's message must be routed while the stuck peer backpressures only itself"
    );

    // Teardown.
    healthy_sender.abort();
    let _ = stuck_conn.close().await;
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
