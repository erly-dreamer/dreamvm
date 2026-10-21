//! Wire order of back-to-back outbound distribution signals.
//!
//! OTP appends every remote signal to one per-connection queue inside the
//! calling BIF (`erts_dsig_send` in `dist.c`), so one process's signals to one
//! peer reach the wire in program order. The reference manual's only
//! guarantee is that if A sends S1 and later S2 to B, S1 does not arrive after
//! S2 (`ref_man_processes.md`).
//!
//! Each scenario runs the real `dist_signal_order` fixture, which issues its
//! signals in one slice with no yield between them, against an erly peer that
//! records the frames DREAM writes. Every scenario runs twice through the real
//! `DistributionRuntime`: with the process on the scheduler that owns the node,
//! and with the process on a sibling scheduler whose worker service publishes
//! its claim to the coordinator.

use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_host_runtime::SchedulerRuntimeService;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerSet};
use erly_erldist_tokio::AsyncAdapter as _;
use erly_erldist_tokio::{
    AcceptOptions, DFlags, DistConnection, DistEvent as WireEvent, DistMessage, HandshakeIdentity,
    HandshakeRole, bind_without_epmd,
};
use erly_etf::Term;
use erly_symbols::NodeName;

use super::selected_tests::selected_test_bif_table;
use super::*;
use crate::DistributionRuntime;

#[derive(Clone, Copy, Debug)]
enum Route {
    /// The process runs on the scheduler that owns the node.
    Primary,
    /// The process runs on a sibling scheduler whose worker service publishes
    /// its claim to the coordinator.
    Worker,
}

struct Wire {
    rt: tokio::runtime::Runtime,
    primary: Scheduler,
    sibling: Scheduler,
    runtime: DistributionRuntime,
    worker_service: Box<dyn SchedulerRuntimeService>,
    peer: DistConnection,
    remote: DreamPid,
    module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl Wire {
    fn new() -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("order-test runtime");
        let bifs = selected_test_bif_table();
        let repr =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("dist_signal_order"))
                .expect("parse the dist_signal_order fixture");
        let module = dreamvm_ir::lower(&repr, &bifs).expect("lower the fixture");
        let mut scheduler =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        // group_leader/2 and friends run through the pinned OTP wrappers.
        for name in ["erlang", "erts_internal"] {
            let repr = dreamvm_loader::parse_beam(
                dreamvm_test_fixtures::otp_fixture_bytes(name).expect("pinned wrapper fixture"),
            )
            .expect("parse the pinned wrapper");
            let wrapper = dreamvm_ir::lower(&repr, &selected_test_bif_table())
                .expect("lower the pinned wrapper");
            scheduler
                .activate_portable_module(Arc::new(wrapper))
                .expect("activate the pinned wrapper");
        }
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate the fixture");
        let mut node = DreamNode::with_epmd_in_domain(
            NodeName::parse("order-dream@identity.test").unwrap(),
            "cookie",
            scheduler.arc_atom_table(),
            "127.0.0.1:9".parse().unwrap(),
            scheduler.vm_identity_domain().clone(),
            scheduler.port_id_generator(),
        )
        .expect("construct the order-test node");
        node.activate_identity_without_listener()
            .expect("the coordinator owns the VM's distribution identity");

        let peer_name = NodeName::parse("order-peer@127.0.0.1").unwrap();
        let (node, peer) = rt.block_on(async move {
            let identity = HandshakeIdentity::new(
                peer_name.clone(),
                1,
                HandshakeRole::Acceptor,
                DFlags::default(),
            );
            let mut listener = bind_without_epmd(
                &identity,
                "cookie",
                "127.0.0.1:0".parse().unwrap(),
                AcceptOptions::default(),
            )
            .await
            .expect("bind the raw peer");
            node = node.with_erl_dist_port(Some(listener.local_addr().port()));
            let (accepted, connected) = tokio::join!(listener.accept(), node.connect(&peer_name));
            connected.expect("DREAM dials the raw peer");
            (node, accepted.expect("the raw peer accepts DREAM"))
        });
        let peer_name = NodeName::parse("order-peer@127.0.0.1").unwrap();
        let remote =
            DreamPid::external(erly_symbols::Pid::new(peer_name.as_atom().clone(), 9, 0, 1));

        let mut schedulers = SchedulerSet::build(scheduler, 2).into_schedulers();
        let primary = schedulers.remove(0);
        let sibling = schedulers.remove(0);
        let mut runtime = DistributionRuntime::new(node, None);
        let worker_service = runtime
            .worker_service()
            .expect("the runtime offers a worker service");
        Self {
            rt,
            primary,
            sibling,
            runtime,
            worker_service,
            peer,
            remote,
            module,
        }
    }

    fn scheduler_for(&mut self, route: Route) -> &mut Scheduler {
        match route {
            Route::Primary => &mut self.primary,
            Route::Worker => &mut self.sibling,
        }
    }

    /// Spawn `function(RemotePid)` on the route's scheduler.
    fn spawn_fixture(&mut self, route: Route, function: &str) -> DreamPid {
        let remote = self.remote.to_erly();
        let module = self.module.clone();
        let scheduler = self.scheduler_for(route);
        let function = scheduler.atom_table().intern(function).unwrap();
        let entry = scheduler
            .prepare_selected_direct_entry(function, &[Term::Pid(remote)])
            .expect("prepare the remote pid argument");
        scheduler.spawn_activated_module(module, entry, SpawnOpts::default())
    }

    /// Run until the fixture waits in a `receive` or ends.
    ///
    /// `await_signals` keeps the scheduler turning through idle gaps until the
    /// fixture has parked new signals, for a fixture that resumes only after a
    /// timer fires or its earlier control reached the wire.
    fn run_until_parked(&mut self, route: Route, fixture: &DreamPid, await_signals: bool) {
        let scheduler = self.scheduler_for(route);
        for _ in 0..600 {
            match scheduler.run_one() {
                RunResult::Exited(exited, _, _) if &exited == fixture => return,
                RunResult::Exception(exited, error) if &exited == fixture => {
                    // A fixture that ends with `exit(Reason)` is the scenario.
                    let report = format!("{error:?}");
                    if report.contains("class: Exit") {
                        return;
                    }
                    panic!("the fixture raised: {report}");
                }
                RunResult::Drained => {
                    let produced = scheduler.dist_outbox().has_pending_relationship_work()
                        || !scheduler.pending_dist_sends().is_empty();
                    if !await_signals || produced {
                        return;
                    }
                    scheduler.park_for_io_public(10);
                }
                _ => {}
            }
        }
        panic!("the fixture never parked");
    }

    /// One service turn: the worker publishes its claim (on the worker
    /// route), then the coordinator installs and drives whatever reached it.
    fn turn(&mut self, route: Route) {
        let handle = self.rt.handle().clone();
        if matches!(route, Route::Worker) {
            self.worker_service.drive(&mut self.sibling, &handle);
        }
        self.runtime.drive(&mut self.primary, &handle);
    }

    /// Messages the raw peer has received since the last call, waiting briefly.
    fn peer_messages(&mut self) -> Vec<DistMessage> {
        let events = self
            .rt
            .block_on(self.peer.poll_with_timeout(Duration::from_millis(20)))
            .expect("the raw peer polls");
        events
            .into_iter()
            .filter_map(|event| match event {
                WireEvent::Message(message) => Some(*message),
                _ => None,
            })
            .collect()
    }

    /// Drive the node until it has nothing outbound left and the peer has been
    /// quiet for a settle window, returning the messages the peer saw.
    fn flush_messages(&mut self, route: Route) -> Vec<DistMessage> {
        self.flush_messages_running(route, false)
    }

    /// [`Self::flush_messages`], also giving the owning scheduler a slot each turn so
    /// processes the traffic starts (an inbound spawn) can run.
    fn flush_messages_running(&mut self, route: Route, run_primary: bool) -> Vec<DistMessage> {
        let mut messages = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut quiet_since = Instant::now();
        while Instant::now() < deadline {
            if run_primary {
                let _ = self.primary.run_one();
            }
            self.turn(route);
            let chunk = self.peer_messages();
            if !chunk.is_empty() || self.runtime.node().selected_dist_outbound_pending() {
                quiet_since = Instant::now();
            } else if quiet_since.elapsed() >= Duration::from_millis(300) {
                return messages;
            }
            messages.extend(chunk);
        }
        panic!(
            "the outbound drain never settled; saw {} messages",
            messages.len()
        );
    }

    /// Drive the node until it has nothing outbound left and the peer has been
    /// quiet for a settle window, returning the frames the peer saw. The
    /// window is what catches a frame that should not exist.
    fn flush(&mut self, route: Route) -> Vec<&'static str> {
        self.flush_running(route, false)
    }

    /// [`Self::flush`], also giving the owning scheduler a slot each turn so
    /// processes the traffic starts (an inbound spawn) can run.
    fn flush_running(&mut self, route: Route, run_primary: bool) -> Vec<&'static str> {
        self.flush_messages_running(route, run_primary)
            .into_iter()
            .map(|message| frame_kind(&message))
            .collect()
    }

    /// Spawn the fixture, let it produce its signals, and return every frame
    /// the peer saw. `release` first flushes what the fixture produced before
    /// its timed wait, then lets it continue.
    fn observe(&mut self, route: Route, function: &str, release: bool) -> Vec<&'static str> {
        let fixture = self.spawn_fixture(route, function);
        self.run_until_parked(route, &fixture, false);
        let mut kinds = self.flush(route);
        if release {
            self.run_until_parked(route, &fixture, true);
            kinds.extend(self.flush(route));
        }
        kinds
    }
}

fn frame_kind(message: &DistMessage) -> &'static str {
    match message {
        DistMessage::Link { .. } => "link",
        DistMessage::UnlinkId { .. } => "unlink_id",
        DistMessage::Send { .. } | DistMessage::SendSender { .. } => "send",
        DistMessage::Exit2 { .. } | DistMessage::PayloadExit2 { .. } => "exit2",
        DistMessage::Exit { .. } | DistMessage::PayloadExit { .. } => "link_exit",
        DistMessage::GroupLeader { .. } => "group_leader",
        DistMessage::MonitorP { .. } => "monitor",
        DistMessage::DemonitorP { .. } => "demonitor",
        DistMessage::SpawnRequest { .. } => "spawn_request",
        DistMessage::SpawnReply { .. } => "spawn_reply",
        _ => "other",
    }
}

fn assert_wire_order(function: &str, release: bool, expected: &[&str]) {
    for route in [Route::Primary, Route::Worker] {
        let mut wire = Wire::new();
        assert_eq!(
            wire.observe(route, function, release),
            expected,
            "{function} over {route:?} must reach the wire in program order"
        );
    }
}

/// `exit(R, first), R ! second`: R sees the kill before the message, so the
/// message is never observed by a process that does not trap exits.
#[test]
fn exit_then_send_reaches_the_wire_exit_first() {
    assert_wire_order("exit_then_send", false, &["exit2", "send"]);
}

#[test]
fn send_then_exit_reaches_the_wire_send_first() {
    assert_wire_order("send_then_exit", false, &["send", "exit2"]);
}

/// The guarantee the old links-before-sends rule was written for, now held by
/// production order alone.
#[test]
fn link_then_send_reaches_the_wire_link_first() {
    assert_wire_order("link_then_send", false, &["link", "send"]);
}

/// The rule over-applied: a link no longer overtakes an earlier send.
#[test]
fn send_then_link_keeps_the_send_first() {
    assert_wire_order("send_then_link", false, &["send", "link"]);
}

/// `link, unlink, link`: the peer must see the second LINK after the UNLINK_ID,
/// or it drops the relation while DREAM still believes it is linked.
#[test]
fn relink_reaches_the_wire_as_link_unlink_link() {
    assert_wire_order("relink", true, &["link", "unlink_id", "link"]);
}

/// A link that is already unlinking sends no EXIT when its process dies
/// (`erts_proc_exit_handle_link` skips an unlinking link), because UNLINK_ID
/// reached the wire first and removed the connection's link pair.
#[test]
fn unlink_then_exit_sends_no_link_exit() {
    assert_wire_order("unlink_then_exit", true, &["link", "unlink_id"]);
}

/// The caller blocks until its group-leader control is on the wire, so the send
/// that follows it cannot overtake; the fixture resumes between the two.
#[test]
fn group_leader_then_send_reaches_the_wire_in_order() {
    assert_wire_order("group_leader_then_send", true, &["group_leader", "send"]);
}

/// The same inversion through the segmented prepared-send path.
#[test]
fn exit_then_large_send_reaches_the_wire_exit_first() {
    assert_wire_order("exit_then_large_send", false, &["exit2", "send"]);
}

#[test]
fn large_send_then_exit_reaches_the_wire_send_first() {
    assert_wire_order("large_send_then_exit", false, &["send", "exit2"]);
}

fn link_signal(scheduler: &mut Scheduler, local: &DreamPid, remote_id: u32) {
    let remote = DreamPid::external(erly_symbols::Pid::new(
        NodeName::parse("order-peer@127.0.0.1")
            .unwrap()
            .as_atom()
            .clone(),
        remote_id,
        0,
        1,
    ));
    scheduler.test_with_resident_ops(|residents| {
        residents.queue_dist_link(dreamvm_process::PendingDistLink {
            target_node: NodeName::parse("order-peer@127.0.0.1").unwrap(),
            local: local.clone(),
            remote,
        })
    });
}

/// A signal the driver could not start (a reverse-exit admission refusal) is
/// parked at the front, so the next turn resumes it before anything behind it.
#[test]
fn a_retained_front_signal_resumes_before_the_rest_of_the_claim() {
    let mut scheduler = Scheduler::new(AtomTable::default(), selected_test_bif_table())
        .expect("qualified test VM clock");
    let local = scheduler.vm_identity_domain().mint_pid(5, 0).unwrap();
    link_signal(&mut scheduler, &local, 1);
    link_signal(&mut scheduler, &local, 2);
    let claim = scheduler
        .dist_outbox()
        .claim()
        .map_payloads(detach_owned_dist_send, detach_dist_spawn_link);
    let mut ingress = OutboundDistIngress::new(claim);

    let Some(DistSignal::Link(first)) = ingress.next() else {
        panic!("the claim starts with the first link");
    };
    assert_eq!(first.remote.to_erly().id(), 1);
    ingress.retain_front(DistSignal::Link(first));
    assert!(!ingress.is_empty());

    let remotes = std::iter::from_fn(|| ingress.next())
        .map(|signal| match signal {
            DistSignal::Link(link) => link.remote.to_erly().id(),
            _ => panic!("only links were parked"),
        })
        .collect::<Vec<_>>();
    assert_eq!(remotes, [1, 2]);
    assert!(ingress.is_empty());
}

/// A process that links a peer and dies in the same slice: the LINK is on the
/// wire before its death, so the peer sees LINK then the link-death EXIT.
#[test]
fn link_then_exit_sends_the_link_and_its_exit() {
    assert_wire_order("link_then_exit", false, &["link", "link_exit"]);
}

/// A monitor whose watcher dies in the same slice leaves nothing behind on the
/// peer: either the exit withdrew the unsent setup, or the setup went out and
/// its DEMONITOR followed it. The inversion would be a lone or reversed pair.
#[test]
fn monitor_then_exit_leaves_no_monitor_on_the_peer() {
    for route in [Route::Primary, Route::Worker] {
        let mut wire = Wire::new();
        let kinds = wire.observe(route, "monitor_then_exit", false);
        assert!(
            kinds.is_empty() || kinds == ["monitor", "demonitor"],
            "monitor_then_exit over {route:?} left {kinds:?} on the wire"
        );
    }
}

/// Run each fixture to its parking point in order, then flush once, so their
/// signals share one claim.
fn observe_all(wire: &mut Wire, route: Route, functions: &[&str]) -> Vec<&'static str> {
    let fixtures = functions
        .iter()
        .map(|function| wire.spawn_fixture(route, function))
        .collect::<Vec<_>>();
    for fixture in &fixtures {
        wire.run_until_parked(route, fixture, false);
    }
    wire.flush(route)
}

/// A reverse-exit admission the node refuses parks that exit at the front of
/// the ingress. Nothing behind it may overtake, and it must still be sent once
/// admission succeeds.
#[test]
fn a_refused_reverse_exit_admission_is_retried_before_anything_behind_it() {
    for route in [Route::Primary, Route::Worker] {
        let mut wire = Wire::new();
        wire.runtime
            .node()
            .reverse_exit_admission_refusals
            .store(2, std::sync::atomic::Ordering::Relaxed);
        let kinds = observe_all(&mut wire, route, &["link_then_exit", "send_then_exit"]);
        assert_eq!(
            kinds,
            ["link", "link_exit", "send", "exit2"],
            "the refused link exit must stay ahead of the later sends over {route:?}"
        );
        assert_eq!(
            wire.runtime
                .node()
                .reverse_exit_admission_refusals
                .load(std::sync::atomic::Ordering::Relaxed),
            0,
            "both refusals were consumed by real retries"
        );
    }
}

/// OTP builds the spawn link and sends SPAWN_REPLY inside the spawn, before the
/// child runs, so a child that dies at once is stamped after its reply and its
/// link-death EXIT cannot overtake it.
#[test]
fn a_spawn_reply_reaches_the_wire_before_its_childs_exit() {
    let mut wire = Wire::new();
    let peer_node = "order-peer@127.0.0.1";
    let requester = erly_symbols::Pid::new(peer_node.parse().unwrap(), 100, 0, 1);
    let request_id = erly_symbols::Ref::new(
        erly_symbols::Atom::from_utf8(peer_node.as_bytes()).unwrap(),
        1,
        &[1, 0, 0],
    )
    .expect("valid ref");
    wire.rt
        .block_on(wire.peer.send(DistMessage::SpawnRequest {
            request_id,
            from: requester.clone(),
            group_leader: requester,
            module: erly_symbols::Atom::from_utf8(b"dist_signal_order").unwrap(),
            function: erly_symbols::Atom::from_utf8(b"quick_exit").unwrap(),
            arity: 0,
            arg_list: Term::Nil,
            options: vec![erly_erldist::SpawnOption::Link].into(),
            trace_token: None,
        }))
        .expect("the SPAWN_REQUEST flushes");
    let kinds = wire.flush_running(Route::Primary, true);
    assert_eq!(kinds, ["spawn_reply", "link_exit"]);
}

/// A remote send whose payload exceeds the 16 MiB write-buffer watermark is
/// encoded and streamed to the peer in quanta rather than failing ETF encoding
/// or rejecting admission.
#[test]
fn remote_send_exceeding_write_buffer_watermark_is_delivered_in_full() {
    use dreamvm_fiber::{DEFAULT_STACK_BYTES, FiberBuild, FiberFuture, selected_normal_completion};
    use dreamvm_nif::Bytes;
    use dreamvm_sched::fiber::spawn_fiber;

    let mut wire = Wire::new();
    let remote = wire.remote.clone();
    let payload_len = 20 * 1024 * 1024;
    let fiber = FiberFuture::from_body(
        FiberBuild {
            label: "large-send".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        move |fiber| {
            fiber
                .send(remote, Bytes::from(vec![42u8; payload_len]))
                .expect("a 20 MiB remote payload must admit");
            selected_normal_completion()
        },
    )
    .expect("alloc large-send fiber");
    let _sender = spawn_fiber(&mut wire.primary, fiber);

    for _ in 0..100 {
        if matches!(wire.primary.run_one(), RunResult::Drained) {
            break;
        }
    }

    let messages = wire.flush_messages(Route::Primary);
    let send_message = messages
        .into_iter()
        .find(|message| {
            matches!(
                message,
                DistMessage::Send { .. } | DistMessage::SendSender { .. }
            )
        })
        .expect("peer must receive the 20 MiB send message");
    let payload = match send_message {
        DistMessage::Send { message, .. } | DistMessage::SendSender { message, .. } => message,
        _ => unreachable!(),
    };
    let Term::Binary(ref bytes) = payload else {
        panic!("expected Term::Binary payload; got {payload:?}");
    };
    assert_eq!(bytes.len(), payload_len);
    assert_eq!(bytes[0], 42);
    assert_eq!(bytes[payload_len - 1], 42);
}

/// A remote spawn request whose argument ETF exceeds the 16 MiB write-buffer
/// watermark is admitted and delivered to the peer, without synthesizing an
/// artificial `noconnection` reply.
#[test]
fn remote_spawn_request_with_large_args_reaches_peer_without_noconnection() {
    use dreamvm_fiber::{DEFAULT_STACK_BYTES, FiberBuild, FiberFuture, selected_normal_completion};
    use dreamvm_process::DistSpawnReplyState;
    use dreamvm_sched::fiber::spawn_fiber;

    let mut wire = Wire::new();
    let peer_node = NodeName::parse("order-peer@127.0.0.1").unwrap();
    let request_ref = wire
        .primary
        .vm_identity_domain()
        .mint_ref([888, 0, 0])
        .expect("valid request ref");

    // Spawn a requester fiber on primary that waits for a reply.
    let fiber = FiberFuture::from_body(
        FiberBuild {
            label: "spawn-requester".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        move |fiber| {
            let _ = fiber.recv::<()>();
            selected_normal_completion()
        },
    )
    .expect("alloc spawn requester fiber");
    let requester = spawn_fiber(&mut wire.primary, fiber);

    // Let the requester run to wait in recv.
    for _ in 0..100 {
        if matches!(wire.primary.run_one(), RunResult::Drained) {
            break;
        }
    }

    // Record spawn reply state on the requester.
    wire.primary.test_with_resident_ops(|residents| {
        residents.record_dist_spawn_reply_state(
            &requester,
            request_ref.clone(),
            DistSpawnReplyState {
                connection_epoch: None,
                peer_node: peer_node.clone(),
                reply_tag: dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known(
                    "spawn_reply",
                )),
                no_smsg: false,
                no_emsg: false,
                link: false,
                monitor: false,
                monitor_tag: None,
            },
        );
    });

    let arg_len = 20 * 1024 * 1024;
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
        assert!(roots.is_empty());
        let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(vec![
            42u8;
            arg_len
        ]))?;
        let nil = builder.nil()?;
        let list = builder.cons(binary, nil)?;
        builder.select_result(list)
    })
    .expect("term plan for 20 MiB spawn argument");

    let (args, incident) = wire
        .primary
        .test_with_resident_ops(|residents| {
            residents.with_term_domain_lease(|lease| {
                dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                    lease,
                    plan,
                    |_| -> Result<dreamvm_term::AtomIndex, std::convert::Infallible> {
                        unreachable!()
                    },
                )
            })
        })
        .expect("build large spawn argument");
    assert!(!incident);

    let request = dreamvm_process::PendingDistSpawnRequest {
        target_node: peer_node,
        connection_epoch: None,
        from: requester.clone(),
        group_leader: requester.clone(),
        module: erly_symbols::Atom::known("dist_signal_order"),
        function: erly_symbols::Atom::known("quick_exit"),
        arity: 1,
        args,
        options: dreamvm_term::OwnedTerm::portable_nil(),
        trace_token: None,
        request_ref: request_ref.clone(),
    };

    wire.primary.test_with_resident_ops(|residents| {
        residents.queue_dist_spawn_request(request);
    });

    let messages = wire.flush_messages_running(Route::Primary, true);
    let spawn_request = messages
        .into_iter()
        .find(|message| matches!(message, DistMessage::SpawnRequest { .. }))
        .expect("peer must receive DistMessage::SpawnRequest");

    let DistMessage::SpawnRequest {
        request_id,
        from,
        module,
        function,
        arity,
        arg_list,
        ..
    } = spawn_request
    else {
        unreachable!();
    };

    assert_eq!(request_id, request_ref.to_erly());
    assert_eq!(from, requester.to_erly());
    assert_eq!(module.as_str(), "dist_signal_order");
    assert_eq!(function.as_str(), "quick_exit");
    assert_eq!(arity, 1);

    let Term::List {
        ref elements,
        ref tail,
    } = arg_list
    else {
        panic!("expected Term::List; got {arg_list:?}");
    };
    assert_eq!(elements.len(), 1);
    let Term::Binary(bytes) = &elements[0] else {
        panic!("expected Term::Binary; got {:?}", elements[0]);
    };
    assert_eq!(bytes.len(), arg_len);
    assert_eq!(bytes[0], 42);
    assert_eq!(bytes[arg_len - 1], 42);
    assert!(matches!(tail.as_ref(), Term::Nil));

    // Requester must NOT have received an artificial noconnection spawn reply.
    let (inbox_len, has_reply) = wire
        .primary
        .test_with_resident(&requester, |process| {
            let replies = &process
                .rare_opt()
                .expect("rare state")
                .dist_spawn_reply_state;
            (
                process.inbox.message_len(),
                replies.contains_key(&request_ref),
            )
        })
        .expect("requester must remain resident");
    assert_eq!(
        inbox_len, 0,
        "requester must not receive an artificial noconnection reply"
    );
    assert!(
        has_reply,
        "pending reply state must remain registered while awaiting peer"
    );
}

fn decode_evacuate_message(msg: &DistMessage, expected_tag: &str) -> Option<(u32, usize)> {
    let payload = match msg {
        DistMessage::Send { message, .. } | DistMessage::SendSender { message, .. } => message,
        _ => return None,
    };
    let elements = match payload {
        Term::Tuple(elements) => elements,
        _ => return None,
    };
    if elements.len() != 3 {
        return None;
    }
    let tag = match &elements[0] {
        Term::Atom(atom) => atom.as_str(),
        _ => return None,
    };
    if tag != expected_tag {
        return None;
    }
    let seq = match elements[1] {
        Term::SmallInteger(n) => n as u32,
        Term::Integer(n) => n as u32,
        _ => return None,
    };
    let sched_id = match elements[2] {
        Term::SmallInteger(n) => n as usize,
        Term::Integer(n) => n as usize,
        _ => return None,
    };
    Some((seq, sched_id))
}

struct FleetWire {
    rt: tokio::runtime::Runtime,
    schedulers: Vec<Scheduler>,
    runtime: DistributionRuntime,
    worker_services: Vec<Box<dyn SchedulerRuntimeService>>,
    peer: DistConnection,
    remote: DreamPid,
    module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
}

impl FleetWire {
    fn new() -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("fleet-test runtime");
        let bifs = selected_test_bif_table();
        let repr =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("dist_signal_order"))
                .expect("parse dist_signal_order");
        let module = dreamvm_ir::lower(&repr, &bifs).expect("lower dist_signal_order");
        let mut scheduler =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        for name in ["erlang", "erts_internal"] {
            let repr = dreamvm_loader::parse_beam(
                dreamvm_test_fixtures::otp_fixture_bytes(name).expect("pinned wrapper fixture"),
            )
            .expect("parse wrapper");
            let wrapper =
                dreamvm_ir::lower(&repr, &selected_test_bif_table()).expect("lower wrapper");
            scheduler
                .activate_portable_module(Arc::new(wrapper))
                .expect("activate wrapper");
        }
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate fixture");
        let mut node = DreamNode::with_epmd_in_domain(
            NodeName::parse("fleet-dream@identity.test").unwrap(),
            "cookie",
            scheduler.arc_atom_table(),
            "127.0.0.1:9".parse().unwrap(),
            scheduler.vm_identity_domain().clone(),
            scheduler.port_id_generator(),
        )
        .expect("construct fleet node");
        node.activate_identity_without_listener()
            .expect("coordinator owns distribution identity");

        let peer_name = NodeName::parse("fleet-peer@127.0.0.1").unwrap();
        let peer_connect_name = peer_name.clone();
        let (node, peer) = rt.block_on(async move {
            let identity = HandshakeIdentity::new(
                peer_connect_name.clone(),
                1,
                HandshakeRole::Acceptor,
                DFlags::default(),
            );
            let mut listener = bind_without_epmd(
                &identity,
                "cookie",
                "127.0.0.1:0".parse().unwrap(),
                AcceptOptions::default(),
            )
            .await
            .expect("bind raw peer");
            node = node.with_erl_dist_port(Some(listener.local_addr().port()));
            let (accepted, connected) =
                tokio::join!(listener.accept(), node.connect(&peer_connect_name));
            connected.expect("DREAM dials peer");
            (node, accepted.expect("peer accepts DREAM"))
        });

        let remote =
            DreamPid::external(erly_symbols::Pid::new(peer_name.as_atom().clone(), 9, 0, 1));
        let mut schedulers = SchedulerSet::build(scheduler, 3).into_schedulers();
        let mut runtime = DistributionRuntime::new(node, None);
        runtime.install_primary_dist_outbox_publisher(&mut schedulers[0]);
        let ws2 = runtime.worker_service().expect("ws 2");
        let ws3 = runtime.worker_service().expect("ws 3");
        Self {
            rt,
            schedulers,
            runtime,
            worker_services: vec![ws2, ws3],
            peer,
            remote,
            module,
        }
    }

    fn turn(&mut self) {
        let handle = self.rt.handle().clone();
        self.worker_services[0].drive(&mut self.schedulers[1], &handle);
        self.worker_services[1].drive(&mut self.schedulers[2], &handle);
        self.runtime.drive(&mut self.schedulers[0], &handle);
    }

    fn step_schedulers(&mut self) {
        for scheduler in &mut self.schedulers {
            let _ = scheduler.run_one();
        }
    }

    fn peer_messages(&mut self) -> Vec<DistMessage> {
        let events = self
            .rt
            .block_on(self.peer.poll_with_timeout(Duration::from_millis(20)))
            .expect("peer polls");
        events
            .into_iter()
            .filter_map(|event| match event {
                WireEvent::Message(message) => Some(*message),
                _ => None,
            })
            .collect()
    }

    fn run_evacuate_sequence(&mut self, from_idx: usize, target_sched_id: usize, tag_name: &str) {
        let remote = self.remote.to_erly();
        let module = self.module.clone();
        let tag = self.schedulers[from_idx]
            .atom_table()
            .intern(tag_name)
            .unwrap();
        let function = self.schedulers[from_idx]
            .atom_table()
            .intern("send_evacuate_send")
            .unwrap();
        let entry = self.schedulers[from_idx]
            .prepare_selected_direct_entry(
                function,
                &[
                    Term::Pid(remote),
                    Term::SmallInteger(target_sched_id as u8),
                    Term::Atom(tag.into()),
                ],
            )
            .expect("prepare send_evacuate_send args");
        let _pid =
            self.schedulers[from_idx].spawn_activated_module(module, entry, SpawnOpts::default());

        let mut observed = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            self.step_schedulers();
            self.turn();
            let chunk = self.peer_messages();
            for msg in chunk {
                if let Some((seq, sched_id)) = decode_evacuate_message(&msg, tag_name) {
                    observed.push((seq, sched_id));
                }
            }
            if observed.len() >= 2 && !self.runtime.node().selected_dist_outbound_pending() {
                break;
            }
        }
        assert_eq!(
            observed.len(),
            2,
            "must observe both signals for {tag_name}; got {observed:?}"
        );
        let (seq1, src_sched) = observed[0];
        let (seq2, dst_sched) = observed[1];
        assert_eq!(seq1, 1, "first signal must be sequence 1");
        assert_eq!(seq2, 2, "second signal must be sequence 2");
        assert_eq!(
            src_sched,
            from_idx + 1,
            "source scheduler must match origin"
        );
        assert_eq!(
            dst_sched, target_sched_id,
            "destination scheduler must match target"
        );
        assert_ne!(
            src_sched, dst_sched,
            "source and destination schedulers must differ"
        );
    }
}

/// A process evacuating mid-sequence preserves outbound signal order across
/// worker-to-worker, primary-to-worker, worker-to-primary, and offline migration.
#[test]
fn evacuating_process_mid_sequence_preserves_remote_signal_order() {
    let mut fleet = FleetWire::new();

    // 1. Worker 2 (idx 1, Sched 2) -> Worker 3 (idx 2, Sched 3)
    fleet.run_evacuate_sequence(1, 3, "w2_to_w3");

    // 2. Primary 1 (idx 0, Sched 1) -> Worker 2 (idx 1, Sched 2)
    fleet.run_evacuate_sequence(0, 2, "p1_to_w2");

    // 3. Worker 2 (idx 1, Sched 2) -> Primary 1 (idx 0, Sched 1)
    fleet.run_evacuate_sequence(1, 1, "w2_to_p1");

    // 4. Worker 3 (idx 2, Sched 3) -> Primary 1 (idx 0, Sched 1)
    fleet.run_evacuate_sequence(2, 1, "w3_to_p1");
}

/// A slow multi-fragment send head to Peer B does not block independent
/// outbound lanes to Peer C.
#[test]
fn slow_send_head_to_peer_b_does_not_block_peer_c() {
    use dreamvm_fiber::{DEFAULT_STACK_BYTES, FiberBuild, FiberFuture, selected_normal_completion};
    use dreamvm_nif::Bytes;
    use dreamvm_sched::fiber::spawn_fiber;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("multipeer-test runtime");
    let bifs = selected_test_bif_table();
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse("multipeer-dream@127.0.0.1").unwrap(),
        "cookie",
        scheduler.arc_atom_table(),
        "127.0.0.1:9".parse().unwrap(),
        scheduler.vm_identity_domain().clone(),
        scheduler.port_id_generator(),
    )
    .expect("construct the multipeer-test node");
    node.activate_identity_without_listener()
        .expect("coordinator owns distribution identity");

    let peer_b_name = NodeName::parse("peer-b@127.0.0.1").unwrap();
    let peer_c_name = NodeName::parse("peer-c@127.0.0.1").unwrap();
    let peer_b_connect_name = peer_b_name.clone();
    let peer_c_connect_name = peer_c_name.clone();

    let (node, mut peer_b, mut peer_c) = rt.block_on(async move {
        let id_b = HandshakeIdentity::new(
            peer_b_connect_name.clone(),
            1,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let mut listener_b = bind_without_epmd(
            &id_b,
            "cookie",
            "127.0.0.1:0".parse().unwrap(),
            AcceptOptions::default(),
        )
        .await
        .expect("bind raw peer B");

        let id_c = HandshakeIdentity::new(
            peer_c_connect_name.clone(),
            1,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let mut listener_c = bind_without_epmd(
            &id_c,
            "cookie",
            "127.0.0.1:0".parse().unwrap(),
            AcceptOptions::default(),
        )
        .await
        .expect("bind raw peer C");

        node = node.with_erl_dist_port(Some(listener_b.local_addr().port()));
        let (accepted_b, connected_b) =
            tokio::join!(listener_b.accept(), node.connect(&peer_b_connect_name));
        connected_b.expect("DREAM dials peer B");
        let peer_b = accepted_b.expect("peer B accepts DREAM");

        node = node.with_erl_dist_port(Some(listener_c.local_addr().port()));
        let (accepted_c, connected_c) =
            tokio::join!(listener_c.accept(), node.connect(&peer_c_connect_name));
        connected_c.expect("DREAM dials peer C");
        let peer_c = accepted_c.expect("peer C accepts DREAM");

        (node, peer_b, peer_c)
    });

    let remote_b = DreamPid::external(erly_symbols::Pid::new(
        peer_b_name.as_atom().clone(),
        9,
        0,
        1,
    ));
    let remote_c = DreamPid::external(erly_symbols::Pid::new(
        peer_c_name.as_atom().clone(),
        9,
        0,
        1,
    ));

    let mut runtime = DistributionRuntime::new(node, None);
    runtime.install_primary_dist_outbox_publisher(&mut scheduler);

    // Enqueue a 20 MiB multi-fragment binary send to Peer B
    let payload_b_len = 20 * 1024 * 1024;
    let fiber_b = FiberFuture::from_body(
        FiberBuild {
            label: "large-send-b".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        move |fiber| {
            fiber
                .send(remote_b, Bytes::from(vec![42u8; payload_b_len]))
                .expect("payload b must admit");
            selected_normal_completion()
        },
    )
    .expect("alloc large-send fiber B");
    spawn_fiber(&mut scheduler, fiber_b);

    // Enqueue a small message to Peer C in the same batch
    let payload_c_len = 100;
    let fiber_c = FiberFuture::from_body(
        FiberBuild {
            label: "small-send-c".to_owned(),
            stack_bytes: DEFAULT_STACK_BYTES,
            on_init_ack: None,
            on_pre_ack_fault: None,
        },
        move |fiber| {
            fiber
                .send(remote_c, Bytes::from(vec![99u8; payload_c_len]))
                .expect("payload c must admit");
            selected_normal_completion()
        },
    )
    .expect("alloc small-send fiber C");
    spawn_fiber(&mut scheduler, fiber_c);

    // Run scheduler until drained so both sends are pending in dist outbox
    for _ in 0..100 {
        if matches!(scheduler.run_one(), RunResult::Drained) {
            break;
        }
    }

    // Drive one outbound turn on Node A
    let handle = rt.handle().clone();
    runtime.drive(&mut scheduler, &handle);

    // Verify that Peer B's lane still has head in flight
    let b_head_active = runtime
        .node()
        .outbound_lanes
        .iter()
        .find(|lane| lane.peer == *peer_b_name.as_atom())
        .is_some_and(|lane| lane.head.is_some());
    assert!(
        b_head_active,
        "Peer B's lane must still have an active multi-fragment head in flight"
    );

    // Verify Peer C has already received its message in full!
    let events_c = rt
        .block_on(peer_c.poll_with_timeout(Duration::from_millis(100)))
        .expect("peer C polls");
    let c_messages: Vec<_> = events_c
        .into_iter()
        .filter_map(|e| match e {
            WireEvent::Message(m) => Some(*m),
            _ => None,
        })
        .collect();
    assert_eq!(
        c_messages.len(),
        1,
        "Peer C must have received its message without waiting for Peer B's head"
    );
    let c_payload = match &c_messages[0] {
        DistMessage::Send { message, .. } | DistMessage::SendSender { message, .. } => message,
        _ => panic!("expected send message on peer C"),
    };
    let Term::Binary(c_bytes) = c_payload else {
        panic!("expected binary payload on peer C");
    };
    assert_eq!(c_bytes.len(), payload_c_len);
    assert_eq!(c_bytes[0], 99);

    // Drive remaining turns until Peer B receives all fragments in exact order
    let mut b_messages = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        runtime.drive(&mut scheduler, &handle);
        let events_b = rt
            .block_on(peer_b.poll_with_timeout(Duration::from_millis(50)))
            .expect("peer B polls");
        for e in events_b {
            if let WireEvent::Message(m) = e {
                b_messages.push(*m);
            }
        }
        if !b_messages.is_empty() && !runtime.node().selected_dist_outbound_pending() {
            break;
        }
    }
    assert_eq!(
        b_messages.len(),
        1,
        "Peer B must receive its message in full"
    );
    let b_payload = match &b_messages[0] {
        DistMessage::Send { message, .. } | DistMessage::SendSender { message, .. } => message,
        _ => panic!("expected send message on peer B"),
    };
    let Term::Binary(b_bytes) = b_payload else {
        panic!("expected binary payload on peer B");
    };
    assert_eq!(b_bytes.len(), payload_b_len);
    assert_eq!(b_bytes[0], 42);
    assert_eq!(b_bytes[payload_b_len - 1], 42);
}
