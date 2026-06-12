//! Daemon-path SPAWN_REQUEST monitor-option wiring (v0.6 distribution follow-up).
//!
//! # What this proves
//!
//! The single-peer `route_events` path already wires the SPAWN_REQUEST monitor
//! option end to end (insert the `(spawn_ref, child, remote_watcher)` triple
//! into the connection's `dist_monitors`, set reply flag bit 1). The LIVE
//! DAEMON, however, drives spawn replies through the inbox-drain +
//! `DreamNode::send_spawn_reply` path, not `route_events`. This test exercises
//! that daemon path directly against a real loopback peer:
//!
//! 1. DREAM listens (EPMD-registered) and accepts one inbound erly initiator,
//!    holding a real `PeerConnection` in the unified pool.
//! 2. `DreamNode::send_spawn_reply(.., monitor_setup = true)` (the call the
//!    daemon's `flush_pending_dist_spawn_req_replies` makes) sends the wire
//!    `DOP_SPAWN_REPLY`. The initiator observes flag bit 1
//!    (`ERTS_DIST_SPAWN_FLAG_MONITOR`) set and bit 0 (link) clear.
//! 3. The locally-spawned child then exits via `exit_local_process`; the
//!    initiator observes a `DOP_MONITOR_P_EXIT` for the spawn ref -- proof the
//!    daemon-path `send_spawn_reply` recorded the monitor in `dist_monitors`
//!    (which `notify_local_exit` drains on local exit). Without the record the
//!    child's death would be silent on the wire.
//!
//! A `[link, monitor]` variant asserts both flag bits ride the same reply.
//!
//! Self-skips when `epmd` is absent on PATH (headless CI convention). Run:
//!   cargo test -p dreamvm-node --test daemon_spawn_reply_monitor
//!
//! # OTP reference
//!
//! - `dist.h:185-186`: `ERTS_DIST_SPAWN_FLAG_LINK = (1<<0)`,
//!   `ERTS_DIST_SPAWN_FLAG_MONITOR = (1<<1)`.
//! - `erl_process.c:13073-13099`: on `SPO_MONITOR` the spawn inserts an
//!   `ERTS_MON_TYPE_DIST_PROC` monitor keyed on the spawn ref into the child's
//!   monitor set + the connection's monitor table, and sets
//!   `dsflags |= ERTS_DIST_SPAWN_FLAG_MONITOR` on the reply.
//! - `dist.c` `DOP_MONITOR_P_EXIT` (op 21): the child's death walks the
//!   connection monitor table and sends `{21, From, To, Ref, Reason}` to the
//!   remote watcher (`erts_proc_sig_send_dist_monitor_down`).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_node::DreamNode;
use dreamvm_process::{ExitReason, ProcessTable, SpawnOpts};
use erly_erldist_tokio::{
    ConnectOptions, DistConnection, DistEvent, DistMessage, MonitorTarget, connect,
};
use erly_symbols::{NodeName, Ref as ErlRef};

use common::{EpmdGuard, epmd_available, initiator_identity};
use dreamvm_test_epmd as common;

const COOKIE: &str = "daemonspawnmoncookie";

/// Accept one inbound erly initiator into the DREAM pool, returning the node,
/// process table, and the initiator's own connection (to read wire replies).
///
/// Mirrors the off-tick accept pattern in `drain_listener.rs`: detach the
/// acceptor, drive the handshake on a task, fold the peer in via
/// `register_inbound_peer`.
async fn accept_one_initiator(
    node_name: &str,
    peer_node: &str,
    epmd_addr: SocketAddr,
    atom_table: Arc<AtomTable>,
) -> (DreamNode, DistConnection) {
    let mut node = DreamNode::with_epmd(node_name, COOKIE, atom_table, epmd_addr)
        .expect("valid node name")
        .with_visibility(true);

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
    node.reattach_acceptor(acceptor);
    let (peer_name, peer_conn) = accept_result.expect("accept must succeed");
    node.register_inbound_peer(peer_name, peer_conn)
        .await
        .expect("register_inbound_peer must succeed");

    let initiator_conn = conn_task.await.expect("initiator task must not panic");
    (node, initiator_conn)
}

/// Poll the initiator connection until a `SpawnReply` for `request_ref` arrives,
/// returning its `(link_setup, monitor_setup)` flag bits. Panics if none arrives
/// in the budget.
async fn await_spawn_reply_flags(conn: &mut DistConnection, request_ref: &ErlRef) -> (bool, bool) {
    for _ in 0..50 {
        if let Ok(events) = conn.poll_with_timeout(Duration::from_millis(20)).await {
            for event in events {
                if let DistEvent::Message(msg) = event
                    && let DistMessage::SpawnReply {
                        request_id, flags, ..
                    } = *msg
                    && &request_id == request_ref
                {
                    return (flags.link_setup, flags.monitor_setup);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("initiator never received a SPAWN_REPLY for the request ref");
}

/// Poll the initiator until a `MonitorPExit` for `ref_` arrives. Returns true
/// if seen within the budget.
///
/// The `from` carried on the wire is the dying child's pid resolved to the
/// node's registered (node, creation) at encode time (C4c), so we correlate on
/// the monitor ref -- the stable key OTP also keys the monitor on -- and assert
/// only that `from` is a pid, not a specific (node, creation).
async fn saw_monitor_p_exit(conn: &mut DistConnection, ref_: &ErlRef) -> bool {
    for _ in 0..50 {
        if let Ok(events) = conn.poll_with_timeout(Duration::from_millis(20)).await {
            for event in events {
                if let DistEvent::Message(msg) = event
                    && let DistMessage::MonitorPExit { from, ref_: r, .. } = *msg
                    && &r == ref_
                {
                    assert!(
                        matches!(from, MonitorTarget::Pid(_)),
                        "MONITOR_P_EXIT from must be a pid; got {from:?}"
                    );
                    return true;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

fn spawn_ref(peer_node: &str, id: &[u32]) -> ErlRef {
    ErlRef::new(
        erly_symbols::Atom::from_utf8(peer_node.as_bytes()).expect("valid node atom"),
        0,
        id,
    )
    .expect("valid ref")
}

/// Daemon-path `send_spawn_reply(monitor_setup = true)` sets reply flag bit 1,
/// records the monitor, and the child's exit fires `DOP_MONITOR_P_EXIT`.
#[tokio::test]
async fn daemon_spawn_reply_monitor_flags_and_child_exit_notifies_watcher() {
    if !epmd_available() {
        eprintln!("hint: `epmd` not on PATH; skipping daemon spawn-reply monitor test");
        return;
    }
    let daemon = match EpmdGuard::start_on_free_port() {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on a free port; skipping");
            return;
        }
    };

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));

    let node_name = "dream_dsm@127.0.0.1";
    let peer_node = "peer_dsm@127.0.0.1";
    let (mut node, mut initiator) =
        accept_one_initiator(node_name, peer_node, daemon.addr(), Arc::clone(&atom_table)).await;

    // The remote requester (lives on the initiator's node) + the local child the
    // spawn produced. The child must be a real local process so `exit_local_process`
    // can drive its death + the reverse DOP_MONITOR_P_EXIT.
    let requester = erly_symbols::Pid::new(peer_node.parse().unwrap(), 100, 0, 0);
    let child = proc_table.spawn(SpawnOpts::default());
    let request_ref = spawn_ref(peer_node, &[1, 0, 0]);

    // Daemon-path reply: monitor only (the call the daemon flush makes for a
    // [monitor]-option spawn request). Bit 1 set, bit 0 clear.
    let sent = node
        .send_spawn_reply(
            peer_node,
            &requester,
            request_ref.clone(),
            Some(child.clone()),
            "",
            false, // link_setup
            true,  // monitor_setup
        )
        .await
        .expect("send_spawn_reply must not error");
    assert!(sent, "peer is connected; reply must be sent");

    let (link_flag, monitor_flag) = await_spawn_reply_flags(&mut initiator, &request_ref).await;
    assert!(
        monitor_flag,
        "monitor-option reply must set ERTS_DIST_SPAWN_FLAG_MONITOR (bit 1)"
    );
    assert!(
        !link_flag,
        "monitor-only reply must leave the link bit clear"
    );

    // The child exits: the daemon-path-recorded `dist_monitors` entry must drive
    // a DOP_MONITOR_P_EXIT to the remote watcher (the requester).
    node.exit_local_process(&child, ExitReason::Normal, &mut proc_table)
        .await
        .expect("exit_local_process must not error");

    assert!(
        saw_monitor_p_exit(&mut initiator, &request_ref).await,
        "child exit must fire DOP_MONITOR_P_EXIT to the remote watcher \
         (proves send_spawn_reply recorded the monitor in dist_monitors)"
    );

    let _ = initiator.close().await;
}

/// `[link, monitor]` together: both reply flag bits ride the same daemon-path
/// reply (the link path was already wired; this guards the parallel).
#[tokio::test]
async fn daemon_spawn_reply_link_and_monitor_sets_both_flags() {
    if !epmd_available() {
        eprintln!("hint: `epmd` not on PATH; skipping daemon spawn-reply link+monitor test");
        return;
    }
    let daemon = match EpmdGuard::start_on_free_port() {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on a free port; skipping");
            return;
        }
    };

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));

    let node_name = "dream_dslm@127.0.0.1";
    let peer_node = "peer_dslm@127.0.0.1";
    let (mut node, mut initiator) =
        accept_one_initiator(node_name, peer_node, daemon.addr(), Arc::clone(&atom_table)).await;

    let requester = erly_symbols::Pid::new(peer_node.parse().unwrap(), 101, 0, 0);
    let child = proc_table.spawn(SpawnOpts::default());
    let request_ref = spawn_ref(peer_node, &[2, 0, 0]);

    let sent = node
        .send_spawn_reply(
            peer_node,
            &requester,
            request_ref.clone(),
            Some(child.clone()),
            "",
            true, // link_setup
            true, // monitor_setup
        )
        .await
        .expect("send_spawn_reply must not error");
    assert!(sent, "peer is connected; reply must be sent");

    let (link_flag, monitor_flag) = await_spawn_reply_flags(&mut initiator, &request_ref).await;
    assert!(
        link_flag && monitor_flag,
        "[link, monitor] reply must set both flag bits, got (link={link_flag}, monitor={monitor_flag})"
    );

    let _ = initiator.close().await;
}
