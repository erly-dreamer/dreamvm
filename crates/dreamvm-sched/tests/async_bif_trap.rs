//! Real passive TCP calls retain selected trap holders and resume under their owner.

#![cfg(feature = "test-observability")]

use std::io::Write;
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_process::{ExitReason, ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, OwnedTermRolePath, PreparedTermBuildPlan};
use erly_etf::Term;
use erly_symbols::Atom;

fn trap_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("I/O runtime")
}

fn scheduler() -> (Scheduler, Arc<ActivatedExecutionModule>) {
    // Genuine gen startup invokes the canonical native lists:keyfind provider.
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    // Scheduler assembly links the inet inventory with its per-VM registry.
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("async_bif_trap"))
        .expect("parse committed passive TCP fixture");
    let module = dreamvm_ir::lower(&repr, &table).expect("lower passive TCP fixture");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
    activate_otp_wrappers(&mut scheduler);
    // Public gen_tcp defaults belong to the real inet_db process, normally
    // initialized by kernel boot before any socket request.
    // inet_config reads application environment through the real AC owner.
    let atoms = scheduler.arc_atom_table();
    let kernel_keys = dreamvm_sched::kernel_app_keys_from_code_path(&scheduler.code_path(), &atoms)
        .expect("kernel.app on the genuine OTP code path");
    let packed_kernel = dreamvm_sched::pack_app_descriptor_etf("kernel", &kernel_keys, &atoms)
        .expect("pack the original kernel application descriptor");
    dreamvm_sched::BootExecutor::new(&mut scheduler)
        .run(&dreamvm_code_server::BootScript {
            name: "inet-db-passive-trap-startup".into(),
            version: "1.0".into(),
            instructions: vec![
                dreamvm_code_server::BootInstruction::KernelProcess(
                    dreamvm_code_server::KernelProcessEntry {
                        name: erly_symbols::Atom::from_utf8(b"application_controller")
                            .expect("AC atom"),
                        module: erly_symbols::Atom::from_utf8(b"application_controller")
                            .expect("AC atom"),
                        function: erly_symbols::Atom::from_utf8(b"start").expect("start atom"),
                        args: vec![packed_kernel],
                    },
                ),
                dreamvm_code_server::BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
                    module: Atom::from_utf8(b"inet_db").expect("module atom"),
                    function: Atom::from_utf8(b"start").expect("function atom"),
                    args: vec![],
                }),
            ],
        })
        .unwrap_or_else(|error| match error {
            dreamvm_sched::BootExecError::ApplyFailed {
                module,
                function,
                arity,
                reason,
            } => {
                let original = dreamvm_etf::owned_to_etf(reason)
                    .expect("project original inet_db boot exception");
                panic!("inet_db startup {module}:{function}/{arity} failed: {original:?}");
            }
            other => panic!("inet_db startup failed: {other}"),
        });
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact TCP fixture");
    (scheduler, module)
}

fn activate_otp_wrappers(scheduler: &mut Scheduler) {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the pinned OTP paths supply genuine classic inet wrappers");
    for ebin in otp.ebin_dirs().expect("pinned OTP library paths") {
        scheduler.code_path_mut().add_pathz(ebin);
    }
    for fixture in ["otp/erlang", "otp/erts_internal"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
            .expect("parse pinned OTP wrappers");
        let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
            .expect("lower pinned OTP wrappers");
        scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate exact OTP wrapper owner");
    }
}

fn build_argument(scheduler: &mut Scheduler, plan: PreparedTermBuildPlan) -> OwnedTerm {
    let atom_table = Arc::clone(&scheduler.arc_environment().atom_table);
    let (argument, incident) = scheduler
        .test_with_resident_ops(|ops| {
            ops.with_term_domain_lease(|lease| {
                dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(lease, plan, |atom: Atom| {
                    atom_table.intern(atom.as_str())
                })
            })
        })
        .expect("build argument in exact scheduler VM");
    assert!(!incident);
    argument
}

fn pid_argument(scheduler: &mut Scheduler, pid: dreamvm_term::Pid) -> OwnedTerm {
    build_argument(
        scheduler,
        PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.pid(pid)?;
            builder.select_result(value)
        })
        .expect("prepare PID argument"),
    )
}

fn binary_argument(scheduler: &mut Scheduler, bytes: &[u8]) -> OwnedTerm {
    build_argument(
        scheduler,
        PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes.to_vec()))?;
            builder.select_result(value)
        })
        .expect("prepare binary argument"),
    )
}

fn atom(name: &str) -> OwnedTerm {
    OwnedTerm::portable_atom(Atom::from_utf8(name.as_bytes()).expect("atom"))
}

fn spawn(
    scheduler: &mut Scheduler,
    module: &Arc<ActivatedExecutionModule>,
    function: &str,
    args: Vec<OwnedTerm>,
) -> dreamvm_term::Pid {
    let function = scheduler.atom_table().intern(function).expect("entry atom");
    scheduler.spawn_activated_module(
        Arc::clone(module),
        EntryPoint { function, args },
        SpawnOpts::default(),
    )
}

fn drive_until_exit(scheduler: &mut Scheduler, pid: &dreamvm_term::Pid, slots: usize) -> OwnedTerm {
    let deadline = Instant::now() + Duration::from_secs(2);
    for _ in 0..slots {
        assert!(
            Instant::now() < deadline,
            "trap terminal exceeded two seconds"
        );
        match scheduler.run_one() {
            RunResult::Exited(done, SchedulerExitReason::Normal, value) if done == *pid => {
                return value;
            }
            RunResult::Exited(done, reason, _) if done == *pid => {
                panic!("trap caller exits abnormally: {reason:?}")
            }
            RunResult::Exception(done, error) if done == *pid => {
                panic!("trap caller raises: {error:?}")
            }
            RunResult::Drained => scheduler.park_for_io_public(1),
            _ => {}
        }
    }
    panic!("trap caller did not complete within {slots} slots");
}

fn take_message(scheduler: &mut Scheduler, owner: &dreamvm_term::Pid) -> Option<OwnedTerm> {
    for _ in 0..64 {
        match scheduler.test_take_mailbox_message(owner) {
            Ok(message) => return message,
            Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(error) => panic!("mailbox detach failed: {error:?}"),
        }
    }
    panic!("mailbox detach did not finish within 64 steps")
}

fn fields(source: OwnedTerm, count: usize) -> Vec<OwnedTerm> {
    let paths = (0..count)
        .map(|index| {
            OwnedTermRolePath::root()
                .tuple_field(index)
                .expect("field path")
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    source
        .select_same_backing_roles(paths)
        .unwrap_or_else(|_| panic!("select original tuple fields"))
        .into_roles()
}

fn wait_message(scheduler: &mut Scheduler, owner: &dreamvm_term::Pid) -> OwnedTerm {
    let deadline = Instant::now() + Duration::from_secs(2);
    for _ in 0..1000 {
        assert!(
            Instant::now() < deadline,
            "socket setup exceeded two seconds"
        );
        let _ = scheduler.run_one();
        if let Some(message) = take_message(scheduler, owner) {
            return message;
        }
        scheduler.park_for_io_public(1);
    }
    panic!("socket setup did not publish its original reply")
}

fn assert_classic_port(source: &OwnedTerm) {
    assert!(matches!(
        dreamvm_etf::owned_to_etf(source.clone()).expect("project canonical classic Port"),
        Term::Port(_)
    ));
}

fn setup_recv(
    mode: &str,
) -> (
    Scheduler,
    Arc<ActivatedExecutionModule>,
    dreamvm_term::Pid,
    TcpStream,
    OwnedTerm,
) {
    let (mut scheduler, module) = scheduler();
    let observer = scheduler.test_admit_resident(SpawnOpts::default());
    let parent = pid_argument(&mut scheduler, observer.clone());
    let receiver = spawn(
        &mut scheduler,
        &module,
        "receive_one",
        vec![parent, atom(mode)],
    );
    let listening = dreamvm_etf::owned_to_etf(wait_message(&mut scheduler, &observer))
        .expect("project port notification");
    let Term::Tuple(reply) = &listening else {
        panic!("expected listening tuple: {listening:?}")
    };
    assert_eq!(reply[0], Term::Atom(Atom::known("listening")));
    let port = match reply[1] {
        Term::Integer(port) => u16::try_from(port).unwrap(),
        Term::SmallInteger(port) => u16::from(port),
        _ => panic!("invalid TCP port"),
    };
    let client = TcpStream::connect(("127.0.0.1", port)).expect("connect real client");
    let mut accepted = fields(wait_message(&mut scheduler, &observer), 2);
    assert_eq!(
        accepted.remove(0).as_portable_atom().map(Atom::as_str),
        Some("accepted")
    );
    let socket = accepted.remove(0);
    assert_classic_port(&socket);
    for _ in 0..100 {
        if scheduler.test_with_resident(&receiver, |p| p.status.clone())
            == Some(ProcessStatus::TrapWaiting)
        {
            break;
        }
        let _ = scheduler.run_one();
    }
    assert!(
        matches!(
            scheduler.test_with_resident(&receiver, |p| p.status.clone()),
            Some(ProcessStatus::TrapWaiting | ProcessStatus::Waiting)
        ),
        "a blocked call keeps its caller parked"
    );
    (scheduler, module, receiver, client, socket)
}

fn assert_ok_bytes(result: OwnedTerm, bytes: &[u8]) {
    let result = dreamvm_etf::owned_to_etf(result).expect("project recv result");
    assert_eq!(
        result,
        Term::Tuple(vec![
            Term::Atom(Atom::known("ok")),
            Term::Binary(bytes.to_vec())
        ])
    );
}

fn is_parked(scheduler: &Scheduler, pid: &dreamvm_term::Pid) -> bool {
    matches!(
        scheduler.test_with_resident(pid, |p| p.status.clone()),
        Some(ProcessStatus::TrapWaiting | ProcessStatus::Waiting)
    )
}

/// Run slots until `pid` has taken its first blocking turn and is parked. A
/// classic socket call parks its caller as `Waiting` on the port's home (not
/// as a trap), and a caller that has not yet had a slot is still runnable,
/// so the parked state is reached rather than assumed.
fn settle_parked(scheduler: &mut Scheduler, pid: &dreamvm_term::Pid) {
    for _ in 0..200 {
        if is_parked(scheduler, pid) {
            return;
        }
        match scheduler.run_one() {
            RunResult::Exited(ref done, _, _) | RunResult::Exception(ref done, _)
                if done == pid =>
            {
                panic!("blocked caller finished before it parked")
            }
            RunResult::Drained => scheduler.park_for_io_public(1),
            _ => {}
        }
    }
    panic!("blocked caller never parked");
}

fn assert_parked(scheduler: &mut Scheduler, receiver: &dreamvm_term::Pid) {
    for _ in 0..20 {
        let result = scheduler.run_one();
        assert!(
            !matches!(result, RunResult::Exited(ref done, _, _) | RunResult::Exception(ref done, _) if done == receiver),
            "parked receiver ran before socket data"
        );
        assert!(
            matches!(
                scheduler.test_with_resident(receiver, |p| p.status.clone()),
                Some(ProcessStatus::TrapWaiting | ProcessStatus::Waiting)
            ),
            "a blocked call keeps its caller parked"
        );
    }
}

#[test]
fn unrelated_message_does_not_wake_trap_parked_process() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, _, receiver, mut client, _) = setup_recv("binary");
    assert!(scheduler.test_deliver_owned_message(&receiver, atom("pubsub_broadcast")));
    assert_parked(&mut scheduler, &receiver);
    let message =
        take_message(&mut scheduler, &receiver).expect("unrelated message remains buffered");
    assert_eq!(
        message.as_portable_atom().map(Atom::as_str),
        Some("pubsub_broadcast")
    );
    client.write_all(b"realdata").expect("send real data");
    assert_ok_bytes(
        drive_until_exit(&mut scheduler, &receiver, 200),
        b"realdata",
    );
}

#[test]
fn passive_list_recv_builds_selected_resume_charlist() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, _, receiver, mut client, _) = setup_recv("list");
    client.write_all(b"resume-local").expect("send real data");
    let result = dreamvm_etf::owned_to_etf(drive_until_exit(&mut scheduler, &receiver, 200))
        .expect("project list recv");
    let Term::Tuple(fields) = &result else {
        panic!("expected recv tuple")
    };
    assert_eq!(fields[0], Term::Atom(Atom::known("ok")));
    let Term::List { elements, tail } = &fields[1] else {
        panic!("expected charlist")
    };
    assert!(matches!(tail.as_ref(), Term::Nil));
    let bytes = elements
        .iter()
        .map(|head| match head {
            Term::SmallInteger(byte) => *byte,
            Term::Integer(byte) => u8::try_from(*byte).unwrap(),
            _ => panic!("nonbyte charlist head"),
        })
        .collect::<Vec<_>>();
    assert_eq!(bytes, b"resume-local");
}

#[test]
fn monitor_down_does_not_wake_trap_parked_process() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, _, receiver, mut client, _) = setup_recv("binary");
    let victim = scheduler.test_admit_resident(SpawnOpts::default());
    let reference = scheduler
        .vm_identity_domain()
        .mint_ref([42, 0, 0])
        .expect("VM reference");
    scheduler
        .test_with_resident_ops(|ops| ops.monitor(&receiver, &victim, reference.clone()))
        .expect("register monitor");
    scheduler.terminate_process(&victim, ExitReason::SystemLimit);
    assert_parked(&mut scheduler, &receiver);
    let down = take_message(&mut scheduler, &receiver).expect("DOWN remains queued during I/O");
    assert_eq!(
        dreamvm_etf::owned_to_etf(down).expect("project original DOWN"),
        Term::Tuple(vec![
            Term::Atom(Atom::known("DOWN")),
            Term::Reference(reference.to_erly()),
            Term::Atom(Atom::known("process")),
            Term::Pid(victim.to_erly()),
            Term::Atom(Atom::known("system_limit")),
        ])
    );
    assert!(take_message(&mut scheduler, &receiver).is_none());
    assert_parked(&mut scheduler, &receiver);
    client.write_all(b"afterdown").expect("send real data");
    assert_ok_bytes(
        drive_until_exit(&mut scheduler, &receiver, 200),
        b"afterdown",
    );
}

#[test]
fn recv_error_resumes_through_scheduler() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, _, receiver, client, _) = setup_recv("binary");
    drop(client);
    let result = dreamvm_etf::owned_to_etf(drive_until_exit(&mut scheduler, &receiver, 200))
        .expect("project closed recv");
    assert_eq!(
        result,
        Term::Tuple(vec![
            Term::Atom(Atom::known("error")),
            Term::Atom(Atom::known("closed"))
        ])
    );
}

#[test]
fn exit_while_trap_parked_cancels_trap() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, _, receiver, mut client, _) = setup_recv("binary");
    settle_parked(&mut scheduler, &receiver);
    scheduler.terminate_process(&receiver, ExitReason::SystemLimit);
    for _ in 0..100 {
        let _ = scheduler.run_one();
        if !scheduler.test_contains_resident(&receiver) {
            break;
        }
        scheduler.park_for_io_public(1);
    }
    assert!(!scheduler.test_contains_resident(&receiver));
    assert!(!scheduler.has_pending_traps());
    let _ = client.write_all(b"late");
    for _ in 0..20 {
        let _ = scheduler.run_one();
    }
    assert!(
        !scheduler.test_contains_resident(&receiver),
        "late completion cannot restore retired owner"
    );
}

#[test]
fn blocking_send_traps_and_resumes_ok() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, module, receiver, mut client, socket) = setup_recv("binary");
    let data = binary_argument(&mut scheduler, b"hello-from-server");
    let sender = spawn(&mut scheduler, &module, "send", vec![socket, data]);
    assert_eq!(
        drive_until_exit(&mut scheduler, &sender, 200)
            .as_portable_atom()
            .map(Atom::as_str),
        Some("ok")
    );
    use std::io::Read;
    client
        .set_read_timeout(Some(Duration::from_secs(1)))
        .expect("read deadline");
    let mut bytes = [0; 17];
    client
        .read_exact(&mut bytes)
        .expect("real peer receives send");
    assert_eq!(&bytes, b"hello-from-server");
    assert!(
        matches!(
            scheduler.test_with_resident(&receiver, |p| p.status.clone()),
            Some(ProcessStatus::TrapWaiting | ProcessStatus::Waiting)
        ),
        "a blocked call keeps its caller parked"
    );
}

fn setup_listener() -> (Scheduler, Arc<ActivatedExecutionModule>, OwnedTerm, u16) {
    let (mut scheduler, module) = scheduler();
    let observer = scheduler.test_admit_resident(SpawnOpts::default());
    let parent = pid_argument(&mut scheduler, observer.clone());
    let _owner = spawn(
        &mut scheduler,
        &module,
        "listener",
        vec![parent, atom("binary")],
    );
    let mut reply = fields(wait_message(&mut scheduler, &observer), 3);
    assert_eq!(
        reply.remove(0).as_portable_atom().map(Atom::as_str),
        Some("listener")
    );
    let port = u16::try_from(reply.remove(0).as_portable_small().expect("port number")).unwrap();
    let listener = reply.remove(0);
    assert_classic_port(&listener);
    (scheduler, module, listener, port)
}

#[test]
fn blocking_accept_parks_and_concurrent_process_runs() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, module, listener, port) = setup_listener();
    let acceptor = spawn(&mut scheduler, &module, "accept_one", vec![listener]);
    let worker = spawn(&mut scheduler, &module, "worker", vec![]);
    assert_eq!(
        drive_until_exit(&mut scheduler, &worker, 50).as_portable_small(),
        Some(99)
    );
    settle_parked(&mut scheduler, &acceptor);
    let _client = TcpStream::connect(("127.0.0.1", port)).expect("connect client");
    let mut reply = fields(drive_until_exit(&mut scheduler, &acceptor, 200), 2);
    assert_eq!(
        reply.remove(0).as_portable_atom().map(Atom::as_str),
        Some("ok")
    );
    assert_classic_port(&reply.remove(0));
}

#[test]
fn blocking_recv_parks_until_data_arrives() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, module, receiver, mut client, _) = setup_recv("binary");
    let worker = spawn(&mut scheduler, &module, "worker", vec![]);
    assert_eq!(
        drive_until_exit(&mut scheduler, &worker, 50).as_portable_small(),
        Some(99)
    );
    assert_parked(&mut scheduler, &receiver);
    client.write_all(b"delayed").expect("send delayed data");
    assert_ok_bytes(drive_until_exit(&mut scheduler, &receiver, 200), b"delayed");
}

#[test]
fn hundred_parked_acceptors_do_not_wedge_the_scheduler() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, module, listener, _) = setup_listener();
    let paths = (0..100)
        .map(|_| OwnedTermRolePath::root())
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let aliases = listener
        .select_same_backing_roles(paths)
        .unwrap_or_else(|_| panic!("retain exact listener aliases"))
        .into_roles();
    let acceptors = aliases
        .into_iter()
        .map(|listener| spawn(&mut scheduler, &module, "accept_one", vec![listener]))
        .collect::<Vec<_>>();
    let worker = spawn(&mut scheduler, &module, "worker", vec![]);
    let mut worker_done = false;
    let mut drained = false;
    // Each acceptor takes a few slots to reach its port's home and park.
    for _ in 0..5_000 {
        match scheduler.run_one() {
            RunResult::Exited(done, SchedulerExitReason::Normal, value) if done == worker => {
                assert_eq!(value.as_portable_small(), Some(99));
                worker_done = true;
            }
            RunResult::Exception(done, error) => panic!("acceptor {done:?} raises: {error:?}"),
            RunResult::Drained => {
                drained = true;
                break;
            }
            _ => {}
        }
    }
    assert!(
        worker_done && drained,
        "worker completes and all acceptors reach quiescence"
    );
    for acceptor in acceptors {
        assert!(
            is_parked(&scheduler, &acceptor),
            "a blocked call keeps its caller parked"
        );
    }
}

#[test]
fn blocking_connect_traps_and_resumes_ok() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind real peer");
    let port = listener.local_addr().unwrap().port();
    listener
        .set_nonblocking(true)
        .expect("bound accept polling");
    let (mut scheduler, module) = scheduler();
    let address = build_argument(
        &mut scheduler,
        PreparedTermBuildPlan::build(0, |builder, _| {
            let a = builder.small(127)?;
            let b = builder.small(0)?;
            let c = builder.small(0)?;
            let d = builder.small(1)?;
            let address = builder.tuple(&[a, b, c, d])?;
            builder.select_result(address)
        })
        .expect("prepare the OTP IPv4 address"),
    );
    // Start the peer's accept deadline only now: scheduler and module setup
    // above can take seconds on a loaded host, and the listener already
    // queues the connection. The deadline only bounds a hang.
    let peer = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match listener.accept() {
                Ok((socket, _)) => return socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("peer accept fails: {error}"),
            }
            assert!(Instant::now() < deadline, "peer connect deadline");
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    let connector = spawn(
        &mut scheduler,
        &module,
        "connect",
        vec![
            address,
            OwnedTerm::portable_small(i64::from(port)).unwrap(),
            OwnedTerm::portable_nil(),
        ],
    );
    let mut reply = fields(drive_until_exit(&mut scheduler, &connector, 200), 2);
    assert_eq!(
        reply.remove(0).as_portable_atom().map(Atom::as_str),
        Some("ok")
    );
    assert_classic_port(&reply.remove(0));
    let _peer_socket = peer.join().expect("real peer accepted");
}

fn probe(
    scheduler: &mut Scheduler,
    module: &Arc<ActivatedExecutionModule>,
    target: &dreamvm_term::Pid,
    key: OwnedTerm,
) -> Term {
    let target = pid_argument(scheduler, target.clone());
    let caller = spawn(scheduler, module, "process_info_probe", vec![target, key]);
    dreamvm_etf::owned_to_etf(drive_until_exit(scheduler, &caller, 500))
        .expect("project actual introspection reply")
}

fn assert_snapshot(reply: &Term, key: &str) {
    let Term::Tuple(fields) = reply else {
        panic!("expected introspection tuple: {reply:?}")
    };
    assert_eq!(fields.len(), 2);
    assert_eq!(
        fields[0],
        Term::Atom(Atom::from_utf8(key.as_bytes()).unwrap())
    );
    match key {
        "status" => assert_eq!(fields[1], Term::Atom(Atom::known("waiting"))),
        "message_queue_len" => assert!(matches!(
            fields[1],
            Term::Integer(0) | Term::SmallInteger(0)
        )),
        "current_function" => assert!(matches!(&fields[1], Term::Tuple(mfa) if mfa.len() == 3)),
        "current_stacktrace" => assert!(
            matches!(&fields[1], Term::Nil)
                || matches!(&fields[1], Term::List { tail, .. } if matches!(tail.as_ref(), Term::Nil))
        ),
        _ => unreachable!(),
    }
}

#[test]
fn process_info_on_trap_parked_target_does_not_wedge() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, module, receiver, _client, _) = setup_recv("binary");
    for key in [
        "current_function",
        "current_stacktrace",
        "status",
        "message_queue_len",
    ] {
        assert_snapshot(&probe(&mut scheduler, &module, &receiver, atom(key)), key);
        settle_parked(&mut scheduler, &receiver);
    }
    let name = scheduler.atom_table().existing("async_bif_trap").unwrap();
    assert!(Arc::ptr_eq(
        &scheduler
            .acquire_current_dispatch_module(&name)
            .expect("current module"),
        &module
    ));
    assert!(
        scheduler
            .code_server()
            .entry(name.atom())
            .expect("module entry")
            .old_module()
            .is_none()
    );
}

#[test]
fn process_info_list_form_on_trap_parked_target_does_not_wedge() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, module, receiver, _client, _) = setup_recv("binary");
    let keys = [
        "current_function",
        "current_stacktrace",
        "status",
        "message_queue_len",
    ];
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut list = builder.nil()?;
        for key in keys.into_iter().rev() {
            let head = builder.atom(Atom::from_utf8(key.as_bytes()).unwrap())?;
            list = builder.cons(head, list)?;
        }
        builder.select_result(list)
    })
    .expect("prepare actual list query");
    let key_list = build_argument(&mut scheduler, plan);
    settle_parked(&mut scheduler, &receiver);
    let reply = probe(&mut scheduler, &module, &receiver, key_list);
    let Term::List { elements, tail } = &reply else {
        panic!("expected list query reply: {reply:?}")
    };
    assert!(matches!(tail.as_ref(), Term::Nil));
    assert_eq!(elements.len(), keys.len());
    for (reply, key) in elements.iter().zip(keys) {
        if key == "status" {
            // A multi-key query is served in the target's own slot, so the
            // status it reads is the one the target holds while serving: the
            // single-key probes above read `waiting`, this one `runnable`.
            let Term::Tuple(fields) = reply else {
                panic!("expected status tuple: {reply:?}")
            };
            assert!(
                matches!(
                    fields[1],
                    Term::Atom(ref status) if matches!(status.as_str(), "waiting" | "runnable")
                ),
                "unexpected status {fields:?}"
            );
        } else {
            assert_snapshot(reply, key);
        }
    }
    settle_parked(&mut scheduler, &receiver);
}

#[test]
fn tail_cross_process_info_resumes_into_caller_frame() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, module, receiver, _client, _) = setup_recv("binary");
    let target = pid_argument(&mut scheduler, receiver);
    let caller = spawn(&mut scheduler, &module, "process_info_tail", vec![target]);
    let reply = dreamvm_etf::owned_to_etf(drive_until_exit(&mut scheduler, &caller, 500))
        .expect("project actual caller return");
    assert_eq!(
        reply,
        Term::Tuple(vec![
            Term::Atom(Atom::known("resumed")),
            Term::Tuple(vec![Term::Atom(Atom::known("dictionary")), Term::Nil])
        ])
    );
}

#[derive(Clone, Copy)]
enum Completion {
    Atom,
    List,
    Exception,
}
static COMPLETION_RECEIVER: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<Completion>>> =
    std::sync::Mutex::new(None);

fn controlled_trap<'call>(
    _: &mut dreamvm_bif_traits::NativeCall<'call>,
    _: dreamvm_bif_traits::BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let receiver = COMPLETION_RECEIVER
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
        .expect("one admitted controller");
    dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
        let completion = receiver
            .await
            .expect("controller lives until completion or cancellation");
        let recipe = match completion {
            Completion::Atom => dreamvm_error::resume::return_build(|builder| {
                let value = builder.atom(Atom::known("a2_completed_result"))?;
                builder.select_result(value)
            }),
            Completion::List => dreamvm_error::resume::return_build(|builder| {
                let mut value = builder.nil()?;
                for number in [9, 8, 7] {
                    let head = builder.small(number)?;
                    value = builder.cons(head, value)?;
                }
                builder.select_result(value)
            }),
            Completion::Exception => {
                dreamvm_error::resume::raise_build(dreamvm_error::Class::Exit, |builder| {
                    let value = builder.atom(Atom::known("a2_completed_exception"))?;
                    builder.select_result(value)
                })
            }
        };
        dreamvm_error::TrapCompletion::Resume(recipe)
    }))
}

fn setup_controlled_trap() -> (
    Scheduler,
    dreamvm_term::Pid,
    tokio::sync::oneshot::Sender<Completion>,
) {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    assert!(
        COMPLETION_RECEIVER
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .replace(receiver)
            .is_none()
    );
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    table.extend_entries([dreamvm_bif_traits::BifRegistration {
        module: "test",
        function: "trap_bif",
        arity: 0,
        func: controlled_trap,
        cost_model: dreamvm_bif_traits::BifCostModel::Constant(1),
        cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
        capability: None,
        visibility: dreamvm_bif_traits::BifVisibility::Public,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }]);
    let repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("pending_trap_resume"))
            .expect("real controlled trap caller");
    let module = dreamvm_ir::lower(&repr, &table).expect("lower controlled caller");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
    activate_otp_wrappers(&mut scheduler);
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate controlled caller");
    let receiver = spawn(&mut scheduler, &module, "run", vec![]);
    for _ in 0..5 {
        let _ = scheduler.run_one();
        if scheduler.test_with_resident(&receiver, |p| p.status.clone())
            == Some(ProcessStatus::TrapWaiting)
        {
            break;
        }
    }
    assert!(
        matches!(
            scheduler.test_with_resident(&receiver, |p| p.status.clone()),
            Some(ProcessStatus::TrapWaiting | ProcessStatus::Waiting)
        ),
        "a blocked call keeps its caller parked"
    );
    scheduler
        .test_with_resident_mut_preserving_membership(&receiver, |p| p.flags.trap_exit = true)
        .expect("live trap survivor");
    (scheduler, receiver, sender)
}

fn push_abnormal_exit(scheduler: &mut Scheduler, receiver: &dreamvm_term::Pid) {
    let from = scheduler.test_admit_resident(SpawnOpts::default());
    scheduler
        .test_with_resident_mut_preserving_membership(receiver, |process| {
            process.push_signal(dreamvm_process::signal_queue::Signal::Exit {
                from,
                origin: dreamvm_process::signal_queue::ResidentSignalExitOrigin::LocalSource,
                reason: ExitReason::SystemLimit,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("retained trap owner");
    scheduler.wake_for_signal(receiver.clone());
}

#[test]
fn exit_interrupt_delivers_completed_trap_result() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, receiver, sender) = setup_controlled_trap();
    sender
        .send(Completion::Atom)
        .unwrap_or_else(|_| panic!("retained trap receiver"));
    push_abnormal_exit(&mut scheduler, &receiver);
    assert_eq!(
        drive_until_exit(&mut scheduler, &receiver, 50)
            .as_portable_atom()
            .map(Atom::as_str),
        Some("a2_completed_result")
    );
}

#[test]
fn exit_interrupt_delivers_completed_compound_result() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, receiver, sender) = setup_controlled_trap();
    sender
        .send(Completion::List)
        .unwrap_or_else(|_| panic!("retained trap receiver"));
    push_abnormal_exit(&mut scheduler, &receiver);
    let result = dreamvm_etf::owned_to_etf(drive_until_exit(&mut scheduler, &receiver, 50))
        .expect("project compound resume");
    assert_eq!(
        result,
        Term::List {
            elements: vec![
                Term::SmallInteger(7),
                Term::SmallInteger(8),
                Term::SmallInteger(9)
            ],
            tail: Box::new(Term::Nil)
        }
    );
}

/// A trapping process blocked in `gen_tcp:recv/3` is not interrupted by an
/// exit signal: the signal becomes an `{'EXIT', From, Reason}` message and the
/// receive stays blocked until its data arrives, as in OTP. (A process that is
/// not trapping exits instead; `exit_while_trap_parked_cancels_trap` covers it.)
#[test]
fn exit_signal_to_a_trapping_receiver_leaves_its_recv_blocked() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, _, receiver, mut client, _) = setup_recv("binary");
    scheduler
        .test_with_resident_mut_preserving_membership(&receiver, |p| p.flags.trap_exit = true)
        .expect("live receiver");
    push_abnormal_exit(&mut scheduler, &receiver);
    assert_parked(&mut scheduler, &receiver);
    let message = dreamvm_etf::owned_to_etf(
        take_message(&mut scheduler, &receiver).expect("the exit signal becomes a message"),
    )
    .expect("project exit message");
    let Term::Tuple(fields) = &message else {
        panic!("expected an EXIT tuple: {message:?}")
    };
    assert_eq!(fields[0], Term::Atom(Atom::known("EXIT")));
    assert_eq!(fields[2], Term::Atom(Atom::known("system_limit")));
    client.write_all(b"after-exit").expect("send data");
    assert_ok_bytes(
        drive_until_exit(&mut scheduler, &receiver, 200),
        b"after-exit",
    );
}

#[test]
fn exit_interrupt_delivers_completed_trap_exception() {
    let _lock = trap_lock();
    let runtime = runtime();
    let _entered = runtime.enter();
    let (mut scheduler, receiver, sender) = setup_controlled_trap();
    sender
        .send(Completion::Exception)
        .unwrap_or_else(|_| panic!("retained trap receiver"));
    push_abnormal_exit(&mut scheduler, &receiver);
    for _ in 0..50 {
        match scheduler.run_one() {
            RunResult::Exception(
                done,
                dreamvm_interp::InterpError::OwnedUncaughtException(exception),
            ) if done == receiver => {
                let (class, _, reason, _) = exception.into_parts();
                assert_eq!(class, dreamvm_error::Class::Exit);
                assert_eq!(
                    reason.as_portable_atom().map(Atom::as_str),
                    Some("a2_completed_exception")
                );
                return;
            }
            RunResult::Exited(done, _, value) if done == receiver => {
                panic!("exception trap returned {value:?}")
            }
            RunResult::Drained => scheduler.park_for_io_public(1),
            _ => {}
        }
    }
    panic!("completed exception must reach the original caller");
}
