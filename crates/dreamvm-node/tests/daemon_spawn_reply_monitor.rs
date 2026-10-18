//! Selected daemon-path SPAWN_REQUEST monitor-option wiring.
//!
//! # What this proves
//!
//! The daemon drains an owned scheduler reply through the selected
//! `SelectedDistSpawnReplyHead`. This test drives that head against a real
//! loopback peer:
//!
//! 1. DREAM listens (EPMD-registered) and accepts one inbound erly initiator,
//!    holding a real `PeerConnection` in the unified pool.
//! 2. The selected daemon drive sends `DOP_SPAWN_REPLY`. The initiator observes
//!    flag bit 1
//!    (`ERTS_DIST_SPAWN_FLAG_MONITOR`) set and bit 0 (link) clear.
//! 3. The scheduler-owned child exits through `terminate_process` before
//!    the queued reply is driven; the
//!    initiator observes a `DOP_MONITOR_P_EXIT` for the spawn ref. The selected
//!    reply commit must have installed the connection monitor record.
//!
//! A `[link, monitor]` variant asserts both flag bits ride the same reply.
//!
//! Uses the in-process EPMD daemon (no external `epmd` binary). Run:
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
use dreamvm_bif_erlang::BifTable;
use dreamvm_node::DreamNode;
use dreamvm_process::{ExitReason, PendingDistSpawnReply, SpawnOpts};
use dreamvm_sched::Scheduler;
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef, VmIdentityDomain};
use erly_erldist_tokio::{
    ConnectOptions, DistConnection, DistEvent, DistMessage, MonitorTarget, connect,
};
use erly_symbols::{NodeName, Ref as ErlRef};

use common::{EpmdGuard, initiator_identity};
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
    identity_domain: VmIdentityDomain,
    controller_port_ids: dreamvm_port::PortIdGenerator,
) -> (DreamNode, DistConnection) {
    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse(node_name).unwrap(),
        COOKIE,
        atom_table,
        epmd_addr,
        identity_domain,
        controller_port_ids,
    )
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
    node.reattach_acceptor(acceptor)
        .expect("acceptor returns to its source node");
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

fn spawn_ref(peer_node: &str, id: &[u32]) -> ErlRef {
    ErlRef::new(
        erly_symbols::Atom::from_utf8(peer_node.as_bytes()).expect("valid node atom"),
        0,
        id,
    )
    .expect("valid ref")
}

async fn drive_selected_reply(node: &mut DreamNode, scheduler: &mut Scheduler) {
    for _ in 0..12 {
        // Transport owns the reply frame; the scheduler owns staged child exit.
        // Use the ordinary drive's timer-aware read while both complete.
        let _ = scheduler.run_one();
        node.drive_scheduler_once(scheduler)
            .await
            .expect("selected daemon drive must advance the spawn reply and child exit");
    }
}

fn queue_selected_reply(
    scheduler: &mut Scheduler,
    peer_node: &str,
    requester: &erly_symbols::Pid,
    request_ref: &ErlRef,
    child: &DreamPid,
    link_setup: bool,
    monitor_setup: bool,
) {
    scheduler.test_queue_dist_spawn_reply(PendingDistSpawnReply {
        peer_node: NodeName::parse(peer_node).expect("valid peer node"),
        to: DreamPid::external(requester.clone()),
        request_id: DreamRef::external(request_ref.clone()),
        result: Some(child.clone()),
        error_reason: erly_symbols::Atom::from_utf8(b"undefined").expect("valid atom"),
        link_setup,
        monitor_setup,
        trace_token: None,
    });
}

/// The selected daemon reply sets monitor flag bit 1 and records the monitor;
/// the child's exit then fires `DOP_MONITOR_P_EXIT`.
#[tokio::test]
async fn daemon_spawn_reply_monitor_flags_and_child_exit_notifies_watcher() {
    let daemon = EpmdGuard::start();

    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let atom_table = scheduler.arc_atom_table();

    let node_name = "dream_dsm@127.0.0.1";
    let peer_node = "peer_dsm@127.0.0.1";
    let (mut node, mut initiator) = accept_one_initiator(
        node_name,
        peer_node,
        daemon.addr(),
        Arc::clone(&atom_table),
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
    )
    .await;

    // The remote requester (lives on the initiator's node) + the local child the
    // spawn produced. The child must be a real resident so scheduler teardown
    // drives its death and the reverse DOP_MONITOR_P_EXIT.
    let requester = erly_symbols::Pid::new(peer_node.parse().unwrap(), 100, 0, 0);
    let child = scheduler.test_admit_resident(SpawnOpts::default());
    let request_ref = spawn_ref(peer_node, &[1, 0, 0]);

    // Daemon-path reply: monitor only. Bit 1 set, bit 0 clear.
    queue_selected_reply(
        &mut scheduler,
        peer_node,
        &requester,
        &request_ref,
        &child,
        false,
        true,
    );
    // Select the original child terminal while its successful spawn reply is
    // still queued. Reverse DOWN must wait for the retained reply admission.
    scheduler.terminate_process(&child, ExitReason::Normal);
    drive_selected_reply(&mut node, &mut scheduler).await;

    // A single transport read can contain both frames. Inspect its original
    // event FIFO together rather than discarding the suffix after the reply.
    let mut flags = None;
    let mut saw_down = false;
    for _ in 0..50 {
        if let Ok(events) = initiator.poll_with_timeout(Duration::from_millis(20)).await {
            for event in events {
                let DistEvent::Message(message) = event else {
                    continue;
                };
                match *message {
                    DistMessage::SpawnReply {
                        request_id,
                        flags: reply_flags,
                        ..
                    } if request_id == request_ref => {
                        assert!(flags.is_none(), "original reply publishes once");
                        flags = Some((reply_flags.link_setup, reply_flags.monitor_setup));
                    }
                    DistMessage::PayloadMonitorPExit {
                        from,
                        ref_: reference,
                        ..
                    } if reference == request_ref => {
                        assert!(
                            flags.is_some(),
                            "spawn reply precedes original reverse DOWN"
                        );
                        assert!(matches!(from, MonitorTarget::Pid(_)));
                        assert!(!saw_down, "original reverse DOWN publishes once");
                        saw_down = true;
                    }
                    _ => {}
                }
            }
        }
        if flags.is_some() && saw_down {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        flags,
        Some((false, true)),
        "original monitor-only reply flags"
    );
    assert!(
        saw_down,
        "the completed child retains its original remote DOWN"
    );
    assert!(!scheduler.test_contains_resident(&child));

    let _ = initiator.close().await;
}

/// `[link, monitor]` together: both reply flag bits ride one selected
/// daemon-path reply.
#[tokio::test]
async fn daemon_spawn_reply_link_and_monitor_sets_both_flags() {
    let daemon = EpmdGuard::start();

    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let atom_table = scheduler.arc_atom_table();

    let node_name = "dream_dslm@127.0.0.1";
    let peer_node = "peer_dslm@127.0.0.1";
    let (mut node, mut initiator) = accept_one_initiator(
        node_name,
        peer_node,
        daemon.addr(),
        Arc::clone(&atom_table),
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
    )
    .await;

    let requester = erly_symbols::Pid::new(peer_node.parse().unwrap(), 101, 0, 0);
    let child = scheduler.test_admit_resident(SpawnOpts::default());
    let request_ref = spawn_ref(peer_node, &[2, 0, 0]);

    queue_selected_reply(
        &mut scheduler,
        peer_node,
        &requester,
        &request_ref,
        &child,
        true,
        true,
    );
    drive_selected_reply(&mut node, &mut scheduler).await;

    let (link_flag, monitor_flag) = await_spawn_reply_flags(&mut initiator, &request_ref).await;
    assert!(
        link_flag && monitor_flag,
        "[link, monitor] reply must set both flag bits, got (link={link_flag}, monitor={monitor_flag})"
    );

    let _ = initiator.close().await;
}
