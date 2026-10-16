//! Public named-node composition through the embedded `Vm` facade.

use std::error::Error;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_host_runtime::{
    BeamBootStage, BootError, SchedulerRuntimeService, SchedulerTopology, ShutdownOutcome, Vm,
    VmConfig, runtime_assembly,
};
use dreamvm_node::{EpmdStrategy, NamedNodeBootError, NamedNodeConfig, VmConfigNodeExt};
use dreamvm_sched::Scheduler;
use erly_epmd_tokio::{EpmdClient, PortResponse};
use erly_symbols::{Atom, NodeName};

const COOKIE: &str = "named_embed_cookie";

fn serial_test() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn private_node(name: &str, epmd: SocketAddr) -> NamedNodeConfig {
    NamedNodeConfig::new(NodeName::parse(name).unwrap(), COOKIE)
        .epmd(EpmdStrategy::Embedded, epmd)
        .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
}

#[test]
fn named_node_accepts_an_explicit_empty_authentication_cookie() -> Result<(), Box<dyn Error>> {
    let _serial = serial_test();
    let fixture = FixtureLibrary::named_boot_probe();
    let name = "empty_named_cookie@127.0.0.1";
    let vm = Vm::start_blocking(
        VmConfig::new().library_dir(fixture.root()).named_node(
            NamedNodeConfig::new(NodeName::parse(name)?, "")
                .epmd(EpmdStrategy::Embedded, unused_address())
                .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))),
        ),
    )?;
    let (observed, alive, cookie, creation, net_kernel): (Atom, bool, Atom, i64, bool) =
        vm.node().eval_blocking(
            "named_boot_probe",
            "identity",
            &[] as &[i64],
            Duration::from_secs(2),
        )?;
    assert_eq!(observed.as_str(), name);
    assert!(alive && net_kernel && creation > 0);
    assert_eq!(cookie.as_str(), "");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}

#[test]
fn named_node_config_debug_redacts_cookie() {
    let secret = "debug-output-must-not-contain-this-cookie";
    let debug = format!(
        "{:?}",
        NamedNodeConfig::new(NodeName::parse("debug_probe@127.0.0.1").unwrap(), secret)
            .visible(false)
            .longnames(true)
            .net_ticktime(30)
    );

    assert!(
        !debug.contains(secret),
        "cookie leaked through Debug: {debug}"
    );
    assert!(debug.contains("[REDACTED]"));
    assert!(debug.contains("debug_probe@127.0.0.1"));
    assert!(debug.contains("net_ticktime: 30"));
}

fn unused_address() -> SocketAddr {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .expect("reserve an ephemeral address");
    listener.local_addr().expect("read ephemeral address")
}

fn boot_error(config: VmConfig) -> BootError {
    match Vm::start_blocking(config) {
        Ok(vm) => {
            assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
            panic!("named node unexpectedly booted")
        }
        Err(error) => error,
    }
}

fn named_source(error: &BootError) -> &NamedNodeBootError {
    match error {
        BootError::Beam(source) if source.stage() == BeamBootStage::RuntimeService => source
            .as_runtime_service_source()
            .expect("runtime-service stage retains its source")
            .downcast_ref::<NamedNodeBootError>()
            .expect("runtime-service error retains the named-node source"),
        other => panic!("expected named-node runtime-service error, got {other:?}"),
    }
}

fn assert_identity(vm: &Vm, expected: &str) {
    assert_eq!(vm.node().name().as_str(), expected);
    assert_eq!(
        format!("{:?}", vm.node()),
        format!("Node {{ name: {expected:?}, .. }}")
    );
    let (node, alive, cookie, creation, net_kernel): (Atom, bool, Atom, i64, bool) = vm
        .node()
        .eval_blocking(
            "named_boot_probe",
            "identity",
            &[] as &[i64],
            Duration::from_secs(2),
        )
        .unwrap_or_else(|error| panic!("the committed BEAM identity probe: {error}"));

    assert_eq!(node.as_str(), expected);
    assert!(alive);
    assert_eq!(cookie.as_str(), COOKIE);
    assert!(creation > 0);
    assert!(net_kernel);
}

struct MemberService {
    events: Arc<Mutex<Vec<&'static str>>>,
}

impl SchedulerRuntimeService for MemberService {
    fn drive(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {}

    fn begin_shutdown(&mut self, _scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        self.events.lock().expect("events lock").push("begin");
    }

    fn finish_shutdown(
        self: Box<Self>,
        _scheduler: &mut Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
        self.events.lock().expect("events lock").push("finish");
    }
}

#[test]
fn named_distribution_composes_with_an_attached_vm_service() {
    let _serial = serial_test();
    let fixture = FixtureLibrary::named_boot_probe();
    let events = Arc::new(Mutex::new(Vec::new()));
    let service_events = Arc::clone(&events);
    let config = runtime_assembly::attach_runtime_service(
        VmConfig::new().library_dir(fixture.root()),
        move |_, _| {
            service_events.lock().expect("events lock").push("factory");
            Ok::<_, std::convert::Infallible>(MemberService {
                events: Arc::clone(&service_events),
            })
        },
    )
    .named_node(private_node("composed_embed@127.0.0.1", unused_address()));

    let vm = Vm::start_blocking(config).expect("composed named VM boots");
    assert_identity(&vm, "composed_embed@127.0.0.1");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(
        *events.lock().expect("events lock"),
        vec!["factory", "begin", "finish"]
    );
}

#[test]
fn owned_and_lent_vm_boot_with_vm_local_node_identity() {
    let _serial = serial_test();
    let fixture = FixtureLibrary::named_boot_probe();
    let owned_epmd = unused_address();
    let owned = Vm::start_blocking(
        VmConfig::new()
            .library_dir(fixture.root())
            .named_node(private_node("owned_embed@127.0.0.1", owned_epmd)),
    )
    .expect("owned named Vm boots");
    assert_identity(&owned, "owned_embed@127.0.0.1");
    assert_eq!(owned.stop_blocking(), ShutdownOutcome::Drained);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("lent runtime");
    let lent_epmd = unused_address();
    let lent = Vm::start_blocking(
        VmConfig::new()
            .tokio_handle(runtime.handle().clone())
            .library_dir(fixture.root())
            .named_node(private_node("lent_embed@127.0.0.1", lent_epmd)),
    )
    .expect("lent named Vm boots");
    assert_identity(&lent, "lent_embed@127.0.0.1");
    assert_eq!(lent.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(
        runtime.block_on(async { tokio::spawn(async { 42 }).await.unwrap() }),
        42,
        "stopping the VM does not stop a lent runtime"
    );
}

#[test]
fn static_named_vm_routes_plain_and_monitor_aliases() {
    let _serial = serial_test();
    let fixture = FixtureLibrary::named_boot_probe();
    let node_name = "alias_embed@127.0.0.1";
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(fixture.root())
            .named_node(private_node(node_name, unused_address())),
    )
    .expect("static named VM boots");

    let (
        plain_node,
        plain_delivery,
        plain_unalias,
        monitor_node,
        monitor_delivery,
        monitor_demonitor,
    ): (Atom, Atom, bool, Atom, Atom, bool) = vm
        .node()
        .eval_blocking(
            "named_boot_probe",
            "alias_roundtrip",
            &[] as &[i64],
            Duration::from_secs(2),
        )
        .unwrap_or_else(|error| panic!("the committed BEAM alias probe: {error}"));

    assert_eq!(plain_node.as_str(), node_name);
    assert_eq!(plain_delivery.as_str(), "delivered");
    assert!(plain_unalias);
    assert_eq!(monitor_node.as_str(), node_name);
    assert_eq!(monitor_delivery.as_str(), "delivered");
    assert!(monitor_demonitor);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn same_named_vms_on_private_epmds_stop_independently() {
    let _serial = serial_test();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("probe runtime");
    let epmd_a = unused_address();
    let epmd_b = unused_address();
    let first = Vm::start_blocking(
        VmConfig::new().named_node(private_node("isolated_embed@127.0.0.1", epmd_a)),
    )
    .expect("first named VM boots");
    let second = Vm::start_blocking(
        VmConfig::new().named_node(private_node("isolated_embed@127.0.0.1", epmd_b)),
    )
    .expect("second named VM boots");

    assert!(matches!(
        runtime
            .block_on(EpmdClient::new(epmd_a).port_please("isolated_embed"))
            .expect("first EPMD answers"),
        PortResponse::Found(_)
    ));
    assert!(matches!(
        runtime
            .block_on(EpmdClient::new(epmd_b).port_please("isolated_embed"))
            .expect("second EPMD answers"),
        PortResponse::Found(_)
    ));

    assert_eq!(first.stop_blocking(), ShutdownOutcome::Drained);
    TcpListener::bind(epmd_a).expect("the first VM released its EPMD listener");
    assert!(matches!(
        runtime
            .block_on(EpmdClient::new(epmd_b).port_please("isolated_embed"))
            .expect("second EPMD remains live"),
        PortResponse::Found(_)
    ));
    assert_eq!(second.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn listener_conflict_preserves_typed_source() {
    let _serial = serial_test();
    let occupied = TcpListener::bind(unused_address()).expect("occupy listener address");
    let listen_address = occupied.local_addr().expect("occupied address");
    let conflict = boot_error(
        VmConfig::new().named_node(
            private_node("listener_conflict@127.0.0.1", unused_address())
                .listen_address(listen_address),
        ),
    );
    assert!(matches!(
        named_source(&conflict),
        NamedNodeBootError::Node(_)
    ));
}

#[test]
fn named_distribution_boots_with_multiple_scheduler_workers() {
    let _serial = serial_test();
    let topology = SchedulerTopology::new(2).expect("valid scheduler topology");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .scheduler_topology(topology)
            .named_node(private_node("multi_embed@127.0.0.1", unused_address())),
    )
    .expect("named distribution supports the configured scheduler set");

    assert_eq!(vm.node().name().as_str(), "multi_embed@127.0.0.1");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn invalid_net_ticktime_is_a_typed_boot_error() {
    let _serial = serial_test();
    let error =
        boot_error(VmConfig::new().named_node(
            private_node("invalid_ticktime@127.0.0.1", unused_address()).net_ticktime(0),
        ));
    assert!(matches!(
        named_source(&error),
        NamedNodeBootError::InvalidNetTicktime { seconds: 0 }
    ));
}

#[test]
fn configured_net_ticktime_is_visible_to_beam() -> Result<(), Box<dyn Error>> {
    let _serial = serial_test();
    let Some(otp_lib) = otp_lib() else {
        eprintln!("SKIP: net_kernel tick-time proof needs the pinned OTP libraries");
        return Ok(());
    };
    let fixture = FixtureLibrary::named_boot_probe();
    for (name, configured) in [
        ("custom_ticktime@127.0.0.1", 7),
        ("maximum_ticktime@127.0.0.1", u32::MAX),
    ] {
        let vm = Vm::start_blocking(
            VmConfig::new()
                .library_dirs([otp_lib.clone(), fixture.root().to_path_buf()])
                .named_node(private_node(name, unused_address()).net_ticktime(configured)),
        )
        .expect("named VM with a custom tick time boots");

        let observed: i64 = vm
            .node()
            .eval_blocking(
                "named_boot_probe",
                "net_ticktime",
                &[] as &[i64],
                Duration::from_secs(2),
            )
            .expect("net_kernel reports the configured transport tick time");
        assert_eq!(observed, i64::from(configured));
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
    Ok(())
}

#[test]
fn embedded_named_vm_reports_its_configured_name_domain() -> Result<(), Box<dyn Error>> {
    let _serial = serial_test();
    let Some(otp_lib) = otp_lib() else {
        eprintln!("SKIP: net_kernel longnames proof needs the pinned OTP libraries");
        return Ok(());
    };

    for (name, longnames, expected) in [
        ("short_embed@127.0.0.1", false, "false"),
        ("long_embed@127.0.0.1", true, "true"),
    ] {
        let vm = Vm::start_blocking(
            VmConfig::new()
                .library_dir(&otp_lib)
                .named_node(private_node(name, unused_address()).longnames(longnames)),
        )?;
        let observed: Atom = vm.node().eval_blocking(
            "net_kernel",
            "longnames",
            &[] as &[i64],
            Duration::from_secs(2),
        )?;
        assert_eq!(observed.as_str(), expected);
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
    Ok(())
}

#[test]
fn a_second_named_node_is_a_typed_boot_conflict() {
    let _serial = serial_test();
    let first_epmd = unused_address();
    let second_epmd = unused_address();
    let error = boot_error(
        VmConfig::new()
            .named_node(private_node("duplicate_first@127.0.0.1", first_epmd))
            .named_node(private_node("duplicate_second@127.0.0.1", second_epmd)),
    );

    assert!(matches!(
        named_source(&error),
        NamedNodeBootError::NetKernelAlreadyRegistered
    ));
    TcpListener::bind(first_epmd).expect("boot conflict released the first named-node service");
    TcpListener::bind(second_epmd).expect("the rejected service did not retain its EPMD address");
}

#[test]
fn application_boot_failure_releases_named_node_resources() {
    let _serial = serial_test();
    let epmd = unused_address();
    let error = boot_error(
        VmConfig::new()
            .named_node(private_node("failed_app@127.0.0.1", epmd))
            .start_application("missing_application"),
    );
    assert!(matches!(
        error,
        BootError::Beam(ref source) if source.stage() == BeamBootStage::KernelApplication
    ));
    TcpListener::bind(epmd).expect("failed application boot released its embedded EPMD");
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
            ebin.join("named_boot_probe.app"),
            b"{application, named_boot_probe, [{vsn, \"1.0.0\"}, {modules, [named_boot_probe]}, {mod, {named_boot_probe, []}}, {applications, [kernel, stdlib]}]}.\n",
        )
        .expect("write application descriptor");
        std::fs::write(
            ebin.join("named_boot_probe.beam"),
            dreamvm_test_fixtures::fixture_bytes("named_boot_probe"),
        )
        .expect("write committed application callback");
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

fn otp_lib() -> Option<PathBuf> {
    // One resolver, which also rejects an unpinned release rather than letting
    // this quietly load another OTP's applications.
    match dreamvm_test_toolchain::OtpInstallation::discover() {
        Ok(otp) => Some(otp.root().join("lib")),
        Err(error) if error.is_absent() => None,
        Err(error) => panic!("{error}"),
    }
}

#[test]
fn application_callback_observes_named_identity_during_start() -> Result<(), Box<dyn Error>> {
    let _serial = serial_test();
    let Some(otp_lib) = otp_lib() else {
        eprintln!("SKIP: application ordering proof needs the pinned OTP libraries");
        return Ok(());
    };
    let fixture = FixtureLibrary::named_boot_probe();
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dirs([otp_lib, fixture.root().to_path_buf()])
            .named_node(private_node("app_boot@127.0.0.1", unused_address()))
            .start_application("named_boot_probe"),
    )?;
    assert_identity(&vm, "app_boot@127.0.0.1");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}

#[cfg(unix)]
mod foreign_crash_reports {
    use super::*;
    use dreamvm_host_runtime::{
        NoMessage, ServiceContext, ServiceSpec, TypedCallReply, TypedGenServer,
    };
    use dreamvm_term::OwnedTerm;
    use erly_etf::Term;
    use std::process::{Child, Command};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    static POLICY_DROPS: AtomicUsize = AtomicUsize::new(0);

    struct Policy;
    impl Drop for Policy {
        fn drop(&mut self) {
            POLICY_DROPS.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl TypedGenServer for Policy {
        type Calls = NoMessage;
        type Cast = NoMessage;
        type Info = NoMessage;

        fn handle_foreign_call(
            &mut self,
            request: OwnedTerm,
            context: &mut ServiceContext<'_>,
        ) -> TypedCallReply<OwnedTerm, Self> {
            assert_eq!(context.resource_owner().pid(), *context.self_pid());
            let decoded = dreamvm_etf::owned_to_etf(request).unwrap();
            let Term::Atom(request) = &decoded else {
                panic!("the hosted report fixture sends an atom request");
            };
            let function = match request.as_str() {
                "probe" => "probe",
                "crash_foreign_neighbours"
                | "crash_hidden_foreign_neighbours"
                | "crash_disconnected_foreign_neighbours" => "crash_with_foreign_neighbour",
                _ => panic!("unexpected hosted report request {request}"),
            };
            TypedCallReply::apply(
                Atom::known("convergence_hosted_application"),
                Atom::known(function),
                vec![],
                |_, result, _| TypedCallReply::Reply(result.expect("normal report policy result")),
            )
        }
    }

    fn prepare_policy(
        arguments: OwnedTerm,
        name: Atom,
        runtime: &tokio::runtime::Handle,
    ) -> Result<dreamvm_host_runtime::PlannedChild, dreamvm_sched::SelectedNativeChildFactoryRefusal>
    {
        drop(arguments);
        Ok(ServiceSpec::typed_async(|_| Box::pin(async { Policy }))
            .registered(name)
            .start(runtime))
    }
    dreamvm_host_runtime::inventory::submit! {
        dreamvm_host_runtime::CompiledNativeChildRegistration {
            name: "hosted_report_policy",
            prepare: prepare_policy,
        }
    }

    struct Peer(Child);
    impl Drop for Peer {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn native_crash_report_queries_visible_foreign_neighbour_as_original_caller() {
        check_foreign_neighbour("visible");
    }

    #[test]
    fn native_crash_report_omits_connected_hidden_foreign_neighbour() {
        check_foreign_neighbour("hidden");
    }

    #[test]
    fn native_crash_report_omits_disconnected_foreign_neighbour() {
        check_foreign_neighbour("disconnected");
    }

    fn check_foreign_neighbour(mode: &str) {
        let hidden = mode == "hidden";
        let function = if mode == "disconnected" {
            "run_disconnected_foreign_neighbours"
        } else {
            "run_foreign_neighbours"
        };
        let _serial = serial_test();
        POLICY_DROPS.store(0, Ordering::SeqCst);
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
        let scratch = tempfile::tempdir().unwrap();
        let ebin = scratch.path().join("convergence_hosted_application-1/ebin");
        std::fs::create_dir_all(&ebin).unwrap();
        for name in ["convergence_hosted_application", "convergence_mixed_target"] {
            std::fs::write(
                ebin.join(format!("{name}.beam")),
                dreamvm_test_fixtures::fixture_bytes(name),
            )
            .unwrap();
        }
        std::fs::write(ebin.join("convergence_hosted_application.app"), b"{application,convergence_hosted_application,[{vsn,\"1\"},{modules,[convergence_hosted_application,convergence_mixed_target]},{applications,[kernel,stdlib]},{mod,{convergence_hosted_application,[]}}]}.").unwrap();
        let epmd = dreamvm_test_epmd::EpmdGuard::start();
        let peer_name = format!("report_peer_{mode}_{}@127.0.0.1", std::process::id());
        let peer_stdout = scratch.path().join("peer.stdout");
        let peer_stderr = scratch.path().join("peer.stderr");
        let mut peer = Peer(
            Command::new(otp.executable("erl").unwrap())
                .env("ERL_EPMD_PORT", epmd.addr().port().to_string())
                .args(hidden.then_some("-hidden"))
                .args([
                    "+S",
                    "1:1",
                    "-noshell",
                    "-noinput",
                    "-no_dot_erlang",
                    "-name",
                    &peer_name,
                    "-setcookie",
                    COOKIE,
                    "-pa",
                ])
                .arg(&ebin)
                .args([
                    "-eval",
                    "io:format(\"FOREIGN_READY~n\"), receive after infinity -> ok end.",
                ])
                .stdout(std::fs::File::create(&peer_stdout).unwrap())
                .stderr(std::fs::File::create(&peer_stderr).unwrap())
                .spawn()
                .unwrap(),
        );
        let ready = Instant::now() + Duration::from_secs(5);
        while !std::fs::read_to_string(&peer_stdout)
            .unwrap()
            .contains("FOREIGN_READY")
        {
            assert!(
                peer.0.try_wait().unwrap().is_none(),
                "foreign peer exited: {}",
                std::fs::read_to_string(&peer_stderr).unwrap()
            );
            assert!(
                Instant::now() < ready,
                "foreign peer did not enter its original receive"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let stock_name = format!("report_stock_{}@127.0.0.1", std::process::id());
        let expression = format!(
            r#"{{ok,_}}=application:ensure_all_started(convergence_hosted_application), io:format("FOREIGN_REPORT=~w~n",[convergence_hosted_application:{function}('{peer_name}')]), halt()."#
        );
        let stock = Command::new("timeout")
            .arg("20s")
            .arg(otp.executable("erl").unwrap())
            .env("ERL_EPMD_PORT", epmd.addr().port().to_string())
            .args([
                "+S",
                "2:2",
                "-noshell",
                "-noinput",
                "-no_dot_erlang",
                "-name",
                &stock_name,
                "-setcookie",
                COOKIE,
                "-pa",
            ])
            .arg(&ebin)
            .args(["-eval", &expression])
            .output()
            .unwrap();
        assert!(
            stock.status.success(),
            "OTP foreign report: stdout={} stderr={}",
            String::from_utf8_lossy(&stock.stdout),
            String::from_utf8_lossy(&stock.stderr)
        );
        assert!(
            String::from_utf8_lossy(&stock.stdout)
                .lines()
                .any(|line| line == "FOREIGN_REPORT={true,true,true,true}"),
            "OTP full report and original RPC caller: {}",
            String::from_utf8_lossy(&stock.stdout)
        );
        let name = format!("report_native_{}@127.0.0.1", std::process::id());
        let vm = Vm::start_blocking(
            VmConfig::new()
                .library_dirs([otp.root().join("lib"), scratch.path().to_path_buf()])
                .named_node(
                    NamedNodeConfig::new(NodeName::parse(&name).unwrap(), COOKIE)
                        .epmd(EpmdStrategy::External, epmd.addr())
                        .listen_address(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))),
                )
                .start_application("convergence_hosted_application"),
        )
        .expect("named VM starts its original application service");
        let report = vm.node().eval_selected_sources_blocking(
            "convergence_hosted_application",
            function,
            vec![dreamvm_nif::SelectedEncodeSource::from_owned(
                Atom::from_utf8(peer_name.as_bytes()).unwrap(),
            )],
            Duration::from_secs(20),
        );
        let policy_drops = POLICY_DROPS.load(Ordering::SeqCst);
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        let report = report.unwrap_or_else(|error| {
            if let dreamvm_host_runtime::EvalError::Raised(exception) = error {
                panic!(
                    "foreign report raised {:?}: {:?}, stack {:?}",
                    exception.class,
                    dreamvm_etf::owned_to_etf(exception.reason),
                    dreamvm_etf::owned_to_etf(exception.stacktrace)
                );
            }
            panic!("foreign report failed: {error:?}");
        });
        assert_eq!(
            dreamvm_etf::owned_to_etf(report).unwrap(),
            Term::Tuple(vec![Term::Atom(Atom::known("true")); 4])
        );
        assert_eq!(
            policy_drops, 2,
            "failed original and stopped replacement retire before VM close"
        );
    }
}
