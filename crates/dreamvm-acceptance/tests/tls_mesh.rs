//! In-process 3-node TLS-dist MESH oracle (v0.5 C8/C9 -- the G1 mesh upgrade).
//!
//! G1a proved cluster formation + crash handling at the *EPMD-registration*
//! level (the spawned daemons register, and a `kill -9`'d node drops out of
//! EPMD). That is registration-level evidence; it does not prove the daemons
//! actually DIALED each other and formed a dist mesh, nor that a dropped peer
//! fires `{nodedown, Node}` at the dist-link (net_kernel) level rather than just
//! disappearing from EPMD.
//!
//! These tests upgrade the assertion to the MESH level, in-process, because the
//! spawned daemons expose no control-plane RPC to read their pool from outside.
//! They stand up REAL [`DreamNode`]s -- mutual-TLS dist, visible, each
//! registered with a private EPMD -- and connect them using the SAME primitives
//! the daemon drives: `dial_seeds` for the outbound side, and the C8 off-tick
//! path (`detach_acceptor` -> spawned `InboundAcceptor::accept` ->
//! `reattach_acceptor` + `register_inbound_peer`) for the inbound TLS handshake
//! -- NOT the older C3 `accept_one`, so the C8 seam has real default-test
//! coverage here.
//!
//! `three_node_tls_mesh_forms_converges_and_nodedowns` asserts:
//!
//! 1. **`nodes/0` converges over the wire.** Each node's `nodes()` (the visible
//!    set) lists the OTHER TWO, established over real loopback mutual-TLS dist
//!    handshakes -- the actual peer pool, not an EPMD listing.
//! 2. **A broadcast crosses nodes.** A REG_SEND fanned out from m1 reaches a
//!    process registered on m2 and m3, over the TLS links.
//! 3. **Dist-link nodedown.** Dropping m2's links makes the survivors deliver
//!    `{nodedown, m2@...}` to a `monitor_nodes` subscriber -- the net_kernel
//!    nodedown (C4), distinct from the EPMD-level drop G1a observed.
//!
//! `simultaneous_connect_converges_to_one_link_no_spurious_nodedown` covers the
//! seeded-mesh boot race: two nodes dialing each other AT THE SAME INSTANT
//! converge to exactly ONE connection each, with NO spurious `{nodedown}`, via
//! the OTP `MyNode > Node` tiebreak (`DreamNode::fold_peer`).
//!
//! Everything here is real: real TLS sockets, real EPMD, real dist handshakes,
//! real `DreamNode` routing. No mocking (ADR 0008 spirit). Self-skips when
//! `epmd` is not runnable (headless-CI convention).
//!
//! Run (single-threaded -- they bind dist sockets + a private EPMD):
//!   cargo test -p dreamvm-acceptance --test tls_mesh -- --test-threads=1
//!
//! # OTP reference
//!
//! `lib/kernel/src/net_kernel.erl`: `nodes/0` enumerates the `connections`
//! table (the dist mesh, not EPMD); `monitor_nodes` subscribers get `{nodedown,
//! Node}` when a dist connection drops (`erts_do_net_exits`); the
//! simultaneous-connect tiebreak is the `accept_pending` handler's `MyNode >
//! Node` arbitration + `dist_util:mark_pending`.

mod harness;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_acceptance::pki::ClusterPki;
use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::{DistTlsConfig, apply_events_to_table};
use dreamvm_node::DreamNode;
use dreamvm_process::{ProcessTable, RegName, SpawnOpts};
use dreamvm_resources::{DistInbox, DistInboxReceiver, DistInboxSender};
use dreamvm_term::{Pid as DreamPid, ReprView, Term};
use erly_symbols::{NodeName, Pid as ErlPid};

use harness::{EpmdGuard, epmd_available};

const COOKIE: &str = "c9meshcookie";
const NODE_NAMES: [&str; 3] = ["m1@127.0.0.1", "m2@127.0.0.1", "m3@127.0.0.1"];

/// One mesh member: a real `DreamNode` + its `ProcessTable` + the shared atom
/// table (kept so the test can intern registered names).
struct MeshNode {
    node: DreamNode,
    proc_table: ProcessTable,
    atoms: Arc<AtomTable>,
    name: NodeName,
    // Chunk-3b: inbox for poll_all -> apply_events_to_table pattern.
    dist_tx: DistInboxSender,
    dist_rx: DistInboxReceiver,
}

impl MeshNode {
    /// Build a visible, mutual-TLS `DreamNode` registered with the private EPMD,
    /// and bind its dist listener.
    async fn start(name: &str, epmd_addr: SocketAddr, cert: &Path, key: &Path, ca: &Path) -> Self {
        let atoms = Arc::new(AtomTable::default());
        let proc_table = ProcessTable::new(Arc::clone(&atoms));
        let identity_domain = proc_table.identity_domain().clone();
        let tls = DistTlsConfig::mutual_auth(cert, key, ca);
        let name = NodeName::parse(name).expect("valid node name");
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
        node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
            .await
            .expect("mesh node must listen + register with EPMD");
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

    /// Spawn a process and register it under `name`, returning its pid.
    fn spawn_registered(&mut self, name: &str) -> DreamPid {
        let pid = self.proc_table.spawn(SpawnOpts::default());
        let idx = self.atoms.intern(name).expect("intern reg name");
        self.proc_table
            .register_name(idx, pid.clone())
            .expect("register name");
        pid
    }

    /// The mailbox terms of the process registered under `name` (empty if the
    /// name is unregistered or the process is gone).
    fn mailbox_of(&self, name: &str) -> Vec<Term> {
        let Some(idx) = self.atoms.intern(name).ok() else {
            return Vec::new();
        };
        match self.proc_table.whereis_name(&idx) {
            Some(RegName::Pid(pid)) => self
                .proc_table
                .get(&pid)
                .map(|p| p.inbox.peek_all())
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    /// Accept ONE inbound peer through the real C8 off-tick path -- the exact
    /// sequence `daemon_cmd::run_until_signal` drives: detach the acceptor onto
    /// an owned task, run the full TLS handshake to completion there (off any
    /// tick budget), then reattach + fold the peer in with the
    /// simultaneous-connect tiebreak. Exercises the C8 seam under the default
    /// test sweep (the old `accept_one` C3 path did not).
    async fn accept_off_tick(&mut self) {
        let Some(acceptor) = self.node.detach_acceptor() else {
            return;
        };
        // Spawn it, exactly like the daemon (the handshake runs on its own task).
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
}

/// The triple of PEM paths for node `idx`.
fn leaf_paths(pki: &ClusterPki, idx: usize) -> (&Path, &Path, &Path) {
    (
        &pki.node_dist[idx].cert_pem,
        &pki.node_dist[idx].key_pem,
        &pki.ca_pem,
    )
}

/// Establish one mesh link: `dialer` dials `target` (the C9 `dial_seeds`
/// outbound side) while `target` accepts through the real C8 off-tick path,
/// concurrently. The two `&mut MeshNode`s are disjoint, so `join!` drives both
/// sides of the one handshake at once -- the dial would otherwise hang waiting
/// for the acceptor.
async fn link(dialer: &mut MeshNode, target: &mut MeshNode) {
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
        dial_out.failed
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn three_node_tls_mesh_forms_converges_and_nodedowns() {
    if !epmd_available() {
        return;
    }
    let Some(epmd) = EpmdGuard::start() else {
        eprintln!("SKIP: could not start a private epmd");
        return;
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr parses");

    let pki = ClusterPki::generate("mesh", NODE_NAMES.len());

    // --- Stand up the three real TLS mesh nodes. ---
    let mut nodes = Vec::with_capacity(3);
    for (idx, name) in NODE_NAMES.iter().enumerate() {
        let (cert, key, ca) = leaf_paths(&pki, idx);
        nodes.push(MeshNode::start(name, epmd_addr, cert, key, ca).await);
    }

    // Register a "mesh_rx" process on each node as the cross-node REG_SEND
    // target (the broadcast oracle) and the monitor_nodes subscriber (nodedown).
    let rx_pids: Vec<DreamPid> = nodes
        .iter_mut()
        .map(|mn| mn.spawn_registered("mesh_rx"))
        .collect();

    // --- Form the full mesh: the three pairs (0-1, 0-2, 1-2), each a real TLS
    //     dist handshake (dial raced with accept). ---
    for (i, j) in [(0usize, 1usize), (0, 2), (1, 2)] {
        let (lo, hi) = nodes.split_at_mut(j);
        link(&mut lo[i], &mut hi[0]).await;
    }

    // A settle poll so every node's pool/flags are fully established.
    //
    // REGRESSION GUARD (G1b TLS-mesh convergence): each `poll_all` over a quiet
    // TLS peer must return PROMPTLY (a short read window), not block for a full
    // net-tick interval (~15s). Before the `DistTransport::poll_with_timeout`
    // TLS bound, a quiet TLS peer pinned every poll for a tick, so these three
    // settle polls alone took ~45s and the whole mesh test ran ~75s. Bound the
    // settle phase well under one tick interval to fail loudly if that
    // pathological per-poll stall ever returns.
    let settle = std::time::Instant::now();
    for mn in &mut nodes {
        let _ = mn.node.poll_all(&mn.dist_tx).await;
        apply_events_to_table(mn.dist_rx.drain(), &mut mn.proc_table, &mn.atoms);
    }
    assert!(
        settle.elapsed() < Duration::from_secs(5),
        "settle polls over a quiet TLS mesh must not block a net-tick interval \
         (took {:?}); a regression in DistTransport::poll_with_timeout's TLS bound",
        settle.elapsed()
    );

    // 1. nodes/0 converges over the wire: each node sees the OTHER TWO, visible.
    for mn in &nodes {
        let mut visible = mn.node.nodes();
        visible.sort();
        let mut expected: Vec<NodeName> = NODE_NAMES
            .iter()
            .map(|name| NodeName::parse(name).unwrap())
            .filter(|name| name != &mn.name)
            .collect();
        expected.sort();
        assert_eq!(
            visible, expected,
            "node {} nodes/0 must list the other two over the TLS mesh",
            mn.name
        );
    }

    // 2. A broadcast from m1 reaches mesh_rx on m2 and m3 over the TLS links.
    {
        let (head, tail) = nodes.split_at_mut(1);
        let m1 = &mut head[0];
        let from = dreamvm_term::Pid::external(ErlPid::new(
            NODE_NAMES[0].parse().unwrap(),
            1,
            0,
            m1.node.node_creation(),
        ));
        let msg = Term::tuple(vec![
            Term::atom_indexed(m1.atoms.intern("ping").unwrap()),
            Term::int(42),
        ]);
        let msg = dreamvm_term::OffHeapTerm::detach(&msg);
        let sent = m1
            .node
            .broadcast("mesh_rx", &msg, &from)
            .await
            .expect("broadcast must fan out to both peers");
        assert_eq!(sent, 2, "broadcast must reach both peers");

        // Drive the receivers so the inbound REG_SEND routes into the mailbox.
        for mn in tail.iter_mut() {
            let mut got = false;
            for _ in 0..100 {
                let _ = mn.node.poll_all(&mn.dist_tx).await;
                apply_events_to_table(mn.dist_rx.drain(), &mut mn.proc_table, &mn.atoms);
                if !mn.mailbox_of("mesh_rx").is_empty() {
                    got = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                got,
                "node {} mesh_rx must receive the cross-node broadcast",
                mn.name
            );
        }
    }

    // 3. Dist-link nodedown: subscribe the survivors, drop m2, assert the
    //    survivors deliver {nodedown, m2@...} at the dist-link level.
    let victim = NODE_NAMES[1].to_string();
    let rx0 = rx_pids[0].clone();
    let rx2 = rx_pids[2].clone();
    {
        let n = &mut nodes[0];
        n.node.monitor_nodes(&rx0, false, false, &mut n.proc_table);
    }
    {
        let n = &mut nodes[2];
        n.node.monitor_nodes(&rx2, false, false, &mut n.proc_table);
    }

    // Drop m2: tear down its links + listener. The survivors observe the dist
    // connection close on their next poll (the same path a kill -9 triggers).
    for peer in nodes[1].node.nodes_connected() {
        nodes[1].node.disconnect(&peer).await;
    }
    nodes[1].node.stop_listening();

    for survivor_idx in [0usize, 2usize] {
        let mut saw_nodedown = false;
        for _ in 0..200 {
            let mn = &mut nodes[survivor_idx];
            let _ = mn.node.poll_all(&mn.dist_tx).await;
            apply_events_to_table(mn.dist_rx.drain(), &mut mn.proc_table, &mn.atoms);
            if mn
                .mailbox_of("mesh_rx")
                .iter()
                .any(|m| is_nodedown(m.view(), &victim))
            {
                saw_nodedown = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            saw_nodedown,
            "survivor {} must observe {{nodedown, {victim}}} at the dist-link level",
            NODE_NAMES[survivor_idx]
        );
    }

    // Teardown.
    for mn in &mut nodes {
        for peer in mn.node.nodes_connected() {
            mn.node.disconnect(&peer).await;
        }
        mn.node.stop_listening();
    }
}

/// Simultaneous connect: two nodes dial each other AND accept at the same
/// instant (the seeded-mesh boot race). The OTP `MyNode > Node` tiebreak must
/// converge them to EXACTLY ONE connection each, with NO spurious `{nodedown}`.
///
/// Routed through the real C8 off-tick path on both sides: each node detaches
/// its acceptor onto a spawned task (so its `dial_seeds` can run concurrently),
/// the two dials race the two accepts, then each node reattaches + folds its
/// accepted peer in via `register_inbound_peer` (which applies the tiebreak in
/// `fold_peer`). Both ends keep the greater-named node's outbound = the
/// lesser-named node's inbound, so the loser link is the one *both* discard --
/// its close is never seen on a survivor, so no nodedown fires.
#[tokio::test(flavor = "multi_thread")]
async fn simultaneous_connect_converges_to_one_link_no_spurious_nodedown() {
    if !epmd_available() {
        return;
    }
    let Some(epmd) = EpmdGuard::start() else {
        eprintln!("SKIP: could not start a private epmd");
        return;
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr parses");
    let pki = ClusterPki::generate("simul", NODE_NAMES.len());

    let (c0, k0, ca) = leaf_paths(&pki, 0);
    let mut n1 = MeshNode::start(NODE_NAMES[0], epmd_addr, c0, k0, ca).await;
    let (c1, k1, _) = leaf_paths(&pki, 1);
    let mut n2 = MeshNode::start(NODE_NAMES[1], epmd_addr, c1, k1, ca).await;

    // Subscribe each node's mesh_rx to node-down events so a spurious nodedown
    // during the connect race would land in a mailbox we can inspect.
    let rx1 = n1.spawn_registered("mesh_rx");
    let rx2 = n2.spawn_registered("mesh_rx");
    n1.node
        .monitor_nodes(&rx1, false, false, &mut n1.proc_table);
    n2.node
        .monitor_nodes(&rx2, false, false, &mut n2.proc_table);

    // Detach both acceptors onto spawned tasks so each node's dial can run
    // concurrently with its own accept (the daemon's exact shape).
    let acc1 = n1.node.detach_acceptor().expect("n1 listening");
    let acc2 = n2.node.detach_acceptor().expect("n2 listening");
    let accept1 = tokio::spawn(acc1.accept());
    let accept2 = tokio::spawn(acc2.accept());

    // Both nodes dial each other AT THE SAME TIME (the boot race).
    let seed2 = vec![NodeName::parse(NODE_NAMES[1]).unwrap()];
    let seed1 = vec![NodeName::parse(NODE_NAMES[0]).unwrap()];
    let dial1 = n1.node.dial_seeds(&seed2);
    let dial2 = n2.node.dial_seeds(&seed1);
    let (out1, out2) = tokio::join!(dial1, dial2);
    assert!(out1.failed.is_empty(), "n1 dial failed: {:?}", out1.failed);
    assert!(out2.failed.is_empty(), "n2 dial failed: {:?}", out2.failed);

    // Reattach + fold the accepted peers in (the tiebreak fires here).
    let (a1, r1) = accept1.await.expect("accept1 joins");
    n1.node
        .reattach_acceptor(a1)
        .expect("acceptor returns to n1");
    if let Ok((peer, conn)) = r1 {
        n1.node.register_inbound_peer(peer, conn).await.unwrap();
    }
    let (a2, r2) = accept2.await.expect("accept2 joins");
    n2.node
        .reattach_acceptor(a2)
        .expect("acceptor returns to n2");
    if let Ok((peer, conn)) = r2 {
        n2.node.register_inbound_peer(peer, conn).await.unwrap();
    }

    // Each node converged to EXACTLY ONE connection to the other.
    assert_eq!(
        n1.node.nodes_connected(),
        vec![NodeName::parse(NODE_NAMES[1]).unwrap()],
        "n1 must hold exactly one connection (to n2) after the simultaneous connect"
    );
    assert_eq!(
        n2.node.nodes_connected(),
        vec![NodeName::parse(NODE_NAMES[0]).unwrap()],
        "n2 must hold exactly one connection (to n1) after the simultaneous connect"
    );

    // Both ends agree on the surviving direction: NODE_NAMES[1] (n2) > [0] (n1),
    // so the greater node n2 keeps its OUTBOUND and n1 keeps its INBOUND.
    assert_eq!(
        n2.node
            .peer_direction(&NodeName::parse(NODE_NAMES[0]).unwrap()),
        Some(dreamvm_node::PeerDirection::Outbound),
        "greater-named n2 keeps its outbound"
    );
    assert_eq!(
        n1.node
            .peer_direction(&NodeName::parse(NODE_NAMES[1]).unwrap()),
        Some(dreamvm_node::PeerDirection::Inbound),
        "lesser-named n1 keeps the inbound n2 dialed"
    );

    // Drain both nodes for a while: the discarded loser link's close must NOT
    // surface as a {nodedown} on either survivor. Poll generously so a stray
    // close would have time to be observed if the tiebreak were wrong.
    for _ in 0..50 {
        let _ = n1.node.poll_all(&n1.dist_tx).await;
        apply_events_to_table(n1.dist_rx.drain(), &mut n1.proc_table, &n1.atoms);
        let _ = n2.node.poll_all(&n2.dist_tx).await;
        apply_events_to_table(n2.dist_rx.drain(), &mut n2.proc_table, &n2.atoms);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for (mn, who) in [(&n1, NODE_NAMES[0]), (&n2, NODE_NAMES[1])] {
        let down = mn.mailbox_of("mesh_rx").iter().any(|m| {
            matches!(m.view(), ReprView::Tuple(e) if !e.is_empty()
                && matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "nodedown"))
        });
        assert!(
            !down,
            "node {who} must NOT see a spurious nodedown after a simultaneous connect"
        );
    }
    // And the surviving link is alive: each still lists the other.
    assert_eq!(n1.node.connection_count(), 1);
    assert_eq!(n2.node.connection_count(), 1);

    for mn in [&mut n1, &mut n2] {
        for peer in mn.node.nodes_connected() {
            mn.node.disconnect(&peer).await;
        }
        mn.node.stop_listening();
    }
}

/// Whether `msg` (a mailbox term head) is a `{nodedown, Node}` for `victim`.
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
