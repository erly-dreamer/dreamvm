//! In-process 3-node TLS-dist MESH oracle (v0.5 C8/C9 -- the G1 mesh upgrade).
//!
//! G1a proved cluster formation + crash handling at the *EPMD-registration*
//! level (the spawned daemons register, and a `kill -9`'d node drops out of
//! EPMD). That is registration-level evidence; it does not prove the daemons
//! actually DIALED each other and formed a dist mesh, nor that a dropped peer
//! fires `{nodedown, Node}` at the dist-link (net_kernel) level rather than just
//! disappearing from EPMD.
//!
//! This test upgrades the assertion to the MESH level, in-process, because the
//! spawned daemons expose no control-plane RPC to read their pool from outside.
//! It stands up three REAL [`DreamNode`]s -- mutual-TLS dist, visible, each
//! registered with a private EPMD -- and connects them into a full mesh using
//! the real dist primitives: a dialer's `connect` (the initiator side
//! `dial_seeds` drives in the daemon) raced against the target's `accept_one`
//! (the inbound TLS handshake the daemon runs off-tick). It then asserts:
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
//! Everything here is real: real TLS sockets, real EPMD, real dist handshakes,
//! real `DreamNode` routing. No mocking (ADR 0008 spirit). Self-skips when
//! `epmd` is not runnable (headless-CI convention).
//!
//! Run (single-threaded -- it binds dist sockets + a private EPMD):
//!   cargo test -p dreamvm-acceptance --test tls_mesh -- --test-threads=1
//!
//! # OTP reference
//!
//! `lib/kernel/src/net_kernel.erl`: `nodes/0` enumerates the `connections`
//! table (the dist mesh, not EPMD); `monitor_nodes` subscribers get `{nodedown,
//! Node}` when a dist connection drops (`erts_do_net_exits`).

mod harness;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_acceptance::pki::ClusterPki;
use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::DistTlsConfig;
use dreamvm_node::DreamNode;
use dreamvm_process::{ProcessTable, RegName, SpawnOpts};
use dreamvm_term::{Repr, Term};
use erly_symbols::Pid as ErlPid;

use harness::{EpmdGuard, epmd_available};

const COOKIE: &str = "c9meshcookie";
const NODE_NAMES: [&str; 3] = ["m1@127.0.0.1", "m2@127.0.0.1", "m3@127.0.0.1"];

/// One mesh member: a real `DreamNode` + its `ProcessTable` + the shared atom
/// table (kept so the test can intern registered names).
struct MeshNode {
    node: DreamNode,
    proc_table: ProcessTable,
    atoms: Arc<AtomTable>,
    name: String,
}

impl MeshNode {
    /// Build a visible, mutual-TLS `DreamNode` registered with the private EPMD,
    /// and bind its dist listener.
    async fn start(name: &str, epmd_addr: SocketAddr, cert: &Path, key: &Path, ca: &Path) -> Self {
        let atoms = Arc::new(AtomTable::default());
        let proc_table = ProcessTable::new(Arc::clone(&atoms));
        let tls = DistTlsConfig::mutual_auth(cert, key, ca);
        let mut node = DreamNode::with_epmd(name, COOKIE, Arc::clone(&atoms), epmd_addr)
            .expect("valid node name")
            .with_visibility(true)
            .with_tls(tls);
        node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
            .await
            .expect("mesh node must listen + register with EPMD");
        Self {
            node,
            proc_table,
            atoms,
            name: name.to_string(),
        }
    }

    /// Spawn a process and register it under `name`, returning its pid.
    fn spawn_registered(&mut self, name: &str) -> ErlPid {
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
                .map(|p| p.mailbox.peek_all())
                .unwrap_or_default(),
            _ => Vec::new(),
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

/// Establish one mesh link: `dialer` dials `target` (the C9 outbound side)
/// while `target` accepts (the C8 inbound TLS handshake), concurrently. The two
/// `&mut MeshNode`s are disjoint, so `join!` drives both sides of the one
/// handshake at once -- the dial would otherwise hang waiting for the acceptor.
async fn link(dialer: &mut MeshNode, target: &mut MeshNode) {
    let target_name = target.name.clone();
    let dial = async {
        dialer
            .node
            .dial_seeds(std::slice::from_ref(&target_name), &mut dialer.proc_table)
            .await
    };
    let accept = async { target.node.accept_one().await };
    let (dial_out, accepted) = tokio::join!(dial, accept);
    assert!(
        dial_out.failed.is_empty(),
        "{} -> {} dial must succeed over TLS: {:?}",
        dialer.name,
        target_name,
        dial_out.failed
    );
    accepted.expect("target must accept the inbound TLS handshake");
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
    let rx_pids: Vec<ErlPid> = nodes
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
    for mn in &mut nodes {
        let _ = mn.node.poll_all(&mut mn.proc_table).await;
    }

    // 1. nodes/0 converges over the wire: each node sees the OTHER TWO, visible.
    for mn in &nodes {
        let mut visible = mn.node.nodes();
        visible.sort();
        let mut expected: Vec<String> = NODE_NAMES
            .iter()
            .filter(|n| **n != mn.name)
            .map(|n| n.to_string())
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
        let from = dreamvm_term::Pid::new(ErlPid::new(
            NODE_NAMES[0].parse().unwrap(),
            1,
            0,
            m1.node.node_creation(),
        ));
        let msg = Term(Repr::Tuple(vec![
            Term(Repr::Atom(m1.atoms.intern("ping").unwrap())),
            Term(Repr::Int(42)),
        ]));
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
                let _ = mn.node.poll_all(&mut mn.proc_table).await;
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
    nodes[0]
        .node
        .monitor_nodes(&rx_pids[0].clone(), false, false);
    nodes[2]
        .node
        .monitor_nodes(&rx_pids[2].clone(), false, false);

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
            let _ = mn.node.poll_all(&mut mn.proc_table).await;
            if mn
                .mailbox_of("mesh_rx")
                .iter()
                .any(|m| is_nodedown(&m.0, &victim))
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

/// Whether `msg` (a mailbox term head) is a `{nodedown, Node}` for `victim`.
fn is_nodedown(msg: &Repr, victim: &str) -> bool {
    let Repr::Tuple(elems) = msg else {
        return false;
    };
    if elems.len() != 2 {
        return false;
    }
    let Repr::Atom(tag) = &elems[0].0 else {
        return false;
    };
    let Repr::Atom(node) = &elems[1].0 else {
        return false;
    };
    tag.atom().as_str() == "nodedown" && node.atom().as_str() == victim
}
