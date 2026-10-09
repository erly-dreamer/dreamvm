//! Mutual-TLS process monitors through real BEAM producers and resident owners.
//!
//! selected_mesh_monitor keeps DOWN in its ordinary mailbox until asked to
//! take it. The tests observe exact references, objects and reasons, including
//! flush after delivery, name rebinding, watcher retirement and reconnect.

mod harness;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_acceptance::pki::ClusterPki;
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_fiber::{
    DEFAULT_STACK_BYTES, Fiber, FiberBuild, FiberFuture, selected_normal_completion,
};
use dreamvm_ir::lower;
use dreamvm_node::DreamNode;
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_resources::{DistEvent, DistInboxNodeDownCause};
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{RootRustHostConfig, Scheduler};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent as Event, OwnedTermVisitor, Pid, Ref};
use erly_etf::Term as Etf;
use erly_symbols::{Atom, NodeName};

use harness::{EpmdGuard, epmd_available};

const COOKIE: &str = "monitorteststcookie";
const NODE_NAMES: [&str; 2] = ["mon1@127.0.0.1", "mon2@127.0.0.1"];

#[derive(Clone, Debug, PartialEq, Eq)]
enum Object {
    Pid(Pid),
    Name(String, String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Down {
    reference: Ref,
    object: Object,
    reason: String,
}
#[derive(Clone, Debug)]
enum Observation {
    Ready(Pid),
    Monitored(Pid, Ref),
    Cancelled(Pid, Ref, bool),
    Taken(Pid, Option<Down>),
}
struct Visitor(Vec<Event>);
impl OwnedTermVisitor for Visitor {
    type Error = ();
    fn visit(&mut self, event: Event) -> Result<(), ()> {
        self.0.push(event);
        Ok(())
    }
}
struct Observer(Arc<Mutex<Vec<Observation>>>);
impl RustProcess for Observer {
    fn handle_message_owned(&mut self, message: OwnedTerm) -> Vec<OwnedTerm> {
        let mut visitor = Visitor(Vec::new());
        message
            .visit_consuming(&mut visitor)
            .unwrap_or_else(|_| panic!("observer message projects"));
        let events = visitor.0.as_slice();
        let observation = match events {
            [
                Event::BeginTuple { arity: 2 },
                Event::Atom(tag),
                Event::Pid(pid),
                Event::End,
            ] if tag.as_str() == "ready" => Observation::Ready(pid.clone()),
            [
                Event::BeginTuple { arity: 3 },
                Event::Atom(tag),
                Event::Pid(pid),
                Event::Reference(reference),
                Event::End,
            ] if tag.as_str() == "monitored" => {
                Observation::Monitored(pid.clone(), reference.clone())
            }
            [
                Event::BeginTuple { arity: 4 },
                Event::Atom(tag),
                Event::Pid(pid),
                Event::Reference(reference),
                Event::Atom(active),
                Event::End,
            ] if tag.as_str() == "cancelled" => {
                Observation::Cancelled(pid.clone(), reference.clone(), active.as_str() == "true")
            }
            [
                Event::BeginTuple { arity: 3 },
                Event::Atom(tag),
                Event::Pid(pid),
                Event::Atom(none),
                Event::End,
            ] if tag.as_str() == "taken" && none.as_str() == "none" => {
                Observation::Taken(pid.clone(), None)
            }
            [
                Event::BeginTuple { arity: 3 },
                Event::Atom(tag),
                Event::Pid(pid),
                down @ ..,
                Event::End,
            ] if tag.as_str() == "taken" => {
                let (reference, object, reason) = match down {
                    [
                        Event::BeginTuple { arity: 5 },
                        Event::Atom(tag),
                        Event::Reference(reference),
                        Event::Atom(kind),
                        Event::Pid(target),
                        Event::Atom(reason),
                        Event::End,
                    ] if tag.as_str() == "DOWN" && kind.as_str() == "process" => (
                        reference.clone(),
                        Object::Pid(target.clone()),
                        reason.as_str().to_owned(),
                    ),
                    [
                        Event::BeginTuple { arity: 5 },
                        Event::Atom(tag),
                        Event::Reference(reference),
                        Event::Atom(kind),
                        Event::BeginTuple { arity: 2 },
                        Event::Atom(name),
                        Event::Atom(node),
                        Event::End,
                        Event::Atom(reason),
                        Event::End,
                    ] if tag.as_str() == "DOWN" && kind.as_str() == "process" => (
                        reference.clone(),
                        Object::Name(name.as_str().to_owned(), node.as_str().to_owned()),
                        reason.as_str().to_owned(),
                    ),
                    _ => panic!("unexpected monitor DOWN shape"),
                };
                Observation::Taken(
                    pid.clone(),
                    Some(Down {
                        reference,
                        object,
                        reason,
                    }),
                )
            }
            _ => panic!("unexpected monitor observer message"),
        };
        self.0.lock().expect("observations").push(observation);
        Vec::new()
    }
}
struct Target;
impl RustProcess for Target {
    fn handle_message_owned(&mut self, _message: OwnedTerm) -> Vec<OwnedTerm> {
        Vec::new()
    }
}

struct MonitorNode {
    node: DreamNode,
    scheduler: Scheduler,
    name: NodeName,
    observer: Pid,
    observations: Arc<Mutex<Vec<Observation>>>,
}
impl MonitorNode {
    async fn start(name: &str, epmd: SocketAddr, cert: &Path, key: &Path, ca: &Path) -> Self {
        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let scheduler =
            Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
        let name = NodeName::parse(name).expect("node name");
        let mut node = DreamNode::with_epmd_in_domain(
            name.clone(),
            COOKIE,
            scheduler.arc_atom_table(),
            epmd,
            scheduler.vm_identity_domain().clone(),
            scheduler.port_id_generator(),
        )
        .expect("node identity")
        .with_visibility(true)
        .with_tls(dreamvm_distribution::DistTlsConfig::mutual_auth(
            cert, key, ca,
        ));
        node.listen("127.0.0.1:0".parse().unwrap())
            .await
            .expect("listen and register");
        let observations = Arc::new(Mutex::new(Vec::new()));
        let mut scheduler = scheduler;
        // demonitor(..., [flush]) enters the actual OTP bytecode helper.
        let repr =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erts_internal"))
                .expect("committed erts_internal wrapper");
        let module = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
            .expect("lower erts_internal wrapper");
        scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact flush helper owner");
        let observer = scheduler
            .admit_root_rust_host(
                Observer(Arc::clone(&observations)),
                RootRustHostConfig::new(SpawnOpts::default(), "monitor-observer"),
            )
            .expect("observer admission");
        Self {
            node,
            scheduler,
            name,
            observer,
            observations,
        }
    }
    fn spawn(&mut self) -> Pid {
        self.scheduler
            .admit_root_rust_host(
                Target,
                RootRustHostConfig::new(SpawnOpts::default(), "monitor-target"),
            )
            .expect("target admission")
    }
    fn watcher(&mut self) -> Pid {
        let name = self
            .scheduler
            .atom_table()
            .intern("selected_mesh_monitor")
            .unwrap();
        let module = if let Some(module) = self.scheduler.acquire_current_dispatch_module(&name) {
            module
        } else {
            let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "selected_mesh_monitor",
            ))
            .expect("real monitor fixture");
            let module = lower(
                &repr,
                self.scheduler.arc_environment().bifs.bif_table.as_ref(),
            )
            .expect("lower monitor fixture");
            self.scheduler
                .activate_portable_module(Arc::new(module))
                .expect("activate monitor fixture")
        };
        let function = self.scheduler.atom_table().intern("run").unwrap();
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(function, &[Etf::Pid(self.observer.to_erly())])
            .expect("observer argument");
        let pid = self
            .scheduler
            .spawn_activated_module(module, entry, SpawnOpts::default());
        self.owner_slots();
        assert!(matches!(
            self.take(|event| matches!(event, Observation::Ready(who) if who == &pid)),
            Some(Observation::Ready(_))
        ));
        pid
    }
    fn owner_slots(&mut self) {
        for _ in 0..64 {
            match self.scheduler.run_one() {
                dreamvm_sched::RunResult::Drained
                | dreamvm_sched::RunResult::ResidentActionWait(_)
                | dreamvm_sched::RunResult::ProfileDeliveryWait
                | dreamvm_sched::RunResult::TraceLifecycleWait => {
                    self.scheduler.park_for_io_public(1);
                }
                dreamvm_sched::RunResult::ProcessCapacityWait(wait) => {
                    self.scheduler.park_for_process_capacity(wait);
                }
                dreamvm_sched::RunResult::Exception(pid, error) => {
                    panic!("monitor owner {pid:?} faulted: {error:?}");
                }
                dreamvm_sched::RunResult::NodeTerminated(reason) => {
                    panic!("monitor node terminated: {reason:?}")
                }
                _ => {}
            }
        }
    }
    fn command(&mut self, body: impl FnOnce(&mut Fiber) + Send + 'static) {
        let fiber = FiberFuture::from_body(
            FiberBuild {
                label: "monitor-command".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                body(fiber);
                selected_normal_completion()
            },
        )
        .expect("command fiber");
        dreamvm_sched::fiber::spawn_fiber(&mut self.scheduler, fiber);
        self.owner_slots();
    }
    fn monitor_pid(&mut self, watcher: &Pid, target: &Pid) -> Ref {
        let expected = watcher.clone();
        let watcher = watcher.clone();
        let target = target.clone();
        self.command(move |fiber| {
            fiber
                .send(watcher, (Atom::known("monitor"), target))
                .expect("monitor command");
        });
        self.monitor_receipt(&expected)
    }
    fn monitor_name(&mut self, watcher: &Pid, name: &str, node: &str) -> Ref {
        let expected = watcher.clone();
        let watcher = watcher.clone();
        let name: Atom = name.parse().unwrap();
        let node: Atom = node.parse().unwrap();
        self.command(move |fiber| {
            fiber
                .send(watcher, (Atom::known("monitor"), (name, node)))
                .expect("name monitor command");
        });
        self.monitor_receipt(&expected)
    }
    fn monitor_receipt(&mut self, watcher: &Pid) -> Ref {
        match self
            .take(|event| matches!(event, Observation::Monitored(who, _) if who == watcher))
            .unwrap_or_else(|| {
                panic!(
                    "monitor receipt absent for {watcher:?}; observations={:?}; {}",
                    self.observations.lock().unwrap(),
                    self.scheduler.render_process_snapshot()
                );
            }) {
            Observation::Monitored(_, reference) => reference,
            _ => unreachable!(),
        }
    }
    fn cancel(&mut self, watcher: &Pid, reference: &Ref, flush: bool) -> bool {
        let expected_watcher = watcher.clone();
        let watcher = watcher.clone();
        let reference = reference.clone();
        let expected = reference.clone();
        self.command(move |fiber| {
            fiber
                .send(watcher, (Atom::known("cancel"), reference, flush))
                .expect("cancel command");
        });
        match self.take(|event| matches!(event, Observation::Cancelled(who, reference, _) if who == &expected_watcher && reference == &expected)).expect("cancel receipt") {
            Observation::Cancelled(_, _, active) => active, _ => unreachable!(),
        }
    }
    fn take_down(&mut self, watcher: &Pid) -> Option<Down> {
        let watcher = watcher.clone();
        let expected = watcher.clone();
        self.command(move |fiber| {
            fiber
                .send(watcher, Atom::known("take_down"))
                .expect("take command");
        });
        match self
            .take(|event| matches!(event, Observation::Taken(who, _) if who == &expected))
            .expect("take receipt")
        {
            Observation::Taken(_, down) => down,
            _ => unreachable!(),
        }
    }
    fn take(&self, predicate: impl Fn(&Observation) -> bool) -> Option<Observation> {
        let mut observations = self.observations.lock().unwrap();
        let index = observations.iter().position(predicate)?;
        Some(observations.remove(index))
    }
    async fn poll(&mut self) {
        self.node
            .drive_scheduler_boot_once(&mut self.scheduler)
            .await
            .expect("selected distribution drive");
        self.owner_slots();
    }
    async fn down(
        &mut self,
        watcher: &Pid,
        limit: usize,
        mut peer: Option<&mut MonitorNode>,
    ) -> Down {
        for _ in 0..limit {
            // The sender retains its reply or exit batch until its own driver
            // commits the frame. Physical target removal alone is not a flush.
            if let Some(peer) = peer.as_deref_mut() {
                peer.poll().await;
            }
            self.poll().await;
            if let Some(down) = self.take_down(watcher) {
                return down;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("remote DOWN absent within original poll bound");
    }
    async fn exit(&mut self, target: &Pid) {
        self.scheduler.terminate_process(target, ExitReason::Normal);
        self.poll().await;
        assert!(
            !self.scheduler.test_contains_resident(target),
            "target physically retires"
        );
    }
    fn register(&mut self, name: &str, pid: &Pid) {
        let name = self.scheduler.atom_table().intern(name).unwrap();
        self.scheduler
            .register_name(name, pid.clone())
            .expect("register target");
    }
    fn monitor_count(&self, pid: &Pid) -> usize {
        self.scheduler
            .test_with_resident(pid, |process| {
                process.rare_opt().map_or(0, |rare| rare.monitors_in.len())
            })
            .unwrap_or(0)
    }
}

async fn link(origin: &mut MonitorNode, target: &mut MonitorNode) {
    let target_name = target.name.clone();
    let dial = async { origin.node.dial_seeds(&[target_name]).await };
    let accept = async {
        let acceptor = target.node.detach_acceptor().expect("listener acceptor");
        let (acceptor, result) = acceptor.accept().await;
        target
            .node
            .reattach_acceptor(acceptor)
            .expect("return acceptor");
        let (peer, connection) = result.expect("TLS accept");
        target
            .node
            .register_inbound_peer(peer, connection)
            .await
            .expect("register TLS peer");
    };
    let (outcome, ()) = tokio::join!(dial, accept);
    assert!(outcome.failed.is_empty(), "TLS dial succeeds");
}
async fn settle(a: &mut MonitorNode, b: &mut MonitorNode, turns: usize) {
    for _ in 0..turns {
        a.poll().await;
        b.poll().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
async fn setup(tag: &str) -> Option<(EpmdGuard, ClusterPki, MonitorNode, MonitorNode)> {
    if !epmd_available() {
        return None;
    }
    let epmd = EpmdGuard::start()?;
    let address = epmd.address().parse().unwrap();
    let pki = ClusterPki::generate(tag, 2);
    let mut a = MonitorNode::start(
        NODE_NAMES[0],
        address,
        &pki.node_dist[0].cert_pem,
        &pki.node_dist[0].key_pem,
        &pki.ca_pem,
    )
    .await;
    let mut b = MonitorNode::start(
        NODE_NAMES[1],
        address,
        &pki.node_dist[1].cert_pem,
        &pki.node_dist[1].key_pem,
        &pki.ca_pem,
    )
    .await;
    link(&mut a, &mut b).await;
    a.poll().await;
    b.poll().await;
    Some((epmd, pki, a, b))
}

async fn remote_exit_case(tag: &str) {
    let Some((_epmd, _pki, mut a, mut b)) = setup(tag).await else {
        return;
    };
    let target = b.spawn();
    let watcher = a.watcher();
    let reference = a.monitor_pid(&watcher, &target);
    settle(&mut a, &mut b, 50).await;
    assert_eq!(b.monitor_count(&target), 1);
    b.exit(&target).await;
    let down = a.down(&watcher, 200, Some(&mut b)).await;
    assert_eq!(
        down,
        Down {
            reference,
            object: Object::Pid(target),
            reason: "normal".to_owned()
        }
    );
    assert!(a.take_down(&watcher).is_none(), "only one DOWN fires");
}

async fn cancelled_case() {
    let Some((_epmd, _pki, mut a, mut b)) = setup("monitor-cancel").await else {
        return;
    };
    let target = b.spawn();
    let watcher = a.watcher();
    let reference = a.monitor_pid(&watcher, &target);
    settle(&mut a, &mut b, 50).await;
    assert_eq!(b.monitor_count(&target), 1);
    assert!(a.cancel(&watcher, &reference, true));
    settle(&mut a, &mut b, 50).await;
    assert_eq!(b.monitor_count(&target), 0);
    b.exit(&target).await;
    for _ in 0..100 {
        a.poll().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        a.take_down(&watcher).is_none(),
        "cancelled monitor cannot fire"
    );
}

async fn delivered_flush_case() {
    let Some((_epmd, _pki, mut a, mut b)) = setup("monitor-flush").await else {
        return;
    };
    let target = b.spawn();
    let watcher = a.watcher();
    let reference = a.monitor_pid(&watcher, &target);
    settle(&mut a, &mut b, 50).await;
    let killed = target.clone();
    b.command(move |fiber| {
        fiber
            .exit(killed, Atom::known("boom"))
            .expect("abnormal target exit");
    });
    b.poll().await;
    assert!(!b.scheduler.test_contains_resident(&target));
    // The fixture selectively waits for commands, so DOWN is not consumed.
    for _ in 0..200 {
        a.poll().await;
        let messages = a
            .scheduler
            .test_with_resident(&watcher, |process| process.inbox.message_len())
            .unwrap();
        if messages == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        a.scheduler
            .test_with_resident(&watcher, |process| process.inbox.message_len()),
        Some(1),
        "exactly one delivered DOWN before flush"
    );
    assert!(
        !a.cancel(&watcher, &reference, true),
        "delivered monitor is no longer active"
    );
    assert!(
        a.take_down(&watcher).is_none(),
        "flush removes the delivered DOWN"
    );
    assert_eq!(
        a.scheduler.test_with_resident(&watcher, |process| process
            .rare_opt()
            .map_or(0, |rare| rare.monitors_out.len())),
        Some(0)
    );
}

async fn node_down_case() {
    let Some((_epmd, _pki, mut a, mut b)) = setup("monitor-node-down").await else {
        return;
    };
    let target = b.spawn();
    let watcher = a.watcher();
    let reference = a.monitor_pid(&watcher, &target);
    settle(&mut a, &mut b, 50).await;
    b.node.disconnect(&a.name).await;
    b.node.stop_listening();
    let down = a.down(&watcher, 200, None).await;
    assert_eq!(
        down,
        Down {
            reference,
            object: Object::Pid(target),
            reason: "noconnection".to_owned()
        }
    );
}

async fn nonexistent_case() {
    let Some((_epmd, _pki, mut a, mut b)) = setup("monitor-noproc").await else {
        return;
    };
    let target = b
        .scheduler
        .vm_identity_domain()
        .mint_pid(424242, 0)
        .expect("absent target identity");
    assert!(!b.scheduler.test_contains_resident(&target));
    let watcher = a.watcher();
    let reference = a.monitor_pid(&watcher, &target);
    settle(&mut a, &mut b, 50).await;
    let down = a.down(&watcher, 200, Some(&mut b)).await;
    assert_eq!(
        down,
        Down {
            reference,
            object: Object::Pid(target),
            reason: "noproc".to_owned()
        }
    );
}

async fn pending_reconnect_case() {
    let Some((_epmd, _pki, mut a, mut b)) = setup("monitor-pending-reconnect").await else {
        return;
    };
    let target = b.spawn();
    let watcher = a.watcher();
    // Only the resident owner has run: distribution has not claimed the monitor.
    let reference = a.monitor_pid(&watcher, &target);
    assert_eq!(
        a.scheduler.test_with_resident(&watcher, |process| process
            .rare_opt()
            .map_or(0, |rare| rare.monitors_out.len())),
        Some(1)
    );
    a.scheduler.dist_inbox_sender().push(DistEvent::NodeDown {
        connection_epoch: Some(
            a.scheduler
                .vm_identity_domain()
                .connected_node_epoch(b.name.as_atom())
                .expect("original connected controller"),
        ),
        node: b.name.clone(),
        cause: DistInboxNodeDownCause::ConnectionClosed,
        is_hidden: false,
        notify_node_observers: true,
        link_pairs: Vec::new(),
        local_monitors: Vec::new(),
    });
    a.owner_slots();
    let down = a
        .take_down(&watcher)
        .expect("unflushed monitor retires on node-down");
    assert_eq!(
        down,
        Down {
            reference,
            object: Object::Pid(target.clone()),
            reason: "noconnection".to_owned()
        }
    );
    assert!(
        a.scheduler.dist_outbox().take_monitors().is_empty(),
        "stale monitor is not sent after reconnect"
    );
    settle(&mut a, &mut b, 50).await;
    assert_eq!(
        b.monitor_count(&target),
        0,
        "reconnected target has no phantom monitor"
    );
    assert!(a.take_down(&watcher).is_none());
}

async fn registered_name_case() {
    let Some((_epmd, _pki, mut a, mut b)) = setup("monitor-name-lifecycle").await else {
        return;
    };
    let absent_watcher = a.watcher();
    let reference = a.monitor_name(&absent_watcher, "missing_worker", NODE_NAMES[1]);
    settle(&mut a, &mut b, 10).await;
    assert_eq!(
        a.down(&absent_watcher, 100, Some(&mut b)).await,
        Down {
            reference,
            object: Object::Name("missing_worker".to_owned(), NODE_NAMES[1].to_owned()),
            reason: "noproc".to_owned()
        }
    );

    let exit_target = b.spawn();
    b.register("exit_worker", &exit_target);
    let exit_watcher = a.watcher();
    let reference = a.monitor_name(&exit_watcher, "exit_worker", NODE_NAMES[1]);
    settle(&mut a, &mut b, 50).await;
    assert_eq!(b.monitor_count(&exit_target), 1);
    b.exit(&exit_target).await;
    assert_eq!(
        a.down(&exit_watcher, 100, Some(&mut b)).await,
        Down {
            reference,
            object: Object::Name("exit_worker".to_owned(), NODE_NAMES[1].to_owned()),
            reason: "normal".to_owned()
        }
    );

    let old_target = b.spawn();
    let replacement = b.spawn();
    b.register("moving_worker", &old_target);
    let watcher = a.watcher();
    let reference = a.monitor_name(&watcher, "moving_worker", NODE_NAMES[1]);
    settle(&mut a, &mut b, 50).await;
    assert_eq!(b.monitor_count(&old_target), 1);
    let name = b.scheduler.atom_table().intern("moving_worker").unwrap();
    assert!(
        b.scheduler
            .test_with_resident_ops(|residents| residents.unregister_name(&name))
    );
    b.register("moving_worker", &replacement);
    assert!(a.cancel(&watcher, &reference, false));
    settle(&mut a, &mut b, 50).await;
    assert_eq!(
        b.monitor_count(&old_target),
        0,
        "demonitor stays bound to original target"
    );
    assert_eq!(
        b.monitor_count(&replacement),
        0,
        "replacement has no original monitor"
    );

    let watched = b.spawn();
    b.register("watcher_exit_worker", &watched);
    let watcher = a.watcher();
    a.monitor_name(&watcher, "watcher_exit_worker", NODE_NAMES[1]);
    settle(&mut a, &mut b, 50).await;
    assert_eq!(b.monitor_count(&watched), 1);
    a.exit(&watcher).await;
    settle(&mut a, &mut b, 50).await;
    assert_eq!(
        b.monitor_count(&watched),
        0,
        "watcher retirement cancels exact named monitor"
    );

    let target = b.spawn();
    b.register("down_worker", &target);
    let watcher = a.watcher();
    let reference = a.monitor_name(&watcher, "down_worker", NODE_NAMES[1]);
    settle(&mut a, &mut b, 50).await;
    b.node.disconnect(&a.name).await;
    b.node.stop_listening();
    assert_eq!(
        a.down(&watcher, 200, None).await,
        Down {
            reference,
            object: Object::Name("down_worker".to_owned(), NODE_NAMES[1].to_owned()),
            reason: "noconnection".to_owned()
        }
    );
    assert!(a.take_down(&absent_watcher).is_none());
    assert!(a.take_down(&exit_watcher).is_none());
}

macro_rules! monitor_test {
    ($name:ident, $body:expr) => {
        #[test]
        fn $name() {
            std::thread::Builder::new()
                .name(stringify!($name).to_owned())
                .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
                .spawn(|| {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("test runtime")
                        .block_on($body)
                })
                .expect("production scheduler stack")
                .join()
                .expect("monitor scenario");
        }
    };
}
monitor_test!(
    remote_process_exit_delivers_down,
    remote_exit_case("monitor-exit")
);
monitor_test!(demonitor_with_flush_suppresses_down, cancelled_case());
monitor_test!(
    demonitor_flush_scrubs_already_delivered_remote_down,
    delivered_flush_case()
);
monitor_test!(nodedown_delivers_noconnection_down, node_down_case());
monitor_test!(
    bif_monitor_2_round_trip_delivers_remote_down,
    remote_exit_case("monitor-bif")
);
monitor_test!(
    monitor_nonexistent_pid_delivers_noproc_down,
    nonexistent_case()
);
monitor_test!(
    pending_dist_monitor_reconnect_race_no_phantom,
    pending_reconnect_case()
);
monitor_test!(
    registered_name_monitor_lifecycle_is_ref_owned,
    registered_name_case()
);
