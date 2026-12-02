//! The `partition_heal` acceptance scenario, re-expressed over [`TestCluster`].
//!
//! `crates/dreamvm-acceptance/tests/partition_heal.rs` proves, with
//! hand-driven polling, that a member leaving the mesh is observed by the
//! survivors (it drops out of `nodes()`) and that it rejoins under the same
//! node identity when it comes back. These tests prove the same shape through
//! the wrapper: a startup-verified full mesh, a member kill that the survivors
//! observe, a restart that reforms the mesh under a stable node name, and a
//! severed link healed again, with none of the manual listener, accept, and
//! poll ceremony.
//!
//! Every cluster runs fully in-process against an embedded EPMD on an
//! OS-assigned loopback port, so it needs no external `epmd` and is safe to run
//! in parallel with sibling clusters. Frame-level fault semantics (drop,
//! duplicate, reorder) are proven against delivered messages in
//! `crates/dreamvm-cluster/tests/local_cluster_embed.rs`; here the fault verbs are
//! checked for name resolution and capability gating.

use std::time::Duration;

use dreamvm_test::{NodeVisibility, TestCluster, TestClusterError};

const CONVERGE_DEADLINE: Duration = Duration::from_secs(10);
const CONVERGE_POLL: Duration = Duration::from_millis(50);

/// The visible peers `node` currently reports (`nodes()`), sorted.
async fn connected(cluster: &TestCluster, node: &str) -> Vec<String> {
    let mut peers: Vec<String> = cluster
        .on(node, |member| async move {
            member
                .nodes(NodeVisibility::Visible)
                .into_iter()
                .map(|peer| peer.as_str().to_owned())
                .collect()
        })
        .await
        .expect("on() reaches a running member");
    peers.sort();
    peers
}

/// Poll `node`'s view until its visible peers equal `expected`.
async fn await_view(cluster: &TestCluster, node: &str, expected: &[&str]) {
    let deadline = std::time::Instant::now() + CONVERGE_DEADLINE;
    loop {
        let observed = connected(cluster, node).await;
        if observed == expected {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{node} never converged: expected {expected:?}, last saw {observed:?}"
        );
        tokio::time::sleep(CONVERGE_POLL).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kill_and_restart_reforms_the_mesh_under_a_stable_identity() {
    let mut cluster = TestCluster::start(["a", "b", "c"])
        .await
        .expect("three-node cluster starts as a full mesh");

    // Startup is verified: every member already sees the other two.
    assert_eq!(
        connected(&cluster, "a").await,
        ["b@127.0.0.1", "c@127.0.0.1"]
    );
    assert_eq!(
        connected(&cluster, "b").await,
        ["a@127.0.0.1", "c@127.0.0.1"]
    );
    assert_eq!(
        connected(&cluster, "c").await,
        ["a@127.0.0.1", "b@127.0.0.1"]
    );

    // Kill b. The survivors observe it leave the mesh. b itself is down.
    cluster.kill("b").await.expect("b is killed");
    assert!(!cluster.is_running("b"));
    await_view(&cluster, "a", &["c@127.0.0.1"]).await;
    await_view(&cluster, "c", &["a@127.0.0.1"]).await;

    // A hook against the downed member is a typed error, not a torn read.
    let down = cluster
        .on("b", |member| async move { member.name() })
        .await
        .expect_err("b is down");
    assert!(matches!(down, TestClusterError::MemberDown { .. }));

    // Restart b under the same node name. The mesh reforms: survivors observe
    // it rejoin with the same identity.
    cluster.restart("b").await.expect("b restarts and rejoins");
    assert!(cluster.is_running("b"));
    let (name, is_visible, peers) = cluster
        .on("b", |member| async move {
            (member.name(), member.is_visible(), member.peers())
        })
        .await
        .expect("b is running again");
    assert_eq!(name.as_str(), "b@127.0.0.1");
    assert!(is_visible);
    assert_eq!(peers.len(), 2);
    await_view(&cluster, "a", &["b@127.0.0.1", "c@127.0.0.1"]).await;
    await_view(&cluster, "b", &["a@127.0.0.1", "c@127.0.0.1"]).await;
    await_view(&cluster, "c", &["a@127.0.0.1", "b@127.0.0.1"]).await;

    cluster.stop().await;
}

/// Severing one link removes only that link: both nodes stay alive and a third
/// member bridging the two stays connected to both. Healing restores the mesh.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sever_and_heal_partitions_one_link_leaving_the_bridge() {
    let mut cluster = TestCluster::start(["a", "b", "c"])
        .await
        .expect("three-node cluster starts as a full mesh");

    await_view(&cluster, "a", &["b@127.0.0.1", "c@127.0.0.1"]).await;

    cluster.sever("a", "b").await.expect("a-b link severs");
    let severed = cluster.severed_links();
    assert_eq!(severed.len(), 1);
    assert_eq!(
        (severed[0].0.as_str(), severed[0].1.as_str()),
        ("a@127.0.0.1", "b@127.0.0.1")
    );
    assert!(cluster.is_running("a") && cluster.is_running("b"));
    await_view(&cluster, "a", &["c@127.0.0.1"]).await;
    await_view(&cluster, "b", &["c@127.0.0.1"]).await;
    await_view(&cluster, "c", &["a@127.0.0.1", "b@127.0.0.1"]).await;

    cluster.heal().await.expect("the partition heals");
    assert!(cluster.severed_links().is_empty());
    await_view(&cluster, "a", &["b@127.0.0.1", "c@127.0.0.1"]).await;
    await_view(&cluster, "b", &["a@127.0.0.1", "c@127.0.0.1"]).await;
    await_view(&cluster, "c", &["a@127.0.0.1", "b@127.0.0.1"]).await;

    cluster.stop().await;
}

/// The message-fault verbs resolve bare names and install on a running member
/// without disturbing the link.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn message_faults_install_without_dropping_the_link() {
    let mut cluster = TestCluster::start(["a", "b"])
        .await
        .expect("two-node cluster starts");

    cluster
        .drop_messages("a", "b", 2)
        .await
        .expect("install a drop fault on b for messages from a");
    cluster
        .duplicate_messages("a", "b", 1)
        .await
        .expect("replace it with a duplicate fault");
    cluster
        .reorder_messages("a", "b", 3)
        .await
        .expect("replace it with a reorder fault");
    cluster
        .clear_link_fault("a", "b")
        .await
        .expect("clear the fault");

    // Only messages are faulted, so the link is still healthy.
    await_view(&cluster, "a", &["b@127.0.0.1"]).await;
    await_view(&cluster, "b", &["a@127.0.0.1"]).await;

    cluster.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_capability_off_cluster_refuses_every_hook() {
    let mut cluster = TestCluster::config()
        .test_capability(false)
        .node("solo")
        .node("peer")
        .start()
        .await
        .expect("a capability-off cluster still boots");

    assert!(!cluster.has_test_capability());

    let on_err = cluster
        .on("solo", |member| async move { member.name() })
        .await
        .expect_err("on() is gated");
    assert!(matches!(on_err, TestClusterError::CapabilityRequired));

    let kill_err = cluster.kill("solo").await.expect_err("kill() is gated");
    assert!(matches!(kill_err, TestClusterError::CapabilityRequired));

    let restart_err = cluster
        .restart("solo")
        .await
        .expect_err("restart() is gated");
    assert!(matches!(restart_err, TestClusterError::CapabilityRequired));

    let sever_err = cluster
        .sever("solo", "peer")
        .await
        .expect_err("sever() is gated");
    assert!(matches!(sever_err, TestClusterError::CapabilityRequired));

    let heal_err = cluster.heal().await.expect_err("heal() is gated");
    assert!(matches!(heal_err, TestClusterError::CapabilityRequired));

    let drop_err = cluster
        .drop_messages("solo", "peer", 1)
        .await
        .expect_err("drop_messages() is gated");
    assert!(matches!(drop_err, TestClusterError::CapabilityRequired));

    let reorder_err = cluster
        .reorder_messages("solo", "peer", 2)
        .await
        .expect_err("reorder_messages() is gated");
    assert!(matches!(reorder_err, TestClusterError::CapabilityRequired));

    cluster.stop().await;
}
