//! Original owned I/O cleanup after leaving its admitting runtime context.
#![cfg(all(feature = "beam", feature = "test-observability", unix))]

use std::io::Read;
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::OwnedTerm;
use erly_etf::Term;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);

fn drive_readiness(
    scheduler: &mut Scheduler,
    listener: &TcpListener,
    owner: &dreamvm_term::Pid,
    wait_parked: bool,
) -> (TcpStream, Term) {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + TIMEOUT;
    let mut peer = None;
    let mut packet = Vec::new();
    let mut parked_marker = false;
    loop {
        let result = match scheduler.run_one() {
            RunResult::Exception(
                _,
                dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception),
            ) => {
                let (class, _, reason, stacktrace) = exception.into_parts();
                panic!(
                    "original resource owner raised {class:?}: {:?}, {:?}",
                    dreamvm_etf::owned_to_etf(reason),
                    dreamvm_etf::owned_to_etf(stacktrace)
                );
            }
            other => other,
        };
        assert!(
            !matches!(result, RunResult::Exception(..) | RunResult::Exited(..)),
            "the original resource owner failed before readiness: {result:?}"
        );
        if peer.is_none() {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(true).unwrap();
                    peer = Some(stream);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("accept original resource connection: {error}"),
            }
        }
        if let Some(stream) = &mut peer {
            let mut bytes = [0; 256];
            match stream.read(&mut bytes) {
                Ok(0) => panic!("the original resource connection closed before readiness"),
                Ok(count) => packet.extend_from_slice(&bytes[..count]),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("read original readiness: {error}"),
            }
            if packet.len() >= 4 {
                let size = u32::from_be_bytes(packet[..4].try_into().unwrap()) as usize;
                assert!(size <= 4096, "the real readiness tuple is bounded");
                if packet.len() == size + 4 {
                    if !wait_parked {
                        return (
                            peer.unwrap(),
                            erly_etf::decode_with_prefix(&packet[4..]).unwrap(),
                        );
                    }
                    if !parked_marker {
                        let parked_with_marker = scheduler.test_with_resident(owner, |process| {
                            process.status == dreamvm_process::ProcessStatus::Waiting
                                && !process.synchronous_port_call
                                && process.pending_trap.is_none()
                                && !process.has_staged_arrival()
                                && process.inbox.message_len() > 0
                                && !process.inbox.has_unscanned_message()
                        }) == Some(true);
                        if parked_with_marker {
                            match scheduler.test_take_mailbox_message(owner) {
                                Ok(Some(message)) => {
                                    parked_marker |=
                                        message.as_portable_atom().is_some_and(|atom| {
                                            atom.as_str() == "resource_close_waiting"
                                        });
                                }
                                Ok(None) => {}
                                Err(
                                    dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                                        dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
                                    ),
                                ) => {}
                                Err(error) => panic!("observe the actual parked marker: {error:?}"),
                            }
                        }
                    }
                    if !parked_marker
                        || !scheduler.test_at_receive_boundary(
                            owner,
                            "native_resource_shutdown",
                            "hold",
                            2,
                        )
                    {
                        assert!(
                            Instant::now() < deadline,
                            "the resource owner never parked after its send"
                        );
                        continue;
                    }
                    return (
                        peer.unwrap(),
                        erly_etf::decode_with_prefix(&packet[4..]).unwrap(),
                    );
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "the original process never published readiness: {result:?}"
        );
        std::thread::yield_now();
    }
}

fn await_rebind<T>(bind: impl Fn() -> std::io::Result<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match bind() {
            Ok(socket) => return socket,
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                assert!(
                    Instant::now() < deadline,
                    "the original address never released"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("rebind original address: {error}"),
        }
    }
}

fn await_marker(marker: &Path) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match std::fs::read(marker) {
            Ok(contents) if contents == b"closed" => return,
            Ok(contents) if contents.is_empty() => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            other => panic!("observe original OS-port EOF: {other:?}"),
        }
        assert!(
            Instant::now() < deadline,
            "the original OS port never closed stdin"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn owner_exit_closes_admitted_resources_without_an_entered_runtime() {
    assert_live_resource_close(false, false);
}

#[test]
fn scheduler_drop_closes_admitted_resources_without_an_entered_runtime() {
    assert_live_resource_close(true, false);
}

#[test]
fn owner_exit_retires_in_flight_socket_reply_without_an_entered_runtime() {
    assert_live_resource_close(false, true);
}

fn assert_live_resource_close(drop_scheduler: bool, in_flight_reply: bool) {
    assert!(tokio::runtime::Handle::try_current().is_err());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let entered = runtime.enter();
    let scratch = std::env::temp_dir().join(format!(
        "dreamvm-direct-close-{}-{drop_scheduler}-{in_flight_reply}",
        std::process::id()
    ));
    std::fs::create_dir_all(&scratch).unwrap();
    let marker = scratch.join("port-closed");
    let _ = std::fs::remove_file(&marker);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    let mut scheduler = Scheduler::new(AtomTable::default(), table).unwrap();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().unwrap();
    for path in otp.ebin_dirs().unwrap() {
        scheduler.code_path_mut().add_pathz(path);
    }
    let repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang")).unwrap();
    let erlang =
        dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
    scheduler
        .activate_portable_module(Arc::new(erlang))
        .unwrap();
    let atoms = scheduler.arc_atom_table();
    let keys =
        dreamvm_sched::kernel_app_keys_from_code_path(&scheduler.code_path(), &atoms).unwrap();
    let kernel = dreamvm_sched::pack_app_descriptor_etf("kernel", &keys, &atoms).unwrap();
    dreamvm_sched::BootExecutor::new(&mut scheduler)
        .run(&dreamvm_code_server::BootScript {
            name: "resource-close-original-owner".into(),
            version: "1".into(),
            instructions: vec![
                dreamvm_code_server::BootInstruction::KernelProcess(
                    dreamvm_code_server::KernelProcessEntry {
                        name: Atom::known("application_controller"),
                        module: Atom::known("application_controller"),
                        function: Atom::known("start"),
                        args: vec![kernel],
                    },
                ),
                dreamvm_code_server::BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
                    module: Atom::known("inet_db"),
                    function: Atom::known("start"),
                    args: vec![],
                }),
            ],
        })
        .unwrap();
    let mut resource_module = None;
    for name in ["otp/lists", "native_resource_shutdown"] {
        let source = dreamvm_test_fixtures::fixture_bytes(name);
        let repr = dreamvm_loader::parse_beam(source).unwrap();
        let module =
            dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let owner = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        if name == "native_resource_shutdown" {
            resource_module = Some(owner);
        }
    }
    let function = scheduler.atom_table().intern("hold").unwrap();
    let pid = scheduler.spawn_activated_module(
        resource_module.expect("the real resource fixture is loaded"),
        EntryPoint {
            function,
            args: vec![
                OwnedTerm::portable_small(i64::from(listener.local_addr().unwrap().port()))
                    .unwrap(),
                OwnedTerm::portable_atom(
                    Atom::from_utf8(marker.to_str().unwrap().as_bytes()).unwrap(),
                ),
            ],
        },
        SpawnOpts::default(),
    );
    let deliveries = scheduler.socket_delivery_registry();
    if in_flight_reply {
        // The send task can publish between any two scheduler turns. Keep its
        // actual reply in the original queue until the owner is closing, so a
        // readiness-observation turn cannot consume the incident's source.
        deliveries.test_hold_inet_replies(Some(pid.clone()));
    }
    let (mut peer, ready) = drive_readiness(&mut scheduler, &listener, &pid, !in_flight_reply);
    if in_flight_reply {
        let deadline = Instant::now() + TIMEOUT;
        while deliveries.test_pending_inet_reply_count(&pid) == 0 {
            assert!(
                Instant::now() < deadline,
                "the actual send reply never queued"
            );
            std::thread::yield_now();
        }
        assert_eq!(deliveries.test_pending_inet_reply_count(&pid), 1);
    }
    let Term::Tuple(fields) = &ready else {
        panic!("original readiness tuple");
    };
    assert!(matches!(&fields[0], Term::Atom(tag) if tag.as_str() == "ready"));
    assert_eq!(fields[1], Term::Pid(pid.to_erly()));
    assert!(matches!(&fields[4], Term::Atom(value) if value.as_str() == "true"));
    let Term::Integer(tcp) = fields[2] else {
        panic!("listener port");
    };
    let Term::Integer(udp) = fields[3] else {
        panic!("datagram port");
    };
    let tcp = u16::try_from(tcp).unwrap();
    let udp = u16::try_from(udp).unwrap();
    assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, tcp)).is_err());
    assert!(UdpSocket::bind((Ipv4Addr::LOCALHOST, udp)).is_err());
    assert!(!marker.exists());
    drop(entered);
    assert!(tokio::runtime::Handle::try_current().is_err());
    let mut retained_scheduler = Some(scheduler);
    if drop_scheduler {
        drop(retained_scheduler.take());
    } else {
        let scheduler = retained_scheduler.as_mut().unwrap();
        scheduler.terminate_process(&pid, ExitReason::Normal);
        if in_flight_reply {
            deliveries.test_hold_inet_replies(None);
        }
        let deadline = Instant::now() + TIMEOUT;
        while scheduler.test_contains_resident(&pid) {
            let result = scheduler.run_one();
            assert!(
                Instant::now() < deadline,
                "original owner exit never settled outside its runtime: {result:?}"
            );
            std::thread::yield_now();
        }
    }
    if in_flight_reply {
        assert_eq!(deliveries.test_pending_inet_reply_count(&pid), 0);
    }
    peer.set_nonblocking(false).unwrap();
    peer.set_read_timeout(Some(TIMEOUT)).unwrap();
    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    let _tcp = await_rebind(|| TcpListener::bind((Ipv4Addr::LOCALHOST, tcp)));
    let _udp = await_rebind(|| UdpSocket::bind((Ipv4Addr::LOCALHOST, udp)));
    await_marker(&marker);
    assert!(tokio::runtime::Handle::try_current().is_err());
    std::fs::remove_dir_all(&scratch).unwrap();
    drop(retained_scheduler);
    drop(runtime);
}
