//! ERLY-4 / G1: two live DREAM nodes converge pg membership over the wire.
//!
//! # What this proves (the closed loop C7 could not)
//!
//! C7 proved each seam in isolation: an inbound REG_SEND to the scope name
//! reaches `handle_peer_message`, and `send_pg_protocol` flushes a REG_SEND to a
//! peer. But it could not prove the *self-initiated* outbound leg -- the host's
//! `discover` / `local_data` / `update` sends -- because those are produced
//! inside the host's Mode-A erly node, which has no peer transport, so erly
//! dropped them silently. The fix (ERLY-4) captures them off the Mode-A node and
//! re-emits them over DREAM's distribution.
//!
//! This test runs TWO real `DreamNode`s against a real private `epmd` over real
//! dist, each hosting a real `erly-pg-host-tokio` `PgHost` (no mocking). It
//! asserts the headline G1 property: a pid joined to a group on one node appears
//! in the *other* node's `get_members` for that group -- observed over the wire,
//! in both directions.
//!
//! Three scenarios, mirroring OTP `pg`'s convergence paths:
//!
//! 1. **join-then-connect** -- node A joins a member, *then* B connects. A's
//!    `local_data` reply to B's discover carries the member (the full-snapshot
//!    sync-on-connect path).
//! 2. **connect-then-join** -- B joins a member *after* the cluster is formed.
//!    B's `update` delta broadcast carries it (the incremental path).
//! 3. **leave converges** -- a member that *leaves* on one node disappears from
//!    the *other* node's `get_members` (the Presence-user-disconnects path:
//!    leaving must propagate cross-node, not just joining). A's `update` delta
//!    with a populated `remove` set rides the same capture -> re-emit seam.
//!
//! Uses the in-process EPMD daemon (no external `epmd` binary). Run:
//!   cargo test -p dreamvm-node --test pg_cross_node_convergence
//!
//! # OTP reference
//!
//! `pg.erl` / `data_publisher.erl`: a scope process broadcasts `discover` on
//! nodeup, replies to a peer's `discover` with its full `local_data` snapshot,
//! and broadcasts `update` deltas on local join/leave. `get_members/2` returns
//! the merged local + remote overlay (`pg.erl::get_members/2` lines 357-375).

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{PgHostHandle, PgSchedulerWiring};
use dreamvm_node::{DreamNode, PendingDistSendBatch};
use dreamvm_resources::{DistEvent, DistInbox, DistInboxReceiver, DistInboxSender};
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Pid as DreamPid, VmIdentityDomain};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom as ErlAtom, NodeName, Pid as ErlPid};

use common::EpmdGuard;
use dreamvm_test_epmd as common;

const COOKIE: &str = "pg_converge_cookie";
const SCOPE: &str = "pg";
const GROUP: &str = "g";

fn erl_atom(name: &str) -> ErlAtom {
    ErlAtom::from_utf8(name.as_bytes()).expect("valid atom")
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

enum SchedulerCommand {
    ApplyDistAndTake(
        Vec<DistEvent>,
        std::sync::mpsc::SyncSender<PendingDistSendBatch>,
    ),
    AdmitResident(std::sync::mpsc::SyncSender<DreamPid>),
    NameIsBound(AtomIndex, std::sync::mpsc::SyncSender<bool>),
    Stop,
}

struct SchedulerHandles {
    wiring: PgSchedulerWiring,
    identity_domain: VmIdentityDomain,
    atom_table: Arc<AtomTable>,
}

/// A real [`Scheduler`] and its resident Store, constructed, driven, observed,
/// and dropped on one background thread for as long as this value lives.
///
/// # Why the node needs one
///
/// Today's pg host talks only to its own Mode-A erly `Node`, so it emits no
/// host ops and a bare resident Store with nothing draining it is survivable.
/// That stops being true with the substrate move
/// (`docs/process/backlog.md`, "Move the pg host onto `DreamSubstrateTx`"):
/// each scope gets a real resident pid, which makes scope creation a
/// `SpawnChildRequest` round-trip. With nothing draining that request this test
/// would *hang* on the reply rather than fail, and a hanging preflight is far
/// worse than a failing one.
///
/// # Why the pump gets its own thread
///
/// The test waits on the host by blocking the test thread
/// (`runtime.block_on(handle.get_members(..))`), so the test thread cannot also
/// be the thing calling `run_one`. Typed commands ask the owner thread for
/// detached observations and distribution batches without lending Scheduler.
struct PumpedScheduler {
    command: Sender<SchedulerCommand>,
    wiring: PgSchedulerWiring,
    identity_domain: VmIdentityDomain,
    atom_table: Arc<AtomTable>,
    thread: Option<JoinHandle<()>>,
}

impl PumpedScheduler {
    fn start() -> Self {
        let (command, commands) = channel();
        let (handles_tx, handles_rx) = sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("pg-converge-scheduler-pump".to_owned())
            .spawn(move || {
                let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
                handles_tx
                    .send(SchedulerHandles {
                        wiring: PgSchedulerWiring::from_scheduler(&scheduler),
                        identity_domain: scheduler.vm_identity_domain().clone(),
                        atom_table: scheduler.arc_atom_table(),
                    })
                    .expect("send pg scheduler handles");
                loop {
                    while let Ok(command) = commands.try_recv() {
                        match command {
                            SchedulerCommand::ApplyDistAndTake(events, reply) => {
                                scheduler.apply_dist_events(events);
                                let _ = reply.send(PendingDistSendBatch::take_from(&mut scheduler));
                            }
                            SchedulerCommand::AdmitResident(reply) => {
                                let pid = scheduler
                                    .test_admit_resident(dreamvm_process::SpawnOpts::default());
                                let _ = reply.send(pid);
                            }
                            SchedulerCommand::NameIsBound(name, reply) => {
                                let bound = scheduler.test_with_resident_ops(|residents| {
                                    residents.whereis_name(&name).is_some()
                                });
                                let _ = reply.send(bound);
                            }
                            SchedulerCommand::Stop => return,
                        }
                    }
                    let result = scheduler.run_one();
                    // `Drained` is not "nothing left to do" (see `RunResult`),
                    // it is "nothing runnable right now". The reply we are
                    // waiting for may still be in flight on a tokio worker. So
                    // a drain only stops the spin, it never ends the pump.
                    if matches!(result, RunResult::Drained) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            })
            .expect("pg test scheduler pump thread spawns");
        let handles = handles_rx.recv().expect("receive pg scheduler handles");
        Self {
            command,
            wiring: handles.wiring,
            identity_domain: handles.identity_domain,
            atom_table: handles.atom_table,
            thread: Some(thread),
        }
    }

    fn wiring(&self) -> PgSchedulerWiring {
        self.wiring.clone()
    }

    fn identity_domain(&self) -> VmIdentityDomain {
        self.identity_domain.clone()
    }

    fn atom_table(&self) -> Arc<AtomTable> {
        Arc::clone(&self.atom_table)
    }

    fn apply_dist_and_take(&self, events: Vec<DistEvent>) -> PendingDistSendBatch {
        let (reply, reply_rx) = sync_channel(0);
        self.command
            .send(SchedulerCommand::ApplyDistAndTake(events, reply))
            .expect("pg scheduler command lane remains open");
        reply_rx
            .recv()
            .expect("pg scheduler returns its detached dist batch")
    }

    fn admit_resident(&self) -> DreamPid {
        let (reply, reply_rx) = sync_channel(0);
        self.command
            .send(SchedulerCommand::AdmitResident(reply))
            .expect("pg scheduler command lane remains open");
        reply_rx.recv().expect("pg scheduler admits resident")
    }

    fn name_is_bound(&self, name: AtomIndex) -> bool {
        let (reply, reply_rx) = sync_channel(0);
        self.command
            .send(SchedulerCommand::NameIsBound(name, reply))
            .expect("pg scheduler command lane remains open");
        reply_rx.recv().expect("pg scheduler answers name query")
    }
}

impl Drop for PumpedScheduler {
    fn drop(&mut self) {
        let _ = self.command.send(SchedulerCommand::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Everything a DREAM node needs to participate in the pg overlay: the
/// coordinator, its pumped scheduler (which owns the resident Store and
/// drives each scope's resident process), and the host handle (for `join` /
/// `get_members`).
struct PgNode {
    node: DreamNode,
    sched: PumpedScheduler,
    handle: PgHostHandle,
    runtime: tokio::runtime::Handle,
    // Shared inbox sender/receiver for chunk-3b inbox-based routing.
    dist_tx: DistInboxSender,
    dist_rx: DistInboxReceiver,
}

impl PgNode {
    /// One cluster service cycle: drive the wire, route inbound REG_SENDs into
    /// the scope process's mailbox, and flush the scope's own outbound sends.
    ///
    /// The scheduler pump drains the mailbox into `handle_peer_message`. The
    /// outbound leg needs the explicit flush: a scope's `discover` /
    /// `local_data` / `update` is a `HostOp::Send` with a remote `SendDest`,
    /// so it parks in the owner-local distribution outbox exactly like a BEAM
    /// `!` to a remote pid, and nothing moves it to the wire until someone
    /// drains that outbox. Production drains it inside
    /// `DreamNode::drive_scheduler_once`; this hand-rolled pump reaches the
    /// same routing through `PendingDistSendBatch` + `flush_dist_send_batch`.
    /// The scheduler owner claims the batch before the wire write, so the
    /// background pump thread never waits on a socket.
    async fn pump(&mut self) {
        let _ = self
            .node
            .poll_all(&self.dist_tx)
            .await
            .expect("poll_all drives every peer");
        let outbound = self.sched.apply_dist_and_take(self.dist_rx.drain());
        self.node.flush_dist_send_batch(outbound).await;
    }

    fn members(&self) -> Vec<ErlPid> {
        self.runtime
            .block_on(self.handle.get_members(EtfTerm::Atom(erl_atom(GROUP))))
            .expect("get_members")
    }

    /// A real, resident member process. Resident rather than merely minted: the
    /// scope monitors every member it is asked to join, and DREAM answers a
    /// monitor on an unknown pid with an immediate `noproc` DOWN.
    fn local_member(&self, _id: u32) -> DreamPid {
        self.sched.admit_resident()
    }
}

/// Build a DREAM node hosting a pg scope: spawn the host task, register the
/// scope name -> the supervised host process in resident state, attach the
/// host (handle + outbound receiver) to the coordinator, and enable peer
/// broadcast. `runtime` is the tokio runtime the host task runs on; this is
/// called from the sync test body (`spawn_in_domain` block_ons internally).
fn build_pg_node(node_name: &str, epmd_addr: SocketAddr, rt: &tokio::runtime::Handle) -> PgNode {
    // The scheduler is built first so its identity domain is the node's
    // authority shared by the coordinator, the pg host, and
    // every pid in this test share.
    let sched = PumpedScheduler::start();
    let atom_table = sched.atom_table();
    let identity_domain = sched.identity_domain();

    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse(node_name).unwrap(),
        COOKIE,
        Arc::clone(&atom_table),
        epmd_addr,
        identity_domain.clone(),
    )
    .expect("valid node name")
    .with_visibility(true);
    rt.block_on(node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap()))
        .expect("activate DREAM distribution before pg host creation");

    let (handle, _events, outbound) = PgHostHandle::spawn_in_domain(
        identity_domain.clone(),
        erl_atom(SCOPE),
        sched.wiring(),
        rt.clone(),
    )
    .expect("pg host task spawns");
    handle
        .enable_peer_broadcast()
        .expect("enable_peer_broadcast");

    // The scope's own resident process is what the host registered the scope
    // name to, so an inbound REG_SEND to `{pg, Node}` resolves to it and the
    // pump drives its mailbox. Wait for that binding before the cluster forms.
    {
        let scope_idx = atom_table.intern(SCOPE).expect("intern scope");
        let mut bound = false;
        for _ in 0..500 {
            if sched.name_is_bound(scope_idx.clone()) {
                bound = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(bound, "the pg host never registered its scope name");
    }

    node.attach_pg_host(handle.clone(), outbound)
        .expect("pg host shares the node's exact identity");

    let (dist_tx, dist_rx) = DistInbox::new_in_domain(identity_domain);
    PgNode {
        node,
        sched,
        handle,
        runtime: rt.clone(),
        dist_tx,
        dist_rx,
    }
}

#[test]
fn two_dream_nodes_converge_pg_membership_over_the_wire() {
    let daemon = EpmdGuard::start();
    let epmd_addr = daemon.addr();

    let node_a_name = "dream_pg_a@127.0.0.1";
    let node_b_name = "dream_pg_b@127.0.0.1";

    let rt = runtime();
    // Host queries return futures. This synchronous integration test waits on
    // them only between the coordinator's async wire-driving steps; production
    // BIF dispatch traps instead of blocking a scheduler.
    let mut a = build_pg_node(node_a_name, epmd_addr, rt.handle());
    let mut b = build_pg_node(node_b_name, epmd_addr, rt.handle());

    // --- Scenario 1: join-then-connect (sync-on-connect via local_data). ---
    // A joins a local member BEFORE the cluster is formed. When B connects, A's
    // local_data reply to B's discover must carry the member.
    let a_member_dream = a.local_member(100);
    let a_member = a_member_dream.to_erly();
    rt.block_on(
        a.handle
            .join(EtfTerm::Atom(erl_atom(GROUP)), vec![a_member_dream.clone()]),
    )
    .expect("A joins its local member");

    // Form the cluster: both nodes already listen so their pg hosts could bind
    // to exact active incarnations; A dials B while B accepts concurrently.
    rt.block_on(async {
        let node_b = NodeName::parse(node_b_name).unwrap();
        let connect_a = a.node.connect(&node_b);
        let accept_b = b.node.accept_one();
        let (ca, ab) = tokio::join!(connect_a, accept_b);
        ca.expect("A dials B via EPMD");
        let accepted = ab.expect("B accepts A");
        assert_eq!(accepted.as_str(), node_a_name, "B accepted A");
    });
    assert!(
        a.node.is_connected(&NodeName::parse(node_b_name).unwrap()),
        "A holds B in its pool"
    );
    assert!(
        b.node.is_connected(&NodeName::parse(node_a_name).unwrap()),
        "B holds A in its pool"
    );

    // Converge: B must learn A's member through the discover/local_data
    // exchange, observed over the wire.
    for _ in 0..100 {
        rt.block_on(async {
            a.pump().await;
            b.pump().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        });
        if b.members().contains(&a_member) {
            break;
        }
    }
    assert!(
        b.members().contains(&a_member),
        "node B's get_members must converge to include node A's joined pid \
         (the cross-node sync-on-connect leg). B sees: {:?}",
        b.members()
    );

    // --- Scenario 2: connect-then-join (incremental update delta). ---
    // B joins a NEW local member now that the cluster is formed. A must learn it
    // through B's update broadcast.
    let b_member_dream = b.local_member(200);
    let b_member = b_member_dream.to_erly();
    rt.block_on(
        b.handle
            .join(EtfTerm::Atom(erl_atom(GROUP)), vec![b_member_dream.clone()]),
    )
    .expect("B joins its local member after cluster formation");

    for _ in 0..100 {
        rt.block_on(async {
            a.pump().await;
            b.pump().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        });
        if a.members().contains(&b_member) {
            break;
        }
    }
    assert!(
        a.members().contains(&b_member),
        "node A's get_members must converge to include node B's post-connect \
         join (the incremental update leg). A sees: {:?}",
        a.members()
    );

    // Both directions hold simultaneously: the overlay is symmetric. A sees its
    // own local member plus B's; B sees its own plus A's.
    assert!(
        a.members().contains(&a_member) && a.members().contains(&b_member),
        "A's overlay = local + remote: {:?}",
        a.members()
    );
    assert!(
        b.members().contains(&a_member) && b.members().contains(&b_member),
        "B's overlay = local + remote: {:?}",
        b.members()
    );

    // --- Scenario 3: leave converges cross-node (the Presence-disconnect path). ---
    // A's member leaves the group. A broadcasts a `leave` / `update`-with-remove
    // delta; B must drop the member from its overlay. This is the headline
    // Presence behavior -- a user disconnecting on one node must disappear from
    // every node's view, not just joining. Rides the SAME ToPid capture ->
    // re-emit seam the join path uses (`broadcast_update` with a populated
    // `remove` set). OTP `pg.erl::leave/3` lines 259-268.
    let removed = rt
        .block_on(
            a.handle
                .leave(EtfTerm::Atom(erl_atom(GROUP)), vec![a_member_dream]),
        )
        .expect("A leaves its local member");
    assert!(removed, "A's member was a member, so leave removes it");

    for _ in 0..100 {
        rt.block_on(async {
            a.pump().await;
            b.pump().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        });
        if !b.members().contains(&a_member) {
            break;
        }
    }
    assert!(
        !b.members().contains(&a_member),
        "node B's get_members must converge to DROP node A's departed pid \
         (the cross-node leave leg -- the Presence-disconnect path). B sees: {:?}",
        b.members()
    );
    // A's own view drops it immediately (local leave); B still has its own.
    assert!(
        !a.members().contains(&a_member),
        "A's local view drops its own departed member: {:?}",
        a.members()
    );
    assert!(
        b.members().contains(&b_member),
        "B's own local member is unaffected by A's leave: {:?}",
        b.members()
    );

    // Symmetric: B's member leaves; A must drop it from its remote overlay.
    let removed = rt
        .block_on(
            b.handle
                .leave(EtfTerm::Atom(erl_atom(GROUP)), vec![b_member_dream]),
        )
        .expect("B leaves its local member");
    assert!(removed, "B's member was a member, so leave removes it");

    for _ in 0..100 {
        rt.block_on(async {
            a.pump().await;
            b.pump().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        });
        if !a.members().contains(&b_member) {
            break;
        }
    }
    assert!(
        !a.members().contains(&b_member),
        "node A's get_members must converge to DROP node B's departed pid \
         (the symmetric cross-node leave leg). A sees: {:?}",
        a.members()
    );

    // The group is now empty on both nodes: every join was paired with a leave.
    assert!(
        a.members().is_empty() && b.members().is_empty(),
        "after both members leave, the group is empty cluster-wide: A={:?} B={:?}",
        a.members(),
        b.members()
    );

    // Clean teardown.
    rt.block_on(async {
        a.node
            .disconnect(&NodeName::parse(node_b_name).unwrap())
            .await;
        b.node
            .disconnect(&NodeName::parse(node_a_name).unwrap())
            .await;
    });
    b.node.stop_listening();
    a.handle.shutdown();
    b.handle.shutdown();
}
