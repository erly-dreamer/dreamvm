//! Pillar 1 dogfood: the `partition_heal` acceptance scenario, re-expressed
//! over [`TestCluster`].
//!
//! `crates/dreamvm-acceptance/tests/partition_heal.rs` proves, at the raw
//! `DreamNode` level with hand-driven polling and a private EPMD, that a member
//! leaving the mesh is observed by the survivors (`nodedown`, drops out of
//! `nodes()`) and that it rejoins under the same node identity when it comes
//! back (`nodeup`, reappears in `nodes()`). This test proves the same shape
//! through the wrapper: a startup-verified full mesh, a member kill that the
//! survivors observe, and a restart that reforms the mesh under a stable node
//! name -- with none of the manual listener/accept/poll ceremony.
//!
//! It runs fully in-process against an embedded EPMD on an OS-assigned loopback
//! port, so it needs no external `epmd` and is safe to run in parallel with
//! sibling clusters. Collector fault tests add the pinned OTP library path
//! for the genuine `erlang:spawn/1` closure wrapper.

use std::path::Path;
use std::time::Duration;

use dreamvm_test::{Atom, TestCluster, TestClusterError, VmConfig};

const OP_TIMEOUT: Duration = Duration::from_secs(5);
const CONVERGE_DEADLINE: Duration = Duration::from_secs(10);
const CONVERGE_POLL: Duration = Duration::from_millis(50);

/// A temporary OTP library directory holding the committed `named_boot_probe`
/// fixture, so each member VM can load `named_boot_probe:connected_nodes/0` off
/// its code path. The `.beam` is compiled from
/// `crates/dreamvm-test-fixtures/sources/named_boot_probe.erl` by the pinned OTP
/// toolchain -- real BEAM code, not a mock.
struct ProbeLibrary {
    root: tempfile::TempDir,
}

impl ProbeLibrary {
    fn stage() -> Self {
        let root = tempfile::tempdir().expect("create probe library");
        let ebin = root.path().join("named_boot_probe-1.0.0").join("ebin");
        std::fs::create_dir_all(&ebin).expect("create probe ebin");
        for module in ["named_boot_probe", "msg_probe"] {
            std::fs::write(
                ebin.join(format!("{module}.beam")),
                dreamvm_test_fixtures::fixture_bytes(module),
            )
            .expect("write committed cluster probe");
        }
        Self { root }
    }

    fn member_config(&self) -> VmConfig {
        VmConfig::new().library_dir(self.root())
    }

    fn root(&self) -> &Path {
        self.root.path()
    }
}

/// The visible peers `node` currently reports through `named_boot_probe:`
/// `connected_nodes/0` (`nodes()`), as short strings, sorted. Read by running a
/// closure on the member through its scheduler-owned eval path.
async fn connected(cluster: &TestCluster, node: &str) -> Vec<String> {
    let mut peers = cluster
        .on(node, |handle| async move {
            handle
                .eval::<Vec<Atom>, i64>("named_boot_probe", "connected_nodes", &[], OP_TIMEOUT)
                .await
        })
        .await
        .expect("on() reaches a running member")
        .expect("connected_nodes/0 evaluates on the member");
    peers.sort();
    peers
        .into_iter()
        .map(|peer| peer.as_str().to_owned())
        .collect()
}

/// Start the `msg_probe` collector on `node`.
async fn start_collector(cluster: &TestCluster, node: &str) {
    cluster
        .on(node, |handle| async move {
            handle
                .eval::<Atom, i64>("msg_probe", "start", &[], OP_TIMEOUT)
                .await
        })
        .await
        .expect("on() reaches the collector node")
        .expect("msg_probe:start/0 registers the collector");
}

/// Send integers `1..=n` from `node` to its peer's collector.
async fn send_n(cluster: &TestCluster, node: &str, n: i64) {
    cluster
        .on(node, |handle| async move {
            handle
                .eval::<Atom, i64>("msg_probe", "send_n", &[n], OP_TIMEOUT)
                .await
        })
        .await
        .expect("on() reaches the sender node")
        .expect("msg_probe:send_n/1 sends to the peer");
}

/// Poll `node`'s collector until the recorded receive order equals `expected`.
async fn await_collected(cluster: &TestCluster, node: &str, expected: &[i64]) {
    let deadline = std::time::Instant::now() + CONVERGE_DEADLINE;
    loop {
        let collected = cluster
            .on(node, |handle| async move {
                handle
                    .eval::<Vec<i64>, i64>("msg_probe", "collected", &[], OP_TIMEOUT)
                    .await
            })
            .await
            .expect("on() reaches the collector node")
            .expect("msg_probe:collected/0 returns the recorded order");
        if collected == expected {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{node} collector never reached {expected:?}, last saw {collected:?}"
        );
        tokio::time::sleep(CONVERGE_POLL).await;
    }
}

/// Poll `node`'s peer view until it equals `expected` or the deadline elapses.
async fn await_view(cluster: &TestCluster, node: &str, expected: &[&str]) {
    let mut expected = expected
        .iter()
        .map(|peer| (*peer).to_owned())
        .collect::<Vec<_>>();
    expected.sort();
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
    let probe = ProbeLibrary::stage();
    let mut cluster = TestCluster::config()
        .node_with("a", probe.member_config())
        .node_with("b", probe.member_config())
        .node_with("c", probe.member_config())
        .start()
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

    // Kill b. The survivors observe it leave the mesh (partition_heal proof #1:
    // nodedown -> drops from nodes()). b itself is down.
    cluster.kill("b").await.expect("b is killed");
    assert!(!cluster.is_running("b"));
    await_view(&cluster, "a", &["c@127.0.0.1"]).await;
    await_view(&cluster, "c", &["a@127.0.0.1"]).await;

    // A hook against the downed member is a typed error, not a torn read.
    let down = cluster
        .on("b", |handle| async move { handle.name() })
        .await
        .expect_err("b is down");
    assert!(matches!(down, TestClusterError::MemberDown { .. }));

    // Restart b under the same node name (local takeover). The mesh reforms:
    // survivors observe it rejoin (partition_heal proofs #4/#5: nodeup ->
    // reappears in nodes() with the same identity).
    cluster.restart("b").await.expect("b restarts and rejoins");
    assert!(cluster.is_running("b"));
    await_view(&cluster, "a", &["b@127.0.0.1", "c@127.0.0.1"]).await;
    await_view(&cluster, "b", &["a@127.0.0.1", "c@127.0.0.1"]).await;
    await_view(&cluster, "c", &["a@127.0.0.1", "b@127.0.0.1"]).await;

    cluster.stop().await;
}

/// Pillar 2 dogfood: `partition_heal`'s proof shape via link-level fault
/// injection. `crates/dreamvm-acceptance/tests/partition_heal.rs` proves, over a
/// raw-`DreamNode` mutual-TLS mesh with hand-driven accept/poll loops, that
/// severing one link (n1-n2) delivers `nodedown` to the survivors while a third
/// node stays connected to both, and that healing delivers `nodeup`. This proves
/// the same shape through `TestCluster::sever`/`heal` -- both nodes stay alive,
/// only the link goes away -- with none of the ceremony.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sever_and_heal_partitions_one_link_leaving_the_bridge() {
    let probe = ProbeLibrary::stage();
    let mut cluster = TestCluster::config()
        .node_with("a", probe.member_config())
        .node_with("b", probe.member_config())
        .node_with("c", probe.member_config())
        .start()
        .await
        .expect("three-node cluster starts as a full mesh");

    await_view(&cluster, "a", &["b@127.0.0.1", "c@127.0.0.1"]).await;

    // Sever a<->b. c bridges: it stays connected to both. Both a and b remain
    // alive; only the link is gone (partition_heal proofs #1/#5/#6).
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

    // Heal reconnects the severed link; both ends observe nodeup and the full
    // mesh is restored (partition_heal proofs #8/#9).
    cluster.heal().await.expect("the partition heals");
    assert!(cluster.severed_links().is_empty());
    await_view(&cluster, "a", &["b@127.0.0.1", "c@127.0.0.1"]).await;
    await_view(&cluster, "b", &["a@127.0.0.1", "c@127.0.0.1"]).await;
    await_view(&cluster, "c", &["a@127.0.0.1", "b@127.0.0.1"]).await;

    cluster.stop().await;
}

/// Pillar 2 dogfood: frame-level message drop. `a` sends five messages to a
/// collector on `b`; with the first two dropped, `b` records only [3, 4, 5]. The
/// link stays up throughout (control frames are never faulted).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_messages_never_reach_the_collector() {
    let probe = ProbeLibrary::stage();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the collector closure uses the pinned erlang spawn/1 wrapper");
    let config = probe.member_config().library_dir(otp.root().join("lib"));
    let mut cluster = TestCluster::config()
        .node_with("a", config.clone())
        .node_with("b", config)
        .start()
        .await
        .expect("two-node cluster starts");

    start_collector(&cluster, "b").await;
    cluster
        .drop_messages("a", "b", 2)
        .await
        .expect("install the drop fault on b for messages from a");
    send_n(&cluster, "a", 5).await;
    await_collected(&cluster, "b", &[3, 4, 5]).await;

    // The link is still healthy: a and b still see each other.
    await_view(&cluster, "a", &["b@127.0.0.1"]).await;

    cluster.stop().await;
}

/// Pillar 2 dogfood: frame-level message reorder. `a` sends three messages to a
/// collector on `b`; a reorder window of three makes `b` record them reversed,
/// [3, 2, 1].
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reordered_messages_arrive_in_reverse_window_order() {
    let probe = ProbeLibrary::stage();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the collector closure uses the pinned erlang spawn/1 wrapper");
    let config = probe.member_config().library_dir(otp.root().join("lib"));
    let mut cluster = TestCluster::config()
        .node_with("a", config.clone())
        .node_with("b", config)
        .start()
        .await
        .expect("two-node cluster starts");

    start_collector(&cluster, "b").await;
    cluster
        .reorder_messages("a", "b", 3)
        .await
        .expect("install the reorder fault on b for messages from a");
    send_n(&cluster, "a", 3).await;
    await_collected(&cluster, "b", &[3, 2, 1]).await;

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
        .on("solo", |handle| async move { handle.name() })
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
