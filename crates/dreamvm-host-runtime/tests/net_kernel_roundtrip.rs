//! ADR 0015 C11 proof: a dist node-up/down event forwards through the scheduler
//! into the `net_kernel` host, which delivers `{nodeup, Node}` / `{nodedown,
//! Node}` to a host-registered `monitor_nodes` subscriber.
//!
//! The full seam against the REAL pieces, no mocks:
//!
//! - a real `dreamvm_sched::Scheduler` owning its resident Store and process
//!   services (so `drain_host_ops` and the
//!   `forward_node_event_to_net_kernel` producer both run end to end);
//! - the real `dreamvm_host_runtime::SupervisedNetKernelHost` drive task on a
//!   real tokio runtime;
//! - the real `Scheduler::dist_inbox_sender` node-up/down producer path the
//!   node coordinator drives.
//!
//! The legs:
//!
//! 1. A caller `gen_server:call(net_kernel, {monitor_nodes, true})` -> `ok`
//!    subscribes the caller at the HOST layer (the C11 substrate-side
//!    subscription, distinct from the emulator process flag).
//! 2. `dist_inbox_sender().push(NodeUp{peer})` -> the scheduler forwards a
//!    `{'$nodeup', peer}` sentinel into net_kernel's mailbox; the host lifts it
//!    to `SubstrateEvent::NodeUp` and sends `{nodeup, peer}` to the subscriber.
//! 3. `dist_inbox_sender().push(NodeDown{peer})` -> symmetric `{nodedown, peer}`.
//! 4. A `nodename` gen_call -> the node name (the state-query surface).
//! 5. `new_ticktime` requests cross the host/runtime-owner queue and preserve
//!    OTP's `unchanged` / `change_initiated` reply shapes.

#![cfg(feature = "beam")]

mod common;

use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifTable, NetTicktimeReply, NetTicktimeState};
use dreamvm_host_runtime::{SubstrateWiring, SupervisedNetKernelHost};
use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
use dreamvm_resources::DistEvent;
use dreamvm_resources::connect_queue::ConnectReq;
use dreamvm_sched::{RootRustHostConfig, Scheduler};
use dreamvm_term::{AtomIndex, Pid};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";
const PEER: &str = "peer@127.0.0.1";
const NET_TICKTIME: u32 = 60;
const CONNECT_A_CREATION: u32 = 21;
const CONNECT_B_CREATION: u32 = 22;
const NODE_EVENT_CREATION: u32 = 23;
const STATE_QUERY_CREATION: u32 = 24;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn atom_term(s: &str) -> EtfTerm {
    EtfTerm::Atom(atom(s))
}

/// A multi-thread runtime so the drive task makes progress while the test thread
/// polls `run_one` / drives the host.
fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

fn reply_to_next_ticktime_request(
    sched: &mut Scheduler,
    state: &NetTicktimeState,
    reply: NetTicktimeReply,
) -> (u64, u64) {
    for _ in 0..300 {
        let _ = sched.run_one();
        if let Some(request) = state.drain().into_iter().next() {
            let values = (request.milliseconds, request.transition_period_ms);
            let _ = request.reply.send(reply);
            return values;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("net_kernel host did not queue a ticktime request");
}

#[test]
fn schedulers_isolate_connect_state_and_waiters() {
    let sched_a = common::scheduler_on_node_creation(
        AtomTable::default(),
        BifTable::new(),
        Some((NODE, CONNECT_A_CREATION)),
    );
    let sched_b = common::scheduler_on_node_creation(
        AtomTable::default(),
        BifTable::new(),
        Some((NODE, CONNECT_B_CREATION)),
    );
    let state_a = sched_a.connect_state();
    let state_b = sched_b.connect_state();
    assert!(!Arc::ptr_eq(&state_a, &state_b));

    let (tx_a, mut rx_a) = tokio::sync::oneshot::channel();
    let (tx_b, mut rx_b) = tokio::sync::oneshot::channel();
    state_a.push(ConnectReq::new(
        erly_symbols::NodeName::parse(PEER).unwrap(),
        Some(Box::new(move |connected| {
            let _ = tx_a.send(connected);
        })),
    ));
    state_b.push(ConnectReq::new(
        erly_symbols::NodeName::parse(PEER).unwrap(),
        Some(Box::new(move |connected| {
            let _ = tx_b.send(connected);
        })),
    ));

    let request_a = state_a.drain().pop().expect("scheduler A request");
    (request_a.reply.expect("scheduler A reply"))(true);
    assert_eq!(rx_a.try_recv(), Ok(true));
    assert!(matches!(
        rx_b.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
    ));
    assert_eq!(state_b.depth(), 1);
}

/// Build `{'$gen_call', {CallerPid, Mref}, Request}` and send it to net_kernel.
fn send_gen_call(
    sched: &mut Scheduler,
    server: &Pid,
    caller: &Pid,
    mref: &ErlRef,
    request: EtfTerm,
) {
    let envelope = EtfTerm::Tuple(vec![
        atom_term("$gen_call"),
        EtfTerm::Tuple(vec![
            EtfTerm::Pid(caller.to_erly()),
            EtfTerm::Reference(mref.clone()),
        ]),
        request,
    ]);
    let source = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
        &envelope,
        sched.vm_identity_domain(),
    )
    .expect("classify gen_call source");
    assert!(
        sched
            .host_op_sender()
            .send_selected_host_source(
                server.clone(),
                dreamvm_node_substrate::SendDest::LocalPid(server.clone()),
                source,
            )
            .is_ok(),
        "gen_call must enqueue into net_kernel's mailbox"
    );
}

/// Retain unmatched messages while observing the exact selected owned mailbox.
fn poll_for_message(
    sched: &mut Scheduler,
    caller: &Pid,
    pending: &mut Vec<EtfTerm>,
    tries: usize,
    matches: impl Fn(&EtfTerm) -> bool,
) -> EtfTerm {
    for _ in 0..tries {
        let _ = sched.run_one();
        if let Some(index) = pending.iter().position(&matches) {
            return pending.remove(index);
        }
        match sched.test_take_mailbox_message(caller) {
            Ok(Some(message)) => {
                let message = dreamvm_etf::owned_to_etf(message).expect("project mailbox ETF");
                if matches(&message) {
                    return message;
                }
                pending.push(message);
            }
            Ok(None)
            | Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(error) => panic!("caller mailbox remains available: {error:?}"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("net_kernel message never reached the caller within {tries} slots");
}

/// Poll for `{Mref, Reply}` without discarding node notifications.
fn poll_for_reply(
    sched: &mut Scheduler,
    caller: &Pid,
    pending: &mut Vec<EtfTerm>,
    mref: &ErlRef,
    tries: usize,
) -> EtfTerm {
    let message = poll_for_message(sched, caller, pending, tries, |term| {
        matches!(term, EtfTerm::Tuple(pair) if pair.len() == 2
            && matches!(&pair[0], EtfTerm::Reference(reference) if reference == mref))
    });
    let EtfTerm::Tuple(pair) = &message else {
        unreachable!("matched a reply tuple")
    };
    pair[1].clone()
}

/// Poll for `{Tag, Node}`, retaining other messages in mailbox order.
fn poll_for_node_message(
    sched: &mut Scheduler,
    subscriber: &Pid,
    pending: &mut Vec<EtfTerm>,
    expect_tag: &str,
    tries: usize,
) -> String {
    let message = poll_for_message(sched, subscriber, pending, tries, |term| {
        matches!(term, EtfTerm::Tuple(pair) if pair.len() == 2
            && matches!(&pair[0], EtfTerm::Atom(tag) if tag.as_str() == expect_tag))
    });
    let EtfTerm::Tuple(pair) = &message else {
        unreachable!("matched a node tuple")
    };
    match &pair[1] {
        EtfTerm::Atom(node) => node.as_str().to_string(),
        other => panic!("{expect_tag} node element must be an atom, got {other:?}"),
    }
}

#[test]
fn node_event_forwards_to_net_kernel_monitor_nodes_subscriber() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node_creation(
        AtomTable::default(),
        BifTable::new(),
        Some((NODE, NODE_EVENT_CREATION)),
    );

    // Spawn the supervisor RustProcess to get the pid net_kernel resolves to.
    let (supervised, inbound) = SupervisedNetKernelHost::new(sched.connect_state());
    let net_ticktime_state = sched.net_ticktime_state();
    let supervisor_pid = sched
        .admit_root_rust_host(
            supervised,
            RootRustHostConfig::new(SpawnOpts::default(), "net-kernel-events"),
        )
        .expect("test process capacity");

    SupervisedNetKernelHost::start(
        supervisor_pid.clone(),
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            query_tx: None,
        },
        atom(NODE),
        net_ticktime_state,
        true,
        rt.handle(),
    );

    // Drain the HostOp::Register so net_kernel resolves.
    let _ = sched.run_one();
    let server_pid =
        match sched
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("net_kernel"), 0, 0))
        {
            Some(RegName::Pid(p)) => p,
            other => panic!("net_kernel must resolve to a pid, got {other:?}"),
        };
    assert_eq!(
        server_pid, supervisor_pid,
        "net_kernel must bind to the supervisor pid (the driven mailbox)"
    );

    // A caller/subscriber that parks on each reply.
    let subscriber = sched.test_admit_resident(SpawnOpts::default());
    let mut pending = Vec::new();

    // --- Leg 1: {monitor_nodes, true} -> ok (host-layer subscribe) ---
    let mref1 =
        ErlRef::new(subscriber.node_atom(), subscriber.creation(), &[1, 0, 0]).expect("ref");
    sched
        .test_with_resident_mut_rescheduled(&subscriber, |process| {
            process.status = ProcessStatus::Waiting;
        })
        .expect("subscriber remains resident");
    send_gen_call(
        &mut sched,
        &server_pid,
        &subscriber,
        &mref1,
        EtfTerm::Tuple(vec![atom_term("monitor_nodes"), atom_term("true")]),
    );
    let _ = sched.run_one();
    let reply1 = poll_for_reply(&mut sched, &subscriber, &mut pending, &mref1, 300);
    assert!(
        matches!(&reply1, EtfTerm::Atom(a) if a.as_str() == "ok"),
        "monitor_nodes(true) must reply `ok`, got {reply1:?}"
    );

    // --- Leg 2: NodeUp forwards into net_kernel -> {nodeup, peer} to subscriber.
    sched.dist_inbox_sender().push(DistEvent::NodeUp {
        is_hidden: false,
        node: erly_symbols::NodeName::parse(PEER).expect("valid peer node"),
        connection_id: None,
    });
    let up_node = poll_for_node_message(&mut sched, &subscriber, &mut pending, "nodeup", 300);
    assert_eq!(up_node, PEER, "subscriber must receive {{nodeup, peer}}");

    // --- Leg 3: NodeDown forwards into net_kernel -> {nodedown, peer}. ---
    sched.dist_inbox_sender().push(DistEvent::NodeDown {
        connection_epoch: None,
        connection_replaced: false,
        is_hidden: false,
        node: erly_symbols::NodeName::parse(PEER).expect("valid peer node"),
        cause: dreamvm_resources::DistInboxNodeDownCause::ConnectionClosed,
        notify_node_observers: true,
        link_pairs: Vec::new(),
        local_monitors: Vec::new(),
    });
    let down_node = poll_for_node_message(&mut sched, &subscriber, &mut pending, "nodedown", 300);
    assert_eq!(
        down_node, PEER,
        "subscriber must receive {{nodedown, peer}}"
    );

    drop(rt);
}

#[test]
fn state_queries_and_idempotent_ticktime_sync_round_trip() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node_creation(
        AtomTable::default(),
        BifTable::new(),
        Some((NODE, STATE_QUERY_CREATION)),
    );

    let (supervised, inbound) = SupervisedNetKernelHost::new(sched.connect_state());
    let net_ticktime_state = sched.net_ticktime_state();
    net_ticktime_state.publish_stable(u64::from(NET_TICKTIME) * 1_000);
    let supervisor_pid = sched
        .admit_root_rust_host(
            supervised,
            RootRustHostConfig::new(SpawnOpts::default(), "net-kernel-state"),
        )
        .expect("test process capacity");
    SupervisedNetKernelHost::start(
        supervisor_pid.clone(),
        inbound,
        SubstrateWiring {
            host_op_tx: sched.host_op_sender(),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            query_tx: None,
        },
        atom(NODE),
        Arc::clone(&net_ticktime_state),
        true,
        rt.handle(),
    );
    let _ = sched.run_one();
    let server_pid =
        match sched
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("net_kernel"), 0, 0))
        {
            Some(RegName::Pid(p)) => p,
            other => panic!("net_kernel must resolve, got {other:?}"),
        };

    let caller = sched.test_admit_resident(SpawnOpts::default());
    let mut pending = Vec::new();
    let mref = ErlRef::new(caller.node_atom(), caller.creation(), &[9, 0, 0]).expect("ref");
    sched
        .test_with_resident_mut_rescheduled(&caller, |process| {
            process.status = ProcessStatus::Waiting;
        })
        .expect("caller remains resident");
    send_gen_call(
        &mut sched,
        &server_pid,
        &caller,
        &mref,
        atom_term("nodename"),
    );
    let _ = sched.run_one();
    let reply = poll_for_reply(&mut sched, &caller, &mut pending, &mref, 300);
    assert!(
        matches!(&reply, EtfTerm::Atom(a) if a.as_str() == NODE),
        "nodename must reply the node name atom, got {reply:?}"
    );

    // OTP's remote-shell handoff always synchronizes its local tick interval
    // with the target. The common equal-value case is a real net_kernel
    // operation, not an unsupported mutation.
    let same_tick_ref =
        ErlRef::new(caller.node_atom(), caller.creation(), &[10, 0, 0]).expect("ref");
    sched
        .test_with_resident_mut_rescheduled(&caller, |process| {
            process.status = ProcessStatus::Waiting;
        })
        .expect("caller remains resident");
    send_gen_call(
        &mut sched,
        &server_pid,
        &caller,
        &same_tick_ref,
        EtfTerm::Tuple(vec![
            atom_term("new_ticktime"),
            EtfTerm::Integer(
                i32::try_from(NET_TICKTIME * 1000).expect("ticktime fits ETF integer"),
            ),
            EtfTerm::Integer(60_000),
        ]),
    );
    let _ = sched.run_one();
    assert_eq!(
        reply_to_next_ticktime_request(
            &mut sched,
            &net_ticktime_state,
            NetTicktimeReply::Unchanged,
        ),
        (60_000, 60_000)
    );
    let same_tick_reply = poll_for_reply(&mut sched, &caller, &mut pending, &same_tick_ref, 300);
    assert!(
        matches!(&same_tick_reply, EtfTerm::Atom(a) if a.as_str() == "unchanged"),
        "same-value new_ticktime must reply `unchanged`, got {same_tick_reply:?}"
    );

    // A different value is admitted by the distribution owner and preserves
    // the native host's asynchronous gen-call reply authority.
    let changed_tick_ref =
        ErlRef::new(caller.node_atom(), caller.creation(), &[11, 0, 0]).expect("ref");
    sched
        .test_with_resident_mut_rescheduled(&caller, |process| {
            process.status = ProcessStatus::Waiting;
        })
        .expect("caller remains resident");
    send_gen_call(
        &mut sched,
        &server_pid,
        &caller,
        &changed_tick_ref,
        EtfTerm::Tuple(vec![
            atom_term("new_ticktime"),
            EtfTerm::Integer(30_000),
            EtfTerm::Integer(60_000),
        ]),
    );
    let _ = sched.run_one();
    assert_eq!(
        reply_to_next_ticktime_request(
            &mut sched,
            &net_ticktime_state,
            NetTicktimeReply::ChangeInitiated,
        ),
        (30_000, 60_000)
    );
    let changed_tick_reply =
        poll_for_reply(&mut sched, &caller, &mut pending, &changed_tick_ref, 300);
    assert!(
        matches!(&changed_tick_reply, EtfTerm::Atom(a)
            if a.as_str() == "change_initiated"),
        "tick-time mutation must return change_initiated, got {changed_tick_reply:?}"
    );

    drop(rt);
}
