//! ERLY-4 / G1: two live DREAM nodes converge pg membership over the wire.
//!
//! # What this proves (the closed loop C7 could not)
//!
//! A live cluster proves that REG_SEND to the scope name reaches the pg host
//! and that its `discover`, `local_data`, and `update` sends enter DREAM's
//! remote registered-name queue. This test drives the `HostOp::Send` route
//! through the scheduler outbox and node distribution FIFO.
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
//!    with a populated `remove` set rides the same registered-name FIFO.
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
use dreamvm_node::{DreamNode, NodeCoordError};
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
    DriveNode(
        Box<DreamNode>,
        tokio::runtime::Handle,
        std::sync::mpsc::SyncSender<(DreamNode, Result<usize, NodeCoordError>)>,
    ),
    AdmitResident(std::sync::mpsc::SyncSender<DreamPid>),
    NameIsBound(AtomIndex, std::sync::mpsc::SyncSender<bool>),
    Stop,
}

struct SchedulerHandles {
    wiring: PgSchedulerWiring,
    identity_domain: VmIdentityDomain,
    atom_table: Arc<AtomTable>,
    port_ids: dreamvm_port::PortIdGenerator,
}

/// A real [`Scheduler`] and its resident Store, constructed, driven, observed,
/// and dropped on one background thread for as long as this value lives.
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
/// (`runtime.block_on(handle.get_members(..))`), so the test thread cannot also
/// be the thing calling `run_one`. Typed commands ask the owner thread for
/// detached observations and distribution batches without lending Scheduler.
struct PumpedScheduler {
    command: Sender<SchedulerCommand>,
    wiring: PgSchedulerWiring,
    identity_domain: VmIdentityDomain,
    atom_table: Arc<AtomTable>,
    port_ids: dreamvm_port::PortIdGenerator,
    thread: Option<JoinHandle<()>>,
}

impl PumpedScheduler {
    fn start() -> Self {
        let (command, commands) = channel();
        let (handles_tx, handles_rx) = sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("pg-converge-scheduler-pump".to_owned())
            .spawn(move || {
                let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new())
                    .expect("qualified test VM clock");
                handles_tx
                    .send(SchedulerHandles {
                        wiring: PgSchedulerWiring::from_scheduler(&scheduler),
                        identity_domain: scheduler.vm_identity_domain().clone(),
                        atom_table: scheduler.arc_atom_table(),
                        port_ids: scheduler.port_id_generator(),
                    })
                    .expect("send pg scheduler handles");
                loop {
                    while let Ok(command) = commands.try_recv() {
                        match command {
                            SchedulerCommand::DriveNode(node, runtime, reply) => {
                                let mut node = *node;
                                let result = runtime
                                    .block_on(node.drive_scheduler_boot_once(&mut scheduler));
                                let _ = reply.send((node, result));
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
            port_ids: handles.port_ids,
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

    fn drive_node_once(&self, node: DreamNode, runtime: tokio::runtime::Handle) -> DreamNode {
        let (reply, reply_rx) = sync_channel(0);
        self.command
            .send(SchedulerCommand::DriveNode(Box::new(node), runtime, reply))
            .expect("pg scheduler command lane remains open");
        let (node, result) = reply_rx
            .recv()
            .expect("pg scheduler returns its node authority");
        let _routed = result.expect("production scheduler-node drive completes");
        node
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
    node: Option<DreamNode>,
    sched: PumpedScheduler,
    handle: PgHostHandle,
    runtime: tokio::runtime::Handle,
}

impl PgNode {
    /// One production scheduler-node cycle, run on the scheduler owner thread.
    ///
    /// This uses the same bounded distribution FIFO driver as the runtime. In
    /// the selected build, installing a batch is only the durable first step;
    /// the canonical driver must advance that source before any wire effect.
    async fn pump(&mut self) {
        let node = self.node.take().expect("pg node authority is present");
        self.node = Some(self.sched.drive_node_once(node, self.runtime.clone()));
    }

    fn node(&self) -> &DreamNode {
        self.node.as_ref().expect("pg node authority is present")
    }

    fn node_mut(&mut self) -> &mut DreamNode {
        self.node.as_mut().expect("pg node authority is present")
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
/// host handle to the coordinator, and enable peer broadcast. `runtime` is the
/// tokio runtime the host task runs on; this is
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
        sched.port_ids.clone(),
    )
    .expect("valid node name")
    .with_visibility(true);
    rt.block_on(node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap()))
        .expect("activate DREAM distribution before pg host creation");

    let (handle, _events) = PgHostHandle::spawn_in_domain(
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

    node.attach_pg_host(handle.clone())
        .expect("pg host shares the node's exact identity");

    PgNode {
        node: Some(node),
        sched,
        handle,
        runtime: rt.clone(),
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
        let connect_a = a.node_mut().connect(&node_b);
        let accept_b = b.node_mut().accept_one();
        let (ca, ab) = tokio::join!(connect_a, accept_b);
        ca.expect("A dials B via EPMD");
        let accepted = ab.expect("B accepts A");
        assert_eq!(accepted.as_str(), node_a_name, "B accepted A");
    });
    assert!(
        a.node()
            .is_connected(&NodeName::parse(node_b_name).unwrap()),
        "A holds B in its pool"
    );
    assert!(
        b.node()
            .is_connected(&NodeName::parse(node_a_name).unwrap()),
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
    // every node's view, not just joining. Rides the same remote registered-name
    // send as the join path (`broadcast_update` with a populated `remove` set).
    // OTP `pg.erl::leave/3` lines 259-268.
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
        a.node_mut()
            .disconnect(&NodeName::parse(node_b_name).unwrap())
            .await;
        b.node_mut()
            .disconnect(&NodeName::parse(node_a_name).unwrap())
            .await;
    });
    b.node_mut().stop_listening();
    a.handle.shutdown();
    b.handle.shutdown();
}

/// `erlang:disconnect_node/1` (and `LocalCluster::sever`) removes the peer from
/// the pool; the pg host must hear about it, or the departed node's members stay
/// in `get_members` and scope monitors never see them leave. OTP's pg removes a
/// node's members on `{nodedown, Node}` (`pg.erl` `handle_info`).
#[test]
fn disconnect_node_drops_the_departed_peers_pg_members() {
    let daemon = EpmdGuard::start();
    let epmd_addr = daemon.addr();
    let node_a_name = "dream_pg_dc_a@127.0.0.1";
    let node_b_name = "dream_pg_dc_b@127.0.0.1";

    let rt = runtime();
    let mut a = build_pg_node(node_a_name, epmd_addr, rt.handle());
    let mut b = build_pg_node(node_b_name, epmd_addr, rt.handle());
    let node_b = NodeName::parse(node_b_name).unwrap();

    let b_member_dream = b.local_member(200);
    let b_member = b_member_dream.to_erly();
    rt.block_on(
        b.handle
            .join(EtfTerm::Atom(erl_atom(GROUP)), vec![b_member_dream]),
    )
    .expect("B joins its local member");

    rt.block_on(async {
        let connect_a = a.node_mut().connect(&node_b);
        let accept_b = b.node_mut().accept_one();
        let (ca, ab) = tokio::join!(connect_a, accept_b);
        ca.expect("A dials B via EPMD");
        ab.expect("B accepts A");
    });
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
        "A learns B's member before the disconnect: {:?}",
        a.members()
    );

    let (inbox, _events) = dreamvm_resources::DistInbox::new_in_domain(a.sched.identity_domain());
    rt.block_on(a.node_mut().disconnect_and_fanout(&node_b, &inbox))
        .expect("disconnect_node fan-out");

    let mut dropped = false;
    for _ in 0..100 {
        if !a.members().contains(&b_member) {
            dropped = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        dropped,
        "A must drop the departed peer's pg members on disconnect. A sees: {:?}",
        a.members()
    );

    rt.block_on(
        b.node_mut()
            .disconnect(&NodeName::parse(node_a_name).unwrap()),
    );
    a.handle.shutdown();
    b.handle.shutdown();
    a.node_mut().stop_listening();
    b.node_mut().stop_listening();
}
