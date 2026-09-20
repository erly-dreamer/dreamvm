#![cfg(not(feature = "term-heap-kernel-migration"))]

//! Daemon-path `busy_dist_port` suspend drain (busy_port chunks 4-5, the
//! distribution-send leg -- the live-daemon wire).
//!
//! # What this proves
//!
//! The send path (`PeerConnection::send_term`) already records a
//! `(SusPid, DistPort)` on a peer's [`DistOutQueue`] whenever an outbound
//! message frame crosses `+zdbbl` (`erlang:system_info(dist_buf_busy_limit)`,
//! default 1 MiB) -- proven in `dreamvm_distribution::dist_out_queue`'s unit
//! tests. The scheduler's `apply_dist_events` already turns a
//! `DistEvent::BusyDistPort` into `{monitor, SusPid, busy_dist_port, DistPort}`
//! for the `system_monitor` process -- proven in
//! `dreamvm_sched`'s `busy_dist_port_monitor` tests.
//!
//! The MISSING link was the live-daemon drain that carries the recorded
//! crossings from the peer's queue to the scheduler inbox. This test drives
//! that drain (`DreamNode::drain_busy_dist_suspends`, the call the daemon serve
//! loop makes right after `flush_pending_dist_sends`) against a REAL loopback
//! peer, using an oversized real send as the queue-size trigger -- no timing,
//! no sleep-race:
//!
//! 1. DREAM listens (EPMD-registered) and accepts one inbound erly initiator,
//!    holding a real `PeerConnection` in the unified pool.
//! 2. A local process sends a > 1 MiB binary to a pid on the peer via
//!    `DreamNode::send`. The connection's traffic observer feeds the frame's
//!    wire bytes into the `+zdbbl` watermark; the single oversized frame crosses
//!    the busy limit (OTP's "one oversized message trips busy" case) and the
//!    send path records the suspend for the local sender pid.
//! 3. `DreamNode::drain_busy_dist_suspends(&inbox)` pushes one
//!    `DistEvent::BusyDistPort { sus_pid, dist_port }` onto the inbox -- the
//!    event the scheduler consumes into the monitor message.
//!
//! A control case (a small, sub-limit send) asserts the drain emits NOTHING, so
//! the trigger is genuinely the queue crossing and not merely "any send".
//!
//! Uses the in-process EPMD daemon (no external `epmd` binary). Run:
//!   cargo test -p dreamvm-node --test daemon_busy_dist_drain
//!
//! # OTP reference
//!
//! - `dist.h:213`: `ERTS_DE_BUSY_LIMIT (1024*1024)` -- the default `+zdbbl`.
//! - `dist.c:3649-3651`: set `ERTS_DE_QFLG_BUSY` when `qsize >=
//!   erts_dist_buf_busy_limit` after enqueuing the frame.
//! - `dist.c:3746`: `monitor_busy_dist_port(ctx->c_p, cid)` on the busy
//!   up-crossing (the suspend/monitor is attributed to the sending process).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_node::DreamNode;
use dreamvm_resources::{DistEvent, DistInbox};
use dreamvm_term::{Pid as DreamPid, Term};
use erly_erldist_tokio::{ConnectOptions, DistConnection, connect};
use erly_symbols::{NodeName, Pid as ErlPid};

use common::{EpmdGuard, initiator_identity};
use dreamvm_test_epmd as common;

const COOKIE: &str = "busydistdraincookie";

/// Accept one inbound erly initiator into the DREAM pool, returning the node and
/// the initiator's own connection. Mirrors the off-tick accept pattern in
/// `daemon_spawn_reply_monitor.rs` / `drain_listener.rs`.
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
    // A configured `+zdbbl` limit (bytes) is stamped BEFORE `listen` so the
    // acceptor -- and thus every accepted peer's `DistOutQueue` -- uses it
    // rather than the 1 MiB default.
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

/// Keep the initiator socket drained in the background so a large outbound frame
/// never deadlocks on a full TCP send buffer. Returns the reader task handle
/// (abort it once the send has completed). This mirrors the live daemon, where
/// `poll_all` continuously reads every peer.
fn spawn_initiator_reader(mut initiator: DistConnection) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let _ = initiator.poll_with_timeout(Duration::from_millis(50)).await;
        }
    })
}

/// An oversized (> 1 MiB) send crosses `+zdbbl`; `drain_busy_dist_suspends`
/// pushes a `BusyDistPort` event naming the sending process onto the inbox.
#[tokio::test]
async fn oversized_dist_send_drains_a_busy_dist_port_event() {
    let daemon = EpmdGuard::start();

    let atom_table = Arc::new(AtomTable::default());
    let node_name = "dream_bdd@127.0.0.1";
    let peer_node = "peer_bdd@127.0.0.1";
    let (mut node, initiator) = accept_one_initiator(
        node_name,
        peer_node,
        daemon.addr(),
        Arc::clone(&atom_table),
        None,
    )
    .await;

    // The local process that drives the peer's queue over the limit (`ctx->c_p`,
    // reported as `SusPid`) and a pid on the peer to address the message to.
    let sender = node
        .identity_domain()
        .mint_pid(77, 0)
        .expect("local sender id is in range");
    let target = DreamPid::external(ErlPid::new(peer_node.parse().unwrap(), 100, 0, 0));

    // A single frame comfortably above the 1 MiB default `+zdbbl` (OTP's "one
    // oversized message trips busy" case). 1.5 MiB of payload => a > 1 MiB wire
    // frame after ETF framing.
    let big = Term::binary(vec![0xABu8; 1536 * 1024]);
    let big = dreamvm_term::OffHeapTerm::detach(&big);

    // Drain the initiator in the background so the large write cannot block on a
    // full loopback send buffer, then send. The traffic observer records the
    // busy crossing as the frame goes out; the send path attributes it to
    // `sender`.
    let reader = spawn_initiator_reader(initiator);
    node.send(&target, &big, Some(&sender), false, None)
        .await
        .expect("oversized dist send must not error");
    reader.abort();

    // The daemon serve loop's drain: carry the recorded crossing to the inbox.
    let (tx, rx) = DistInbox::new_in_domain(node.identity_domain().clone());
    node.drain_busy_dist_suspends(&tx);

    let events = rx.drain();
    let busy: Vec<_> = events
        .into_iter()
        .filter_map(|e| match e {
            DistEvent::BusyDistPort { sus_pid, dist_port } => Some((sus_pid, dist_port)),
            _ => None,
        })
        .collect();

    assert_eq!(
        busy.len(),
        1,
        "one oversized send crossing +zdbbl must drain exactly one BusyDistPort event, got {busy:?}"
    );
    assert_eq!(
        busy[0].0, sender,
        "the BusyDistPort event must name the sending process as SusPid"
    );
    // The DistPort is the peer's synthesised distribution controller port (OTP
    // `dep->cid`), minted on the local node identity -- present for a registered
    // node, and its node half must be the local node.
    assert_eq!(
        busy[0].1.node_atom().as_str(),
        node_name,
        "the DistPort (cid) is minted on the local node identity"
    );

    // A second drain is empty -- the suspend log is one-shot.
    node.drain_busy_dist_suspends(&tx);
    assert!(
        rx.drain().is_empty(),
        "the per-peer suspend log is drained once; a second drain yields nothing"
    );
}

/// A small, sub-limit send records no crossing; the drain emits nothing. Guards
/// against the drain firing on any send rather than only a `+zdbbl` crossing.
#[tokio::test]
async fn sub_limit_dist_send_drains_no_event() {
    let daemon = EpmdGuard::start();

    let atom_table = Arc::new(AtomTable::default());
    let node_name = "dream_bds@127.0.0.1";
    let peer_node = "peer_bds@127.0.0.1";
    let (mut node, initiator) = accept_one_initiator(
        node_name,
        peer_node,
        daemon.addr(),
        Arc::clone(&atom_table),
        None,
    )
    .await;

    let sender = node
        .identity_domain()
        .mint_pid(88, 0)
        .expect("local sender id is in range");
    let target = DreamPid::external(ErlPid::new(peer_node.parse().unwrap(), 101, 0, 0));

    // Well under the 1 MiB default `+zdbbl`.
    let small = Term::binary(vec![0x01u8; 4096]);
    let small = dreamvm_term::OffHeapTerm::detach(&small);

    let reader = spawn_initiator_reader(initiator);
    node.send(&target, &small, Some(&sender), false, None)
        .await
        .expect("small dist send must not error");
    reader.abort();

    let (tx, rx) = DistInbox::new_in_domain(node.identity_domain().clone());
    node.drain_busy_dist_suspends(&tx);
    assert!(
        rx.drain().is_empty(),
        "a sub-limit send crosses no busy watermark, so the drain must emit nothing"
    );
}

/// A node booted with a small `+zdbbl` limit trips busy on a send that stays
/// UNDER the 1 MiB default -- proving the configured `+zdbbl` value flows into
/// the per-peer [`DistOutQueue`] watermark rather than the hard-coded default
/// (task #105).
///
/// This is the behavioural companion to the two default-limit cases above:
/// they prove the default is 1 MiB (a 4 KiB send stays quiet, a 1.5 MiB send
/// trips); this proves a *configured* `+zdbbl 128` (128 KiB) lowers the
/// watermark so a mid-size 256 KiB send -- which the 1 MiB default would let
/// through silently -- now crosses. Against the pre-#105 code (where the flag
/// never reached the queue), the accepted peer used the 1 MiB default and this
/// test fails: no `BusyDistPort` event drains.
///
/// OTP: `erl +zdbbl N` sets `erts_dist_buf_busy_limit = N * 1024`
/// (`erl_init.c:2379`; the flag is in KiB).
#[tokio::test]
async fn configured_zdbbl_lowers_the_per_peer_busy_watermark() {
    let daemon = EpmdGuard::start();

    let atom_table = Arc::new(AtomTable::default());
    let node_name = "dream_zdc@127.0.0.1";
    let peer_node = "peer_zdc@127.0.0.1";

    // +zdbbl 128 => a 128 KiB (128 * 1024 bytes) busy watermark, well under the
    // 1 MiB default.
    let busy_limit = 128 * 1024;
    let (mut node, initiator) = accept_one_initiator(
        node_name,
        peer_node,
        daemon.addr(),
        Arc::clone(&atom_table),
        Some(busy_limit),
    )
    .await;

    let sender = node
        .identity_domain()
        .mint_pid(55, 0)
        .expect("local sender id is in range");
    let target = DreamPid::external(ErlPid::new(peer_node.parse().unwrap(), 200, 0, 0));

    // 256 KiB of payload => a > 128 KiB wire frame: above the configured limit
    // but comfortably BELOW the 1 MiB default. With the flag wired this crosses
    // the busy watermark; without it (the default) it would not.
    let mid = Term::binary(vec![0x5Au8; 256 * 1024]);
    let mid = dreamvm_term::OffHeapTerm::detach(&mid);

    let reader = spawn_initiator_reader(initiator);
    node.send(&target, &mid, Some(&sender), false, None)
        .await
        .expect("mid-size dist send must not error");
    reader.abort();

    let (tx, rx) = DistInbox::new_in_domain(node.identity_domain().clone());
    node.drain_busy_dist_suspends(&tx);
    let busy: Vec<_> = rx
        .drain()
        .into_iter()
        .filter_map(|e| match e {
            DistEvent::BusyDistPort { sus_pid, .. } => Some(sus_pid),
            _ => None,
        })
        .collect();

    assert_eq!(
        busy.len(),
        1,
        "a 256 KiB send must cross the configured 128 KiB +zdbbl watermark and drain exactly one \
         BusyDistPort event; got {busy:?} (a miss means +zdbbl did not flow into the per-peer \
         DistOutQueue and the peer used the 1 MiB default)"
    );
    assert_eq!(
        busy[0], sender,
        "the BusyDistPort event must name the sending process as SusPid"
    );
}
