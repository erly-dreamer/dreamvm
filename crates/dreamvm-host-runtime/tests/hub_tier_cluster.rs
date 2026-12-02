//! Multi-node `TopologyPolicy::HubTier` (`Core` full-mesh + `Worker` edge spokes)
//! verification across both `LocalCluster` (`CoreDreamNode`) and `VmCluster` (real BEAM VMs).

#![cfg(feature = "cluster")]
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::Duration;

use dreamvm_cluster::core_dist::CoreMonitorTarget;
use dreamvm_cluster::{
    HubRole, LocalCluster, LocalClusterConfig, LocalClusterNodeConfig, NodeVisibility,
    TopologyPolicy,
};
use dreamvm_core_actor::kernel::{
    DetachedTerm, PidSlotDirectory, SignalEnvelope, SignalFoldResult, fold_signal_into_actor,
};
use dreamvm_core_actor::{Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, LocalTimerWheel};
use dreamvm_core_heap::origin_alloc::OriginAlloc;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
#[cfg(feature = "beam-core")]
use dreamvm_host_runtime::embedded_node::{VmCluster, VmClusterConfig};
#[cfg(feature = "beam-core")]
use dreamvm_host_runtime::{
    Delivery, NodeDest, ProcessExit, ProcessSpec, ShutdownOutcome, VmConfig,
};
#[cfg(feature = "beam-core")]
use dreamvm_nif::Bytes;
#[cfg(feature = "beam-core")]
use dreamvm_nif::core_codec::OwnedTerm;
#[cfg(feature = "beam-core")]
use erly_symbols::Atom;
use erly_symbols::NodeName;

#[cfg(feature = "beam-core")]
mod support;

const TIMEOUT: Duration = Duration::from_secs(10);

fn node_name(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name")
}

struct IdleBody;
impl AsyncActorBody for IdleBody {
    fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        AsyncPoll::Yield
    }
}

fn drain_mailbox_words(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
) -> Vec<RawWord> {
    let Some((sched, _, slot_idx)) = actor.hot.pid.as_pid() else {
        return Vec::new();
    };
    let slot = dir.shards[sched as usize].slot_arc(slot_idx).unwrap();
    let mut sigs: Vec<SignalEnvelope, OriginAlloc<_>> = Vec::new_in(OriginAlloc::new());
    slot.drain_into(&mut sigs);
    for sig in sigs {
        let _: SignalFoldResult = fold_signal_into_actor(actor, sig, dir, wheel);
    }
    let mut mh = actor.hot.msg_head;
    let mut sc = actor.hot.save_cursor;
    let mut out = Vec::new();
    while let Some(w) = actor.exec.mailbox.pop_front(&mut mh, &mut sc) {
        out.push(w);
    }
    actor.hot.msg_head = mh;
    actor.hot.save_cursor = sc;
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_cluster_hub_tier_bounds_worker_sockets_relays_2hop_fifo_and_fires_noconnection() {
    let c1 = node_name("hub_c1@127.0.0.1");
    let c2 = node_name("hub_c2@127.0.0.1");
    let w1 = node_name("hub_w1@127.0.0.1");
    let w2 = node_name("hub_w2@127.0.0.1");
    let w3 = node_name("hub_w3@127.0.0.1");
    let w4 = node_name("hub_w4@127.0.0.1");

    let make_tables = || {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let nodes = Arc::new(NodeIdentityTable::new());
        let dir = PidSlotDirectory::new(
            2,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        (atoms, nodes, dir)
    };
    let (atoms_w1, nodes_w1, dir_w1) = make_tables();
    let (atoms_w4, nodes_w4, dir_w4) = make_tables();

    let mut cluster = LocalCluster::start(
        LocalClusterConfig::new("hub-tier-local-cookie")
            .hub_tier([c1.clone(), c2.clone()], 2)
            .node(c1.clone())
            .node(c2.clone())
            .node_with(
                w1.clone(),
                LocalClusterNodeConfig::new().tables(
                    Arc::clone(&atoms_w1),
                    Arc::clone(&nodes_w1),
                    Arc::clone(&dir_w1),
                ),
            )
            .node(w2.clone())
            .node(w3.clone())
            .node_with(
                w4.clone(),
                LocalClusterNodeConfig::new().tables(
                    Arc::clone(&atoms_w4),
                    Arc::clone(&nodes_w4),
                    Arc::clone(&dir_w4),
                ),
            ),
    )
    .await
    .expect("start 6-node hub_tier cluster");

    // 1. Verify O(N) socket bound: each Worker has ONLY 2 sockets (`[c1, c2]`, 0 Worker-to-Worker!),
    //    while `cluster_members()` on every node reports all 6 cluster nodes!
    let mut all_six = vec![
        c1.clone(),
        c2.clone(),
        w1.clone(),
        w2.clone(),
        w3.clone(),
        w4.clone(),
    ];
    all_six.sort();

    for worker in [&w1, &w2, &w3, &w4] {
        let node = cluster.node(worker).expect("worker running");
        assert!(matches!(
            node.topology(),
            TopologyPolicy::HubTier {
                role: HubRole::Worker,
                worker_fanout_k: 2,
                ..
            }
        ));
        let mut direct = node.nodes(NodeVisibility::Connected);
        direct.sort();
        assert_eq!(
            direct,
            vec![c1.clone(), c2.clone()],
            "Worker {worker} must connect ONLY to Core nodes (0 Worker-to-Worker sockets)"
        );
        assert_eq!(node.cluster_members(), all_six);
    }

    // 2. Verify 2-hop `Worker 1 -> Core -> Worker 4` causal FIFO across 100 sequential messages
    //    PLUS a 128 KiB multi-fragment binary!
    let (_, pid_w1, _) = dir_w1.reserve_pid_on(0);
    let mut actor_w1 = Actor::new_rust_async(pid_w1, Box::new(IdleBody), 512, 256);
    let mut wheel_w1 = LocalTimerWheel::new(1);

    let (_, pid_w4, _) = dir_w4.reserve_pid_on(0);
    let mut actor_w4 = Actor::new_rust_async(pid_w4, Box::new(IdleBody), 2048, 512);
    let mut wheel_w4 = LocalTimerWheel::new(1);
    let sink_w4_atom = atoms_w4.intern("w4_sink");
    assert!(dir_w4.register_name(sink_w4_atom, pid_w4));

    let node_w1 = cluster.node_arc(&w1).unwrap();
    let target_name_on_w1 = atoms_w1.intern("w4_sink");

    for seq in 0..100i64 {
        node_w1
            .reg_send_detached(
                &w4,
                pid_w1,
                target_name_on_w1,
                DetachedTerm::immediate(RawWord::small(seq)),
                None,
            )
            .expect("2-hop reg_send small seq");
    }
    let mut owner_big = RegionOwner::with_capacity(1024, 256);
    let big_payload: Vec<u8> = (0..(128 * 1024)).map(|i| (i % 251) as u8).collect();
    let big_bin_w = owner_big.try_alloc_refc_bin(&big_payload).unwrap();
    let big_det = DetachedTerm::from_owner(&mut owner_big, big_bin_w);
    node_w1
        .reg_send_detached(&w4, pid_w1, target_name_on_w1, big_det, None)
        .expect("2-hop reg_send 128 KiB fragmented binary");

    let deadline = tokio::time::Instant::now() + TIMEOUT;
    let mut received = Vec::new();
    while received.len() < 101 {
        received.extend(drain_mailbox_words(&mut actor_w4, &dir_w4, &mut wheel_w4));
        if received.len() < 101 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for 101 2-hop messages on w4 (got {})",
                received.len()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    for (expected, &word) in (0..100i64).zip(received.iter().take(100)) {
        assert_eq!(
            word.as_small(),
            Some(expected),
            "2-hop Worker -> Core -> Worker must preserve strict per-(sender_pid, dst) causal FIFO"
        );
    }
    let last_word = received[100];
    actor_w4
        .exec
        .heap
        .with_turn_read(last_word, |read, bw| {
            let tail = read.space_slice(bw.raw().0);
            let idx = bw.raw().ptr_index();
            let blen = RawWord::header_payload(tail[idx].0);
            let bid = tail[idx + 1].0 as u32;
            assert_eq!(read.bins().get_slice(bid, blen).unwrap(), &big_payload[..]);
        })
        .unwrap();

    // Still 0 Worker-to-Worker sockets after 101 routed messages!
    assert_eq!(node_w1.connection_count(), 2);

    // 3. Arm a remote monitor from `w1` -> `{w4_sink, w4}` across the 2-hop relay, then kill `w4`
    //    and verify `{'DOWN', Ref, process, {w4_sink, w4}, noconnection}` + membership convergence!
    let mon_ref = 777_001u64;
    node_w1
        .monitor_p(
            &w4,
            pid_w1,
            CoreMonitorTarget::RegisteredName {
                name_atom: target_name_on_w1,
            },
            mon_ref,
            None,
        )
        .expect("2-hop monitor_p");

    cluster.kill(&w4).await.expect("kill w4");

    let mut down_msgs = Vec::new();
    let down_deadline = tokio::time::Instant::now() + TIMEOUT;
    while down_msgs.is_empty() || node_w1.cluster_members().contains(&w4) {
        down_msgs.extend(drain_mailbox_words(&mut actor_w1, &dir_w1, &mut wheel_w1));
        if down_msgs.is_empty() || node_w1.cluster_members().contains(&w4) {
            assert!(
                tokio::time::Instant::now() < down_deadline,
                "timed out waiting for routed noconnection DOWN and w4 membership eviction"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    actor_w1
        .exec
        .heap
        .with_turn_read(down_msgs[0], |read, bw| {
            assert_eq!(read.tuple_arity(bw), Some(5));
            let reason_w = read.tuple_element_1based(bw, 5).unwrap().raw();
            assert_eq!(
                atoms_w1.resolve(reason_w.as_atom().unwrap()).as_deref(),
                Some("noconnection")
            );
        })
        .unwrap();

    let mut surviving_five = vec![c1, c2, w1, w2, w3];
    surviving_five.sort();
    assert_eq!(node_w1.cluster_members(), surviving_five);

    cluster.stop().await;
}

// The members run a `.beam` probe and evaluate Erlang, which needs the BEAM runtime.
#[cfg(feature = "beam-core")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vm_cluster_hub_tier_beam_nodes_vs_dreamvm_cluster_members_and_2hop_send() {
    let c1 = node_name("vmhub_c1@127.0.0.1");
    let c2 = node_name("vmhub_c2@127.0.0.1");
    let w1 = node_name("vmhub_w1@127.0.0.1");
    let w2 = node_name("vmhub_w2@127.0.0.1");
    let w3 = node_name("vmhub_w3@127.0.0.1");

    // `worker_fanout_k = 1` forces each Worker to maintain ONLY 1 Core socket, exercising
    // both 2-hop (`W -> C -> W`) and inter-Core (`W -> C1 -> C2 -> W`) relays!
    let probe_bytes =
        dreamvm_test_support::fixtures::fixture_bytes("dist_closure_spawn_probe").to_vec();
    let otp_root = support::otp_root("hub-tier outbound spawn probe");
    let base_vm_cfg = || {
        let mut cfg = VmConfig::new().with_beam_bytes(probe_bytes.clone());
        if let Some(root) = &otp_root {
            cfg = cfg.library_dir(root.join("lib"));
        }
        cfg
    };
    let cluster = VmCluster::start(
        VmClusterConfig::new("vm-hub-tier-cookie")
            .hub_tier([c1.clone(), c2.clone()], 1)
            .node(c1.clone(), base_vm_cfg())
            .node(c2.clone(), base_vm_cfg())
            .node(w1.clone(), base_vm_cfg())
            .node(w2.clone(), base_vm_cfg())
            .node(w3.clone(), base_vm_cfg()),
    )
    .await
    .expect("start 5-node hub_tier VmCluster");

    let vm_w1 = cluster.member(&w1).expect("w1");
    let vm_w2 = cluster.member(&w2).expect("w2");
    // `w1` and `w2` hash to different Core uplinks, so their traffic crosses
    // both Cores.
    assert_ne!(
        vm_w1.connected_nodes(),
        vm_w2.connected_nodes(),
        "the communicating workers must use different Core uplinks"
    );

    // 1. BEAM `erlang:nodes/0` on `w1` reports ONLY its 1 connected Core uplink!
    let beam_nodes: Vec<Atom> = vm_w1
        .node()
        .eval("erlang", "nodes", Vec::<i64>::new(), TIMEOUT)
        .await
        .expect("erlang:nodes/0 on w1");
    assert_eq!(
        beam_nodes.len(),
        1,
        "erlang:nodes/0 on hub_tier Worker with K=1 must report only 1 Core socket, got {beam_nodes:?}"
    );
    assert!(
        beam_nodes[0].as_str() == c1.as_str() || beam_nodes[0].as_str() == c2.as_str(),
        "Worker's sole socket must be a Core arbiter"
    );

    // 2. BEAM `dreamvm_cluster:members/0` on `w1` reports all 5 cluster members!
    let mut beam_members: Vec<String> = vm_w1
        .node()
        .eval::<_, Vec<Atom>>("dreamvm_cluster", "members", Vec::<i64>::new(), TIMEOUT)
        .await
        .expect("dreamvm_cluster:members/0 on w1")
        .into_iter()
        .map(|a| a.as_str().to_owned())
        .collect();
    beam_members.sort();
    let mut expected_members = vec![
        c1.as_str().to_owned(),
        c2.as_str().to_owned(),
        w1.as_str().to_owned(),
        w2.as_str().to_owned(),
        w3.as_str().to_owned(),
    ];
    expected_members.sort();
    assert_eq!(beam_members, expected_members);

    // 3. Spawn a receiver on `w2` and send both BEAM `erlang:send/2` and Rust `Node::send`
    //    (including a 96 KiB fragmented binary) from `w1` -> `w2` without opening a direct socket!
    let (rx_tx, mut rx_rx) = tokio::sync::mpsc::unbounded_channel();
    let _recv_proc = vm_w2
        .node()
        .spawn_process(
            ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                while let Some(Delivery::Info((seq, body))) = ctx.recv::<(i64, Bytes)>().await {
                    let _ = rx_tx.send((seq, body.as_slice().to_vec()));
                }
                Ok(())
            })
            .registered(Atom::known("hub_w2_collector")),
        )
        .await
        .expect("spawn collector on w2");

    let big_96k: Vec<u8> = (0..(96 * 1024)).map(|i| ((i * 3) % 251) as u8).collect();
    let _: OwnedTerm = vm_w1
        .node()
        .eval(
            "erlang",
            "send",
            vec![
                OwnedTerm::encode(&(Atom::known("hub_w2_collector"), w2.as_atom().clone()))
                    .unwrap(),
                OwnedTerm::encode(&(1_i64, Bytes::from(big_96k.clone()))).unwrap(),
            ],
            TIMEOUT,
        )
        .await
        .expect("BEAM erlang:send({hub_w2_collector, w2}, ...) across hub_tier");

    vm_w1
        .node()
        .send(
            NodeDest::name_on_node(Atom::known("hub_w2_collector"), w2.clone()),
            (2_i64, Bytes::from(vec![7u8, 8, 9])),
        )
        .await
        .expect("Rust Node::send to {hub_w2_collector, w2} across hub_tier");

    let first = tokio::time::timeout(TIMEOUT, rx_rx.recv())
        .await
        .expect("receive msg 1")
        .expect("channel open");
    let second = tokio::time::timeout(TIMEOUT, rx_rx.recv())
        .await
        .expect("receive msg 2")
        .expect("channel open");
    assert_eq!(first, (1, big_96k));
    assert_eq!(second, (2, vec![7u8, 8, 9]));

    // 4. Verify 2-hop `Worker 1 <-> Worker 3` `link` AND `spawn_opt(..., [link, monitor])`
    //    crash propagation with real EPMD-assigned `creation = 1..3` (confirming `dist_links`
    //    and `HubRoutedEnvelope::src_creation` preserve exact `NodeSlot` creations so linked
    //    exit signals are never discarded as stale incarnations)!
    //
    //    (a) `w1` links a process on `w2` and sends `exit(Target, boom_from_w1)`; `w1`
    //        (`trap_exit = true`) receives `{'EXIT', TargetOnW3, boom_from_w1}`!
    let victim_w2 = vm_w2
        .node()
        .spawn_process(ProcessSpec::thread(|mut ctx| {
            ctx.ready();
            while ctx.recv::<OwnedTerm>().is_some() {}
            Ok(())
        }))
        .await
        .expect("spawn victim on w2")
        .pid();
    let (link_a_tx, link_a_rx) = tokio::sync::oneshot::channel();
    let target_w2 = victim_w2.clone();
    vm_w1
        .node()
        .spawn_process(
            ProcessSpec::async_task(move |mut ctx| async move {
                ctx.ready();
                ctx.link(&target_w2).expect("link w1 -> w2");
                ctx.exit(&target_w2, Atom::known("boom_from_w1"))
                    .expect("exit w1 -> w2");
                let deliv = ctx.recv_timeout::<OwnedTerm>(TIMEOUT).await.ok();
                let _ = link_a_tx.send(deliv);
                Ok(())
            })
            .trap_exit(true),
        )
        .await
        .expect("spawn linker on w1");
    let got_a = tokio::time::timeout(TIMEOUT, link_a_rx)
        .await
        .expect("w1 link exit timeout")
        .expect("w1 link exit channel");
    assert!(
        matches!(
            got_a,
            Some(Delivery::Exit {
                ref pid,
                ref reason_atom,
                ..
            }) if pid.node() == w2.as_atom() && reason_atom.as_deref() == Some("boom_from_w1")
        ),
        "expected linked EXIT from w2 with reason boom_from_w1, got {got_a:?}"
    );

    //    (b) Reverse direction: a process on `w1` links to a trapping watcher on `w2` and
    //        terminates with `ProcessExit::stop("bye_from_w1")`; `w2` receives `{'EXIT', W1Pid, bye_from_w1}`!
    let (link_b_tx, link_b_rx) = tokio::sync::oneshot::channel();
    let watcher_w2 = vm_w2
        .node()
        .spawn_process(
            ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                let deliv = ctx.recv_timeout::<OwnedTerm>(TIMEOUT).ok();
                let _ = link_b_tx.send(deliv);
                Ok(())
            })
            .trap_exit(true),
        )
        .await
        .expect("spawn watcher on w2")
        .pid();
    vm_w1
        .node()
        .spawn_process(ProcessSpec::async_task(move |mut ctx| async move {
            ctx.ready();
            ctx.link(&watcher_w2).expect("link w1 -> watcher_w2");
            ctx.sleep(Duration::from_millis(50)).await;
            Err(ProcessExit::stop("bye_from_w1"))
        }))
        .await
        .expect("spawn crashing linker on w1");
    let got_b = tokio::time::timeout(TIMEOUT, link_b_rx)
        .await
        .expect("w2 link exit timeout")
        .expect("w2 link exit channel");
    assert!(
        matches!(
            got_b,
            Some(Delivery::Exit {
                ref pid,
                ref reason_atom,
                ..
            }) if pid.node() == w1.as_atom() && reason_atom.as_deref() == Some("bye_from_w1")
        ),
        "expected linked EXIT from w1 with reason bye_from_w1, got {got_b:?}"
    );

    //    (c) Real `.beam` `dist_closure_spawn_probe:verify_outbound_probes(w2, 53)` from `w1`
    //        (exercises remote `spawn` + `spawn_opt(..., [link, monitor])` normal AND abnormal
    //        crash propagation `{remote_closure_boom, ...}` across the 2-hop Core relay)!
    if otp_root.is_some() {
        let probe_ok: Atom = vm_w1
            .node()
            .eval(
                "dist_closure_spawn_probe",
                "verify_outbound_probes",
                vec![
                    OwnedTerm::encode(&w2.as_atom()).expect("encode w2 node atom"),
                    OwnedTerm::from_i64(53),
                ],
                TIMEOUT,
            )
            .await
            .expect("verify_outbound_probes on hub_tier w1 -> Core -> w2");
        assert_eq!(probe_ok.as_str(), "ok");
    }

    // Confirm zero Worker-to-Worker sockets were dialed!
    assert_eq!(vm_w1.connected_nodes().len(), 1);
    assert_eq!(vm_w2.connected_nodes().len(), 1);

    // Worker traffic is relayed through the cores, so cutting a pair of members
    // would not stop it: a hub-tier cluster refuses to partition.
    assert!(matches!(
        cluster.partition(std::slice::from_ref(&w1), std::slice::from_ref(&w2)),
        Err(dreamvm_host_runtime::embedded_node::VmClusterError::HubTierPartition)
    ));

    for (member, outcome) in cluster.stop().await {
        assert_eq!(
            outcome.expect("stop member"),
            ShutdownOutcome::Drained,
            "{member}"
        );
    }
}
