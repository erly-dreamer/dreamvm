//! Public in-process cluster composition through embedded `Vm` runtimes.

use std::error::Error;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::Path;
use std::time::Duration;

use dreamvm_host_runtime::{BeamBootStage, BootError, ShutdownOutcome, VmConfig};
use dreamvm_node::{
    EpmdStrategy, LocalCluster, LocalClusterConfig, LocalClusterMemberError, LocalClusterStartError,
};
use erly_symbols::{Atom, NodeName};

const COOKIE: &str = "local_cluster_embed_cookie";

fn serial_test() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn unused_address() -> SocketAddr {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .expect("reserve an ephemeral address");
    listener.local_addr().expect("read ephemeral address")
}

fn member_config(fixture: &FixtureLibrary) -> VmConfig {
    VmConfig::new().library_dir(fixture.root())
}

fn node_name(name: &str) -> NodeName {
    NodeName::parse(name).expect("valid node name")
}

#[test]
fn local_cluster_authenticates_with_an_explicit_empty_cookie() -> Result<(), Box<dyn Error>> {
    let _serial = serial_test();
    let fixture = FixtureLibrary::named_boot_probe();
    let alpha = "empty_alpha@127.0.0.1";
    let beta = "empty_beta@127.0.0.1";
    let cluster = LocalCluster::start_blocking(
        LocalClusterConfig::new("")
            .node(node_name(alpha), member_config(&fixture))
            .node(node_name(beta), member_config(&fixture)),
    )?;
    await_connected(&cluster, alpha, &[beta]);
    await_connected(&cluster, beta, &[alpha]);
    for name in [alpha, beta] {
        let (observed, alive, cookie, creation, net_kernel): (Atom, bool, Atom, i64, bool) =
            cluster
                .node(&node_name(name))
                .expect("original cluster member")
                .eval_blocking(
                    "named_boot_probe",
                    "identity",
                    &[] as &[i64],
                    Duration::from_secs(2),
                )?;
        assert_eq!(observed.as_str(), name);
        assert!(alive && net_kernel && creation > 0);
        assert_eq!(cookie.as_str(), "");
    }
    assert_eq!(
        cluster.stop_blocking(),
        vec![
            (node_name(alpha), ShutdownOutcome::Drained),
            (node_name(beta), ShutdownOutcome::Drained)
        ]
    );
    Ok(())
}

#[test]
fn local_cluster_config_debug_redacts_cookie() {
    let secret = "cluster-debug-output-must-not-contain-this-cookie";
    let debug = format!(
        "{:?}",
        LocalClusterConfig::new(secret)
            .node(node_name("debug_alpha@127.0.0.1"), VmConfig::new())
            .node(node_name("debug_beta@127.0.0.1"), VmConfig::new())
    );

    assert!(
        !debug.contains(secret),
        "cookie leaked through Debug: {debug}"
    );
    assert!(debug.contains("[REDACTED]"));
    assert!(debug.contains("debug_alpha@127.0.0.1"));
    assert!(debug.contains("debug_beta@127.0.0.1"));
    assert!(debug.contains("tokio_runtime: \"owned\""));
}

fn connected_nodes(cluster: &LocalCluster, member: &str) -> Vec<String> {
    let mut nodes = cluster
        .node(&node_name(member))
        .expect("cluster member exists")
        .eval_blocking::<Vec<Atom>, i64>(
            "named_boot_probe",
            "connected_nodes",
            &[],
            Duration::from_secs(2),
        )
        .expect("read connected nodes")
        .into_iter()
        .map(|node| node.as_str().to_owned())
        .collect::<Vec<_>>();
    nodes.sort();
    nodes
}

/// Poll `member`'s peer view until it equals `expected` or a deadline elapses.
fn await_connected(cluster: &LocalCluster, member: &str, expected: &[&str]) {
    let mut expected = expected
        .iter()
        .map(|peer| (*peer).to_owned())
        .collect::<Vec<_>>();
    expected.sort();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let observed = connected_nodes(cluster, member);
        if observed == expected {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{member} never converged: expected {expected:?}, last saw {observed:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn owned_three_node_cluster_is_a_full_mesh_with_isolated_vm_state() -> Result<(), Box<dyn Error>> {
    let _serial = serial_test();
    let fixture = FixtureLibrary::named_boot_probe();
    let cluster = LocalCluster::start_blocking(
        LocalClusterConfig::new(COOKIE)
            .node(node_name("alpha@127.0.0.1"), member_config(&fixture))
            .node(node_name("beta@127.0.0.1"), member_config(&fixture))
            .node(node_name("gamma@127.0.0.1"), member_config(&fixture)),
    )?;
    assert_eq!(
        cluster.epmd_ownership(),
        dreamvm_node::EpmdOwnership::Embedded
    );

    assert_eq!(
        connected_nodes(&cluster, "alpha@127.0.0.1"),
        ["beta@127.0.0.1", "gamma@127.0.0.1"]
    );
    assert_eq!(
        connected_nodes(&cluster, "beta@127.0.0.1"),
        ["alpha@127.0.0.1", "gamma@127.0.0.1"]
    );
    assert_eq!(
        connected_nodes(&cluster, "gamma@127.0.0.1"),
        ["alpha@127.0.0.1", "beta@127.0.0.1"]
    );

    for name in ["alpha@127.0.0.1", "beta@127.0.0.1", "gamma@127.0.0.1"] {
        assert_eq!(
            cluster
                .node(&node_name(name))
                .expect("cluster member exists")
                .name()
                .as_str(),
            name
        );
        let (observed, alive, cookie, creation, net_kernel): (Atom, bool, Atom, i64, bool) =
            cluster
                .node(&node_name(name))
                .expect("cluster member exists")
                .eval_blocking(
                    "named_boot_probe",
                    "identity",
                    &[] as &[i64],
                    Duration::from_secs(2),
                )?;
        assert_eq!(observed.as_str(), name);
        assert!(alive);
        assert_eq!(cookie.as_str(), COOKIE);
        assert!(creation > 0);
        assert!(net_kernel);
    }

    let alpha = cluster
        .node(&node_name("alpha@127.0.0.1"))
        .expect("alpha exists");
    let beta = cluster
        .node(&node_name("beta@127.0.0.1"))
        .expect("beta exists");
    let _: Atom = alpha.eval_blocking(
        "named_boot_probe",
        "put_state",
        &["alpha-state".to_owned()],
        Duration::from_secs(2),
    )?;
    let _: Atom = beta.eval_blocking(
        "named_boot_probe",
        "put_state",
        &["beta-state".to_owned()],
        Duration::from_secs(2),
    )?;
    assert_eq!(
        alpha.eval_blocking::<String, i64>(
            "named_boot_probe",
            "state",
            &[],
            Duration::from_secs(2),
        )?,
        "alpha-state"
    );
    assert_eq!(
        beta.eval_blocking::<String, i64>(
            "named_boot_probe",
            "state",
            &[],
            Duration::from_secs(2),
        )?,
        "beta-state"
    );

    let epmd = cluster.epmd_address();
    let outcomes = cluster.stop_blocking();
    assert_eq!(
        outcomes,
        vec![
            (node_name("alpha@127.0.0.1"), ShutdownOutcome::Drained),
            (node_name("beta@127.0.0.1"), ShutdownOutcome::Drained),
            (node_name("gamma@127.0.0.1"), ShutdownOutcome::Drained),
        ]
    );
    TcpListener::bind(epmd).expect("cluster shutdown released its private EPMD");
    Ok(())
}

#[test]
fn cluster_can_borrow_a_runtime_without_owning_its_shutdown() -> Result<(), Box<dyn Error>> {
    let _serial = serial_test();
    let fixture = FixtureLibrary::named_boot_probe();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let cluster = runtime.block_on(LocalCluster::start(
        LocalClusterConfig::new(COOKIE)
            .tokio_handle(runtime.handle().clone())
            .node(node_name("lent_alpha@127.0.0.1"), member_config(&fixture))
            .node(node_name("lent_beta@127.0.0.1"), member_config(&fixture)),
    ))?;

    assert_eq!(
        connected_nodes(&cluster, "lent_alpha@127.0.0.1"),
        ["lent_beta@127.0.0.1"]
    );
    let outcomes = runtime.block_on(cluster.stop());
    assert!(
        outcomes
            .iter()
            .all(|(_, outcome)| matches!(outcome, Ok(ShutdownOutcome::Drained)))
    );
    assert_eq!(
        runtime.block_on(async { tokio::spawn(async { 42 }).await.unwrap() }),
        42,
        "cluster shutdown leaves the borrowed runtime live"
    );
    Ok(())
}

#[test]
fn partial_node_boot_failure_rolls_back_vms_and_shared_epmd() {
    let _serial = serial_test();
    let epmd = unused_address();
    let error = LocalCluster::start_blocking(
        LocalClusterConfig::new(COOKIE)
            .epmd(EpmdStrategy::Embedded, epmd)
            .node(node_name("rollback_alpha@127.0.0.1"), VmConfig::new())
            .node(
                node_name("rollback_beta@127.0.0.1"),
                VmConfig::new().start_application("missing_application"),
            ),
    )
    .expect_err("second member boot must fail");

    assert!(matches!(
        error,
        LocalClusterStartError::NodeBoot {
            node,
            source: BootError::Beam(source),
        } if node == node_name("rollback_beta@127.0.0.1")
            && source.stage() == BeamBootStage::KernelApplication
    ));
    TcpListener::bind(epmd).expect("rollback released the cluster-owned EPMD");
}

#[test]
fn membership_validation_fails_before_runtime_acquisition() {
    let _serial = serial_test();
    assert!(matches!(
        LocalCluster::start_blocking(LocalClusterConfig::new(COOKIE)),
        Err(LocalClusterStartError::NoMembers)
    ));
    assert!(matches!(
        LocalCluster::start_blocking(
            LocalClusterConfig::new(COOKIE)
                .node(node_name("duplicate@127.0.0.1"), VmConfig::new())
                .node(node_name("duplicate@127.0.0.1"), VmConfig::new())
        ),
        Err(LocalClusterStartError::DuplicateNode { node })
            if node == node_name("duplicate@127.0.0.1")
    ));
}

#[test]
fn killing_and_restarting_a_member_reforms_the_mesh_under_a_stable_identity() {
    let _serial = serial_test();
    let fixture = FixtureLibrary::named_boot_probe();
    let mut cluster = LocalCluster::start_blocking(
        LocalClusterConfig::new(COOKIE)
            .node(node_name("takeover_a@127.0.0.1"), member_config(&fixture))
            .node(node_name("takeover_b@127.0.0.1"), member_config(&fixture))
            .node(node_name("takeover_c@127.0.0.1"), member_config(&fixture)),
    )
    .expect("three-node cluster boots as a full mesh");

    // Kill the middle member: its identity is retained, the survivors keep
    // running, and it drops out of their peer view (nodedown is
    // eventually-consistent, so poll for it).
    cluster
        .kill_blocking(&node_name("takeover_b@127.0.0.1"))
        .expect("member b is taken down");
    assert!(!cluster.is_member_running(&node_name("takeover_b@127.0.0.1")));
    assert!(cluster.node(&node_name("takeover_b@127.0.0.1")).is_none());
    await_connected(&cluster, "takeover_a@127.0.0.1", &["takeover_c@127.0.0.1"]);
    await_connected(&cluster, "takeover_c@127.0.0.1", &["takeover_a@127.0.0.1"]);

    // A double kill is a typed error, not a panic.
    assert!(matches!(
        cluster.kill_blocking(&node_name("takeover_b@127.0.0.1")),
        Err(LocalClusterMemberError::AlreadyDown { node })
            if node == node_name("takeover_b@127.0.0.1")
    ));

    // Restart under the same node name; the full mesh reforms. Restart waits
    // for convergence before returning, so the survivors see b immediately.
    cluster
        .restart_blocking(&node_name("takeover_b@127.0.0.1"))
        .expect("member b restarts and rejoins");
    assert!(cluster.is_member_running(&node_name("takeover_b@127.0.0.1")));
    assert_eq!(
        connected_nodes(&cluster, "takeover_a@127.0.0.1"),
        ["takeover_b@127.0.0.1", "takeover_c@127.0.0.1"]
    );
    assert_eq!(
        connected_nodes(&cluster, "takeover_b@127.0.0.1"),
        ["takeover_a@127.0.0.1", "takeover_c@127.0.0.1"]
    );

    // Restarting a running member is refused.
    assert!(matches!(
        cluster.restart_blocking(&node_name("takeover_a@127.0.0.1")),
        Err(LocalClusterMemberError::AlreadyRunning { node })
            if node == node_name("takeover_a@127.0.0.1")
    ));

    let _ = cluster.stop_blocking();
}

#[test]
fn severing_a_link_partitions_it_while_a_bridge_survives_then_heal_reconnects() {
    let _serial = serial_test();
    let fixture = FixtureLibrary::named_boot_probe();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build runtime");
    // Async cluster over a borrowed runtime; the blocking `connected_nodes`
    // reads run on this test thread, never inside `block_on`.
    let mut cluster = runtime
        .block_on(LocalCluster::start(
            LocalClusterConfig::new(COOKIE)
                .tokio_handle(runtime.handle().clone())
                .node(node_name("sev_a@127.0.0.1"), member_config(&fixture))
                .node(node_name("sev_b@127.0.0.1"), member_config(&fixture))
                .node(node_name("sev_c@127.0.0.1"), member_config(&fixture)),
        ))
        .expect("three-node cluster boots as a full mesh");

    // Sever a<->b. c bridges and stays connected to both; a and b lose only
    // each other.
    runtime
        .block_on(cluster.sever(&node_name("sev_a@127.0.0.1"), &node_name("sev_b@127.0.0.1")))
        .expect("a-b link severs");
    assert_eq!(
        cluster.severed_links(),
        vec![(node_name("sev_a@127.0.0.1"), node_name("sev_b@127.0.0.1"))]
    );
    await_connected(&cluster, "sev_a@127.0.0.1", &["sev_c@127.0.0.1"]);
    await_connected(&cluster, "sev_b@127.0.0.1", &["sev_c@127.0.0.1"]);
    await_connected(
        &cluster,
        "sev_c@127.0.0.1",
        &["sev_a@127.0.0.1", "sev_b@127.0.0.1"],
    );

    // Heal reconnects the severed link and reforms the full mesh.
    runtime
        .block_on(cluster.heal())
        .expect("the partition heals");
    assert!(cluster.severed_links().is_empty());
    await_connected(
        &cluster,
        "sev_a@127.0.0.1",
        &["sev_b@127.0.0.1", "sev_c@127.0.0.1"],
    );
    await_connected(
        &cluster,
        "sev_b@127.0.0.1",
        &["sev_a@127.0.0.1", "sev_c@127.0.0.1"],
    );

    let _ = runtime.block_on(cluster.stop());
}

struct FixtureLibrary {
    root: tempfile::TempDir,
}

impl FixtureLibrary {
    fn named_boot_probe() -> Self {
        let root = tempfile::tempdir().expect("create fixture library");
        let ebin = root.path().join("named_boot_probe-1.0.0").join("ebin");
        std::fs::create_dir_all(&ebin).expect("create fixture library");
        std::fs::write(
            ebin.join("named_boot_probe.beam"),
            dreamvm_test_fixtures::fixture_bytes("named_boot_probe"),
        )
        .expect("write committed identity probe");
        // is_alive/0 is an Erlang function in the actual preloaded erlang
        // module, not a native BIF. Declare its pinned wrapper in this minimal
        // fixture library so the ordinary code-path resolver can load it.
        for module in ["erlang", "erts_internal"] {
            std::fs::write(
                ebin.join(format!("{module}.beam")),
                dreamvm_test_fixtures::fixture_bytes(&format!("otp/{module}")),
            )
            .expect("write committed preloaded wrapper");
        }
        Self { root }
    }

    fn root(&self) -> &Path {
        self.root.path()
    }
}
