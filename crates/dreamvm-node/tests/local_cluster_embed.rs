//! Public in-process cluster composition through embedded `Vm` runtimes.

use std::error::Error;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use dreamvm_host_runtime::{BeamBootStage, BootError, ShutdownOutcome, VmConfig};
use dreamvm_node::{EpmdStrategy, LocalCluster, LocalClusterConfig, LocalClusterStartError};
use erly_symbols::Atom;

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

#[test]
fn local_cluster_config_debug_redacts_cookie() {
    let secret = "cluster-debug-output-must-not-contain-this-cookie";
    let debug = format!(
        "{:?}",
        LocalClusterConfig::new(secret)
            .node("debug_alpha@127.0.0.1", VmConfig::new())
            .node("debug_beta@127.0.0.1", VmConfig::new())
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
        .node(member)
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

#[test]
fn owned_three_node_cluster_is_a_full_mesh_with_isolated_vm_state() -> Result<(), Box<dyn Error>> {
    let _serial = serial_test();
    let fixture = FixtureLibrary::named_boot_probe();
    let cluster = LocalCluster::start_blocking(
        LocalClusterConfig::new(COOKIE)
            .node("alpha@127.0.0.1", member_config(&fixture))
            .node("beta@127.0.0.1", member_config(&fixture))
            .node("gamma@127.0.0.1", member_config(&fixture)),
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
                .node(name)
                .expect("cluster member exists")
                .name()
                .as_str(),
            name
        );
        let (observed, alive, cookie, creation, net_kernel): (Atom, bool, Atom, i64, bool) =
            cluster
                .node(name)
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

    let alpha = cluster.node("alpha@127.0.0.1").expect("alpha exists");
    let beta = cluster.node("beta@127.0.0.1").expect("beta exists");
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
            ("alpha@127.0.0.1".to_owned(), ShutdownOutcome::Drained),
            ("beta@127.0.0.1".to_owned(), ShutdownOutcome::Drained),
            ("gamma@127.0.0.1".to_owned(), ShutdownOutcome::Drained),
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
            .node("lent_alpha@127.0.0.1", member_config(&fixture))
            .node("lent_beta@127.0.0.1", member_config(&fixture)),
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
            .node("rollback_alpha@127.0.0.1", VmConfig::new())
            .node(
                "rollback_beta@127.0.0.1",
                VmConfig::new().start_application("missing_application"),
            ),
    )
    .expect_err("second member boot must fail");

    assert!(matches!(
        error,
        LocalClusterStartError::NodeBoot {
            node,
            source: BootError::Beam(source),
        } if node == "rollback_beta@127.0.0.1"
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
                .node("duplicate@127.0.0.1", VmConfig::new())
                .node("duplicate@127.0.0.1", VmConfig::new())
        ),
        Err(LocalClusterStartError::DuplicateNode { node })
            if node == "duplicate@127.0.0.1"
    ));
    assert!(matches!(
        LocalCluster::start_blocking(
            LocalClusterConfig::new(COOKIE).node("missing-host", VmConfig::new())
        ),
        Err(LocalClusterStartError::InvalidNodeName { name, .. }) if name == "missing-host"
    ));
}

struct FixtureLibrary {
    root: PathBuf,
}

impl FixtureLibrary {
    fn named_boot_probe() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "dreamvm-local-cluster-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let ebin = root.join("named_boot_probe-1.0.0").join("ebin");
        std::fs::create_dir_all(&ebin).expect("create fixture library");
        std::fs::write(
            ebin.join("named_boot_probe.beam"),
            dreamvm_test_fixtures::fixture_bytes("named_boot_probe"),
        )
        .expect("write committed identity probe");
        Self { root }
    }

    fn root(&self) -> &Path {
        &self.root
    }
}

impl Drop for FixtureLibrary {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
