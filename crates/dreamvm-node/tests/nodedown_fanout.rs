//! Peer-disconnect (nodedown) fan-out integration test (v0.5 C4).
//!
//! # What this proves
//!
//! The symmetric twin of the reverse-exit hook (`exit_local_process`): when a
//! remote peer disconnects, every LOCAL process affected must be told, and
//! `net_kernel:monitor_nodes` subscribers must get `{nodedown, Node}`. Against a
//! real private `epmd` over localhost this asserts, on a dropped peer:
//!
//! 1. A local process linked to a remote pid on the peer receives a link exit
//!    with reason `noconnection` (delivered as `{'EXIT', From, noconnection}`
//!    when trapping).
//! 2. A local process monitoring a remote pid on the peer receives a `DOWN` with
//!    reason `noconnection`.
//! 3. A `monitor_nodes` subscriber receives `{nodedown, Node}`.
//!
//! The peer is dropped by closing the erly initiator's socket (EOF ->
//! `NodeDownReason::ConnectionClosed` -> `noconnection`).
//!
//! Uses the in-process EPMD daemon (no external `epmd` binary). Run:
//!   cargo test -p dreamvm-node --test nodedown_fanout
//!
//! # OTP reference
//!
//! `erts/emulator/beam/dist.c::erts_do_net_exits`: on connection loss, delivers
//! a link-propagated EXIT (reason `am_noconnection`) to each local linker and a
//! local `{'DOWN', _, _, _, noconnection}` to each local origin monitor.
//! `lib/kernel/src/net_kernel.erl`: `{nodedown, Node}` to each `monitor_nodes`
//! subscriber.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::apply_events_to_table;
use dreamvm_node::DreamNode;
use dreamvm_process::signal_queue::Signal;
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_resources::DistInbox;
use dreamvm_term::{Pid as DreamPid, ReprView, VmIdentityDomain};
use erly_erldist_tokio::{
    AsyncAdapter, ConnectOptions, DistMessage, HandshakeIdentity, HandshakeRole, connect,
};
use erly_symbols::{NodeName, Pid as ErlPid};

use common::{EpmdGuard, initiator_dflags};
use dreamvm_test_epmd as common;

const COOKIE: &str = "c4nodedowncookie";
const PEER: &str = "dead_peer@127.0.0.1";
const HUB: &str = "dream_c4nd@127.0.0.1";

#[tokio::test]
async fn peer_disconnect_fans_out_noconnection_and_nodedown() {
    let daemon = EpmdGuard::start();
    let epmd_addr = daemon.addr();

    let atom_table = Arc::new(AtomTable::default());
    let identity_domain = VmIdentityDomain::new();
    let mut proc_table =
        ProcessTable::new_in_domain(Arc::clone(&atom_table), identity_domain.clone());

    // Local processes: one linked across the peer, one monitoring across it, one
    // subscribed to node events.
    let linker = proc_table.spawn(SpawnOpts::default());
    let watcher = proc_table.spawn(SpawnOpts::default());
    let subscriber = proc_table.spawn(SpawnOpts::default());

    // DREAM hub: listening + EPMD-registered.
    // The hub is a normal (VISIBLE) node: it must advertise DFLAG_PUBLISHED so
    // that the peer (which publishes via `initiator_dflags()`) negotiates as
    // visible. A plain `monitor_nodes(true)` subscriber is VISIBLE-only (OTP's
    // `node_type` default, `dreamvm_process::NodeTypeOpt::admits`), so it only
    // receives a visible peer's nodedown -- both sides must publish.
    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse(HUB).unwrap(),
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

    // Subscribe to node up/down events (plain monitor_nodes(true)).
    node.monitor_nodes(&subscriber, false, false, &mut proc_table);

    // The peer dials in.
    let peer_task = spawn_initiator(PEER, HUB, epmd_addr);
    let accepted = node
        .accept_loop(Some(1), Some(Duration::from_secs(5)))
        .await
        .expect("accept_loop must accept the peer");
    assert_eq!(accepted, vec![NodeName::parse(PEER).unwrap()]);
    let mut peer_conn = peer_task.await.expect("initiator task");

    // A remote pid on the peer.
    let remote_pid = DreamPid::external(ErlPid::new(PEER.parse().unwrap(), 100, 0, 1));

    // --- Establish a LINK from the remote pid to our local `linker`. ---
    // The peer sends DOP_LINK; one poll_all records it in the connection's
    // dist_links table (and queues a Signal::Link to the local linker).
    peer_conn
        .send(DistMessage::Link {
            from: remote_pid.to_erly(),
            to: linker.to_erly(),
        })
        .await
        .expect("LINK must flush");

    // --- Establish a LOCAL monitor: our `watcher` monitors the remote pid. ---
    // Record it on the connection (the outbound monitor/2 dist BIF surface drives
    // this; here we wire the connection-level state directly).
    let monitor_ref = identity_domain
        .mint_ref([7, 0, 0])
        .expect("valid local monitor ref");
    assert!(
        node.record_local_monitor(
            &NodeName::parse(PEER).unwrap(),
            monitor_ref.clone(),
            watcher.clone(),
            remote_pid.clone()
        ),
        "the peer must be in the pool so the local monitor is recorded"
    );

    // Chunk-3b: poll_all pushes to inbox; drain+apply delivers to proc_table.
    let (tx, rx) = DistInbox::new_in_domain(identity_domain);

    // Drive one poll_all so the inbound LINK is recorded before we drop the peer.
    node.poll_all(&tx)
        .await
        .expect("poll_all must route the inbound LINK");
    apply_events_to_table(rx.drain(), &mut proc_table, &atom_table);

    // Drain the Signal::Link queued on `linker` so the next signal we observe is
    // unambiguously the nodedown exit.
    {
        let p = proc_table.get_mut(&linker).expect("linker alive");
        while p.next_signal().is_some() {}
    }

    // --- Drop the peer: close the erly initiator's socket (EOF). ---
    peer_conn.close().await.expect("peer close");

    // Drive poll_all until DREAM observes the close and runs the fan-out.
    let mut dropped = false;
    for _ in 0..100 {
        node.poll_all(&tx).await.expect("poll_all must not error");
        apply_events_to_table(rx.drain(), &mut proc_table, &atom_table);
        if !node.is_connected(&NodeName::parse(PEER).unwrap()) {
            dropped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(dropped, "DREAM must detect the peer's disconnect");

    // 1. The linker received Signal::Exit with reason `noconnection`.
    let linker_proc = proc_table.get_mut(&linker).expect("linker alive");
    let exit = drain_find(linker_proc, |s| matches!(s, Signal::Exit { .. }))
        .expect("linker must receive a nodedown exit signal");
    match exit {
        Signal::Exit { reason, .. } => {
            assert_reason_atom(&reason.term_clone(&atom_table), &atom_table, "noconnection");
        }
        _ => unreachable!(),
    }

    // 2. The watcher received Signal::Down with reason `noconnection`.
    let watcher_proc = proc_table.get_mut(&watcher).expect("watcher alive");
    let down = drain_find(watcher_proc, |s| matches!(s, Signal::Down { .. }))
        .expect("watcher must receive a nodedown DOWN signal");
    match down {
        Signal::Down {
            reason,
            object: dreamvm_process::MonitorObject::Pid(pid),
            ..
        } => {
            assert_reason_atom(&reason, &atom_table, "noconnection");
            assert_eq!(&pid, &remote_pid, "DOWN must name the monitored remote pid");
        }
        other => panic!("expected pid-target DOWN, got {other:?}"),
    }

    // 3. The subscriber received {nodedown, Node}.
    let msgs = proc_table
        .get(&subscriber)
        .expect("subscriber alive")
        .inbox
        .peek_all();
    let got_nodedown = msgs.iter().any(|m| match m.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            is_atom(&elems[0], &atom_table, "nodedown") && is_atom(&elems[1], &atom_table, PEER)
        }
        _ => false,
    });
    assert!(
        got_nodedown,
        "monitor_nodes subscriber must receive {{nodedown, {PEER}}}; got {msgs:?}"
    );

    node.stop_listening();
}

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

/// Drain a process's signal queue, returning the first signal matching `pred`.
fn drain_find(
    proc: &mut dreamvm_process::Process,
    pred: impl Fn(&Signal) -> bool,
) -> Option<Signal> {
    while let Some(sig) = proc.next_signal() {
        if pred(&sig) {
            return Some(sig);
        }
    }
    None
}

fn is_atom(term: &dreamvm_term::Term, _at: &Arc<AtomTable>, expected: &str) -> bool {
    // The canonical name lives on the AtomIndex (ADR 0004); a by_index table
    // lookup would resolve the wrong atom post the immediate-atom flip (task #40).
    match term.view() {
        ReprView::Atom(idx) => idx.atom().as_str() == expected,
        _ => false,
    }
}

fn assert_reason_atom(term: &dreamvm_term::Term, at: &Arc<AtomTable>, expected: &str) {
    assert!(
        is_atom(term, at, expected),
        "expected reason atom `{expected}`; got {term:?}"
    );
}
