//! Scenario 4 from `docs/process/cluster-ops-smoke-plan.md`:
//! dynamic add/remove (cluster membership churn) across a 3-node TLS cluster.
//!
//! Uses the same in-process `MeshNode` / TLS-dist shape as `partition_heal.rs`
//! and `tls_mesh.rs` -- real `DreamNode` instances connected over loopback
//! mutual-TLS against a private EPMD -- extended with a `PgHostHandle` on each
//! node so pg-scope convergence can be asserted at the daemon level.
//!
//! ## What this test proves
//!
//! 1. `monitor_nodes(true)` on n1 delivers `{nodeup, n4@...}` when n4 joins.
//! 2. pg-scope on n4 converges to include a member pid from n1 (the
//!    sync-on-connect `local_data` path: n1 already has a local member when n4
//!    connects, so n4's `get_members` must include it after the discover exchange).
//! 3. Disconnecting n4 (close from n4's side, mirroring
//!    `erlang:disconnect_node/1` in the daemon path) delivers
//!    `{nodedown, n4@...}` to n1's subscriber.
//! 4. After n4 disconnects, n1's pg scope drops n4's remote member (the
//!    cross-node leave-on-disconnect path: `peer_disconnected` fires in the host
//!    task and drops the n4 scope from the overlay).
//!
//! ## pg-mesh model
//!
//! Each node hosts a pg scope "pg" (same scope name as
//! `dreamvm-node/tests/pg_cross_node_convergence.rs`, the reference fixture).
//! Convergence is asserted in both directions:
//! - n1 has a local member joined BEFORE n4 connects; n4 must see it.
//! - n4 has a local member joined BEFORE it dials n1; n1 must see it.
//! - After n4 disconnects, n1's overlay drops n4's member.
//!
//! ## Seeds workaround
//!
//! `[cluster] seed_nodes` is static in the daemon (Scenario 4 substrate gap
//! documented in the smoke plan). In-process we handle this by dialing n1 from
//! n4 and accepting on n1's side, which is the exact seeds-reconnect-loop
//! primitive the daemon uses for seed dials. n4's seed is n1; n1/n2/n3 do not
//! pre-configure n4 (they discover it when n4 dials in).
//!
//! ## Self-skip convention
//!
//! Returns green without panicking when `epmd` is not runnable (same headless-CI
//! convention as `tls_mesh.rs`, `partition_heal.rs`, and
//! `multi_peer_remote_monitor.rs`).
//!
//! ## Run
//!
//!   cargo test -p dreamvm-acceptance --test dynamic_member -- --test-threads=1

mod harness;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use dreamvm_acceptance::pki::ClusterPki;
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_distribution::DistTlsConfig;
use dreamvm_host_runtime::{PgHostHandle, PgSchedulerWiring};
use dreamvm_node::{DreamNode, PendingDistSendBatch};
use dreamvm_node_substrate::{HostOp, QuiescenceAck, QuiescenceWaitOutcome};
use dreamvm_process::SpawnOpts;
use dreamvm_resources::{DistEvent, DistInbox, DistInboxReceiver, DistInboxSender};
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{RootRustHostConfig, RunResult, Scheduler};
use dreamvm_term::{
    AtomIndex, OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid as DreamPid, VmIdentityDomain,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom as ErlAtom, NodeName, Pid as ErlPid};

use harness::{EpmdGuard, epmd_available};

const COOKIE: &str = "dynmembercookie";
const SCOPE: &str = "pg";
const GROUP: &str = "test_group";
/// 3 base nodes + 1 dynamic joiner.
const NODE_NAMES: [&str; 4] = [
    "dm1@127.0.0.1",
    "dm2@127.0.0.1",
    "dm3@127.0.0.1",
    "dm4@127.0.0.1",
];

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn erl_atom(name: &str) -> ErlAtom {
    ErlAtom::from_utf8(name.as_bytes()).expect("valid atom")
}

// ---------------------------------------------------------------------------
// MeshPgNode -- TLS DreamNode + pg scope
// ---------------------------------------------------------------------------

/// A real [`Scheduler`] -- and so the node's authoritative resident owner --
/// driven by a background thread for as long as this value lives.
///
/// # Why the node needs one
///
/// The pg host drives DREAM's substrate, so every scope gets a real resident
/// pid and scope creation is a
/// `SpawnChildRequest` round-trip. With nothing draining that request this test
/// would *hang* on the reply rather than fail, and a hanging preflight is far
/// worse than a failing one.
///
/// # Why the pump gets its own thread
///
/// The test waits on the host by blocking the test thread
/// (`runtime.block_on(pg.get_members(..))`), so the test thread cannot also be
/// the thing calling `run_one`. Typed commands carry only detached requests and
/// replies across that boundary; the scheduler remains on its owner thread.
struct PumpedScheduler {
    commands: Sender<SchedulerCommand>,
    atom_table: Arc<AtomTable>,
    identity_domain: VmIdentityDomain,
    wiring: PgSchedulerWiring,
    thread: Option<JoinHandle<()>>,
}

struct SchedulerStartup {
    atom_table: Arc<AtomTable>,
    identity_domain: VmIdentityDomain,
    wiring: PgSchedulerWiring,
}

type MemberMessages = Arc<Mutex<Vec<OwnedTerm>>>;
struct MemberReceiver(MemberMessages);
impl RustProcess for MemberReceiver {
    fn handle_message_owned(&mut self, message: OwnedTerm) -> Vec<OwnedTerm> {
        self.0.lock().expect("member observations").push(message);
        Vec::new()
    }
}

enum SchedulerCommand {
    Admit(SyncSender<DreamPid>),
    Whereis {
        name: AtomIndex,
        reply: SyncSender<Option<DreamPid>>,
    },
    Mailbox {
        pid: DreamPid,
        reply: SyncSender<Vec<OwnedTerm>>,
    },
    SubscribeBareMonitorNodes {
        subscriber: DreamPid,
        reply: SyncSender<usize>,
    },
    RouteDist {
        events: Vec<DistEvent>,
        reply: SyncSender<PendingDistSendBatch>,
    },
    Shutdown,
}

impl PumpedScheduler {
    fn start() -> Self {
        let (commands, command_rx) = mpsc::channel();
        let (ready, startup_rx) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("dynamic-member-scheduler-pump".to_owned())
            .spawn(move || {
                run_scheduler_owner(ready, command_rx);
            })
            .expect("mesh scheduler pump thread spawns");
        let startup = match startup_rx.recv() {
            Ok(startup) => startup,
            Err(_) => match thread.join() {
                Ok(()) => panic!("mesh scheduler owner exited before startup"),
                Err(payload) => std::panic::resume_unwind(payload),
            },
        };
        Self {
            commands,
            atom_table: startup.atom_table,
            identity_domain: startup.identity_domain,
            wiring: startup.wiring,
            thread: Some(thread),
        }
    }

    fn atom_table(&self) -> Arc<AtomTable> {
        Arc::clone(&self.atom_table)
    }

    fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    fn wiring(&self) -> PgSchedulerWiring {
        self.wiring.clone()
    }

    fn admit(&self) -> DreamPid {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(SchedulerCommand::Admit(reply))
            .expect("mesh scheduler owner accepts admission");
        response
            .recv()
            .expect("mesh scheduler owner returns admitted pid")
    }

    fn whereis(&self, name: AtomIndex) -> Option<DreamPid> {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(SchedulerCommand::Whereis { name, reply })
            .expect("mesh scheduler owner accepts name observation");
        response
            .recv()
            .expect("mesh scheduler owner returns name observation")
    }

    fn mailbox(&self, pid: &DreamPid) -> Vec<OwnedTerm> {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(SchedulerCommand::Mailbox {
                pid: pid.clone(),
                reply,
            })
            .expect("mesh scheduler owner accepts mailbox observation");
        response
            .recv()
            .expect("mesh scheduler owner returns mailbox observation")
    }

    fn subscribe_bare_monitor_nodes(&self, subscriber: &DreamPid) -> usize {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(SchedulerCommand::SubscribeBareMonitorNodes {
                subscriber: subscriber.clone(),
                reply,
            })
            .expect("mesh scheduler owner accepts monitor_nodes subscription");
        response
            .recv()
            .expect("mesh scheduler owner returns monitor_nodes subscriber count")
    }

    fn route_dist(&self, events: Vec<DistEvent>) -> PendingDistSendBatch {
        let (reply, response) = mpsc::sync_channel(1);
        self.commands
            .send(SchedulerCommand::RouteDist { events, reply })
            .expect("mesh scheduler owner accepts distribution events");
        response
            .recv()
            .expect("mesh scheduler owner returns distribution outbox")
    }
}

impl Drop for PumpedScheduler {
    fn drop(&mut self) {
        let already_panicking = std::thread::panicking();
        let fence_outcome = if already_panicking {
            None
        } else {
            let ack = QuiescenceAck::new();
            let sent = self
                .wiring
                .host_op_tx
                .send(HostOp::QuiescenceFence { ack: ack.clone() });
            Some(sent.map(|()| ack.wait_timeout(Duration::from_secs(5))))
        };

        let _ = self.commands.send(SchedulerCommand::Shutdown);
        let joined = self.thread.take().map(JoinHandle::join);
        if already_panicking {
            return;
        }
        if let Some(Err(payload)) = joined {
            std::panic::resume_unwind(payload);
        }
        match fence_outcome {
            Some(Ok(QuiescenceWaitOutcome::Applied)) => {}
            Some(Ok(outcome)) => {
                panic!("mesh scheduler quiescence fence failed: {outcome:?}")
            }
            Some(Err(error)) => panic!("mesh scheduler quiescence fence failed: {error}"),
            None => unreachable!("normal teardown always records a quiescence outcome"),
        }
    }
}

fn run_scheduler_owner(ready: SyncSender<SchedulerStartup>, commands: Receiver<SchedulerCommand>) {
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let mut observations = Vec::new();
    ready
        .send(SchedulerStartup {
            atom_table: scheduler.arc_atom_table(),
            identity_domain: scheduler.vm_identity_domain().clone(),
            wiring: PgSchedulerWiring::from_scheduler(&scheduler),
        })
        .expect("dynamic-member harness receives scheduler startup");

    'owner: loop {
        loop {
            match commands.try_recv() {
                Ok(command) => {
                    if serve_scheduler_command(command, &mut scheduler, &mut observations) {
                        break 'owner;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break 'owner,
            }
        }
        if matches!(scheduler.run_one(), RunResult::Drained) {
            match commands.recv_timeout(Duration::from_millis(1)) {
                Ok(command) => {
                    if serve_scheduler_command(command, &mut scheduler, &mut observations) {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    }
}

fn serve_scheduler_command(
    command: SchedulerCommand,
    scheduler: &mut Scheduler,
    observations: &mut Vec<(DreamPid, MemberMessages)>,
) -> bool {
    match command {
        SchedulerCommand::Admit(reply) => {
            let messages = Arc::new(Mutex::new(Vec::new()));
            let pid = scheduler
                .admit_root_rust_host(
                    MemberReceiver(Arc::clone(&messages)),
                    RootRustHostConfig::new(SpawnOpts::default(), "dynamic-member-receiver"),
                )
                .expect("member receiver admission");
            observations.push((pid.clone(), messages));
            let _ = reply.send(pid);
            false
        }
        SchedulerCommand::Whereis { name, reply } => {
            let pid = match scheduler.process_services().whereis_name(&name) {
                Some(dreamvm_process::RegName::Pid(pid)) => Some(pid),
                Some(dreamvm_process::RegName::Port(_)) | None => None,
            };
            let _ = reply.send(pid);
            false
        }
        SchedulerCommand::Mailbox { pid, reply } => {
            let messages = observations
                .iter()
                .find(|(who, _)| who == &pid)
                .map(|(_, messages)| messages.lock().expect("member observations").clone())
                .unwrap_or_default();
            let _ = reply.send(messages);
            false
        }
        SchedulerCommand::SubscribeBareMonitorNodes { subscriber, reply } => {
            scheduler.test_with_resident_ops(|residents| {
                residents
                    .subscribe_monitor_nodes(&subscriber, dreamvm_process::MonitorNodesOpts::BARE)
            });
            let subscribers = scheduler
                .test_resident_pids()
                .into_iter()
                .filter(|pid| {
                    scheduler.test_with_resident_ops(|residents| {
                        residents
                            .monitor_nodes_count(pid)
                            .is_some_and(|count| count > 0)
                    })
                })
                .count();
            let _ = reply.send(subscribers);
            false
        }
        SchedulerCommand::RouteDist { events, reply } => {
            for event in events {
                scheduler.dist_inbox_sender().push(event);
            }
            let _ = scheduler.run_one();
            let _ = reply.send(PendingDistSendBatch::take_from(scheduler));
            false
        }
        SchedulerCommand::Shutdown => true,
    }
}

/// One TLS-dist mesh node with a pg scope attached.
///
/// Mirrors `partition_heal.rs`'s `MeshNode` shape, extended with a pg host and
/// a pumped scheduler that owns the node's residents. The scope's own
/// resident process carries the scope name and its mail, and the pump drives it,
/// so this node holds no separate host-process drive handle.
struct MeshPgNode {
    // Drop order is contractual: the node releases its attached host clone,
    // then the explicit pg handle closes, and only then may the scheduler
    // fence and stop its owner thread.
    node: DreamNode,
    pg: PgHostHandle,
    sched: PumpedScheduler,
    name: NodeName,
    dist_tx: DistInboxSender,
    dist_rx: DistInboxReceiver,
    runtime: tokio::runtime::Handle,
}

impl MeshPgNode {
    /// Build a listening TLS-dist mesh node + incarnation-bound pg scope.
    ///
    /// Listener activation and `spawn_in_domain` both use `block_on`, so this
    /// constructor must be called outside any async context.
    fn build(
        node_name: &str,
        epmd_addr: SocketAddr,
        cert: &Path,
        key: &Path,
        ca: &Path,
        runtime: &tokio::runtime::Handle,
    ) -> Self {
        // The scheduler is built first so its own resident state is the node's:
        // its identity domain is the authority the coordinator, the pg host,
        // and every pid in this test share.
        let sched = PumpedScheduler::start();
        let atoms = sched.atom_table();
        let identity_domain = sched.identity_domain().clone();

        let tls = DistTlsConfig::mutual_auth(cert, key, ca);
        let name = NodeName::parse(node_name).expect("valid node name");
        let mut node = DreamNode::with_epmd_in_domain(
            name.clone(),
            COOKIE,
            Arc::clone(&atoms),
            epmd_addr,
            identity_domain.clone(),
        )
        .expect("valid node name")
        .with_visibility(true)
        .with_tls(tls);
        runtime
            .block_on(node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap()))
            .expect("mesh node must listen + register with EPMD");

        // Spawn the pg host task (block_on-safe outside async).
        let scope_atom = erl_atom(SCOPE);
        let (pg, _events) = PgHostHandle::spawn_in_domain(
            identity_domain.clone(),
            scope_atom.clone(),
            sched.wiring(),
            runtime.clone(),
        )
        .expect("pg host task spawns");
        pg.enable_peer_broadcast().expect("enable_peer_broadcast");

        // The host binds the scope name to the scope's own resident process, so
        // inbound REG_SENDs from peers route through the scheduler.
        // Scope creation is async; wait for the binding before the mesh forms.
        {
            let scope_idx = atoms.intern(SCOPE).expect("intern scope name");
            let mut bound = false;
            for _ in 0..500 {
                if sched.whereis(scope_idx.clone()).is_some() {
                    bound = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(bound, "the pg host never registered its scope name");
        }

        node.attach_pg_host(pg.clone())
            .expect("pg host shares the node's exact identity");

        let (dist_tx, dist_rx) = DistInbox::new_in_domain(identity_domain);

        Self {
            node,
            pg,
            sched,
            name,
            dist_tx,
            dist_rx,
            runtime: runtime.clone(),
        }
    }

    /// A real, resident member process. Resident rather than merely minted: the
    /// scope monitors every member it is asked to join, and DREAM answers a
    /// monitor on an unknown pid with an immediate `noproc` DOWN.
    fn local_member(&self, _id: u32) -> DreamPid {
        self.sched.admit()
    }

    /// Spawn a bare process (for monitor_nodes subscriber).
    fn spawn(&mut self) -> DreamPid {
        self.sched.admit()
    }

    /// Peek at the mailbox of a pid.
    fn mailbox_of(&self, pid: &DreamPid) -> Vec<OwnedTerm> {
        self.sched.mailbox(pid)
    }

    /// One drive cycle: poll wire, route events into the scope process's
    /// mailbox, and flush the scope's own outbound sends.
    ///
    /// The scheduler pump drains that mailbox into the host. The outbound leg
    /// needs the explicit flush: a scope's `discover` / `local_data` /
    /// `update` is a `HostOp::Send` with a remote `SendDest`, so it parks on
    /// the scheduler's pending distribution sends exactly like a BEAM `!` to a
    /// remote pid, and nothing moves it to the wire until someone drains that
    /// queue.
    /// Production drains it inside `DreamNode::drive_scheduler_once`; this
    /// hand-rolled pump reaches the same routing through
    /// `PendingDistSendBatch` + `flush_dist_send_batch`. A typed command claims
    /// the batch on the owner thread, then the async test flushes that detached
    /// batch without making the scheduler wait on a socket.
    async fn pump(&mut self) {
        let _ = self.node.poll_all(&self.dist_tx).await;
        let outbound = self.sched.route_dist(self.dist_rx.drain());
        self.node.flush_dist_send_batch(outbound).await;
    }

    /// Accept one inbound peer via the C8 off-tick path (same as partition_heal.rs).
    async fn accept_off_tick(&mut self) {
        let Some(acceptor) = self.node.detach_acceptor() else {
            return;
        };
        let handle = tokio::spawn(acceptor.accept());
        let (acceptor, result) = handle.await.expect("accept task joins");
        self.node
            .reattach_acceptor(acceptor)
            .expect("acceptor returns to its source node");
        if let Ok((peer, conn)) = result {
            self.node
                .register_inbound_peer(peer, conn)
                .await
                .expect("register inbound peer");
        }
    }

    /// pg `get_members` for `GROUP`.
    fn members(&self) -> Vec<ErlPid> {
        self.runtime
            .block_on(self.pg.get_members(EtfTerm::Atom(erl_atom(GROUP))))
            .expect("get_members")
    }
}

/// PKI leaf paths for node `idx`.
fn leaf_paths(pki: &ClusterPki, idx: usize) -> (&Path, &Path, &Path) {
    (
        &pki.node_dist[idx].cert_pem,
        &pki.node_dist[idx].key_pem,
        &pki.ca_pem,
    )
}

struct NotificationVisitor(Vec<OwnedTermVisitEvent>);
impl OwnedTermVisitor for NotificationVisitor {
    type Error = ();
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), ()> {
        self.0.push(event);
        Ok(())
    }
}
fn is_notification(msg: OwnedTerm, expected: &str, victim: &str) -> bool {
    let mut visitor = NotificationVisitor(Vec::new());
    msg.visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("notification projects"));
    matches!(visitor.0.as_slice(), [OwnedTermVisitEvent::BeginTuple { arity: 2 },
        OwnedTermVisitEvent::Atom(tag), OwnedTermVisitEvent::Atom(node),
        OwnedTermVisitEvent::End] if tag.as_str() == expected && node.as_str() == victim)
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

/// Scenario 4: dynamic add/remove (cluster membership churn).
///
/// 1. Boot a 3-node TLS cluster (n1, n2, n3) -- each hosts a pg scope.
/// 2. Subscribe n1 to `monitor_nodes(true)`.
/// 3. n1 joins a pg group member (pre-connect, so n4 picks it up on sync-on-connect).
/// 4. Boot n4 with pg scope; n4 joins its own pg member.
/// 5. n4 dials n1 (the seeds-mechanism: n4's seed list = [n1]).
/// 6. Assert n1 receives `{nodeup, dm4@127.0.0.1}`.
/// 7. Assert n4's pg scope converges to include n1's member (sync-on-connect).
/// 8. Assert n1's pg scope converges to include n4's member (update delta).
/// 9. Disconnect n4: close from n4's side (the right-level simulation of
///    `erlang:disconnect_node/1`, same pattern as partition_heal.rs).
/// 10. Assert n1 receives `{nodedown, dm4@127.0.0.1}`.
/// 11. Assert n1's pg scope drops n4's member (peer_disconnected cleanup).
#[test]
fn dynamic_node_join_and_leave_delivers_nodeup_nodedown_and_pg_converges() {
    if !epmd_available() {
        return;
    }
    let Some(epmd) = EpmdGuard::start() else {
        eprintln!("SKIP: could not start a private epmd");
        return;
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr parses");

    // One tokio runtime for the whole test. Node listener activation and pg
    // host setup use block_on and therefore run outside an async context.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime builds");

    // 4 certs: n1, n2, n3, n4 all share the same CA.
    let pki = ClusterPki::generate("dynamic-member", NODE_NAMES.len());

    // --- Step 1: Boot a 3-node cluster. ---
    // Build the listening nodes outside async: each pg host binds only after
    // the node's exact distribution incarnation is active.
    let (c0, k0, ca) = leaf_paths(&pki, 0);
    let mut n1 = MeshPgNode::build(NODE_NAMES[0], epmd_addr, c0, k0, ca, rt.handle());
    let (c1, k1, _) = leaf_paths(&pki, 1);
    let mut n2 = MeshPgNode::build(NODE_NAMES[1], epmd_addr, c1, k1, ca, rt.handle());
    let (c2, k2, _) = leaf_paths(&pki, 2);
    let mut n3 = MeshPgNode::build(NODE_NAMES[2], epmd_addr, c2, k2, ca, rt.handle());

    // Form the 3-node mesh: n1-n2, n1-n3, n2-n3.
    rt.block_on(async {
        // n1 -> n2
        {
            let n2_name = n2.name.clone();
            let dial = n1.node.dial_seeds(std::slice::from_ref(&n2_name));
            let accept = n2.accept_off_tick();
            let (out, ()) = tokio::join!(dial, accept);
            assert!(
                out.failed.is_empty(),
                "n1 -> n2 dial must succeed: {:?}",
                out.failed
            );
        }
        // n1 -> n3
        {
            let n3_name = n3.name.clone();
            let dial = n1.node.dial_seeds(std::slice::from_ref(&n3_name));
            let accept = n3.accept_off_tick();
            let (out, ()) = tokio::join!(dial, accept);
            assert!(
                out.failed.is_empty(),
                "n1 -> n3 dial must succeed: {:?}",
                out.failed
            );
        }
        // n2 -> n3
        {
            let n3_name = n3.name.clone();
            let dial = n2.node.dial_seeds(std::slice::from_ref(&n3_name));
            let accept = n3.accept_off_tick();
            let (out, ()) = tokio::join!(dial, accept);
            assert!(
                out.failed.is_empty(),
                "n2 -> n3 dial must succeed: {:?}",
                out.failed
            );
        }

        // Settle: let the pool flags, pg discover/local_data exchange, and
        // resident/name routes establish fully before adding n4.
        for _ in 0..10 {
            n1.pump().await;
            n2.pump().await;
            n3.pump().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });

    // Precondition: all three nodes see each other.
    {
        let mut n1_visible = n1.node.nodes();
        n1_visible.sort();
        let mut expected: Vec<NodeName> = [NODE_NAMES[1], NODE_NAMES[2]]
            .iter()
            .map(|name| NodeName::parse(name).unwrap())
            .collect();
        expected.sort();
        assert_eq!(
            n1_visible, expected,
            "precondition: n1 must see both n2 and n3 before n4 joins"
        );
    }

    // --- Step 2: Subscribe n1 to monitor_nodes(true). ---
    let subscriber = n1.spawn();
    assert_eq!(
        n1.sched.subscribe_bare_monitor_nodes(&subscriber),
        1,
        "n1 must have exactly one monitor_nodes subscriber"
    );

    // --- Step 3: n1 joins a pg member BEFORE n4 connects. ---
    // This exercises the sync-on-connect (local_data reply to n4's discover):
    // n4 must see this member after the cluster forms.
    let n1_member = n1.local_member(101);
    rt.block_on(
        n1.pg
            .join(EtfTerm::Atom(erl_atom(GROUP)), vec![n1_member.clone()]),
    )
    .expect("n1 joins its pg member");

    // Pump n1 briefly so the join is registered in the host task state.
    rt.block_on(async {
        for _ in 0..5 {
            n1.pump().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });

    // --- Step 4: Boot n4 with its own pg scope + member. ---
    // Build remains outside async for the incarnation-bound pg setup.
    let (c3, k3, _) = leaf_paths(&pki, 3);
    let mut n4 = MeshPgNode::build(NODE_NAMES[3], epmd_addr, c3, k3, ca, rt.handle());

    let n4_member = n4.local_member(401);
    rt.block_on(
        n4.pg
            .join(EtfTerm::Atom(erl_atom(GROUP)), vec![n4_member.clone()]),
    )
    .expect("n4 joins its pg member");

    // --- Step 5: n4 dials n1 (the seeds-mechanism workaround). ---
    // n4 seeds n1 only; n1/n2/n3 do not pre-configure n4.
    rt.block_on(async {
        let n1_name = n1.name.clone();
        let dial = n4.node.dial_seeds(std::slice::from_ref(&n1_name));
        let accept = n1.accept_off_tick();
        let (out, ()) = tokio::join!(dial, accept);
        assert!(
            out.failed.is_empty(),
            "n4 -> n1 dial must succeed: {:?}",
            out.failed
        );
    });

    // --- Step 6: Assert n1 receives {nodeup, dm4@127.0.0.1} within 10s. ---
    // The nodeup is delivered via `pending_nodeups` -> `DistEvent::NodeUp` ->
    // `deliver_nodeup` in n1's poll_all (the seam tested in tls_mesh.rs and
    // partition_heal.rs). We poll at 20ms for up to 500 iterations (10s).
    let n4_name = NODE_NAMES[3];
    let got_nodeup = rt.block_on(async {
        for _ in 0..500 {
            n1.pump().await;
            n4.pump().await;
            if n1
                .mailbox_of(&subscriber)
                .into_iter()
                .any(|m| is_notification(m, "nodeup", n4_name))
            {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    });
    assert!(
        got_nodeup,
        "n1 must receive {{nodeup, {n4_name}}} within 10s of n4 joining"
    );

    // Also confirm n4 appears in n1's nodes() list.
    assert!(
        n1.node.nodes().contains(&NodeName::parse(n4_name).unwrap()),
        "n4 must appear in n1's nodes() list after joining"
    );

    // --- Step 7: Assert n4's pg scope converges to include n1's member. ---
    // n1 had its member joined before n4 connected, so this exercises the
    // sync-on-connect (local_data reply) path. We allow 100 cycles (2s).
    //
    // Pattern mirrors pg_cross_node_convergence.rs: each iteration drives the
    // wire to completion, then the synchronous test harness waits on the
    // handle's query future outside any async context.
    let mut pg_n4_sees_n1 = false;
    for _ in 0..100 {
        rt.block_on(async {
            n1.pump().await;
            n4.pump().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        });
        if n4.members().contains(&n1_member.to_erly()) {
            pg_n4_sees_n1 = true;
            break;
        }
    }
    assert!(
        pg_n4_sees_n1,
        "n4's pg scope must converge to include n1's pre-connect member \
         (sync-on-connect local_data path). n4 sees: {:?}",
        n4.members()
    );

    // --- Step 8: Assert n1's pg scope converges to include n4's member. ---
    // n4 joined its member before connecting, so n4's local_data reply to n1's
    // discover carries it (the symmetric path).
    let mut pg_n1_sees_n4 = false;
    for _ in 0..100 {
        rt.block_on(async {
            n1.pump().await;
            n4.pump().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        });
        if n1.members().contains(&n4_member.to_erly()) {
            pg_n1_sees_n4 = true;
            break;
        }
    }
    assert!(
        pg_n1_sees_n4,
        "n1's pg scope must converge to include n4's member after n4 joins \
         (local_data reply path). n1 sees: {:?}",
        n1.members()
    );

    // --- Step 9: Disconnect n4 from n4's side. ---
    // Mirrors partition_heal.rs step 3: close from the disconnecting node's
    // perspective. n1's pool entry for n4 points at a dead socket; on n1's
    // next poll_all, ConnectionClosed fires nodedown_fanout -> mailbox delivery.
    rt.block_on(async {
        n4.node
            .disconnect(&NodeName::parse(NODE_NAMES[0]).unwrap())
            .await;
    });

    // --- Step 10: Assert n1 receives {nodedown, dm4@127.0.0.1} within 2s. ---
    // Same timing contract as partition_heal.rs: 100 iterations * 20ms = 2s.
    let got_nodedown = rt.block_on(async {
        for _ in 0..100 {
            n1.pump().await;
            if n1
                .mailbox_of(&subscriber)
                .into_iter()
                .any(|m| is_notification(m, "nodedown", n4_name))
            {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    });
    assert!(
        got_nodedown,
        "n1 must receive {{nodedown, {n4_name}}} within 2s of n4 disconnecting"
    );

    // n4 must also be gone from n1's nodes() list.
    assert!(
        !n1.node.nodes().contains(&NodeName::parse(n4_name).unwrap()),
        "n4 must no longer appear in n1's nodes() list after disconnecting"
    );

    // --- Step 11: Assert n1's pg scope drops n4's member. ---
    // `peer_disconnected` fires in n1's node (wired in poll_all's dead-peer
    // cleanup path), which forwards to the pg host task, which drops the n4
    // remote scope from the overlay. We allow 100 pump cycles (2s).
    //
    // Same block_on-per-iteration pattern as steps 7-8: members() must not
    // be called from within an async context.
    let mut pg_n4_gone_from_n1 = false;
    for _ in 0..100 {
        rt.block_on(async {
            n1.pump().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        });
        if !n1.members().contains(&n4_member.to_erly()) {
            pg_n4_gone_from_n1 = true;
            break;
        }
    }
    assert!(
        pg_n4_gone_from_n1,
        "n1's pg scope must drop n4's member after n4 disconnects \
         (peer_disconnected cleanup path). n1 still sees: {:?}",
        n1.members()
    );

    // Sanity: n1 still has its own local member (only n4's remote entry is gone).
    assert!(
        n1.members().contains(&n1_member.to_erly()),
        "n1's own local pg member must survive n4's disconnect: {:?}",
        n1.members()
    );

    // --- Teardown. ---
    rt.block_on(async {
        for mn in [&mut n1, &mut n2, &mut n3, &mut n4] {
            for peer in mn.node.nodes_connected() {
                mn.node.disconnect(&peer).await;
            }
            mn.node.stop_listening();
        }
    });
    for mn in [&mut n1, &mut n2, &mut n3, &mut n4] {
        mn.pg.shutdown();
    }
}
