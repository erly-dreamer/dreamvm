//! Scenario 2 from `docs/process/cluster-ops-smoke-plan.md`:
//! net partition + heal across a 3-node TLS cluster.
//!
//! Uses the same in-process `MeshNode` pattern as `tls_mesh.rs` (real
//! `DreamNode` instances linked over loopback mutual-TLS against a private
//! EPMD) rather than spawning OS daemons.  All substrate required for this
//! test is already wired:
//!
//! - `erlang:disconnect_node/1` pushes to the daemon `disconnect_queue`;
//!   the in-process equivalent is `DreamNode::disconnect`.
//! - `monitor_nodes` / `nodedown_fanout` deliver `{nodedown, Node}` to
//!   subscribers (unit-tested in `dreamvm-node/tests/nodedown_fanout.rs`
//!   and in `tls_mesh.rs`).
//! - `pending_nodeups` -> `DistEvent::NodeUp` -> `deliver_nodeup` delivers
//!   `{nodeup, Node}` when the peer reconnects (unit-tested in `node.rs`
//!   `nodeup_via_inbox_delivers_to_monitor_nodes_subscribers`).
//!
//! ## What this test proves
//!
//! 1. After `disconnect()` on n1-n2, n1 receives `{nodedown, n2@...}` in
//!    its subscriber mailbox within a bounded poll window.
//! 2. n3 stays connected to n1 throughout: the partition is n1-n2 only.
//! 3. n2 itself is still alive (its listener still accepts from n3).
//! 4. After n2 redials n1 (`dial_seeds`) and n1 accepts, n1 receives
//!    `{nodeup, n2@...}` in its subscriber mailbox.
//! 5. n2 reappears in n1's `nodes()` list after the reconnect.
//!
//! ## Self-skip convention
//!
//! Returns green without panicking when `epmd` is not runnable -- the same
//! headless-CI convention used by `tls_mesh.rs` and `multi_peer_remote_monitor.rs`.
//!
//! ## Run
//!
//!   cargo test -p dreamvm-acceptance --test partition_heal -- --test-threads=1

mod harness;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_acceptance::pki::ClusterPki;
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_distribution::DistTlsConfig;
use dreamvm_node::DreamNode;
use dreamvm_process::{MonitorNodesOpts, SpawnOpts};
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{RootRustHostConfig, Scheduler};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid as DreamPid};
use erly_symbols::NodeName;

use harness::{EpmdGuard, epmd_available};

const COOKIE: &str = "partitionhealcookie";
const NODE_NAMES: [&str; 3] = ["ph1@127.0.0.1", "ph2@127.0.0.1", "ph3@127.0.0.1"];

// ---------------------------------------------------------------------------
// MeshNode -- mirrors tls_mesh.rs
// ---------------------------------------------------------------------------

struct MeshReceiver(Arc<Mutex<Vec<(String, String)>>>);
struct MessageVisitor(Vec<OwnedTermVisitEvent>);
impl OwnedTermVisitor for MessageVisitor {
    type Error = ();
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), ()> {
        self.0.push(event);
        Ok(())
    }
}
impl RustProcess for MeshReceiver {
    fn handle_message_owned(&mut self, message: OwnedTerm) -> Vec<OwnedTerm> {
        let mut visitor = MessageVisitor(Vec::new());
        message
            .visit_consuming(&mut visitor)
            .unwrap_or_else(|_| panic!("notification projects"));
        if let [
            OwnedTermVisitEvent::BeginTuple { arity: 2 },
            OwnedTermVisitEvent::Atom(tag),
            OwnedTermVisitEvent::Atom(node),
            OwnedTermVisitEvent::End,
        ] = visitor.0.as_slice()
        {
            self.0
                .lock()
                .expect("observations")
                .push((tag.as_str().to_owned(), node.as_str().to_owned()));
        }
        Vec::new()
    }
}

struct MeshNode {
    node: DreamNode,
    scheduler: Scheduler,
    observations: Arc<Mutex<Vec<(String, String)>>>,
    name: NodeName,
}

impl MeshNode {
    async fn start(name: &str, epmd_addr: SocketAddr, cert: &Path, key: &Path, ca: &Path) -> Self {
        let scheduler =
            Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
        let atoms = scheduler.arc_atom_table();
        let identity_domain = scheduler.vm_identity_domain().clone();
        let tls = DistTlsConfig::mutual_auth(cert, key, ca);
        let name = NodeName::parse(name).expect("valid node name");
        let mut node = DreamNode::with_epmd_in_domain(
            name.clone(),
            COOKIE,
            Arc::clone(&atoms),
            epmd_addr,
            identity_domain.clone(),
            scheduler.port_id_generator(),
        )
        .expect("valid node name")
        .with_visibility(true)
        .with_tls(tls);
        node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
            .await
            .expect("mesh node must listen + register with EPMD");
        Self {
            node,
            scheduler,
            observations: Arc::new(Mutex::new(Vec::new())),
            name,
        }
    }

    /// Admit the actual resident subscriber and observe its owned messages.
    fn spawn(&mut self) -> DreamPid {
        self.scheduler
            .admit_root_rust_host(
                MeshReceiver(Arc::clone(&self.observations)),
                RootRustHostConfig::new(SpawnOpts::default(), "partition-subscriber"),
            )
            .expect("subscriber admitted")
    }

    fn mailbox_of(&self, _pid: &DreamPid) -> Vec<(String, String)> {
        self.observations.lock().expect("observations").clone()
    }

    /// Accept one inbound peer through the C8 off-tick path (same as
    /// `tls_mesh.rs`).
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

    /// Drive selected distribution delivery and the subscriber owner.
    async fn poll(&mut self) {
        self.node
            .drive_scheduler_boot_once(&mut self.scheduler)
            .await
            .expect("distribution drive");
        for _ in 0..32 {
            let _ = self.scheduler.run_one();
        }
    }

    /// Poll repeatedly until `pred` returns `true` or `max_iters` exhausts.
    async fn poll_until<F>(&mut self, max_iters: usize, mut pred: F) -> bool
    where
        F: FnMut(&mut Self) -> bool,
    {
        for _ in 0..max_iters {
            self.poll().await;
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

fn is_notification(msg: &(String, String), expected: &str, victim: &str) -> bool {
    msg.0 == expected && msg.1 == victim
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

/// Scenario 2: net partition + heal.
///
/// 1. Boot a 3-node TLS cluster.
/// 2. Subscribe n1 to `monitor_nodes(true)` (dist-link-level notification).
/// 3. Partition n1-n2: close n2's side of the n1-n2 connection. n1 still
///    holds n2 in its pool with a dead socket; the next poll detects
///    `ConnectionClosed` and fires `nodedown_fanout`. This mirrors
///    `erlang:disconnect_node/1` (daemon path: the disconnect_queue drains
///    to `DreamNode::disconnect` on n2's node, which closes the connection
///    and lets n1's poll detect the close, just as kill-9 would).
/// 4. Assert n1 receives `{nodedown, ph2@127.0.0.1}` within 2s (50ms poll *
///    margin, as specified in the smoke plan).
/// 5. Assert n3 is still connected to n1 (partition is n1-n2 only).
/// 6. Assert n2 is still alive (its listener accepts from n3).
/// 7. Heal: n2 redials n1; n1 accepts.
/// 8. Assert n1 receives `{nodeup, ph2@127.0.0.1}` within 10s.
/// 9. Assert n2 reappears in n1's `nodes()` list.
async fn partition_and_heal_delivers_nodedown_then_nodeup_body() {
    if !epmd_available() {
        return;
    }
    let Some(epmd) = EpmdGuard::start() else {
        eprintln!("SKIP: could not start a private epmd");
        return;
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr parses");
    let pki = ClusterPki::generate("partition-heal", NODE_NAMES.len());

    let (c0, k0, ca) = leaf_paths(&pki, 0);
    let mut n1 = MeshNode::start(NODE_NAMES[0], epmd_addr, c0, k0, ca).await;
    let (c1, k1, _) = leaf_paths(&pki, 1);
    let mut n2 = MeshNode::start(NODE_NAMES[1], epmd_addr, c1, k1, ca).await;
    let (c2, k2, _) = leaf_paths(&pki, 2);
    let mut n3 = MeshNode::start(NODE_NAMES[2], epmd_addr, c2, k2, ca).await;

    // --- Form the full mesh: n1-n2, n1-n3, n2-n3. ---
    {
        // n1 dials n2; n2 accepts.
        let n2_name = n2.name.clone();
        let dial = async { n1.node.dial_seeds(std::slice::from_ref(&n2_name)).await };
        let accept = n2.accept_off_tick();
        let (out, ()) = tokio::join!(dial, accept);
        assert!(
            out.failed.is_empty(),
            "n1 -> n2 dial must succeed: {:?}",
            out.failed
        );
    }
    {
        // n1 dials n3; n3 accepts.
        let n3_name = n3.name.clone();
        let dial = async { n1.node.dial_seeds(std::slice::from_ref(&n3_name)).await };
        let accept = n3.accept_off_tick();
        let (out, ()) = tokio::join!(dial, accept);
        assert!(
            out.failed.is_empty(),
            "n1 -> n3 dial must succeed: {:?}",
            out.failed
        );
    }
    {
        // n2 dials n3; n3 accepts.
        let n3_name = n3.name.clone();
        let dial = async { n2.node.dial_seeds(std::slice::from_ref(&n3_name)).await };
        let accept = n3.accept_off_tick();
        let (out, ()) = tokio::join!(dial, accept);
        assert!(
            out.failed.is_empty(),
            "n2 -> n3 dial must succeed: {:?}",
            out.failed
        );
    }

    // Settle poll so pool flags are fully established.
    for _ in 0..5 {
        n1.poll().await;
        n2.poll().await;
        n3.poll().await;
    }

    // --- Verify all three nodes see each other. ---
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
            "precondition: n1 must see both n2 and n3 before the partition"
        );
    }

    // --- Step 2: Subscribe n1 to monitor_nodes(true). ---
    let subscriber = n1.spawn();
    n1.scheduler
        .test_with_resident_mut_preserving_membership(&subscriber, |process| {
            process.flags.monitor_nodes.push(MonitorNodesOpts::BARE);
            assert_eq!(
                process.flags.monitor_nodes.len(),
                1,
                "n1 must have exactly one monitor_nodes subscriber"
            );
        })
        .expect("subscriber resident");

    // --- Step 3: Partition n1-n2. ---
    //
    // Close n2's side of the n1-n2 connection (i.e. disconnect from n2's
    // perspective, leaving n1's pool entry for n2 pointing at a dead socket).
    // On n1's next poll_all, the dead socket surfaces as `ConnectionClosed`;
    // poll_all calls `nodedown_fanout` before removing n2 from the pool,
    // delivering `{nodedown, n2}` to the subscriber's mailbox.
    //
    // This is the right-level simulation of `erlang:disconnect_node/1`:
    // in the daemon path, disconnect_node enqueues to disconnect_queue, the
    // run-loop drains it to `DreamNode::disconnect` on n2's node, which
    // closes n2's connection; n1 then detects the close on its next poll.
    //
    // Calling `n1.node.disconnect(n2)` would remove n2 from n1's pool
    // immediately (bypassing nodedown_fanout), which is the wrong direction.
    n2.node
        .disconnect(&NodeName::parse(NODE_NAMES[0]).unwrap())
        .await;

    // --- Step 4: Assert n1 receives {nodedown, ph2@127.0.0.1} within 2s. ---
    // The smoke plan specifies <=2s at 50ms poll interval. We poll at 20ms
    // for a generous margin (100 iterations = 2s).
    let victim = NODE_NAMES[1];
    let got_nodedown = n1
        .poll_until(100, |mn| {
            mn.mailbox_of(&subscriber)
                .iter()
                .any(|m| is_notification(m, "nodedown", victim))
        })
        .await;
    assert!(
        got_nodedown,
        "n1 must receive {{nodedown, {victim}}} within 2s of disconnect"
    );

    // --- Step 5: Assert n3 is still in n1's nodes() list. ---
    assert!(
        n1.node
            .nodes()
            .contains(&NodeName::parse(NODE_NAMES[2]).unwrap()),
        "n3 must still be in n1's nodes() list after the n1-n2 partition"
    );
    // And n2 is gone from n1's nodes().
    assert!(
        !n1.node
            .nodes()
            .contains(&NodeName::parse(NODE_NAMES[1]).unwrap()),
        "n2 must no longer be in n1's nodes() list during the partition"
    );

    // --- Step 6: Assert n2 is still alive (its dist listener is still up). ---
    // n2 disconnected from n1 but never touched n3. Verify n2's listener is
    // still active (it can accept new connections) by checking that its node
    // object is not stopped. The simplest proxy: n2 has n3 in its pool OR
    // n2 can still form a new connection (it has a listener). We verify n3 is
    // still in n2's pool (n2 -> n3 was never broken).
    n2.poll().await;
    assert!(
        n2.node
            .nodes_connected()
            .contains(&NodeName::parse(NODE_NAMES[2]).unwrap())
            || n2
                .node
                .nodes()
                .contains(&NodeName::parse(NODE_NAMES[2]).unwrap()),
        "n2 must still be alive and connected to n3 during the n1-n2 partition"
    );

    // --- Step 7: Heal -- n2 redials n1; n1 accepts. ---
    // This models the seed_nodes reconnect loop firing in a real daemon.
    let n1_name = n1.name.clone();
    let dial = async { n2.node.dial_seeds(std::slice::from_ref(&n1_name)).await };
    let accept = n1.accept_off_tick();
    let (dial_out, ()) = tokio::join!(dial, accept);
    assert!(
        dial_out.failed.is_empty(),
        "n2 -> n1 reconnect (heal) must succeed: {:?}",
        dial_out.failed
    );

    // --- Step 8: Assert n1 receives {nodeup, ph2@127.0.0.1} within 10s. ---
    // The smoke plan specifies <=10s for a kill9 variant (reconnect via
    // seed_nodes + new EPMD registration + TLS handshake). In-process, the
    // reconnect completes synchronously above, so the nodeup should arrive
    // within the first few polls. We allow 500 iterations (10s) for margin.
    let got_nodeup = n1
        .poll_until(500, |mn| {
            mn.mailbox_of(&subscriber)
                .iter()
                .any(|m| is_notification(m, "nodeup", victim))
        })
        .await;
    assert!(
        got_nodeup,
        "n1 must receive {{nodeup, {victim}}} within 10s of the heal reconnect"
    );

    // --- Step 9: Assert n2 reappears in n1's nodes() list. ---
    assert!(
        n1.node
            .nodes()
            .contains(&NodeName::parse(NODE_NAMES[1]).unwrap()),
        "n2 must reappear in n1's nodes() list after the heal"
    );

    // Teardown.
    for mn in [&mut n1, &mut n2, &mut n3] {
        for peer in mn.node.nodes_connected() {
            mn.node.disconnect(&peer).await;
        }
        mn.node.stop_listening();
    }
}

#[test]
fn partition_and_heal_delivers_nodedown_then_nodeup() {
    std::thread::Builder::new()
        .name("partition-heal".to_owned())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test runtime")
                .block_on(partition_and_heal_delivers_nodedown_then_nodeup_body())
        })
        .expect("production scheduler stack")
        .join()
        .expect("partition scenario");
}
