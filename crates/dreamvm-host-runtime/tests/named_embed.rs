//! Named-node EPMD strategy, registration reporting, and port-release contracts.

#![cfg(feature = "cluster")]
#![forbid(unsafe_code)]

use std::error::Error;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::time::Duration;

use dreamvm_cluster::{EpmdOwnership, EpmdStartError, EpmdStrategy};
use dreamvm_host_runtime::embedded_node::{NamedNodeConfig, NamedNodeError, NamedVm};
use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig, VmNodeExt};
use erly_epmd::tokio::EpmdClient;
use erly_symbols::NodeName;

const COOKIE: &str = "named-embed-cookie";

/// A named node hosted on its own private EPMD at an OS-assigned loopback
/// port, the shape the private strategy exists for.
fn private_epmd_node(name: &str) -> NamedNodeConfig {
    NamedNodeConfig::new(NodeName::parse(name).expect("valid node name"), COOKIE)
        .epmd(
            EpmdStrategy::Private,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        )
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
}

fn expect_private_epmd(vm: &Vm) -> SocketAddr {
    let Some((address, EpmdOwnership::Embedded)) = vm.named_node_epmd() else {
        panic!("a private named VM must report the EPMD it registered with");
    };
    assert_eq!(
        address.ip(),
        IpAddr::from([127, 0, 0, 1]),
        "the reported address keeps the configured registration address"
    );
    assert_ne!(address.port(), 0, "the reported port is the bound one");
    address
}

fn names_list_node(address: SocketAddr, name: &str, runtime: &tokio::runtime::Runtime) {
    let names = runtime
        .block_on(EpmdClient::new(address).names())
        .expect("the reported EPMD answers a names request");
    assert!(
        names.entries.iter().any(|entry| entry.name == name),
        "the reported EPMD must list {name}, got {:?}",
        names.entries
    );
}

/// The port the accessor reports is released again: a TCP connect is refused
/// and the port binds as a fresh listener.
fn assert_port_is_free(address: SocketAddr) {
    let connect = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(1));
    assert!(
        connect.is_err(),
        "a TCP connect to the released port must be refused"
    );
    let bind = TcpListener::bind(address);
    assert!(bind.is_ok(), "the released port must bind again");
    drop(bind);
}

#[test]
fn a_vm_without_a_named_node_reports_no_epmd() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("plain VM boots");
    assert!(vm.named_node_epmd().is_none());
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn a_private_named_vm_reports_the_epmd_it_registered_with() -> Result<(), Box<dyn Error>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("probe runtime");
    let vm = NamedVm::start_blocking(
        VmConfig::new(),
        private_epmd_node("private_report@127.0.0.1"),
    )
    .expect("private named VM boots");

    let address = expect_private_epmd(vm.vm());
    assert_eq!(
        vm.named_node_epmd(),
        Some((address, EpmdOwnership::Embedded))
    );
    names_list_node(address, "private_report", &runtime);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}

#[test]
fn an_external_named_vm_reports_the_daemon_it_registered_with() -> Result<(), Box<dyn Error>> {
    let owner = NamedVm::start_blocking(VmConfig::new(), private_epmd_node("epmd_owner@127.0.0.1"))
        .expect("owner VM boots");
    let owner_epmd = expect_private_epmd(owner.vm());

    let guest = NamedVm::start_blocking(
        VmConfig::new(),
        NamedNodeConfig::new(
            NodeName::parse("epmd_guest@127.0.0.1").expect("valid node name"),
            COOKIE,
        )
        .epmd(EpmdStrategy::External, owner_epmd)
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))),
    )
    .expect("guest VM boots");

    assert_eq!(
        guest.vm().named_node_epmd(),
        Some((owner_epmd, EpmdOwnership::External))
    );

    assert_eq!(guest.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(owner.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}

/// One `NamedNodeConfig` boots two named VMs, so what a running VM reports
/// must be collected per boot rather than shared through the config.
#[test]
fn one_config_started_twice_reports_one_epmd_per_vm() -> Result<(), Box<dyn Error>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("probe runtime");
    let node_cfg = private_epmd_node("cloned_boot@127.0.0.1");
    let first =
        NamedVm::start_blocking(VmConfig::new(), node_cfg.clone()).expect("first cloned VM boots");
    let second =
        NamedVm::start_blocking(VmConfig::new(), node_cfg).expect("second cloned VM boots");

    let first_address = expect_private_epmd(first.vm());
    let second_address = expect_private_epmd(second.vm());
    assert_ne!(
        first_address, second_address,
        "each VM reports its own daemon, not a value shared through the config"
    );
    names_list_node(first_address, "cloned_boot", &runtime);
    names_list_node(second_address, "cloned_boot", &runtime);

    assert_eq!(first.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(second.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}

/// A private EPMD stops with its VM on an owned runtime.
#[test]
fn stopping_a_private_vm_releases_its_epmd_port_on_an_owned_runtime() -> Result<(), Box<dyn Error>>
{
    let vm = NamedVm::start_blocking(VmConfig::new(), private_epmd_node("stop_owned@127.0.0.1"))
        .expect("private named VM boots");
    let address = expect_private_epmd(vm.vm());

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    assert_port_is_free(address);
    Ok(())
}

/// A private EPMD stops with its VM on a lent runtime (catching any leaked task
/// that would otherwise survive because the lent runtime stays alive).
#[test]
fn stopping_a_private_vm_releases_its_epmd_port_on_a_lent_runtime() -> Result<(), Box<dyn Error>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("lent runtime");
    let vm = NamedVm::start_blocking(
        VmConfig::new().tokio_handle(runtime.handle().clone()),
        private_epmd_node("stop_lent@127.0.0.1"),
    )
    .expect("private named VM boots");
    let address = expect_private_epmd(vm.vm());

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    assert_port_is_free(address);
    Ok(())
}

/// Dropping a `NamedVm` without calling `stop` on a lent runtime still releases
/// its private EPMD port before `drop` returns.
#[test]
fn dropping_a_private_vm_releases_its_epmd_port() -> Result<(), Box<dyn Error>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("lent runtime");
    let vm = NamedVm::start_blocking(
        VmConfig::new().tokio_handle(runtime.handle().clone()),
        private_epmd_node("drop_lent@127.0.0.1"),
    )
    .expect("private named VM boots");
    let address = expect_private_epmd(vm.vm());

    drop(vm);
    assert_port_is_free(address);
    Ok(())
}

#[test]
fn private_epmd_conflict_preserves_typed_source() {
    let owner = NamedVm::start_blocking(VmConfig::new(), private_epmd_node("conflict_a@127.0.0.1"))
        .expect("owner VM boots");
    let taken = expect_private_epmd(owner.vm());

    let err = NamedVm::start_blocking(
        VmConfig::new(),
        NamedNodeConfig::new(
            NodeName::parse("conflict_b@127.0.0.1").expect("valid node name"),
            COOKIE,
        )
        .epmd(EpmdStrategy::Private, taken)
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))),
    )
    .expect_err("second private EPMD at the same address must fail");

    assert!(
        matches!(
            err,
            NamedNodeError::Epmd(EpmdStartError::Bind { address, .. }) if address == taken
        ),
        "expected typed EpmdStartError::Bind at {taken}, got {err:?}"
    );
    assert_eq!(owner.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn named_node_config_debug_redacts_every_cookie() {
    let peer = NodeName::parse("peer@127.0.0.1").expect("valid node name");
    let config = NamedNodeConfig::new(
        NodeName::parse("debug@127.0.0.1").expect("valid node name"),
        "default-secret",
    )
    .peer_cookie(peer, "peer-secret");
    let shown = format!("{config:?}");
    assert!(shown.contains("debug@127.0.0.1"), "{shown}");
    assert!(shown.contains("peer@127.0.0.1"), "{shown}");
    assert!(!shown.contains("default-secret"), "{shown}");
    assert!(!shown.contains("peer-secret"), "{shown}");
}

/// A stray message sent to the membership service's registered name is
/// dropped, and `dreamvm_cluster:members/0` keeps answering.
#[cfg(feature = "beam-core")]
#[test]
fn membership_service_survives_a_stray_message() {
    let vm = NamedVm::start_blocking(VmConfig::new(), private_epmd_node("stray@127.0.0.1"))
        .expect("private named VM boots");
    vm.node()
        .send_blocking("__dreamvm_cluster_members", 42_i64)
        .expect("the membership service is registered");
    let members: Vec<erly_symbols::Atom> = vm
        .node()
        .eval_blocking(
            "dreamvm_cluster",
            "members",
            &[] as &[i64],
            Duration::from_secs(5),
        )
        .expect("dreamvm_cluster:members/0 answers after a stray message");
    assert_eq!(
        members
            .iter()
            .map(erly_symbols::Atom::as_str)
            .collect::<Vec<_>>(),
        ["stray@127.0.0.1"]
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// QUIC carries its own TLS settings, so a node configured with both
/// transports is rejected before it registers or listens.
#[cfg(all(feature = "tls", feature = "quic"))]
#[test]
fn tls_and_quic_together_are_rejected() {
    use dreamvm_cluster::{DistNodeError, NodeQuicConfig, NodeTlsConfig};

    let tls = NodeTlsConfig::mutual_auth("cert.pem", "key.pem", "ca.pem");
    let err = NamedVm::start_blocking(
        VmConfig::new(),
        private_epmd_node("both@127.0.0.1")
            .tls(tls.clone())
            .quic(NodeQuicConfig::new(tls)),
    )
    .expect_err("tls and quic together must be rejected");
    assert!(
        matches!(err, NamedNodeError::Node(DistNodeError::InvalidConfig(_))),
        "expected InvalidConfig, got {err:?}"
    );
}

/// An application that takes the membership service's registered name while
/// the VM boots fails the named start with the typed spawn error, and the
/// listener and the owned EPMD are released by the time start returns.
#[cfg(feature = "beam-core")]
#[tokio::test(flavor = "current_thread")]
async fn a_taken_membership_name_fails_start_and_releases_the_node() {
    use std::process::Command;

    use dreamvm_host_runtime::SpawnError;
    use dreamvm_test::toolchain::{OtpInstallation, output_bounded};

    const APP: &str = "membership_squatter";
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join(format!("{APP}.erl"));
    std::fs::write(
        &source,
        format!(
            "-module({APP}).\n\
             -behaviour(application).\n\
             -export([start/2, stop/1]).\n\
             start(_Type, _Args) ->\n    \
                 Pid = spawn(fun() -> receive stop -> ok end end),\n    \
                 true = register('__dreamvm_cluster_members', Pid),\n    \
                 {{ok, Pid}}.\n\
             stop(_State) -> ok.\n"
        ),
    )
    .expect("write the application module");
    std::fs::write(
        dir.path().join(format!("{APP}.app")),
        format!(
            "{{application, {APP}, [{{vsn, \"1\"}}, {{modules, [{APP}]}}, {{registered, []}}, \
             {{applications, [kernel, stdlib]}}, {{mod, {{{APP}, []}}}}]}}.\n"
        ),
    )
    .expect("write the application resource file");
    let mut erlc = Command::new(otp.executable("erlc").expect("erlc"));
    erlc.arg("-o").arg(dir.path()).arg(&source);
    let out = output_bounded(&mut erlc, Duration::from_secs(30));
    assert!(
        out.status.success(),
        "erlc failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let free_port = || {
        TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|listener| listener.local_addr())
            .expect("a free loopback port")
    };
    let (epmd, listen) = (free_port(), free_port());
    let err = NamedVm::start(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .library_dir(dir.path())
            .start_application(APP),
        NamedNodeConfig::new(
            NodeName::parse("squatted@127.0.0.1").expect("valid node name"),
            COOKIE,
        )
        .epmd(EpmdStrategy::Private, epmd)
        .listen(listen),
    )
    .await
    .expect_err("the membership name is taken");
    assert!(
        matches!(
            err,
            NamedNodeError::Membership(SpawnError::AlreadyStarted { .. })
        ),
        "expected the typed membership spawn error, got {err:?}"
    );
    assert_port_is_free(listen);
    assert_port_is_free(epmd);
}
