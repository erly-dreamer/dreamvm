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

    /// Frames the raw peer has received since the last call, waiting briefly.
    fn peer_frames(&mut self) -> Vec<&'static str> {
        let events = self
            .rt
            .block_on(self.peer.poll_with_timeout(Duration::from_millis(20)))
            .expect("the raw peer polls");
        events
            .into_iter()
            .filter_map(|event| match event {
                WireEvent::Message(message) => Some(frame_kind(&message)),
                _ => None,
            })
            .collect()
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
        let mut kinds = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut quiet_since = Instant::now();
        while Instant::now() < deadline {
            if run_primary {
                let _ = self.primary.run_one();
            }
            self.turn(route);
            let frames = self.peer_frames();
            if !frames.is_empty() || self.runtime.node().selected_dist_outbound_pending() {
                quiet_since = Instant::now();
            } else if quiet_since.elapsed() >= Duration::from_millis(300) {
                return kinds;
            }
            kinds.extend(frames);
        }
        panic!("the outbound drain never settled; saw {kinds:?}");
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
