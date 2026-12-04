//! Integration tests for [`LocalCluster`] over [`CoreDreamNode`]: full-mesh
//! convergence, member `kill`/`restart` under a stable `NodeName`, network
//! `sever`/`partition`/`heal`, and inbound message fault injection
//! (`drop_messages`, `duplicate_messages`, `reorder_messages`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_cluster::{
    EpmdOwnership, LocalCluster, LocalClusterConfig, LocalClusterMemberError,
    LocalClusterNodeConfig, LocalClusterStartError, NodeVisibility,
};
use dreamvm_core_actor::kernel::{DetachedTerm, PidSlotDirectory, fold_signal_into_actor};
use dreamvm_core_actor::{Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, LocalTimerWheel};
use dreamvm_core_heap::origin_alloc::OriginAlloc;
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
use erly_symbols::NodeName;

const COOKIE: &str = "local_cluster_core_cookie";

struct NoopBody;

impl AsyncActorBody for NoopBody {
    fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        AsyncPoll::Yield
    }
}

fn nn(name: &str) -> NodeName {
    NodeName::parse(name).expect("valid node name")
}

fn pack_local_pid_id_serial(pid: RawWord) -> u64 {
    let (sched, gen_val, local_id) = pid.as_pid().expect("local pid");
    let serial = ((u32::from(sched) & 0x3FF) << 14) | (u32::from(gen_val) & 0x3FFF);
    (u64::from(serial) << 32) | u64::from(local_id)
}

async fn recv_small_ints(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
    expected_count: usize,
    timeout: Duration,
) -> Vec<i64> {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::with_capacity(expected_count);
    let (sched, _, slot_idx) = actor.hot.pid.as_pid().expect("local pid");
    while out.len() < expected_count && Instant::now() < deadline {
        let slot = dir.shards[sched as usize].slot_arc(slot_idx).unwrap();
        let mut drained = Vec::new_in(OriginAlloc::new());
        slot.drain_into(&mut drained);
        for sig in drained {
            let _ = fold_signal_into_actor(actor, sig, dir, wheel);
        }
        let mut mh = actor.hot.msg_head;
        let mut sc = actor.hot.save_cursor;
        while let Some(msg) = actor.exec.mailbox.pop_front(&mut mh, &mut sc) {
            out.push(msg.as_small().expect("small int message"));
        }
        actor.hot.msg_head = mh;
        actor.hot.save_cursor = sc;
        if out.len() < expected_count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    out
}

#[test]
fn validation_rejects_empty_and_duplicate_members() {
    assert!(matches!(
        LocalCluster::start_blocking(LocalClusterConfig::new(COOKIE)),
        Err(LocalClusterStartError::NoMembers)
    ));

    let dup = nn("dup@127.0.0.1");
    assert!(matches!(
        LocalCluster::start_blocking(
            LocalClusterConfig::new(COOKIE)
                .node(dup.clone())
                .node(dup.clone())
        ),
        Err(LocalClusterStartError::DuplicateNode { node }) if node == dup
    ));
}

#[tokio::test]
async fn three_member_mesh_kill_restart_partition_and_heal() {
    let a = nn("lc_a@127.0.0.1");
    let b = nn("lc_b@127.0.0.1");
    let c = nn("lc_c@127.0.0.1");

    let mut cluster = LocalCluster::start(
        LocalClusterConfig::new(COOKIE)
            .node(a.clone())
            .node(b.clone())
            .node(c.clone()),
    )
    .await
    .expect("start 3-node cluster");

    assert_eq!(cluster.epmd_ownership(), EpmdOwnership::Embedded);
    #[cfg(target_os = "linux")]
    assert!(
        tokio::net::TcpListener::bind((
            std::net::Ipv4Addr::new(127, 0, 0, 2),
            cluster.epmd_address().port()
        ))
        .await
        .is_ok()
    );
    assert_eq!(cluster.member_names().len(), 3);

    assert_eq!(
        cluster
            .node(&a)
            .unwrap()
            .nodes(NodeVisibility::Visible)
            .len(),
        2
    );
    assert_eq!(
        cluster
            .node(&b)
            .unwrap()
            .nodes(NodeVisibility::Visible)
            .len(),
        2
    );
    assert_eq!(
        cluster
            .node(&c)
            .unwrap()
            .nodes(NodeVisibility::Visible)
            .len(),
        2
    );

    assert!(matches!(
        cluster.restart(&b).await,
        Err(LocalClusterMemberError::AlreadyRunning { node }) if node == b
    ));

    let unknown = nn("missing@127.0.0.1");
    assert!(matches!(
        cluster.partition(std::slice::from_ref(&a), &[b.clone(), unknown.clone()]).await,
        Err(LocalClusterMemberError::UnknownMember { node }) if node == unknown
    ));
    assert!(cluster.severed_links().is_empty());
    assert!(cluster.node(&a).unwrap().is_connected(&b));

    cluster.kill(&b).await.expect("kill b");
    assert!(!cluster.is_member_running(&b));
    assert!(matches!(
        cluster.kill(&b).await,
        Err(LocalClusterMemberError::AlreadyDown { node }) if node == b
    ));

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if !cluster.node(&a).unwrap().is_connected(&b)
            && !cluster.node(&c).unwrap().is_connected(&b)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!cluster.node(&a).unwrap().is_connected(&b));

    cluster.restart(&b).await.expect("restart b");
    assert!(cluster.is_member_running(&b));
    assert!(cluster.node(&a).unwrap().is_connected(&b));
    assert!(cluster.node(&c).unwrap().is_connected(&b));

    cluster
        .partition(std::slice::from_ref(&a), &[b.clone(), c.clone()])
        .await
        .expect("partition a from b,c");
    assert_eq!(cluster.severed_links().len(), 2);
    assert!(cluster.node(&b).unwrap().is_connected(&c));

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if !cluster.node(&a).unwrap().is_connected(&b)
            && !cluster.node(&a).unwrap().is_connected(&c)
            && !cluster.node(&b).unwrap().is_connected(&a)
            && !cluster.node(&c).unwrap().is_connected(&a)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!cluster.node(&a).unwrap().is_connected(&b));
    assert!(!cluster.node(&a).unwrap().is_connected(&c));
    assert!(!cluster.node(&b).unwrap().is_connected(&a));
    assert!(!cluster.node(&c).unwrap().is_connected(&a));

    cluster.heal().await.expect("heal partition");
    assert!(cluster.severed_links().is_empty());
    assert!(cluster.node(&a).unwrap().is_connected(&b));
    assert!(cluster.node(&a).unwrap().is_connected(&c));

    cluster.stop().await;
}

#[tokio::test]
async fn link_fault_drop_duplicate_and_reorder_over_live_tcp() {
    let a = nn("fault_a@127.0.0.1");
    let b = nn("fault_b@127.0.0.1");

    let atoms_b = Arc::new(AtomTable::with_bootstrap());
    let nodes_b = Arc::new(NodeIdentityTable::new());
    let dir_b = PidSlotDirectory::new(
        2,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );
    let (_, recv_pid, _) = dir_b.reserve_pid_on(0);
    let mut recv_actor = Actor::new_rust_async(recv_pid, Box::new(NoopBody), 2048, 512);
    let mut wheel_b = LocalTimerWheel::new(1);

    let cluster = LocalCluster::start(LocalClusterConfig::new(COOKIE).node(a.clone()).node_with(
        b.clone(),
        LocalClusterNodeConfig::new().tables(atoms_b, nodes_b, Arc::clone(&dir_b)),
    ))
    .await
    .expect("start 2-node fault cluster");

    let node_a = cluster.node(&a).expect("node a");
    let peer_b_on_a = node_a.peer_handle(&b).expect("peer b handle").peer_slot();
    let target_id_serial = pack_local_pid_id_serial(recv_pid);

    // 1. Drop first 2 messages, deliver 3rd (`30`).
    cluster.drop_messages(&a, &b, 2).await.expect("drop 2");
    for v in [10_i64, 20, 30] {
        node_a
            .send_detached_to_pid(
                &b,
                peer_b_on_a,
                target_id_serial,
                DetachedTerm::Immediate(RawWord::small(v)),
                None,
            )
            .expect("send");
    }
    let got_drop = recv_small_ints(
        &mut recv_actor,
        &dir_b,
        &mut wheel_b,
        1,
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(got_drop, vec![30]);

    // 2. Duplicate next 1 message (`40` -> `[40, 40]`), followed by `50`.
    cluster
        .duplicate_messages(&a, &b, 1)
        .await
        .expect("duplicate 1");
    for v in [40_i64, 50] {
        node_a
            .send_detached_to_pid(
                &b,
                peer_b_on_a,
                target_id_serial,
                DetachedTerm::Immediate(RawWord::small(v)),
                None,
            )
            .expect("send");
    }
    let got_dup = recv_small_ints(
        &mut recv_actor,
        &dir_b,
        &mut wheel_b,
        3,
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(got_dup, vec![40, 40, 50]);

    // 3. Reorder window of 3 (`[1, 2, 3]` -> `[3, 2, 1]`).
    cluster
        .reorder_messages(&a, &b, 3)
        .await
        .expect("reorder 3");
    for v in [1_i64, 2, 3] {
        node_a
            .send_detached_to_pid(
                &b,
                peer_b_on_a,
                target_id_serial,
                DetachedTerm::Immediate(RawWord::small(v)),
                None,
            )
            .expect("send");
    }
    let got_reord = recv_small_ints(
        &mut recv_actor,
        &dir_b,
        &mut wheel_b,
        3,
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(got_reord, vec![3, 2, 1]);

    cluster.clear_link_fault(&a, &b).await.expect("clear fault");
    // Restoration: with no fault installed, the next message is delivered
    // as-is and in order.
    node_a
        .send_detached_to_pid(
            &b,
            peer_b_on_a,
            target_id_serial,
            DetachedTerm::Immediate(RawWord::small(7)),
            None,
        )
        .expect("send after clear");
    let got_clear = recv_small_ints(
        &mut recv_actor,
        &dir_b,
        &mut wheel_b,
        1,
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(got_clear, vec![7]);

    cluster.stop().await;
}
