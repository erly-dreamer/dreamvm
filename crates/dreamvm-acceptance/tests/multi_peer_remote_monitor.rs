//! Dist monitor round-trip -- end-to-end integration test.
//!
//! Proves the full cross-node `erlang:monitor(process, RemotePid)` signal path
//! introduced in the three-commit arc:
//!
//! - `f20193a` -- dist monitor signal path: four legs (DOP_MONITOR_P outbound,
//!   DOP_MONITOR_P_EXIT inbound, DOP_MONITOR_P_EXIT on local exit,
//!   noconnection synthesis on nodedown).
//! - `0776eef` -- BIF integration: `bif_monitor_2`'s remote-pid arm queues
//!   `PendingDistMonitor`, daemon run-loop drains it via `DreamNode::send_monitor_p`.
//! - `21cad69` -- demonitor integration: remote-pid monitor ref recorded in
//!   `monitors_out`, `demonitor_impl` queues `PendingDistDemonitor`, daemon drains
//!   via `DreamNode::send_demonitor_p`.
//!
//! ## What is proven
//!
//! All three tests exercise a LIVE two-node in-process TLS-dist setup (same
//! approach as `tls_mesh.rs`): real `DreamNode` instances linked over loopback
//! mutual-TLS with a private EPMD. No mocking; no OS daemon processes.
//!
//! ### `remote_process_exit_delivers_down`
//!
//! Leg 1 + Leg 2 end-to-end:
//! 1. Node 1 records a monitor on a pid that lives on Node 2.
//! 2. Node 2 exits that process.
//! 3. Node 2's `exit_local_process` sends `DOP_MONITOR_P_EXIT` to Node 1.
//! 4. Node 1 polls; the router delivers `Signal::Down` to the watcher's queue.
//!
//! Reverts that break this test:
//! - f20193a: `DreamNode::record_local_monitor` and the `exit_local_process`
//!   watcher-cleanup path are gone -> compile error.
//! - 0776eef: `DreamNode::send_monitor_p` is gone -> compile error.
//! - 21cad69: no direct impact on this test; covered by
//!   `demonitor_with_flush_suppresses_down`.
//!
//! ### `demonitor_with_flush_suppresses_down`
//!
//! Leg 1 + `DOP_DEMONITOR_P` (explicit cancel):
//! 1. Node 1 sets up the monitor (send_monitor_p).
//! 2. Node 1 sends DOP_DEMONITOR_P to cancel it before the target exits.
//! 3. Node 2 exits the target.
//! 4. Node 1 polls: no DOWN must arrive (the monitor was cancelled).
//!
//! This exercises `DreamNode::send_demonitor_p` directly; reverting 21cad69
//! removes that method -> compile error.
//!
//! ### `nodedown_delivers_noconnection_down`
//!
//! Leg 4 (nodedown synthesis):
//! 1. Node 1 records a monitor on a Node-2 pid.
//! 2. Node 2's connection is dropped (simulates kill -9 / net partition).
//! 3. Node 1 polls; `nodedown_fanout` delivers `Signal::Down { reason:
//!    noconnection }` from `local_monitors.downs_on_nodedown()`.
//!
//! ## Self-skip convention
//!
//! All three tests call `epmd_available()` and return early (green, no panic)
//! when `epmd` is not runnable -- the same headless-CI convention used by
//! `tls_mesh.rs`.
//!
//! ### `monitor_nonexistent_pid_delivers_noproc_down` (chunk 4a)
//!
//! MONITOR_P noproc reply -- the BEAM-compat path for absent target pids:
//! 1. Node 2 records a monitor on a pid that does not exist on Node 1.
//! 2. Node 1 receives the `DOP_MONITOR_P`; the target pid is absent.
//! 3. Node 1 calls `send_monitor_p_exit_noproc` (what the daemon's
//!    `flush_pending_dist_noproc_replies` does after `apply_dist_events`
//!    pushes a `NoprocReply`).
//! 4. Node 2 polls; the inbound `DOP_MONITOR_P_EXIT(noproc)` is routed
//!    into the watcher's signal queue as `Signal::Down { reason: noproc }`.
//!
//! ## Run
//!
//!   cargo test -p dreamvm-acceptance --test multi_peer_remote_monitor -- --test-threads=1

mod harness;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_acceptance::pki::ClusterPki;
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::PROCESS_BIF_REGISTRY;
use dreamvm_distribution::{DistTlsConfig, apply_events_to_table};
use dreamvm_node::DreamNode;
use dreamvm_process::{
    DistMonitorTarget, ExitReason, MonitorObject, MonitorRef, OutgoingMonitorTarget,
    PendingDistMonitor, ProcessTable, SpawnOpts, signal_queue::Signal,
};
use dreamvm_resources::{DistEvent, DistInbox, DistInboxNodeDownCause};
use dreamvm_term::{Pid as DvmPid, Ref as DvmRef, ReprView, Term};
use erly_symbols::{Atom, NodeName, Pid as ErlPid};

use harness::{EpmdGuard, epmd_available};

const COOKIE: &str = "monitorteststcookie";
const NODE_NAMES: [&str; 2] = ["mon1@127.0.0.1", "mon2@127.0.0.1"];

fn node_name(name: &str) -> NodeName {
    NodeName::parse(name).expect("valid node name")
}

// ---------------------------------------------------------------------------
// Shared infrastructure (mirrors tls_mesh.rs's MeshNode pattern)
// ---------------------------------------------------------------------------

struct MonitorNode {
    node: DreamNode,
    proc_table: ProcessTable,
    atoms: Arc<AtomTable>,
    name: NodeName,
    // Chunk-3b: inbox sender/receiver for poll_all -> apply_events_to_table pattern.
    dist_tx: dreamvm_resources::DistInboxSender,
    dist_rx: dreamvm_resources::DistInboxReceiver,
}

impl MonitorNode {
    /// Build a mutual-TLS `DreamNode` registered with the private EPMD.
    ///
    /// The node and process table share one `VmIdentityDomain`, so spawned pids
    /// retain local provenance while `DOP_MONITOR_P_EXIT` projects and
    /// reclassifies the registered wire identity at the distribution boundary.
    async fn start(name: &str, epmd_addr: SocketAddr, cert: &Path, key: &Path, ca: &Path) -> Self {
        let atoms = Arc::new(AtomTable::default());
        let tls = DistTlsConfig::mutual_auth(cert, key, ca);
        let name = node_name(name);
        let mut node = DreamNode::with_epmd(name.clone(), COOKIE, Arc::clone(&atoms), epmd_addr)
            .expect("valid node name")
            .with_visibility(true)
            .with_tls(tls);
        let identity_domain = node.identity_domain().clone();
        let proc_table = ProcessTable::new_in_domain(Arc::clone(&atoms), identity_domain.clone());
        node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
            .await
            .expect("monitor node must listen + register with EPMD");
        let (dist_tx, dist_rx) = DistInbox::new_in_domain(identity_domain);
        Self {
            node,
            proc_table,
            atoms,
            name,
            dist_tx,
            dist_rx,
        }
    }

    /// Spawn a local process and return its pid.
    fn spawn(&mut self) -> DvmPid {
        self.proc_table.spawn(SpawnOpts::default())
    }

    /// Accept one inbound connection via the off-tick acceptor path (C8).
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

    /// Drain the process's signal queue, returning the first `Signal::Down`
    /// found (if any). Called after `poll_all` has routed the incoming dist
    /// message to the watcher's signal queue.
    fn take_down_signal(&mut self, pid: &DvmPid) -> Option<Signal> {
        let proc = self.proc_table.get_mut(pid)?;
        while let Some(sig) = proc.next_signal() {
            if matches!(sig, Signal::Down { .. }) {
                return Some(sig);
            }
        }
        None
    }

    /// Count the pending signals in a process's signal queue WITHOUT draining
    /// them. Used by the `[flush]` test to assert the queued cross-node DOWN is
    /// present before the flush and gone after. In that test the watcher's only
    /// pending signal is the single inbound DOWN, so the count is a faithful
    /// proxy for "is the cross-node DOWN still queued?".
    fn pending_signal_count(&self, pid: &DvmPid) -> usize {
        self.proc_table
            .get(pid)
            .map(|proc| proc.inbox.signal_len())
            .unwrap_or(0)
    }

    /// Apply every decoded distribution event and complete the second phase of
    /// inbound registered-name monitor setup.
    fn apply_received(&mut self) {
        for event in self.dist_rx.drain() {
            let name_monitor_peer = match &event {
                DistEvent::MonitorPName { peer_node, .. } => Some(peer_node.clone()),
                _ => None,
            };
            let outcome = apply_events_to_table(vec![event], &mut self.proc_table, &self.atoms);
            for (ref_, target) in outcome.name_monitor_binds {
                let peer_node = name_monitor_peer
                    .as_ref()
                    .expect("only a named monitor event produces a name-monitor bind");
                let ref_ = self
                    .node
                    .identity_domain()
                    .classify_ref(ref_, None)
                    .expect("the peer monitor reference has a valid external identity");
                self.node
                    .bind_inbound_name_monitor(peer_node, &ref_, target);
            }
        }
    }

    /// Poll the peer pool until `pred` returns `true` or `max_iters` is
    /// exhausted, sleeping a short interval between iterations.
    async fn poll_until<F>(&mut self, max_iters: usize, mut pred: F) -> bool
    where
        F: FnMut(&mut Self) -> bool,
    {
        for _ in 0..max_iters {
            let _ = self.node.poll_all(&self.dist_tx).await;
            self.apply_received();
            if pred(self) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }
}

/// PKI short-hand: `(cert, key, ca)` for node `idx`.
fn leaf_paths(pki: &ClusterPki, idx: usize) -> (&Path, &Path, &Path) {
    (
        &pki.node_dist[idx].cert_pem,
        &pki.node_dist[idx].key_pem,
        &pki.ca_pem,
    )
}

/// Form one link: `dialer` dials `target`; `target` accepts (C8 off-tick path).
async fn link(dialer: &mut MonitorNode, target: &mut MonitorNode) {
    let target_name = target.name.clone();
    let dial = async {
        dialer
            .node
            .dial_seeds(std::slice::from_ref(&target_name))
            .await
    };
    let accept = target.accept_off_tick();
    let (dial_out, ()) = tokio::join!(dial, accept);
    assert!(
        dial_out.failed.is_empty(),
        "{} -> {} dial must succeed over TLS: {:?}",
        dialer.name,
        target_name,
        dial_out.failed,
    );
}

/// Mint a monitor reference in the issuing node's exact identity domain.
fn make_ref(node: &MonitorNode, serial: u32) -> DvmRef {
    node.proc_table
        .identity_domain()
        .mint_ref([serial, 0, 0])
        .expect("valid monitor ref")
}

/// Record the origin half of a registered-name monitor and put its MONITOR_P
/// frame on the real distribution connection.
async fn send_name_monitor(
    origin: &mut MonitorNode,
    remote_node: &str,
    watcher: &DvmPid,
    name: &str,
    ref_: DvmRef,
) {
    let remote_atom: Atom = remote_node.parse().expect("valid remote node atom");
    let watched_name: Atom = name.parse().expect("valid registered name atom");
    let name_idx = origin.atoms.intern(name).expect("intern monitor name");
    let node_idx = origin
        .atoms
        .intern(remote_node)
        .expect("intern monitor node");
    let watcher_proc = origin
        .proc_table
        .get_mut(watcher)
        .expect("watcher process exists");
    let rare = watcher_proc.rare_mut();
    rare.monitors_out.insert(
        ref_.clone(),
        OutgoingMonitorTarget::Name {
            name: name_idx,
            node: node_idx,
            resolved_local_pid: None,
        },
    );

    assert!(
        origin
            .node
            .send_monitor_p(
                watcher,
                &DistMonitorTarget::Name {
                    node: remote_atom,
                    name: watched_name,
                },
                ref_,
            )
            .await
            .expect("name MONITOR_P send must succeed"),
        "peer must be connected"
    );
}

fn assert_name_object(node: &MonitorNode, object: &MonitorObject, name: &str, peer: &str) {
    let MonitorObject::Name {
        name: name_idx,
        node: node_idx,
    } = object
    else {
        panic!("expected registered-name monitor object, got {object:?}");
    };
    assert_eq!(node.atoms.by_index(name_idx.clone()).as_deref(), Some(name));
    assert_eq!(node.atoms.by_index(node_idx.clone()).as_deref(), Some(peer));
}

// ---------------------------------------------------------------------------
// Test 1: remote process exit delivers DOWN to the local watcher
// ---------------------------------------------------------------------------

/// Remote-process exit delivers `Signal::Down` to the local monitor watcher.
///
/// Full leg 1 + 2 (outbound DOP_MONITOR_P recorded, target exits, inbound
/// DOP_MONITOR_P_EXIT routed into the watcher's signal queue).
///
/// Coverage:
/// - f20193a: `DreamNode::record_local_monitor` (leg 1 recording),
///   `exit_local_process`'s outbound DOP_MONITOR_P_EXIT walk (leg 3 / target
///   side). Reverting removes these methods: compile error.
/// - 0776eef: `DreamNode::send_monitor_p` is the method this test directly
///   calls. Reverting removes the method: compile error.
#[tokio::test(flavor = "multi_thread")]
async fn remote_process_exit_delivers_down() {
    if !epmd_available() {
        return;
    }
    let Some(epmd) = EpmdGuard::start() else {
        eprintln!("SKIP: could not start a private epmd");
        return;
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr parses");
    let pki = ClusterPki::generate("monitor-exit", NODE_NAMES.len());

    let (c0, k0, ca) = leaf_paths(&pki, 0);
    let mut n1 = MonitorNode::start(NODE_NAMES[0], epmd_addr, c0, k0, ca).await;
    let (c1, k1, _) = leaf_paths(&pki, 1);
    let mut n2 = MonitorNode::start(NODE_NAMES[1], epmd_addr, c1, k1, ca).await;

    // Form the link: n1 dials n2.
    link(&mut n1, &mut n2).await;

    // Spawn the target on n2 and the watcher on n1.
    let target = n2.spawn();
    let watcher = n1.spawn();

    // Mint a monitor reference (what erlang:monitor/2 would produce).
    let ref_ = make_ref(&n1, 1);

    // Leg 1: record the outbound monitor on n1's pool entry for n2.
    // This is what `flush_pending_dist_monitors` calls in the daemon run-loop.
    let sent = n1
        .node
        .send_monitor_p(
            &watcher,
            &DistMonitorTarget::Pid(target.clone()),
            ref_.clone(),
        )
        .await
        .expect("send_monitor_p must not error");
    assert!(
        sent,
        "send_monitor_p must return true when the peer is connected (n2 is in n1's pool)"
    );

    // Let n2 receive and absorb the DOP_MONITOR_P.
    for _ in 0..50 {
        let _ = n2.node.poll_all(&n2.dist_tx).await;
        apply_events_to_table(n2.dist_rx.drain(), &mut n2.proc_table, &n2.atoms);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Leg 2: exit the target on n2. `exit_local_process` walks `dist_monitors`
    // and sends DOP_MONITOR_P_EXIT back to n1.
    n2.node
        .exit_local_process(&target, ExitReason::Normal, &mut n2.proc_table)
        .await
        .expect("exit_local_process must succeed");

    // n1 polls until the inbound DOP_MONITOR_P_EXIT arrives and is routed to
    // the watcher's signal queue.
    let got_down = n1
        .poll_until(200, |mn| mn.take_down_signal(&watcher).is_some())
        .await;
    assert!(
        got_down,
        "watcher on {} must receive Signal::Down after the remote target exits on {}",
        NODE_NAMES[0], NODE_NAMES[1],
    );

    // Verify the signal carries the correct ref and the target pid.
    //
    // The assertion above already consumed the DOWN via `take_down_signal`; we
    // call it once more on the same watcher to show there is only one DOWN.
    // (The first poll_until stops as soon as it gets one.)  We can also do a
    // shape check by extracting the signal during the poll_until; for clarity
    // we do a final drain and confirm nothing else is queued.
    assert!(
        n1.take_down_signal(&watcher).is_none(),
        "exactly one DOWN must be delivered (no duplicates)"
    );

    // Teardown.
    for peer in n1.node.nodes_connected() {
        n1.node.disconnect(&peer).await;
    }
    n1.node.stop_listening();
    for peer in n2.node.nodes_connected() {
        n2.node.disconnect(&peer).await;
    }
    n2.node.stop_listening();
}

// ---------------------------------------------------------------------------
// Test 2: demonitor before exit suppresses the DOWN
// ---------------------------------------------------------------------------

/// `demonitor` before the remote target exits suppresses the DOWN.
///
/// Sets up the monitor, then cancels it via `send_demonitor_p` (which emits
/// DOP_DEMONITOR_P). When the target then exits, no DOWN must reach the
/// watcher.
///
/// Coverage:
/// - 21cad69: `DreamNode::send_demonitor_p` is the method under test.
///   Reverting removes this method: compile error.
/// - f20193a: `send_demonitor_p` on `PeerConnection` and
///   `DistLocalMonitorTable::drain_by_watcher` are gone: compile error.
#[tokio::test(flavor = "multi_thread")]
async fn demonitor_with_flush_suppresses_down() {
    if !epmd_available() {
        return;
    }
    let Some(epmd) = EpmdGuard::start() else {
        eprintln!("SKIP: could not start a private epmd");
        return;
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr parses");
    let pki = ClusterPki::generate("monitor-demonitor", NODE_NAMES.len());

    let (c0, k0, ca) = leaf_paths(&pki, 0);
    let mut n1 = MonitorNode::start(NODE_NAMES[0], epmd_addr, c0, k0, ca).await;
    let (c1, k1, _) = leaf_paths(&pki, 1);
    let mut n2 = MonitorNode::start(NODE_NAMES[1], epmd_addr, c1, k1, ca).await;

    link(&mut n1, &mut n2).await;

    let target = n2.spawn();
    let watcher = n1.spawn();
    let ref_ = make_ref(&n1, 2);

    // Set up the monitor.
    let sent = n1
        .node
        .send_monitor_p(
            &watcher,
            &DistMonitorTarget::Pid(target.clone()),
            ref_.clone(),
        )
        .await
        .expect("send_monitor_p must not error");
    assert!(
        sent,
        "send_monitor_p must return true when peer is connected"
    );

    // Let n2 process the incoming DOP_MONITOR_P so it records the monitor.
    for _ in 0..50 {
        let _ = n2.node.poll_all(&n2.dist_tx).await;
        apply_events_to_table(n2.dist_rx.drain(), &mut n2.proc_table, &n2.atoms);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Cancel the monitor from n1's side before the target exits.
    // This sends DOP_DEMONITOR_P to n2 and removes the local_monitors entry on n1.
    let cancelled = n1
        .node
        .send_demonitor_p(&watcher, &target, &ref_)
        .await
        .expect("send_demonitor_p must not error");
    assert!(
        cancelled,
        "send_demonitor_p must return true when the peer is connected"
    );

    // Let n2 process the DOP_DEMONITOR_P (so it removes the entry from
    // dist_monitors before the target exits).
    for _ in 0..50 {
        let _ = n2.node.poll_all(&n2.dist_tx).await;
        apply_events_to_table(n2.dist_rx.drain(), &mut n2.proc_table, &n2.atoms);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Now exit the target on n2. Because the monitor was cancelled, n2 must
    // NOT send a DOP_MONITOR_P_EXIT back to n1.
    n2.node
        .exit_local_process(&target, ExitReason::Normal, &mut n2.proc_table)
        .await
        .expect("exit_local_process must succeed");

    // Give n1 generous time to receive any spurious DOWN.
    for _ in 0..100 {
        let _ = n1.node.poll_all(&n1.dist_tx).await;
        apply_events_to_table(n1.dist_rx.drain(), &mut n1.proc_table, &n1.atoms);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert!(
        n1.take_down_signal(&watcher).is_none(),
        "no DOWN must arrive after demonitor cancelled the monitor before the target exited"
    );

    // Teardown.
    for peer in n1.node.nodes_connected() {
        n1.node.disconnect(&peer).await;
    }
    n1.node.stop_listening();
    for peer in n2.node.nodes_connected() {
        n2.node.disconnect(&peer).await;
    }
    n2.node.stop_listening();
}

// ---------------------------------------------------------------------------
// Test 2b: demonitor(Ref, [flush]) scrubs an ALREADY-DELIVERED cross-node DOWN
// ---------------------------------------------------------------------------

/// `demonitor(Ref, [flush])` scrubs a `{'DOWN', ...}` that a remote target's
/// exit already delivered into the watcher's signal queue.
///
/// # The gap this closes (vs `demonitor_with_flush_suppresses_down`)
///
/// `demonitor_with_flush_suppresses_down` cancels the monitor BEFORE the target
/// exits, so there is never a DOWN to scrub -- it pins the outbound
/// `DOP_DEMONITOR_P` race-suppression leg. This test pins the *other* half of
/// the `[flush]` contract: the target exits FIRST, the inbound
/// `DOP_MONITOR_P_EXIT` is routed into the watcher's signal queue as a real
/// `Signal::Down` (the same wire path `remote_process_exit_delivers_down`
/// proves), and a LATER `demonitor(Ref, [flush])` must scrub that queued DOWN.
///
/// This is the `gen_server:call` timeout-safety pattern over a dist link: the
/// caller monitors the remote callee, the callee dies, the `{'DOWN', ...}`
/// races into the mailbox/signal queue, and the post-call
/// `demonitor(Mref, [flush])` must remove it so the caller's next `receive`
/// never sees a stray DOWN.
///
/// # Why this is a faithful cross-node differential
///
/// Once the inbound `DOP_MONITOR_P_EXIT` is routed to a `Signal::Down`, the
/// flush-scrub itself (`ProcessTable::demonitor(.., flush = true)` ->
/// `scrub_down` -> `SignalQueue::flush_down_signal`) is identical to the
/// single-node case (unit-pinned in `dreamvm-process`
/// `demonitor_dead_target_with_flush_clears_observer_state_and_scrubs_down`).
/// The cross-node-specific part
/// this test pins is the *composition*: a DOWN that arrived over the wire (with
/// the EPMD-stamped, wire-round-tripped ref) is the same ref the watcher's
/// `monitors_out` holds, so the dead-target arm of `demonitor` finds it and
/// scrubs it. A ref-shape mismatch between the minted monitor ref and the
/// inbound `DOP_MONITOR_P_EXIT` ref would leave the DOWN un-scrubbed -- exactly
/// the class of cross-node bug the differential discipline (ADR 0008) exists to
/// catch.
///
/// # OTP reference (the observable C BEAM produces)
///
/// `erts/emulator/beam/bif.c` `demonitor_2` (lines 636-643): with `[flush]`,
/// demonitor traps to `erts_internal:flush_monitor_messages/3`
/// unconditionally, including when the monitor is already deactivated by a
/// fired DOWN. `erl_proc_sig_queue.c` `erts_proc_sig_send_demonitor` plus the
/// flush walk remove the `{'DOWN', Ref, process, Pid, Reason}` message. On a
/// dist monitor the DOWN is `am_noconnection` on nodedown or the remote exit
/// reason on `DOP_MONITOR_P_EXIT` -- either way `demonitor(Ref, [flush])`
/// scrubs it. The C BEAM observable: after the flushing demonitor, the
/// watcher's mailbox holds no DOWN for that ref.
#[tokio::test(flavor = "multi_thread")]
async fn demonitor_flush_scrubs_already_delivered_remote_down() {
    if !epmd_available() {
        return;
    }
    let Some(epmd) = EpmdGuard::start() else {
        eprintln!("SKIP: could not start a private epmd");
        return;
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr parses");
    let pki = ClusterPki::generate("monitor-flush-scrub", NODE_NAMES.len());

    let (c0, k0, ca) = leaf_paths(&pki, 0);
    let mut n1 = MonitorNode::start(NODE_NAMES[0], epmd_addr, c0, k0, ca).await;
    let (c1, k1, _) = leaf_paths(&pki, 1);
    let mut n2 = MonitorNode::start(NODE_NAMES[1], epmd_addr, c1, k1, ca).await;

    link(&mut n1, &mut n2).await;

    let target = n2.spawn();
    let watcher = n1.spawn();
    let ref_ = make_ref(&n1, 3);

    // Leg 1: record the outbound monitor on n1's pool entry for n2, AND record
    // the watcher's `monitors_out[ref] = target` mapping -- exactly what the
    // real `erlang:monitor(process, RemotePid)` BIF does (its remote arm both
    // queues a `PendingDistMonitor` and inserts into the caller's
    // `monitors_out`). The flush BIF reads `monitors_out` to find the target,
    // so without this mapping the dead-target scrub arm would never run.
    let sent = n1
        .node
        .send_monitor_p(
            &watcher,
            &DistMonitorTarget::Pid(target.clone()),
            ref_.clone(),
        )
        .await
        .expect("send_monitor_p must not error");
    assert!(
        sent,
        "send_monitor_p must return true when peer is connected"
    );
    n1.proc_table
        .get_mut(&watcher)
        .expect("watcher process exists")
        .rare_mut()
        .monitors_out
        .insert(ref_.clone(), OutgoingMonitorTarget::Pid(target.clone()));

    // Let n2 absorb the DOP_MONITOR_P so it records the reverse monitor.
    for _ in 0..50 {
        let _ = n2.node.poll_all(&n2.dist_tx).await;
        apply_events_to_table(n2.dist_rx.drain(), &mut n2.proc_table, &n2.atoms);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // The target exits on n2 (abnormal reason so the DOWN carries it). n2's
    // `exit_local_process` walks `dist_monitors` and sends DOP_MONITOR_P_EXIT
    // back to n1.
    let boom = Term::atom_indexed(n2.atoms.intern("boom").expect("intern boom"));
    n2.node
        .exit_local_process(&target, ExitReason::Abnormal(boom), &mut n2.proc_table)
        .await
        .expect("exit_local_process must succeed");

    // n1 polls until the inbound DOP_MONITOR_P_EXIT is routed into the
    // watcher's signal queue as a Signal::Down. We must NOT consume it (that is
    // what the real receive does); we only need it queued so the flush can
    // scrub it.
    let arrived = n1
        .poll_until(200, |mn| mn.pending_signal_count(&watcher) > 0)
        .await;
    assert!(
        arrived,
        "the remote target's exit must deliver a Signal::Down into the watcher's \
         signal queue (DOP_MONITOR_P_EXIT -> route_events)"
    );
    assert_eq!(
        n1.pending_signal_count(&watcher),
        1,
        "exactly one cross-node DOWN must be queued before the flush"
    );

    // Now the watcher calls demonitor(Ref, [flush]). The target is remote
    // (absent from n1's process table), so this hits the dead-target arm:
    // clears monitors_out[ref] and scrubs the queued Signal::Down.
    let ok = n1
        .proc_table
        .demonitor(&watcher, &target, &MonitorRef(ref_.clone()), true);
    assert!(
        ok,
        "demonitor on a live watcher must return true even when the target is remote/dead"
    );

    // The differential observable: the queued cross-node DOWN is gone, and the
    // monitor bookkeeping is clear -- matching C BEAM's demonitor(Ref, [flush]).
    assert_eq!(
        n1.pending_signal_count(&watcher),
        0,
        "demonitor(Ref, [flush]) must scrub the already-delivered cross-node DOWN \
         from the watcher's signal queue (matching C BEAM demonitor_2 [flush])"
    );
    assert!(
        n1.proc_table
            .get(&watcher)
            .expect("watcher process exists")
            .rare_opt()
            .is_none_or(|r| r.monitors_out.is_empty()),
        "monitors_out must be cleared by the dead-target demonitor arm"
    );
    // And a fresh drain confirms no DOWN survives anywhere on the watcher.
    assert!(
        n1.take_down_signal(&watcher).is_none(),
        "no DOWN may survive the flush"
    );

    // Teardown.
    for peer in n1.node.nodes_connected() {
        n1.node.disconnect(&peer).await;
    }
    n1.node.stop_listening();
    for peer in n2.node.nodes_connected() {
        n2.node.disconnect(&peer).await;
    }
    n2.node.stop_listening();
}

// ---------------------------------------------------------------------------
// Test 3: nodedown synthesises noconnection DOWN (leg 4)
// ---------------------------------------------------------------------------

/// Dropping the peer connection synthesises a `noconnection` DOWN via
/// `nodedown_fanout` -> `DistLocalMonitorTable::downs_on_nodedown`.
///
/// Leg 4 of the dist monitor signal path (f20193a): when the link to the
/// target's node is lost before a DOP_MONITOR_P_EXIT arrives, the local
/// watcher must receive `Signal::Down { reason: noconnection }`.
///
/// Coverage:
/// - f20193a: `DistLocalMonitorTable::downs_on_nodedown` + the
///   `nodedown_fanout` watcher walk are gone: the DOWN is never synthesised;
///   the test assertion fails (or compile error if the API is removed).
#[tokio::test(flavor = "multi_thread")]
async fn nodedown_delivers_noconnection_down() {
    if !epmd_available() {
        return;
    }
    let Some(epmd) = EpmdGuard::start() else {
        eprintln!("SKIP: could not start a private epmd");
        return;
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr parses");
    let pki = ClusterPki::generate("monitor-nodedown", NODE_NAMES.len());

    let (c0, k0, ca) = leaf_paths(&pki, 0);
    let mut n1 = MonitorNode::start(NODE_NAMES[0], epmd_addr, c0, k0, ca).await;
    let (c1, k1, _) = leaf_paths(&pki, 1);
    let mut n2 = MonitorNode::start(NODE_NAMES[1], epmd_addr, c1, k1, ca).await;

    link(&mut n1, &mut n2).await;

    // Spawn a "remote" target pid on n2 (it does not need to actually execute;
    // we just need its pid as the monitor target).
    let target = n2.spawn();
    let watcher = n1.spawn();
    let ref_ = make_ref(&n1, 3);

    // Record the local-origin monitor on n1. Use `send_monitor_p` so the entry
    // is also committed into the peer connection's `local_monitors` table (the
    // `nodedown_fanout` path reads it from there).
    let sent = n1
        .node
        .send_monitor_p(
            &watcher,
            &DistMonitorTarget::Pid(target.clone()),
            ref_.clone(),
        )
        .await
        .expect("send_monitor_p must not error");
    assert!(
        sent,
        "send_monitor_p must return true when peer is connected"
    );

    // Short settle so the DOP_MONITOR_P send completes on the wire.
    for _ in 0..20 {
        let _ = n2.node.poll_all(&n2.dist_tx).await;
        apply_events_to_table(n2.dist_rx.drain(), &mut n2.proc_table, &n2.atoms);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Drop n2's side of the connection (simulates a kill -9 / net partition).
    // On n1's next poll, the closed socket surfaces as a `ConnectionClosed`
    // event; `poll_all` calls `peer_disconnected` -> `nodedown_fanout`, which
    // walks `local_monitors.downs_on_nodedown()` and pushes a `Signal::Down {
    // reason: noconnection }` to the watcher.
    for peer in n2.node.nodes_connected() {
        n2.node.disconnect(&peer).await;
    }
    n2.node.stop_listening();

    // n1 polls until the noconnection DOWN arrives.
    let got_down = n1
        .poll_until(300, |mn| {
            mn.take_down_signal(&watcher)
                .map(|sig| {
                    // Verify it is the noconnection reason.
                    if let Signal::Down { reason, .. } = &sig
                        && let ReprView::Atom(a) = reason.view()
                    {
                        return a.atom().as_str() == "noconnection";
                    }
                    false
                })
                .unwrap_or(false)
        })
        .await;

    assert!(
        got_down,
        "watcher on {} must receive a noconnection DOWN after n2's connection drops",
        NODE_NAMES[0],
    );

    // Teardown (n2 already closed its side).
    for peer in n1.node.nodes_connected() {
        n1.node.disconnect(&peer).await;
    }
    n1.node.stop_listening();
}

// ---------------------------------------------------------------------------
// Test 4: BIF-surface round-trip (audit D2)
// ---------------------------------------------------------------------------

/// `bif_monitor_2` drives the full remote-monitor signal path end-to-end.
///
/// This is the BIF-surface audit (D2, ticket #97): instead of calling
/// `DreamNode::send_monitor_p` directly (as tests 1-3 do), this test
/// drives the actual `erlang:monitor/2` BIF shim from `PROCESS_BIF_REGISTRY`.
///
/// ## What this proves over tests 1-3
///
/// Tests 1-3 start at leg 1 (the `send_monitor_p` wire call).  This test
/// starts one step earlier at the BIF dispatch boundary:
///
/// 1. `bif_monitor_2_shim` is looked up in `PROCESS_BIF_REGISTRY` (the
///    same table the interpreter uses) and called with the remote-pid
///    target term.
/// 2. The BIF must:
///    a. Recognise the target as remote (`target.node_atom() != local_node()`).
///    b. Push one `PendingDistMonitor` onto `ProcessTable::pending_dist_monitors`.
///    c. Record the ref in the watcher's `monitors_out`.
///    d. Return a `Term::Ref`.
/// 3. The test drains `take_pending_dist_monitors()` and forwards each entry
///    to `DreamNode::send_monitor_p` -- mirroring the daemon's
///    `flush_pending_dist_monitors` tick loop.
/// 4. n2 absorbs the inbound DOP_MONITOR_P.
/// 5. The target exits on n2; n2 emits DOP_MONITOR_P_EXIT.
/// 6. n1 polls until `Signal::Down` arrives in the watcher's signal queue.
/// 7. The DOWN ref matches the ref the BIF returned.
///
/// Coverage: reverting `0776eef` (the BIF wire-up) causes the BIF to omit
/// the `PendingDistMonitor` push; step 3 sends nothing, step 6 never fires.
#[tokio::test(flavor = "multi_thread")]
async fn bif_monitor_2_round_trip_delivers_remote_down() {
    if !epmd_available() {
        return;
    }
    let Some(epmd) = EpmdGuard::start() else {
        eprintln!("SKIP: could not start a private epmd");
        return;
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr parses");
    let pki = ClusterPki::generate("monitor-bif-d2", NODE_NAMES.len());

    let (c0, k0, ca) = leaf_paths(&pki, 0);
    let mut n1 = MonitorNode::start(NODE_NAMES[0], epmd_addr, c0, k0, ca).await;
    let (c1, k1, _) = leaf_paths(&pki, 1);
    let mut n2 = MonitorNode::start(NODE_NAMES[1], epmd_addr, c1, k1, ca).await;

    // Form the link: n1 dials n2.
    link(&mut n1, &mut n2).await;

    // Spawn the target on n2, the watcher on n1.
    let target = n2.spawn();
    let watcher = n1.spawn();

    // -----------------------------------------------------------------------
    // Step 1: Drive the BIF surface.
    //
    // Look up `erlang:monitor/2` in PROCESS_BIF_REGISTRY -- the same static
    // table the interpreter consults -- and call the shim directly with a
    // remote-pid target term.  The shim unpacks args, calls the macro-
    // generated `bif_monitor_2_inner`, and returns a `Term::Ref`.
    // -----------------------------------------------------------------------

    // Locate the erlang:monitor/2 shim.
    let monitor_bif = PROCESS_BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == "monitor" && e.arity == 2)
        .expect("erlang:monitor/2 must be in PROCESS_BIF_REGISTRY");

    // Build the caller handle (the `wants_process = true` convention: first
    // argument to the shim is a `&dreamvm_term::Pid` wrapping the caller's
    // erly_symbols::Pid).
    let caller_dvm = watcher.clone();

    // Mark the VM as distributed. `erlang:monitor(process, RemotePid)` runs the
    // OTP `erts_dsig_prepare` NOT_ALIVE gate: on a non-distributed node it raises
    // `error:badarg` rather than queuing a dist monitor (verified vs OTP 29.0.5;
    // see `bif_monitor_2` in dreamvm-bif-erlang). This test drives a real 2-node
    // cluster, so the watcher's VM IS alive -- seed the off-slot fallback
    // registry the BIF consults via `current_or_fallback`.
    dreamvm_bif_erlang::lifecycle::seed_node_alive(
        dreamvm_bif_erlang::vm_registries::fallback_registries(),
        true,
    );

    // Build the two BIF arguments: `process` atom + remote-pid term.
    let process_atom =
        Term::atom(Atom::from_utf8(b"process").expect("'process' is a valid BEAM atom"));
    let target_term = Term::from(target.clone());
    let args = [process_atom, target_term];

    // Call the BIF through the call-scoped resident authority supplied by the
    // owning process table.
    let current_key = n1
        .proc_table
        .local_pid_key(&caller_dvm)
        .expect("watcher must remain seated in node one");
    let current = dreamvm_process::CurrentResident::new(&caller_dvm, &current_key);
    let mut resident_ops = dreamvm_process::ResidentOps::bind(&mut n1.proc_table, Some(current));
    let bif_result_br = (monitor_bif.func)(&caller_dvm, &args, &mut resident_ops);
    let bif_result = match bif_result_br {
        dreamvm_error::NativeOutcome::Return(t) => t,
        dreamvm_error::NativeOutcome::Except(e) => {
            panic!("erlang:monitor/2 must not raise on a valid remote-pid target: {e:?}")
        }
        dreamvm_error::NativeOutcome::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::NativeOutcome::Yielding(_) => {
            unreachable!("erlang:monitor/2 does not yield CPU continuations")
        }
        dreamvm_error::NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("erlang:monitor/2 is not an HO BIF; ApplyFunCall is impossible here")
        }
        dreamvm_error::NativeOutcome::AwaitMailbox(_) => {
            unreachable!("erlang:monitor/2 does not await; AwaitMailbox is impossible here")
        }
    };

    // The BIF must return a Ref term.
    let ReprView::Ref(dvm_ref) = bif_result.view() else {
        panic!("erlang:monitor/2 must return a Ref; got {:?}", bif_result);
    };
    let monitor_ref = dvm_ref.clone();

    // -----------------------------------------------------------------------
    // Step 2: Verify BIF side-effects on the ProcessTable.
    // -----------------------------------------------------------------------

    // The BIF must have pushed exactly one PendingDistMonitor entry.
    assert_eq!(
        n1.proc_table.pending_dist_monitors.len(),
        1,
        "bif_monitor_2 must push one PendingDistMonitor for a remote-pid target"
    );

    // The watcher's monitors_out must record the ref -> target mapping.
    {
        let watcher_proc = n1
            .proc_table
            .get(&watcher)
            .expect("watcher process must exist");
        assert_eq!(
            watcher_proc.rare_opt().map_or(0, |r| r.monitors_out.len()),
            1,
            "bif_monitor_2 must record the ref in the watcher's monitors_out"
        );
        let recorded_target = watcher_proc
            .rare_opt()
            .and_then(|r| r.monitors_out.get(&monitor_ref))
            .expect("monitors_out must contain the BIF-issued ref");
        assert_eq!(
            recorded_target,
            &OutgoingMonitorTarget::Pid(target.clone()),
            "monitors_out[ref] must map to the remote target pid"
        );
    }

    // -----------------------------------------------------------------------
    // Step 3: Drain pending_dist_monitors -- mirrors flush_pending_dist_monitors
    // in the daemon run-loop.
    // -----------------------------------------------------------------------

    let pending = n1.proc_table.take_pending_dist_monitors();
    assert_eq!(
        pending.len(),
        1,
        "exactly one pending dist monitor to drain"
    );

    for entry in pending {
        let sent = n1
            .node
            .send_monitor_p(&entry.watcher, &entry.target, entry.ref_)
            .await
            .expect("send_monitor_p must not error");
        assert!(
            sent,
            "send_monitor_p must return true; n2 is connected to n1"
        );
    }

    // -----------------------------------------------------------------------
    // Step 4: Let n2 absorb the inbound DOP_MONITOR_P.
    // -----------------------------------------------------------------------

    for _ in 0..50 {
        let _ = n2.node.poll_all(&n2.dist_tx).await;
        apply_events_to_table(n2.dist_rx.drain(), &mut n2.proc_table, &n2.atoms);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // -----------------------------------------------------------------------
    // Step 5: Exit the target on n2; n2 emits DOP_MONITOR_P_EXIT.
    // -----------------------------------------------------------------------

    n2.node
        .exit_local_process(&target, ExitReason::Normal, &mut n2.proc_table)
        .await
        .expect("exit_local_process must succeed");

    // -----------------------------------------------------------------------
    // Step 6: n1 polls until Signal::Down arrives in the watcher's queue.
    // -----------------------------------------------------------------------

    // Capture the signal so we can assert on its ref.
    let mut captured_down: Option<Signal> = None;
    let got_down = n1
        .poll_until(200, |mn| {
            if let Some(sig) = mn.take_down_signal(&watcher) {
                captured_down = Some(sig);
                true
            } else {
                false
            }
        })
        .await;

    assert!(
        got_down,
        "watcher on {} must receive Signal::Down after the remote target exits",
        NODE_NAMES[0],
    );

    // -----------------------------------------------------------------------
    // Step 7: Assert the DOWN carries the ref the BIF issued.
    // -----------------------------------------------------------------------

    let Signal::Down { ref_id, .. } = captured_down.expect("DOWN must have been captured") else {
        panic!("captured signal must be Signal::Down");
    };
    assert_eq!(
        ref_id, monitor_ref,
        "Signal::Down ref_id must match the ref that erlang:monitor/2 returned"
    );

    // Teardown.
    for peer in n1.node.nodes_connected() {
        n1.node.disconnect(&peer).await;
    }
    n1.node.stop_listening();
    for peer in n2.node.nodes_connected() {
        n2.node.disconnect(&peer).await;
    }
    n2.node.stop_listening();
}

// ---------------------------------------------------------------------------
// Test 5: monitoring a non-existent local pid delivers DOWN(noproc)
// ---------------------------------------------------------------------------

/// Monitoring a non-existent local pid delivers `Signal::Down { reason: noproc }`.
///
/// Chunk 4a -- the BEAM-compat noproc reply path (Q1).  OTP replies with
/// `DOP_MONITOR_P_EXIT reason=noproc` when the watched pid is absent
/// (`dist.c:2379-2412`).  Before chunk 4a, DREAM silently dropped the
/// event and the remote watcher's `erlang:monitor/2` would hang instead
/// of resolving.
///
/// ## What this proves
///
/// 1. `DreamNode::send_monitor_p_exit_noproc` (the new method that the daemon's
///    `flush_pending_dist_noproc_replies` calls after `Scheduler::apply_dist_events`
///    pushes a `NoprocReply`) correctly sends `DOP_MONITOR_P_EXIT(noproc)` over
///    the peer connection.
/// 2. Node 2's `apply_events_to_table` delivers `Signal::Down { reason: noproc }`
///    to the watcher's signal queue.
/// 3. The `dist_monitors` entry inserted optimistically by
///    `route_events_to_inbox` (Q2) is removed by the noproc send (via
///    `PeerConnection::send_monitor_p_exit_noproc`).
#[tokio::test(flavor = "multi_thread")]
async fn monitor_nonexistent_pid_delivers_noproc_down() {
    if !epmd_available() {
        return;
    }
    let Some(epmd) = EpmdGuard::start() else {
        eprintln!("SKIP: could not start a private epmd");
        return;
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr parses");
    let pki = ClusterPki::generate("monitor-noproc", NODE_NAMES.len());

    let (c0, k0, ca) = leaf_paths(&pki, 0);
    let mut n1 = MonitorNode::start(NODE_NAMES[0], epmd_addr, c0, k0, ca).await;
    let (c1, k1, _) = leaf_paths(&pki, 1);
    let mut n2 = MonitorNode::start(NODE_NAMES[1], epmd_addr, c1, k1, ca).await;

    // Form the link: n2 dials n1.
    link(&mut n2, &mut n1).await;

    // Spawn a watcher on n2; deliberately do NOT spawn a target on n1.
    let watcher = n2.spawn();

    // Mint a monitor ref for the noproc test.
    let ref_ = make_ref(&n2, 5);

    // Fabricate a dead pid on n1: n1's exact wire identity with an id never
    // issued by its process table, so it is guaranteed absent.
    let n1_atom: Atom = NODE_NAMES[0].parse().expect("valid node name atom");
    let dead_on_n1 = DvmPid::external(ErlPid::new(n1_atom, 9999, 0, n1.node.node_creation()));

    // n2 sends DOP_MONITOR_P to n1 targeting the non-existent pid.
    let sent = n2
        .node
        .send_monitor_p(
            &watcher,
            &DistMonitorTarget::Pid(dead_on_n1.clone()),
            ref_.clone(),
        )
        .await
        .expect("send_monitor_p must not error");
    assert!(
        sent,
        "send_monitor_p must return true; n1 is connected to n2"
    );

    // Let n1 receive the inbound DOP_MONITOR_P so route_events_to_inbox can
    // record it in dist_monitors (Q2) and push it onto the DistInbox.
    for _ in 0..30 {
        let _ = n1.node.poll_all(&n1.dist_tx).await;
        apply_events_to_table(n1.dist_rx.drain(), &mut n1.proc_table, &n1.atoms);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Emit the noproc reply: this is what the daemon's
    // flush_pending_dist_noproc_replies does after draining pending_dist_replies.
    // In the full daemon loop, Scheduler::apply_dist_events detects the dead pid
    // and pushes a NoprocReply; the daemon then calls this method.
    let replied = n1
        .node
        // Pid-target monitor: the watched slot is the exact pid target.
        .send_monitor_p_exit_noproc(
            &node_name(NODE_NAMES[1]),
            &DistMonitorTarget::Pid(dead_on_n1.clone()),
            &watcher,
            &ref_,
        )
        .await
        .expect("send_monitor_p_exit_noproc must not error");
    assert!(
        replied,
        "send_monitor_p_exit_noproc must return true; n2 is connected to n1"
    );

    // n2 polls until Signal::Down arrives in the watcher's queue.
    let mut captured_reason: Option<Term> = None;
    let got_down = n2
        .poll_until(200, |mn| {
            if let Some(Signal::Down { reason, .. }) = mn.take_down_signal(&watcher) {
                captured_reason = Some(reason);
                true
            } else {
                false
            }
        })
        .await;

    assert!(
        got_down,
        "watcher on {} must receive Signal::Down(noproc) after monitoring a non-existent pid on {}",
        NODE_NAMES[1], NODE_NAMES[0],
    );

    // Verify the reason is `noproc`.
    let reason = captured_reason.expect("DOWN must have been captured");
    let ReprView::Atom(reason_atom) = reason.view() else {
        panic!("DOWN reason must be an atom; got {reason:?}");
    };
    assert_eq!(
        reason_atom.atom().as_str(),
        "noproc",
        "DOWN reason must be 'noproc' for a monitor on a non-existent pid"
    );

    // Teardown.
    for peer in n1.node.nodes_connected() {
        n1.node.disconnect(&peer).await;
    }
    n1.node.stop_listening();
    for peer in n2.node.nodes_connected() {
        n2.node.disconnect(&peer).await;
    }
    n2.node.stop_listening();
}

// ---------------------------------------------------------------------------
// Test 6: PendingDistMonitor + reconnect race (Option B fix, #83)
// ---------------------------------------------------------------------------

/// A stale `PendingDistMonitor` queued before nodedown is pruned at nodedown
/// time; no phantom `local_monitors` entry is created on the new connection.
///
/// Proves the Option B fix for the PendingDistMonitor + reconnect race:
///
/// Setup:
/// 1. Watcher on n1 has a `PendingDistMonitor` for a target on n2 queued
///    (simulating `bif_monitor_2` having run but `flush_pending_dist_monitors`
///    not yet having drained it).
/// 2. n2's connection drops before the flush.
///
/// Without the fix, `flush_pending_dist_monitors` would call `send_monitor_p`
/// on the NEW (reconnected) n2 connection, inserting a phantom
/// `local_monitors` entry for a ref the remote side has no `monitors_in`
/// for.  The phantom would fire a spurious DOWN only when the new connection
/// eventually drops, not when the target actually exits.
///
/// With the fix (`apply_nodedown_to_table` / `deliver_nodedown` drain stale
/// pending entries at nodedown time), the watcher gets an immediate
/// `noconnection` DOWN, and `pending_dist_monitors` is empty by the time
/// any reconnect flush runs.
///
/// Assertions:
/// - The watcher receives a `Signal::Down { reason: noconnection }`.
/// - `n1.proc_table.pending_dist_monitors` is empty after the nodedown event
///   (the stale entry was pruned, so no phantom can be forwarded to a new
///   connection -- a simulated flush at that point would have nothing to send).
#[tokio::test(flavor = "multi_thread")]
async fn pending_dist_monitor_reconnect_race_no_phantom() {
    if !epmd_available() {
        return;
    }
    let Some(epmd) = EpmdGuard::start() else {
        eprintln!("SKIP: could not start a private epmd");
        return;
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr parses");
    let pki = ClusterPki::generate("monitor-reconnect-race", NODE_NAMES.len());

    let (c0, k0, ca) = leaf_paths(&pki, 0);
    let mut n1 = MonitorNode::start(NODE_NAMES[0], epmd_addr, c0, k0, ca).await;
    let (c1, k1, _) = leaf_paths(&pki, 1);
    let mut n2 = MonitorNode::start(NODE_NAMES[1], epmd_addr, c1, k1, ca).await;

    // Form the link: n1 dials n2.
    link(&mut n1, &mut n2).await;

    // Spawn the target on n2 and the watcher on n1.
    let target = n2.spawn();
    let watcher = n1.spawn();
    let ref_ = make_ref(&n1, 6);

    // -----------------------------------------------------------------------
    // Step 1: Push a PendingDistMonitor directly onto n1's ProcessTable,
    // simulating bif_monitor_2 having queued it but flush_pending_dist_monitors
    // not yet having drained it (the "between queue and drain" window).
    //
    // Also record the ref in the watcher's monitors_out (the BIF side-effect
    // that bif_monitor_2 performs atomically with the queue push).
    // -----------------------------------------------------------------------
    n1.proc_table
        .pending_dist_monitors
        .push(PendingDistMonitor {
            watcher: watcher.clone(),
            target: dreamvm_process::DistMonitorTarget::Pid(target.clone()),
            ref_: ref_.clone(),
        });
    // Record in monitors_out: bif_monitor_2 always sets this.  The interpreter's
    // Signal::Down drain gates on monitors_out[ref] being present; without this
    // the DOWN would be discarded as "stale" (as if demonitor had already run).
    n1.proc_table
        .get_mut(&watcher)
        .expect("watcher must exist")
        .rare_mut()
        .monitors_out
        .insert(ref_.clone(), OutgoingMonitorTarget::Pid(target.clone()));

    assert_eq!(
        n1.proc_table.pending_dist_monitors.len(),
        1,
        "one pending dist monitor must be in the queue before nodedown"
    );

    // -----------------------------------------------------------------------
    // Step 2: Simulate n2 dropping before the flush.
    //
    // Inject a DistEvent::NodeDown for n2 directly into n1's dist inbox.
    // The `local_monitors` list is EMPTY because send_monitor_p was never
    // called -- the old connection has no committed entry for this ref.
    // Without the fix, this nodedown delivers no DOWN for ref_; the stale
    // pending entry survives and would be forwarded to a reconnected n2.
    // -----------------------------------------------------------------------
    n1.dist_tx.push(DistEvent::NodeDown {
        is_hidden: false,
        node: node_name(NODE_NAMES[1]),
        cause: DistInboxNodeDownCause::ConnectionClosed,
        notify_node_observers: true,
        link_pairs: vec![],
        local_monitors: vec![],
    });
    apply_events_to_table(n1.dist_rx.drain(), &mut n1.proc_table, &n1.atoms);

    // -----------------------------------------------------------------------
    // Step 3: Assert the watcher received a noconnection DOWN.
    //
    // The fix synthesizes an immediate Signal::Down(noconnection) from the
    // stale pending entry at nodedown time.
    // -----------------------------------------------------------------------
    let down = n1.take_down_signal(&watcher);
    assert!(
        down.is_some(),
        "watcher on {} must receive Signal::Down after the stale pending dist monitor \
         was pruned by nodedown (PendingDistMonitor + reconnect race fix, #83)",
        NODE_NAMES[0],
    );
    if let Some(Signal::Down { reason, ref_id, .. }) = down {
        assert_eq!(ref_id, ref_, "DOWN must carry the correct monitor ref");
        let ReprView::Atom(reason_atom) = reason.view() else {
            panic!("DOWN reason must be an atom");
        };
        assert_eq!(
            reason_atom.atom().as_str(),
            "noconnection",
            "DOWN reason must be noconnection for a pending monitor on a disconnected node"
        );
    }

    // -----------------------------------------------------------------------
    // Step 4: Assert the stale pending entry was pruned.
    //
    // After apply_events_to_table, the pending queue must be empty.  This is
    // the proxy for "no phantom on the new connection": if the entry was
    // consumed here, flush_pending_dist_monitors has nothing to forward to a
    // reconnected n2.
    // -----------------------------------------------------------------------
    assert!(
        n1.proc_table.pending_dist_monitors.is_empty(),
        "pending_dist_monitors must be empty after nodedown drains the stale entry; \
         a surviving entry would be forwarded to a reconnected n2 and create a \
         phantom local_monitors entry (the #83 race)"
    );

    // -----------------------------------------------------------------------
    // Step 5: Verify the new connection would not receive the phantom.
    //
    // Since Step 4 proves pending_dist_monitors is empty, a simulated flush
    // (draining the queue and forwarding to send_monitor_p) has nothing to
    // forward.  The assertion below is a final proof-of-invariant that the
    // state is clean even after the simulated nodedown, without requiring an
    // actual reconnect (which would need to first close the live connection
    // that was only simulated as down via the inbox injection above).
    // -----------------------------------------------------------------------
    let to_flush = n1.proc_table.take_pending_dist_monitors();
    assert!(
        to_flush.is_empty(),
        "pending_dist_monitors must stay empty after nodedown; \
         a non-empty queue here means the stale entry survived nodedown and \
         would install a phantom local_monitors entry on a new n2 connection"
    );

    // Teardown.
    for peer in n1.node.nodes_connected() {
        n1.node.disconnect(&peer).await;
    }
    n1.node.stop_listening();
    for peer in n2.node.nodes_connected() {
        n2.node.disconnect(&peer).await;
    }
    n2.node.stop_listening();
}

/// Registered-name monitors retain the name object and bind cancellation to
/// the process selected at monitor time.
///
/// This runs each edge through the TLS distribution decoder, connection
/// bookkeeping, inbox router, and process-table apply path. It covers absent
/// names, target exit, unregister/re-register before demonitor, watcher exit,
/// and nodedown. The last nodedown also proves earlier MONITOR_P_EXIT frames
/// retired their local connection records: they must not fire twice.
#[tokio::test(flavor = "multi_thread")]
async fn registered_name_monitor_lifecycle_is_ref_owned() {
    if !epmd_available() {
        return;
    }
    let Some(epmd) = EpmdGuard::start() else {
        eprintln!("SKIP: could not start a private epmd");
        return;
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr parses");
    let pki = ClusterPki::generate("monitor-name-lifecycle", NODE_NAMES.len());
    let (c0, k0, ca) = leaf_paths(&pki, 0);
    let mut n1 = MonitorNode::start(NODE_NAMES[0], epmd_addr, c0, k0, ca).await;
    let (c1, k1, _) = leaf_paths(&pki, 1);
    let mut n2 = MonitorNode::start(NODE_NAMES[1], epmd_addr, c1, k1, ca).await;
    link(&mut n1, &mut n2).await;

    // An absent name returns noproc with the original {Name, Node} object.
    let absent_watcher = n1.spawn();
    let absent_ref = make_ref(&n1, 101);
    send_name_monitor(
        &mut n1,
        NODE_NAMES[1],
        &absent_watcher,
        "missing_worker",
        absent_ref.clone(),
    )
    .await;
    for _ in 0..10 {
        let _ = n2.node.poll_all(&n2.dist_tx).await;
        n2.apply_received();
    }
    assert!(
        n2.node
            .send_monitor_p_exit_noproc(
                &node_name(NODE_NAMES[0]),
                &DistMonitorTarget::Name {
                    node: NODE_NAMES[1].parse().expect("valid watched node atom"),
                    name: "missing_worker".parse().expect("valid watched name atom"),
                },
                &absent_watcher,
                &absent_ref,
            )
            .await
            .expect("name noproc reply must send")
    );
    let mut absent_down = None;
    assert!(
        n1.poll_until(100, |node| {
            absent_down = node.take_down_signal(&absent_watcher);
            absent_down.is_some()
        })
        .await
    );
    let Signal::Down { object, reason, .. } = absent_down.unwrap() else {
        unreachable!()
    };
    assert_name_object(&n1, &object, "missing_worker", NODE_NAMES[1]);
    assert!(matches!(reason.view(), ReprView::Atom(a) if a.atom().as_str() == "noproc"));

    // A live target exit echoes the name on MONITOR_P_EXIT, not its resolved pid.
    let exit_target = n2.spawn();
    let exit_name = n2.atoms.intern("exit_worker").unwrap();
    n2.proc_table
        .register_name(exit_name, exit_target.clone())
        .unwrap();
    let exit_watcher = n1.spawn();
    let exit_ref = make_ref(&n1, 102);
    send_name_monitor(
        &mut n1,
        NODE_NAMES[1],
        &exit_watcher,
        "exit_worker",
        exit_ref,
    )
    .await;
    assert!(
        n2.poll_until(100, |node| node.pending_signal_count(&exit_target) > 0)
            .await
    );
    n2.node
        .exit_local_process(&exit_target, ExitReason::Normal, &mut n2.proc_table)
        .await
        .unwrap();
    let mut exit_down = None;
    assert!(
        n1.poll_until(100, |node| {
            exit_down = node.take_down_signal(&exit_watcher);
            exit_down.is_some()
        })
        .await
    );
    let Signal::Down { object, .. } = exit_down.unwrap() else {
        unreachable!()
    };
    assert_name_object(&n1, &object, "exit_worker", NODE_NAMES[1]);

    // Demonitor remains attached to the original process after the name moves.
    let old_target = n2.spawn();
    let replacement = n2.spawn();
    let moving_name = n2.atoms.intern("moving_worker").unwrap();
    n2.proc_table
        .register_name(moving_name.clone(), old_target.clone())
        .unwrap();
    let moving_watcher = n1.spawn();
    let moving_ref = make_ref(&n1, 103);
    let moving_wire_ref = moving_ref.clone();
    send_name_monitor(
        &mut n1,
        NODE_NAMES[1],
        &moving_watcher,
        "moving_worker",
        moving_ref.clone(),
    )
    .await;
    assert!(
        n2.poll_until(100, |node| node.pending_signal_count(&old_target) > 0)
            .await
    );
    assert!(n2.proc_table.unregister_name(&moving_name));
    n2.proc_table
        .register_name(moving_name, replacement.clone())
        .unwrap();
    let moving_atom: Atom = "moving_worker".parse().unwrap();
    assert!(
        n1.node
            .send_demonitor_p_target(
                &moving_watcher,
                &DistMonitorTarget::Name {
                    node: NODE_NAMES[1].parse().expect("valid remote node atom"),
                    name: moving_atom,
                },
                &moving_ref,
            )
            .await
            .unwrap()
    );
    assert!(
        n2.poll_until(100, |node| {
            node.proc_table.get(&old_target).is_some_and(|process| {
                process
                    .inbox
                    .signal_iter()
                    .any(|signal| matches!(signal, Signal::Demonitor { ref_id } if ref_id == &moving_wire_ref))
            })
        })
        .await
    );
    assert_eq!(
        n2.pending_signal_count(&replacement),
        0,
        "replacement owner must not receive the original monitor's demonitor"
    );

    // Exiting a watcher emits a name-target DEMONITOR_P to the selected target.
    let watched_after_exit = n2.spawn();
    let watcher_exit_name = n2.atoms.intern("watcher_exit_worker").unwrap();
    n2.proc_table
        .register_name(watcher_exit_name, watched_after_exit.clone())
        .unwrap();
    let dead_watcher = n1.spawn();
    let watcher_exit_ref = make_ref(&n1, 104);
    let watcher_exit_wire_ref = watcher_exit_ref.clone();
    send_name_monitor(
        &mut n1,
        NODE_NAMES[1],
        &dead_watcher,
        "watcher_exit_worker",
        watcher_exit_ref.clone(),
    )
    .await;
    assert!(
        n2.poll_until(100, |node| node.pending_signal_count(&watched_after_exit)
            > 0)
            .await
    );
    n1.node
        .exit_local_process(&dead_watcher, ExitReason::Normal, &mut n1.proc_table)
        .await
        .unwrap();
    assert!(
        n2.poll_until(100, |node| {
            node.proc_table
                .get(&watched_after_exit)
                .is_some_and(|process| {
                    process.inbox.signal_iter().any(|signal| {
                        matches!(signal, Signal::Demonitor { ref_id } if ref_id == &watcher_exit_wire_ref)
                    })
                })
        })
        .await
    );

    // Nodedown retains {Name, Node}; previously-fired monitors do not repeat.
    let down_target = n2.spawn();
    let down_name = n2.atoms.intern("down_worker").unwrap();
    n2.proc_table
        .register_name(down_name, down_target.clone())
        .unwrap();
    let down_watcher = n1.spawn();
    let down_ref = make_ref(&n1, 105);
    send_name_monitor(
        &mut n1,
        NODE_NAMES[1],
        &down_watcher,
        "down_worker",
        down_ref,
    )
    .await;
    assert!(
        n2.poll_until(100, |node| node.pending_signal_count(&down_target) > 0)
            .await
    );
    for peer in n2.node.nodes_connected() {
        n2.node.disconnect(&peer).await;
    }
    n2.node.stop_listening();
    let mut nodedown = None;
    assert!(
        n1.poll_until(200, |node| {
            nodedown = node.take_down_signal(&down_watcher);
            nodedown.is_some()
        })
        .await
    );
    let Signal::Down { object, reason, .. } = nodedown.unwrap() else {
        unreachable!()
    };
    assert_name_object(&n1, &object, "down_worker", NODE_NAMES[1]);
    assert!(matches!(reason.view(), ReprView::Atom(a) if a.atom().as_str() == "noconnection"));
    assert_eq!(n1.pending_signal_count(&absent_watcher), 0);
    assert_eq!(n1.pending_signal_count(&exit_watcher), 0);

    n1.node.stop_listening();
}
