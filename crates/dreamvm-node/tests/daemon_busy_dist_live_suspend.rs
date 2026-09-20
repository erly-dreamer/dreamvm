#![cfg(not(feature = "term-heap-kernel-migration"))]

//! LIVE end-to-end proof of the accumulating dist producer (busy_dist true
//! suspend/resume) through the REAL send path -- the certification the
//! `send_term`/`send_reg` flip is gated on.
//!
//! # What this proves (beyond the unit tests)
//!
//! `dist_out_queue`'s unit tests prove the watermark math; the scheduler's
//! `busy_dist_port_suspend` tests prove `SuspendDistSender`/`ResumeDistSenders`
//! park and resume a real process. This test proves the LIVE WIRE between them:
//! that `DreamNode::send` -> `PeerConnection::send_term` on a plaintext peer
//!
//! 1. **fast peer** (continuously drained): sub-limit frames flush in the single
//!    inline `try_flush`, so the queue never accumulates and NO park is ever
//!    recorded -- the fast path stays fast, zero suspend. The wall time of the
//!    send burst is measured and asserted non-blocking.
//! 2. **never-reading peer**: an oversized frame accumulates past `+zdbbl`, the
//!    send path records a TRUE park (`SuspendDistSender`) WITHOUT blocking (the
//!    old synchronous `write_all` would have deadlocked on the full socket), and
//!    once the peer drains, the serve-loop backstop (`backstop_flush_dist`)
//!    reconciles the watermark below `+zdbbl / 2` and records the resume
//!    (`ResumeDistSenders`).
//!
//! Uses the in-process EPMD daemon (no external `epmd`). Run:
//!   cargo test -p dreamvm-node --test daemon_busy_dist_live_suspend

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_node::DreamNode;
use dreamvm_resources::{DistEvent, DistInbox};
use dreamvm_term::{Pid as DreamPid, Term};
use erly_erldist_tokio::{ConnectOptions, DistConnection, connect};
use erly_symbols::{NodeName, Pid as ErlPid};

use common::{EpmdGuard, initiator_identity};
use dreamvm_test_epmd as common;

const COOKIE: &str = "busydistlivecookie";

/// Accept one inbound erly initiator into the DREAM pool. Mirrors
/// `daemon_busy_dist_drain.rs::accept_one_initiator`.
async fn accept_one_initiator(
    node_name: &str,
    peer_node: &str,
    epmd_addr: SocketAddr,
    atom_table: Arc<AtomTable>,
    busy_limit: Option<u64>,
) -> (DreamNode, DistConnection) {
    let mut node = DreamNode::with_epmd(
        NodeName::parse(node_name).unwrap(),
        COOKIE,
        atom_table,
        epmd_addr,
    )
    .expect("valid node name")
    .with_visibility(true);
    if let Some(limit) = busy_limit {
        node = node.with_dist_buf_busy_limit(limit);
    }

    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("listen must succeed");

    let acceptor = node
        .detach_acceptor()
        .expect("acceptor must be present after listen");

    let peer_owned = peer_node.to_string();
    let target = node_name.to_string();
    let conn_task = tokio::spawn(async move {
        let id = initiator_identity(&peer_owned);
        let peer = NodeName::parse(&target).unwrap();
        let opts = ConnectOptions {
            epmd_address: epmd_addr,
            ..ConnectOptions::default()
        };
        connect(&id, &peer, COOKIE, &opts)
            .await
            .expect("initiator handshake must complete")
    });

    let (acceptor, accept_result) = acceptor.accept().await;
    node.reattach_acceptor(acceptor)
        .expect("acceptor returns to its source node");
    let (peer_name, peer_conn) = accept_result.expect("accept must succeed");
    node.register_inbound_peer(peer_name, peer_conn)
        .await
        .expect("register_inbound_peer must succeed");

    let initiator_conn = conn_task.await.expect("initiator task must not panic");
    (node, initiator_conn)
}

/// Count the `SuspendDistSender` (park) events a `drain_busy_dist_suspends`
/// produces.
fn drain_park_count(node: &mut DreamNode) -> usize {
    let (tx, rx) = DistInbox::new_in_domain(node.identity_domain().clone());
    node.drain_busy_dist_suspends(&tx);
    rx.drain()
        .into_iter()
        .filter(|e| matches!(e, DistEvent::SuspendDistSender { .. }))
        .count()
}

/// A FAST peer (continuously drained) never parks a sender, and the send burst
/// is non-blocking (the accumulating `try_flush` drains each sub-limit frame in
/// line). This is the fast-path-stays-fast certification.
#[tokio::test]
async fn fast_peer_never_parks_and_stays_fast() {
    let daemon = EpmdGuard::start();
    let atom_table = Arc::new(AtomTable::default());
    let node_name = "dream_fast@127.0.0.1";
    let peer_node = "peer_fast@127.0.0.1";
    let (mut node, mut initiator) = accept_one_initiator(
        node_name,
        peer_node,
        daemon.addr(),
        Arc::clone(&atom_table),
        None,
    )
    .await;

    let sender = node
        .identity_domain()
        .mint_pid(11, 0)
        .expect("local sender id is in range");
    let target = DreamPid::external(ErlPid::new(peer_node.parse().unwrap(), 100, 0, 0));
    let payload = Term::binary(vec![0x42u8; 8 * 1024]); // 8 KiB, well under 1 MiB.
    let payload = dreamvm_term::OffHeapTerm::detach(&payload);

    // Drain the initiator continuously so the peer is genuinely fast.
    let reader = tokio::spawn(async move {
        loop {
            let _ = initiator.poll_with_timeout(Duration::from_millis(20)).await;
        }
    });

    const N: usize = 200;
    let start = Instant::now();
    for _ in 0..N {
        node.send(&target, &payload, Some(&sender), false, None)
            .await
            .expect("fast-peer send must not error");
    }
    let elapsed = start.elapsed();
    reader.abort();

    // Fast path: no accumulation, so not a single park across the burst.
    let parks = drain_park_count(&mut node);
    assert_eq!(
        parks, 0,
        "a fast peer draining sub-limit frames must NEVER park a sender (fast path); got {parks}"
    );

    // Non-blocking: 200 accumulating sends to a fast peer are near-instant. A
    // loose 5 s ceiling only guards against a re-introduced synchronous stall;
    // the measured per-send latency is reported for the record.
    let per_send = elapsed / N as u32;
    println!(
        "fast-path: {N} sends in {elapsed:?} ({:.1} us/send)",
        per_send.as_secs_f64() * 1e6
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "the accumulating send path must stay non-blocking on a fast peer; {N} sends took {elapsed:?}"
    );
}

/// A NEVER-READING peer: an oversized frame accumulates past `+zdbbl` and the
/// send path records a TRUE park (SUSPEND) without blocking; once the peer
/// drains, the serve-loop backstop reconciles the watermark and records the
/// resume (RESUME). End-to-end through the real send path.
#[tokio::test]
async fn slow_peer_parks_then_resumes_end_to_end() {
    let daemon = EpmdGuard::start();
    let atom_table = Arc::new(AtomTable::default());
    let node_name = "dream_slow@127.0.0.1";
    let peer_node = "peer_slow@127.0.0.1";
    // Keep the default 1 MiB +zdbbl; send a frame comfortably above both the
    // limit AND any plausible loopback socket buffer so residual STAYS queued.
    let (mut node, mut initiator) = accept_one_initiator(
        node_name,
        peer_node,
        daemon.addr(),
        Arc::clone(&atom_table),
        None,
    )
    .await;

    let sender = node
        .identity_domain()
        .mint_pid(22, 0)
        .expect("local sender id is in range");
    let target = DreamPid::external(ErlPid::new(peer_node.parse().unwrap(), 200, 0, 0));
    // 4 MiB payload -> a > 4 MiB wire frame: far above the 1 MiB +zdbbl and any
    // loopback kernel send buffer, so try_flush leaves the bulk queued.
    let big = Term::binary(vec![0xC3u8; 4 * 1024 * 1024]);
    let big = dreamvm_term::OffHeapTerm::detach(&big);

    // The peer is NOT polled here, so it never reads. The old synchronous
    // write_all send would DEADLOCK on the full socket; the accumulating path
    // returns immediately having recorded the park.
    let send_start = Instant::now();
    node.send(&target, &big, Some(&sender), false, None)
        .await
        .expect("oversized send to a stalled peer must not error OR block");
    let send_elapsed = send_start.elapsed();
    println!("slow-path: non-blocking oversized send returned in {send_elapsed:?}");
    assert!(
        send_elapsed < Duration::from_secs(5),
        "the accumulating send must not block on a non-reading peer; took {send_elapsed:?}"
    );

    // SUSPEND: the busy up-crossing recorded a park for the sender.
    let (tx, rx) = DistInbox::new_in_domain(node.identity_domain().clone());
    node.drain_busy_dist_suspends(&tx);
    let parks: Vec<_> = rx
        .drain()
        .into_iter()
        .filter_map(|e| match e {
            DistEvent::SuspendDistSender { sus_pid, dist_port } => Some((sus_pid, dist_port)),
            _ => None,
        })
        .collect();
    assert_eq!(
        parks.len(),
        1,
        "an oversized frame that stays queued past +zdbbl must record exactly one park; got {parks:?}"
    );
    assert_eq!(
        parks[0].0, sender,
        "the park must name the sending process as SusPid"
    );

    // Now the peer starts reading. Interleave the initiator's reads with the
    // serve-loop backstop so the queue drains and reconciles below +zdbbl / 2.
    let (tx2, rx2) = DistInbox::new_in_domain(node.identity_domain().clone());
    let mut resumes = 0usize;
    let mut rounds = 0usize;
    // The queue must STAY busy while the buffer is above +zdbbl/2 and resume
    // only once it drains below it. Bound generously: a single owned initiator
    // reads one slice per round, so draining a 4 MiB frame takes many rounds
    // (the live daemon's poll_all reads far more per cycle).
    for i in 0..600 {
        rounds = i + 1;
        // Peer reads a slice, then the serve-loop backstop drains + reconciles.
        let _ = initiator.poll_with_timeout(Duration::from_millis(20)).await;
        node.backstop_flush_dist();
        node.drain_busy_dist_resumes(&tx2);
        resumes += rx2
            .drain()
            .into_iter()
            .filter(|e| matches!(e, DistEvent::ResumeDistSenders { .. }))
            .count();
        if resumes > 0 {
            break;
        }
    }
    println!(
        "slow-path: queue drained below +zdbbl/2 and resumed after {rounds} read/backstop rounds (final qsize={:?})",
        node.dist_peer_queue_size(&NodeName::parse(peer_node).unwrap())
    );

    assert_eq!(
        resumes, 1,
        "once the peer drains below +zdbbl/2 the backstop must record exactly one resume"
    );
}
