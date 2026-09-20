//! Multi-peer unified-pool integration test (v0.5 C3).
//!
//! # What this proves
//!
//! The C3 headline: DREAM maintains N simultaneous peers in ONE unified pool,
//! mixing inbound-accepted and outbound-dialed connections, and drives them all
//! in a single step. Against a real private `epmd` (from the `mise.toml`-pinned
//! OTP) over localhost this asserts:
//!
//! 1. DREAM listens (EPMD-registered, visible) and `accept_loop` folds TWO
//!    inbound erly initiators into the pool, each tagged `PeerDirection::Inbound`.
//! 2. DREAM `connect`s OUT to a third erly peer (an erly acceptor registered in
//!    the same private EPMD), tagged `PeerDirection::Outbound`.
//! 3. The pool holds all THREE simultaneously; `nodes_connected()` lists all
//!    three; `nodes()` lists exactly the peers that negotiated `DFLAG_PUBLISHED`.
//! 4. Each inbound peer routes a SEND through one `poll_all` drive-all step.
//!    Default observes the local ProcessTable mailbox; selected observes both
//!    typed FIFO heads. DREAM then routes a SEND to the outbound peer. Selected
//!    uses the real HostOp, owned scheduler outbox, and prepared node FIFO.
//!
//! Uses the in-process EPMD daemon (no external `epmd` binary). Run:
//!   cargo test -p dreamvm-node --test multi_peer_pool
//!
//! # OTP reference
//!
//! A node maintains a *set* of connections (`lib/kernel/src/net_kernel.erl`, the
//! `connections` table); `nodes/0` vs `nodes(connected)` enumerate visible vs
//! all. The continuous acceptor loop mirrors `inet_tcp_dist.erl` `accept_loop/2`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_erlang::BifTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_distribution::apply_events_to_table;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_node::PendingDistSendBatch;
use dreamvm_node::{DreamNode, PeerDirection};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_node_substrate::DreamSubstrateTx;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{ProcessTable, SpawnOpts};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::DistEvent as DreamDistEvent;
use dreamvm_resources::DistInbox;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_rust_process::RustProcess;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{RootRustHostConfig, RunResult, Scheduler};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::VmIdentityDomain;
use dreamvm_term::{Pid as DreamPid, Term};
use erly_erldist_tokio::{
    AcceptOptions, AsyncAdapter, ConnectOptions, DFlag, DFlags, DistMessage, HandshakeIdentity,
    HandshakeRole, bind, connect,
};
use erly_etf::Term as EtfTerm;
#[cfg(feature = "term-heap-kernel-migration")]
use erly_node_substrate::{NodeSubstrate, SendTarget};
use erly_symbols::NodeName;

use common::{EpmdGuard, initiator_dflags};
use dreamvm_test_epmd as common;

const COOKIE: &str = "c3poolcookie";

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedSendOrigin;

#[cfg(feature = "term-heap-kernel-migration")]
impl RustProcess for SelectedSendOrigin {
    fn handle_message_owned(&mut self, _message: OwnedTerm) -> Vec<OwnedTerm> {
        Vec::new()
    }
}

/// An initiator identity that advertises `DFLAG_PUBLISHED` (the normal/visible
/// node default), so the negotiated flags include `Published` and the peer
/// shows up in `nodes/0`. `initiator_dflags()` already publishes; this helper
/// keeps the intent explicit at the call site.
fn published_initiator_identity(node: &str) -> HandshakeIdentity {
    let name = NodeName::parse(node).expect("valid initiator node name");
    let dflags = DFlags::from_bits(initiator_dflags().bits() | DFlag::Published.bits());
    HandshakeIdentity::new(name, 1, HandshakeRole::Initiator, dflags)
}

/// An initiator identity that *clears* `DFLAG_PUBLISHED` to model a HIDDEN node
/// (`erl -hidden`): the negotiated flags omit `Published`, so the peer appears
/// only in `nodes(connected)`, not `nodes/0`. `initiator_dflags()` publishes by
/// default (a normal node), so this masks the bit off explicitly.
fn hidden_initiator_identity(node: &str) -> HandshakeIdentity {
    let name = NodeName::parse(node).expect("valid initiator node name");
    let dflags = DFlags::from_bits(initiator_dflags().bits() & !DFlag::Published.bits());
    HandshakeIdentity::new(name, 1, HandshakeRole::Initiator, dflags)
}

#[tokio::test]
async fn dream_holds_two_inbound_and_one_outbound_peer_in_one_pool() {
    let daemon = EpmdGuard::start();
    let epmd_addr = daemon.addr();

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let atom_table = Arc::new(AtomTable::default());
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let identity_domain = VmIdentityDomain::new();
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    #[cfg(feature = "term-heap-kernel-migration")]
    let atom_table = scheduler.arc_atom_table();
    #[cfg(feature = "term-heap-kernel-migration")]
    let identity_domain = scheduler.vm_identity_domain().clone();
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let mut proc_table =
        ProcessTable::new_in_domain(Arc::clone(&atom_table), identity_domain.clone());

    // A local process that will receive the inbound SENDs.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let local_target = proc_table.spawn(SpawnOpts::default());
    #[cfg(feature = "term-heap-kernel-migration")]
    let local_target = scheduler
        .admit_root_rust_host(
            SelectedSendOrigin,
            RootRustHostConfig::new(
                dreamvm_process::SpawnOpts::default(),
                "multi-peer-send-origin",
            ),
        )
        .expect("selected outbound origin must be a resident Rust host");
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut selected_send = DreamSubstrateTx::with_self_pid(
        scheduler.host_op_sender(),
        scheduler.arc_pid_gen(),
        scheduler.arc_atom_table(),
        local_target.clone(),
    );

    // --- DREAM hub: visible, listening, EPMD-registered. ---
    // Literal IPv4 host so initiator `@host` resolution matches the 127.0.0.1
    // bind (the IPv6 gotcha documented in the C2 acceptor test).
    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse("dream_hub@127.0.0.1").unwrap(),
        COOKIE,
        Arc::clone(&atom_table),
        epmd_addr,
        identity_domain.clone(),
    )
    .expect("valid node name")
    .with_visibility(true);
    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("DREAM hub must listen + register with EPMD");

    // --- Two inbound erly initiators dial DREAM via EPMD discovery. ---
    // One advertises Published (visible in nodes/0), one hidden.
    let inbound_pub = spawn_initiator(
        published_initiator_identity("peer_in_pub@127.0.0.1"),
        "dream_hub@127.0.0.1",
        epmd_addr,
    );
    let inbound_hidden = spawn_initiator(
        hidden_initiator_identity("peer_in_hidden@127.0.0.1"),
        "dream_hub@127.0.0.1",
        epmd_addr,
    );

    // DREAM accepts BOTH inbound peers into the unified pool (loop, not one-shot).
    let accepted = node
        .accept_loop(Some(2), Some(Duration::from_secs(5)))
        .await
        .expect("accept_loop must fold both inbound peers");
    assert_eq!(accepted.len(), 2, "two inbound peers must be accepted");

    let mut peer_in_pub = inbound_pub.await.expect("inbound pub initiator task");
    let mut peer_in_hidden = inbound_hidden.await.expect("inbound hidden initiator task");

    // Both are in the pool, tagged Inbound.
    assert_eq!(
        node.peer_direction(&NodeName::parse("peer_in_pub@127.0.0.1").unwrap()),
        Some(PeerDirection::Inbound)
    );
    assert_eq!(
        node.peer_direction(&NodeName::parse("peer_in_hidden@127.0.0.1").unwrap()),
        Some(PeerDirection::Inbound)
    );

    // --- An erly acceptor that DREAM dials OUT to. ---
    let out_id = HandshakeIdentity::new(
        NodeName::parse("peer_out@127.0.0.1").unwrap(),
        1,
        HandshakeRole::Acceptor,
        // Published so the negotiated flags include it -> visible in nodes/0.
        DFlags::from_bits(initiator_dflags().bits() | DFlag::Published.bits()),
    );
    let mut out_listener = bind(
        &out_id,
        COOKIE,
        "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
        AcceptOptions {
            epmd_address: epmd_addr,
            ..AcceptOptions::default()
        },
    )
    .await
    .expect("erly outbound peer must bind + register with EPMD");

    // DREAM dials out; the erly peer accepts concurrently.
    let out_accept = tokio::spawn(async move {
        out_listener
            .accept()
            .await
            .expect("erly outbound peer must accept DREAM's dial")
    });
    node.connect(&NodeName::parse("peer_out@127.0.0.1").unwrap())
        .await
        .expect("DREAM must dial the outbound peer via EPMD");
    let mut peer_out_conn = out_accept.await.expect("outbound accept task");

    assert_eq!(
        node.peer_direction(&NodeName::parse("peer_out@127.0.0.1").unwrap()),
        Some(PeerDirection::Outbound)
    );

    // --- All THREE peers are held simultaneously in the unified pool. ---
    assert_eq!(node.connection_count(), 3, "pool holds all three peers");
    let mut all = node.nodes_connected();
    all.sort();
    assert_eq!(
        all,
        vec![
            NodeName::parse("peer_in_hidden@127.0.0.1").unwrap(),
            NodeName::parse("peer_in_pub@127.0.0.1").unwrap(),
            NodeName::parse("peer_out@127.0.0.1").unwrap(),
        ],
        "nodes(connected) must list all three peers regardless of direction/visibility"
    );

    // nodes/0 lists only the published (visible) peers.
    let mut visible = node.nodes();
    visible.sort();
    assert_eq!(
        visible,
        vec![
            NodeName::parse("peer_in_pub@127.0.0.1").unwrap(),
            NodeName::parse("peer_out@127.0.0.1").unwrap(),
        ],
        "nodes/0 must list exactly the peers that negotiated DFLAG_PUBLISHED"
    );

    // --- Route a message FROM each inbound peer into a local mailbox. ---
    for peer in [&mut peer_in_pub, &mut peer_in_hidden] {
        peer.send(DistMessage::Send {
            to: local_target.to_erly(),
            message: EtfTerm::Integer(7),
            trace_token: None,
        })
        .await
        .expect("inbound initiator SEND must flush");
    }

    // One drive-all-peers step routes both inbound SENDs (poll until delivered).
    // Chunk-3b: poll_all pushes to inbox; drain+apply delivers to proc_table.
    let (tx, rx) = DistInbox::new_in_domain(identity_domain);
    let mut routed = 0usize;
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut selected_inbound = 0usize;
    for _ in 0..50 {
        routed += node
            .poll_all(&tx)
            .await
            .expect("poll_all must drive every peer in the pool");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        apply_events_to_table(rx.drain(), &mut proc_table, &atom_table);
        #[cfg(feature = "term-heap-kernel-migration")]
        while let Some(event) = rx.take_front() {
            if let DreamDistEvent::Send { to, message } = event {
                assert_eq!(to, local_target);
                drop(message);
                selected_inbound += 1;
            }
        }
        if routed >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        routed, 2,
        "both inbound SENDs must route via the one poll_all"
    );
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    assert_eq!(
        proc_table
            .get(&local_target)
            .expect("local target alive")
            .inbox
            .message_len(),
        2,
        "both inbound messages must land in the local mailbox"
    );
    #[cfg(feature = "term-heap-kernel-migration")]
    assert_eq!(
        selected_inbound, 2,
        "both inbound messages must remain as typed selected FIFO heads"
    );

    // --- Route a message TO the outbound peer and confirm it arrives. ---
    // Routing only keys on the target's node name; the creation word is
    // irrelevant to which pool connection the SEND flushes over.
    let out_target = DreamPid::external(erly_symbols::Pid::new(
        "peer_out@127.0.0.1".parse().unwrap(),
        99,
        0,
        1,
    ));
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let outbound_msg = dreamvm_term::OffHeapTerm::detach(&Term::int(42));
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    node.send(&out_target, &outbound_msg, None, false, None)
        .await
        .expect("DREAM must send to the outbound peer");
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        selected_send
            .send(
                SendTarget::RemotePid(out_target.to_erly()),
                EtfTerm::Integer(42),
            )
            .expect("resident substrate must retain the selected host send source");

        let mut installed = false;
        for _ in 0..50 {
            let result = scheduler.run_one();
            let batch = PendingDistSendBatch::take_from(&mut scheduler);
            if !batch.is_empty() {
                node.flush_dist_send_batch(batch).await;
                installed = true;
                break;
            }
            if matches!(result, RunResult::Drained) {
                std::thread::yield_now();
            }
        }
        assert!(
            installed,
            "selected resident host source must reach the owned distribution outbox"
        );
    }

    let mut got_outbound = false;
    for _ in 0..50 {
        #[cfg(feature = "term-heap-kernel-migration")]
        node.drive_scheduler_boot_once(&mut scheduler)
            .await
            .expect("selected prepared FIFO drive must not error");
        for ev in peer_out_conn.poll().await.expect("poll outbound peer") {
            if let erly_erldist_tokio::DistEvent::Message(msg) = ev
                && matches!(msg.as_ref(), DistMessage::Send { .. })
            {
                got_outbound = true;
            }
        }
        if got_outbound {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(got_outbound, "the outbound peer must receive DREAM's SEND");

    // Clean teardown: close both the erly-side connections and DREAM's pool
    // peers, and stop listening, so the sockets are released promptly.
    let _ = peer_in_pub.close().await;
    let _ = peer_in_hidden.close().await;
    let _ = peer_out_conn.close().await;
    node.disconnect(&NodeName::parse("peer_in_pub@127.0.0.1").unwrap())
        .await;
    node.disconnect(&NodeName::parse("peer_in_hidden@127.0.0.1").unwrap())
        .await;
    node.disconnect(&NodeName::parse("peer_out@127.0.0.1").unwrap())
        .await;
    node.stop_listening();
}

/// Spawn an erly initiator that discovers DREAM via EPMD and completes the
/// initiator-side handshake, returning the established connection.
fn spawn_initiator(
    id: HandshakeIdentity,
    target: &str,
    epmd_addr: SocketAddr,
) -> tokio::task::JoinHandle<erly_erldist_tokio::DistConnection> {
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
