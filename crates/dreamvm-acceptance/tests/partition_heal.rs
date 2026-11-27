//! Network partition, `nodedown` / `nodeup` observation, and heal convergence
//! over a 3-node mutual-TLS [`LocalCluster`].

mod harness;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_acceptance::pki::ClusterPki;
use dreamvm_cluster::{
    CoreMonitorNodesOpts, EpmdStrategy, LocalCluster, LocalClusterConfig, LocalClusterNodeConfig,
    NodeTlsConfig, NodeVisibility,
};
use dreamvm_core_actor::kernel::{PidSlotDirectory, fold_signal_into_actor};
use dreamvm_core_actor::{Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, LocalTimerWheel};
use dreamvm_core_heap::origin_alloc::OriginAlloc;
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use erly_symbols::NodeName;

use harness::{EpmdGuard, epmd_available};

const COOKIE: &str = "partition_heal_tls_cookie";
const NAMES: [&str; 3] = ["ph1@127.0.0.1", "ph2@127.0.0.1", "ph3@127.0.0.1"];

struct NoopBody;

impl AsyncActorBody for NoopBody {
    fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        AsyncPoll::Yield
    }
}

async fn recv_node_event(
    atoms: &AtomTable,
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
    timeout: Duration,
) -> (String, String) {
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
            return actor
                .exec
                .heap
                .with_turn_read(msg, |read, w| {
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
                    (
                        atoms.resolve(tag).expect("tag atom"),
                        atoms.resolve(peer).expect("peer atom"),
                    )
                })
                .unwrap();
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for node event"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn partition_and_heal_restores_mutual_tls_full_mesh() {
    if !epmd_available() {
        return;
    }
    let epmd = match EpmdGuard::start() {
        Some(g) => g,
        None => return,
    };
    let epmd_addr: SocketAddr = epmd.address().parse().expect("epmd addr");
    let pki = ClusterPki::generate("partition-heal-3node", 3);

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

    assert!(
        cluster
            .node(&n1)
            .unwrap()
            .monitor_nodes(obs_pid, true, CoreMonitorNodesOpts::bare())
    );

    // Partition `{n1}` from `{n2, n3}`; n2 and n3 stay connected to each other.
    cluster
        .partition(std::slice::from_ref(&n1), &[n2.clone(), n3.clone()])
        .await
        .expect("partition n1 from {n2, n3}");
    assert!(
        cluster
            .node(&n1)
            .unwrap()
            .nodes(NodeVisibility::Visible)
            .is_empty()
    );
    assert_eq!(
        cluster.node(&n2).unwrap().nodes(NodeVisibility::Visible),
        vec![n3.clone()]
    );

    let mut downs = vec![
        recv_node_event(
            &atoms_1,
            &mut obs_actor,
            &dir_1,
            &mut wheel_1,
            Duration::from_secs(3),
        )
        .await,
        recv_node_event(
            &atoms_1,
            &mut obs_actor,
            &dir_1,
            &mut wheel_1,
            Duration::from_secs(3),
        )
        .await,
    ];
    downs.sort();
    assert_eq!(
        downs,
        vec![
            ("nodedown".to_owned(), NAMES[1].to_owned()),
            ("nodedown".to_owned(), NAMES[2].to_owned()),
        ]
    );

    // Heal the partition and assert `{nodeup, ...}` + full 3-node mesh restoration.
    cluster.heal().await.expect("heal partition");
    let mut ups = vec![
        recv_node_event(
            &atoms_1,
            &mut obs_actor,
            &dir_1,
            &mut wheel_1,
            Duration::from_secs(3),
        )
        .await,
        recv_node_event(
            &atoms_1,
            &mut obs_actor,
            &dir_1,
            &mut wheel_1,
            Duration::from_secs(3),
        )
        .await,
    ];
    ups.sort();
    assert_eq!(
        ups,
        vec![
            ("nodeup".to_owned(), NAMES[1].to_owned()),
            ("nodeup".to_owned(), NAMES[2].to_owned()),
        ]
    );

    for member in [&n1, &n2, &n3] {
        assert_eq!(
            cluster
                .node(member)
                .unwrap()
                .nodes(NodeVisibility::Visible)
                .len(),
            2
        );
    }

    cluster.stop().await;
}
