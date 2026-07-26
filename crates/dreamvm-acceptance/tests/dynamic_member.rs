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
use std::sync::Arc;
use std::time::Duration;

use dreamvm_acceptance::pki::ClusterPki;
use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::{DistTlsConfig, apply_events_to_table};
use dreamvm_host_runtime::{PgHostHandle, SupervisedPgHost};
use dreamvm_node::DreamNode;
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_resources::{DistInbox, DistInboxReceiver, DistInboxSender};
use dreamvm_rust_process::{RustProcessHost, spawn_rust_process};
use dreamvm_term::ReprView;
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

/// A local-pid shaped for `node` that the pg host will treat as a local member
/// (pid.node() == host node name, creation 1 matches the host node config).
fn local_member(node: &str, id: u32) -> ErlPid {
    ErlPid::new(erl_atom(node), id, 0, 1)
}

// ---------------------------------------------------------------------------
// MeshPgNode -- TLS DreamNode + pg scope
// ---------------------------------------------------------------------------

/// One TLS-dist mesh node with a pg scope attached.
///
/// Mirrors `partition_heal.rs`'s `MeshNode` shape, extended with a pg host.
/// The host is driven by `host_drive.drive(&mut proc_table)` each pump cycle
/// (the same `RustProcessHost` drive the pg_cross_node_convergence test uses).
struct MeshPgNode {
    node: DreamNode,
    proc_table: ProcessTable,
    atoms: Arc<AtomTable>,
    name: NodeName,
    dist_tx: DistInboxSender,
    dist_rx: DistInboxReceiver,
    host_drive: RustProcessHost<SupervisedPgHost>,
    pg: PgHostHandle,
}

impl MeshPgNode {
    /// Build a TLS-dist mesh node + pg scope (sync portion only).
    ///
    /// Constructs the `DreamNode`, process table, and pg host handle. Does NOT
    /// bind the dist listener (that is async -- call `listen_and_register`
    /// from within a `block_on` context afterward).
    ///
    /// `PgHostHandle::spawn` calls `block_on` internally and MUST be called
    /// from outside any async context. This two-phase init pattern mirrors
    /// `pg_cross_node_convergence.rs`'s `build_pg_node`.
    fn build(
        node_name: &str,
        epmd_addr: SocketAddr,
        cert: &Path,
        key: &Path,
        ca: &Path,
        runtime: &tokio::runtime::Handle,
    ) -> Self {
        let atoms = Arc::new(AtomTable::default());
        let mut proc_table = ProcessTable::new(Arc::clone(&atoms));

        // Spawn the pg host task (block_on-safe outside async).
        let scope_atom = erl_atom(SCOPE);
        let (pg, _events, outbound) =
            PgHostHandle::spawn(node_name, COOKIE, scope_atom.clone(), runtime.clone())
                .expect("pg host task spawns");
        pg.enable_peer_broadcast().expect("enable_peer_broadcast");

        // Supervised host process: registered under the scope name so inbound
        // REG_SENDs from peers route to it via `apply_events_to_table`.
        let supervised = SupervisedPgHost::new(pg.clone());
        let (host_pid, host_drive) =
            spawn_rust_process(supervised, SpawnOpts::default(), &mut proc_table)
                .expect("test process capacity");
        let scope_idx = atoms.intern(SCOPE).expect("intern scope name");
        proc_table
            .register_name(scope_idx, host_pid)
            .expect("register scope name");

        // Build the TLS-dist DreamNode, attach the pg host.
        let tls = DistTlsConfig::mutual_auth(cert, key, ca);
        let name = NodeName::parse(node_name).expect("valid node name");
        let mut node = DreamNode::with_epmd(name.clone(), COOKIE, Arc::clone(&atoms), epmd_addr)
            .expect("valid node name")
            .with_visibility(true)
            .with_tls(tls);
        node.attach_pg_host(pg.clone(), outbound);

        let (dist_tx, dist_rx) = DistInbox::new();

        Self {
            node,
            proc_table,
            atoms,
            name,
            dist_tx,
            dist_rx,
            host_drive,
            pg,
        }
    }

    /// Bind the dist listener and register with EPMD (async -- must be called
    /// from within a `block_on` / `async` context). Phase 2 of init.
    async fn listen_and_register(&mut self) {
        self.node
            .listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
            .await
            .expect("mesh node must listen + register with EPMD");
    }

    /// Spawn a bare process (for monitor_nodes subscriber).
    fn spawn(&mut self) -> ErlPid {
        self.proc_table.spawn(SpawnOpts::default())
    }

    /// Peek at the mailbox of a pid.
    fn mailbox_of(&self, pid: &ErlPid) -> Vec<dreamvm_term::Term> {
        self.proc_table
            .get(pid)
            .map(|p| p.inbox.peek_all())
            .unwrap_or_default()
    }

    /// One drive cycle: poll wire + route events + drive the pg host process.
    async fn pump(&mut self) {
        let _ = self.node.poll_all(&self.dist_tx).await;
        apply_events_to_table(self.dist_rx.drain(), &mut self.proc_table, &self.atoms);
        self.host_drive.drive(&mut self.proc_table);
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
        self.pg
            .get_members(EtfTerm::Atom(erl_atom(GROUP)))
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

/// Whether `msg` is a `{nodeup, victim}` tuple.
fn is_nodeup(msg: ReprView, victim: &str) -> bool {
    let ReprView::Tuple(elems) = msg else {
        return false;
    };
    if elems.len() != 2 {
        return false;
    }
    let ReprView::Atom(tag) = elems[0].view() else {
        return false;
    };
    let ReprView::Atom(node) = elems[1].view() else {
        return false;
    };
    tag.atom().as_str() == "nodeup" && node.atom().as_str() == victim
}

/// Whether `msg` is a `{nodedown, victim}` tuple.
fn is_nodedown(msg: ReprView, victim: &str) -> bool {
    let ReprView::Tuple(elems) = msg else {
        return false;
    };
    if elems.len() != 2 {
        return false;
    }
    let ReprView::Atom(tag) = elems[0].view() else {
        return false;
    };
    let ReprView::Atom(node) = elems[1].view() else {
        return false;
    };
    tag.atom().as_str() == "nodedown" && node.atom().as_str() == victim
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

    // One tokio runtime for the whole test: PgHostHandle::spawn calls block_on
    // internally, which requires being called from OUTSIDE an async context.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime builds");

    // 4 certs: n1, n2, n3, n4 all share the same CA.
    let pki = ClusterPki::generate("dynamic-member", NODE_NAMES.len());

    // --- Step 1: Boot a 3-node cluster. ---
    // Build the sync portion (PgHostHandle::spawn uses block_on internally
    // and MUST run outside any async context -- same constraint as
    // pg_cross_node_convergence.rs). The async listen/register step follows
    // inside block_on once the pg host tasks are all spawned.
    let (c0, k0, ca) = leaf_paths(&pki, 0);
    let mut n1 = MeshPgNode::build(NODE_NAMES[0], epmd_addr, c0, k0, ca, rt.handle());
    let (c1, k1, _) = leaf_paths(&pki, 1);
    let mut n2 = MeshPgNode::build(NODE_NAMES[1], epmd_addr, c1, k1, ca, rt.handle());
    let (c2, k2, _) = leaf_paths(&pki, 2);
    let mut n3 = MeshPgNode::build(NODE_NAMES[2], epmd_addr, c2, k2, ca, rt.handle());

    // Bind listeners + EPMD registration (async phase of init).
    rt.block_on(async {
        n1.listen_and_register().await;
        n2.listen_and_register().await;
        n3.listen_and_register().await;
    });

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
        // process table routes establish fully before adding n4.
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
    n1.node
        .monitor_nodes(&subscriber, false, false, &mut n1.proc_table);
    assert_eq!(
        n1.node.count_monitor_nodes_subscribers(&n1.proc_table),
        1,
        "n1 must have exactly one monitor_nodes subscriber"
    );

    // --- Step 3: n1 joins a pg member BEFORE n4 connects. ---
    // This exercises the sync-on-connect (local_data reply to n4's discover):
    // n4 must see this member after the cluster forms.
    let n1_member = local_member(NODE_NAMES[0], 101);
    n1.pg
        .join(EtfTerm::Atom(erl_atom(GROUP)), vec![n1_member.clone()])
        .expect("n1 joins its pg member");

    // Pump n1 briefly so the join is registered in the host task state.
    rt.block_on(async {
        for _ in 0..5 {
            n1.pump().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });

    // --- Step 4: Boot n4 with its own pg scope + member. ---
    // Build is sync (PgHostHandle::spawn must run outside async context);
    // listen_and_register is async (runs inside block_on).
    let (c3, k3, _) = leaf_paths(&pki, 3);
    let mut n4 = MeshPgNode::build(NODE_NAMES[3], epmd_addr, c3, k3, ca, rt.handle());
    rt.block_on(async { n4.listen_and_register().await });

    let n4_member = local_member(NODE_NAMES[3], 401);
    n4.pg
        .join(EtfTerm::Atom(erl_atom(GROUP)), vec![n4_member.clone()])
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
                .iter()
                .any(|m| is_nodeup(m.view(), n4_name))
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
    // Pattern mirrors pg_cross_node_convergence.rs: each iteration is a
    // separate block_on call so `members()` (which calls PgHostHandle::recv
    // -> block_on internally) runs OUTSIDE any async context.
    let mut pg_n4_sees_n1 = false;
    for _ in 0..100 {
        rt.block_on(async {
            n1.pump().await;
            n4.pump().await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        });
        if n4.members().contains(&n1_member) {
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
        if n1.members().contains(&n4_member) {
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
                .iter()
                .any(|m| is_nodedown(m.view(), n4_name))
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
        if !n1.members().contains(&n4_member) {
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
        n1.members().contains(&n1_member),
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
