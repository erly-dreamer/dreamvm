//! Mutual-TLS 3-node full-mesh convergence, cross-node delivery, and `nodedown`
//! notification over [`LocalCluster`] and [`CoreDreamNode`].

mod harness;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_acceptance::pki::ClusterPki;
use dreamvm_cluster::{
    CoreMonitorNodesOpts, EpmdStrategy, LocalCluster, LocalClusterConfig, LocalClusterNodeConfig,
    NodeTlsConfig, NodeVisibility,
};
use dreamvm_core_actor::kernel::{DetachedTerm, PidSlotDirectory, fold_signal_into_actor};
use dreamvm_core_actor::{Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, LocalTimerWheel};
use dreamvm_core_heap::origin_alloc::OriginAlloc;
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
use erly_symbols::NodeName;

use harness::{EpmdGuard, epmd_available};

const COOKIE: &str = "tls_mesh_acceptance_cookie";
const NAMES: [&str; 3] = ["n1@127.0.0.1", "n2@127.0.0.1", "n3@127.0.0.1"];

struct NoopBody;

impl AsyncActorBody for NoopBody {
    fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        AsyncPoll::Yield
    }
}

async fn recv_msg(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
    timeout: Duration,
) -> RawWord {
    let deadline = Instant::now() + timeout;
    let (sched, _, slot_idx) = actor.hot.pid.as_pid().expect("local pid");
    loop {
        let slot = dir.shards[sched as usize].slot_arc(slot_idx).unwrap();
        let mut drained = Vec::new_in(OriginAlloc::new());
        slot.drain_into(&mut drained);
        for sig in drained {
            let _ = fold_signal_into_actor(actor, sig, dir, wheel);
        }
        let mut mh = actor.hot.msg_head;
        let mut sc = actor.hot.save_cursor;
        if let Some(msg) = actor.exec.mailbox.pop_front(&mut mh, &mut sc) {
            actor.hot.msg_head = mh;
            actor.hot.save_cursor = sc;
            return msg;
        }
        assert!(Instant::now() < deadline, "timed out waiting for message");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn three_node_tls_mesh_forms_converges_and_nodedowns() {
    if !epmd_available() {
        return;
    }
    let epmd = match EpmdGuard::start() {
        Some(g) => g,
        None => return,
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr");
    let pki = ClusterPki::generate("tls-mesh-3node", 3);

    let atoms_1 = Arc::new(AtomTable::with_bootstrap());
    let nodes_1 = Arc::new(NodeIdentityTable::new());
    let dir_1 = PidSlotDirectory::new(
        2,
        atoms_1.intern("kill"),
        atoms_1.intern("killed"),
        atoms_1.intern("noproc"),
    );
    let (_, obs_pid, _) = dir_1.reserve_pid_on(0);
    let mut obs_actor = Actor::new_rust_async(obs_pid, Box::new(NoopBody), 2048, 512);
    let mut wheel_1 = LocalTimerWheel::new(1);
    assert!(dir_1.register_name(atoms_1.intern("sink"), obs_pid));

    let n1 = NodeName::parse(NAMES[0]).unwrap();
    let n2 = NodeName::parse(NAMES[1]).unwrap();
    let n3 = NodeName::parse(NAMES[2]).unwrap();

    let mut cluster = LocalCluster::start(
        LocalClusterConfig::new(COOKIE)
            .epmd(EpmdStrategy::External, epmd_addr)
            .node_with(
                n1.clone(),
                LocalClusterNodeConfig::new()
                    .tls(NodeTlsConfig::mutual_auth(
                        &pki.node_dist[0].cert_pem,
                        &pki.node_dist[0].key_pem,
                        &pki.ca_pem,
                    ))
                    .tables(Arc::clone(&atoms_1), nodes_1, Arc::clone(&dir_1)),
            )
            .node_with(
                n2.clone(),
                LocalClusterNodeConfig::new().tls(NodeTlsConfig::mutual_auth(
                    &pki.node_dist[1].cert_pem,
                    &pki.node_dist[1].key_pem,
                    &pki.ca_pem,
                )),
            )
            .node_with(
                n3.clone(),
                LocalClusterNodeConfig::new().tls(NodeTlsConfig::mutual_auth(
                    &pki.node_dist[2].cert_pem,
                    &pki.node_dist[2].key_pem,
                    &pki.ca_pem,
                )),
            ),
    )
    .await
    .expect("start 3-node mutual-TLS cluster");

    for member in [&n1, &n2, &n3] {
        assert_eq!(
            cluster
                .node(member)
                .unwrap()
                .nodes(NodeVisibility::Visible)
                .len(),
            2,
            "member {member:?} must see both TLS peers"
        );
    }

    assert!(
        cluster
            .node(&n1)
            .unwrap()
            .monitor_nodes(obs_pid, true, CoreMonitorNodesOpts::bare())
    );

    // Cross-node send over mutual-TLS from n2 -> {sink, n1}.
    let node_2 = cluster.node(&n2).unwrap();
    let sink_atom_2 = node_2.atoms().intern("sink");
    let ping_atom_2 = node_2.atoms().intern("mesh_ping");
    node_2
        .reg_send_detached(
            &n1,
            RawWord::local_pid(0, 1, 1),
            sink_atom_2,
            DetachedTerm::immediate(RawWord::atom(ping_atom_2)),
            None,
        )
        .expect("reg_send over mutual-TLS");

    let got_ping = recv_msg(&mut obs_actor, &dir_1, &mut wheel_1, Duration::from_secs(3)).await;
    assert_eq!(
        atoms_1.resolve(got_ping.as_atom().unwrap()).as_deref(),
        Some("mesh_ping")
    );

    // Kill n3 and assert n1 receives `{nodedown, 'n3@127.0.0.1'}` and converges to `[n2]`.
    cluster.kill(&n3).await.expect("kill n3");
    let down = recv_msg(&mut obs_actor, &dir_1, &mut wheel_1, Duration::from_secs(3)).await;
    obs_actor
        .exec
        .heap
        .with_turn_read(down, |read, w| {
            assert_eq!(read.tuple_arity(w), Some(2));
            let tag = read
                .tuple_element_1based(w, 1)
                .unwrap()
                .raw()
                .as_atom()
                .unwrap();
            let peer = read
                .tuple_element_1based(w, 2)
                .unwrap()
                .raw()
                .as_atom()
                .unwrap();
            assert_eq!(atoms_1.resolve(tag).as_deref(), Some("nodedown"));
            assert_eq!(atoms_1.resolve(peer).as_deref(), Some(NAMES[2]));
        })
        .unwrap();

    assert_eq!(
        cluster.node(&n1).unwrap().nodes(NodeVisibility::Visible),
        vec![n2.clone()]
    );

    cluster.stop().await;
}
