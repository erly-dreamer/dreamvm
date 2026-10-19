//! Canonical descriptor birth and actual production scheduler-drain controls.
//! No loaded OTP wrapper or application throughput is measured.
use super::*;
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, NativeCallBrand, RegionTermRefPairVisitor,
    RegionTermRefVisitor, TermScope, TermScopeBackend,
};
use dreamvm_gc::{ProcessHeap, ProcessTermScope};
use dreamvm_term::{ExecutionWord, Port as DreamPort};
use erly_etf::Term;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(60);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Idle,
    Pending,
    Ready,
    Canceled,
    Refused,
    Compute,
}

// This lender projects actual heap words; it supplies no execution or result mock.
struct Arguments<'scope, 'heap> {
    words: [ExecutionWord; 2],
    scope: std::cell::RefCell<&'scope mut ProcessTermScope<'heap>>,
}
impl TermScopeBackend for Arguments<'_, '_> {
    fn argument_count(&self) -> usize {
        self.words.len()
    }
    fn with_argument(
        &self,
        index: usize,
        visitor: &mut dyn RegionTermRefVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        let word = *self
            .words
            .get(index)
            .ok_or(BifArgAccessRejection::OutOfRange {
                index,
                len: self.words.len(),
            })?;
        self.scope
            .borrow_mut()
            .with_term_ref(word, |value| visitor.visit(value))
            .map_err(BifArgAccessRejection::Resident)
    }
    fn with_argument_pair(
        &self,
        left: usize,
        right: usize,
        visitor: &mut dyn RegionTermRefPairVisitor,
    ) -> Result<(), BifArgAccessRejection> {
        let get = |index| {
            self.words
                .get(index)
                .copied()
                .ok_or(BifArgAccessRejection::OutOfRange {
                    index,
                    len: self.words.len(),
                })
        };
        self.scope
            .borrow_mut()
            .with_term_ref_pair(get(left)?, get(right)?, |left, right| {
                visitor.visit(left, right)
            })
            .map_err(BifArgAccessRejection::Resident)
    }
    fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
        let word = *self
            .words
            .get(index)
            .ok_or(BifArgAccessRejection::OutOfRange {
                index,
                len: self.words.len(),
            })?;
        self.scope
            .borrow_mut()
            .with_term_ref(word, |value| {
                value.bounded_structural_len(dreamvm_bif_traits::BIF_COST_LIST_CELL_LIMIT)
            })
            .map_err(BifArgAccessRejection::Resident)?
            .map_err(BifArgAccessRejection::Projection)
    }
}

fn pin(cpu: usize) {
    let mut affinity = rustix::thread::CpuSet::new();
    affinity.set(cpu);
    rustix::thread::sched_setaffinity(None, &affinity).unwrap();
    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
}
fn activate(scheduler: &mut crate::Scheduler, bytes: &[u8]) {
    let parsed = dreamvm_loader::parse_beam(bytes).unwrap();
    let module = dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
    scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap();
}
fn spawn(
    scheduler: &mut crate::Scheduler,
    module: &str,
    function: &str,
    args: Vec<OwnedTerm>,
) -> DreamPid {
    let module = scheduler.atom_table().intern(module).unwrap();
    let owner = scheduler
        .env
        .modules
        .acquire_current_dispatch(&module)
        .unwrap();
    let entry = crate::EntryPoint {
        function: scheduler.atom_table().intern(function).unwrap(),
        args,
    };
    let opts = SpawnOpts {
        scheduler_binding: core::num::NonZeroUsize::new(scheduler.scheduler_id().get() as usize),
        ..SpawnOpts::default()
    };
    let pid = scheduler.spawn_activated_module(owner, entry, opts);
    assert!(pid.local_parts(scheduler.vm_identity_domain()).is_some());
    pid
}
fn parked(scheduler: &mut crate::Scheduler, module: &str, function: &str) -> DreamPid {
    let pid = spawn(scheduler, module, function, Vec::new());
    let deadline = Instant::now() + DEADLINE;
    loop {
        assert!(
            Instant::now() < deadline,
            "original interpreted caller park deadline"
        );
        if scheduler
            .kernel
            .with_resident(&pid, |p| {
                matches!(p.status, dreamvm_process::ProcessStatus::Waiting)
            })
            .unwrap_or(false)
        {
            return pid;
        }
        assert!(!matches!(
            wait_step(scheduler),
            crate::RunResult::Exception(..) | crate::RunResult::Exited(..)
        ));
    }
}
fn remove(scheduler: &mut crate::Scheduler, pid: &DreamPid) {
    let selected = match scheduler.kernel.select_resident_halt(pid).unwrap() {
        ResidentHaltStart::Ready(selected) => selected,
        ResidentHaltStart::Missing => panic!("the actual admitted caller remains present"),
    };
    scheduler.kernel.finish_selected_halt_terminal(selected);
    assert!(!scheduler.kernel.state().live_set_handle().contains(pid));
    assert!(scheduler.kernel.resident_pid(pid).is_none());
}
struct ClearPid;
impl Drop for ClearPid {
    fn drop(&mut self) {
        dreamvm_resources::async_bif::clear_current_pid();
    }
}
fn birth(scheduler: &mut crate::Scheduler, controller: &DreamPid, tcp: bool) -> DreamPort {
    use dreamvm_bif_inet::{ClassicBirthPlan, ClassicBirthRegistry, ClassicTcpFamily};
    let mut drive = scheduler.drive_context();
    let scheduler = drive.scheduler_mut();
    let _pid = ClearPid;
    dreamvm_resources::async_bif::set_current_pid(controller.clone());
    let mut heap =
        ProcessHeap::new_in_term_domain(scheduler.kernel.state().term_domain_lease()).unwrap();
    let plan = heap.with_term_scope(|mut scope| {
        let words = [scope.small(0).unwrap(), scope.nil()];
        let brand = NativeCallBrand::new();
        let arguments = Arguments {
            words,
            scope: std::cell::RefCell::new(&mut scope),
        };
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
        if tcp {
            ClassicBirthPlan::tcp_listen(args, ClassicTcpFamily::Inet).unwrap()
        } else {
            ClassicBirthPlan::udp_open(args, 2, false).unwrap()
        }
    });
    let route = plan.registry().clone();
    let mut admission = scheduler
        .io
        .port_table
        .prepare_classic_port_admission(
            controller.clone(),
            Arc::clone(&scheduler.env.inet_monitor_registry),
            scheduler.socket_delivery_registry(),
        )
        .unwrap();
    let port = admission.port().clone();
    let domain = scheduler.vm_identity_domain().clone();
    match &route {
        ClassicBirthRegistry::Tcp(registry) => registry
            .prepare_classic_locator(port.clone(), &domain)
            .unwrap(),
        ClassicBirthRegistry::Udp(registry) => registry
            .prepare_classic_locator(port.clone(), &domain)
            .unwrap(),
    }
    // Only the host future runs here, outside table/resident/heap loans. This
    // is the actual already-admitted plan, not a BIF body blocking its home.
    let ready = tokio::runtime::Handle::current()
        .block_on(plan.start(port.clone(), admission.activity_source().clone()))
        .unwrap();
    scheduler
        .io
        .port_table
        .prepare_classic_port_resource(
            &mut admission,
            ready.resource(),
            &route,
            ready.backend_override(),
            ready.tcp_runtime(),
        )
        .unwrap();
    let locator = scheduler
        .io
        .port_table
        .prepared_classic_port_locator(&admission)
        .unwrap();
    route
        .with_prepared_classic_locator_publication(&port, &domain, |credit| {
            scheduler
                .io
                .port_table
                .commit_prepared_classic_port_admission(&mut admission)
                .unwrap();
            credit.commit(locator);
        })
        .unwrap();
    admission.retire().unwrap();
    ready.activate();
    assert_eq!(
        scheduler.io.port_table.selected_port_home(&port).unwrap(),
        Some(scheduler.io.port_table.original_home())
    );
    assert_eq!(
        scheduler
            .io
            .port_table
            .owner_snapshot(&port)
            .unwrap()
            .as_ref(),
        Some(controller)
    );
    port
}
fn accept(scheduler: &mut crate::Scheduler, listener: &DreamPort, caller: &DreamPid) -> u16 {
    let (reply, retirement) = scheduler.io.port_table.prepare_classic_async_accept(
        listener,
        caller,
        &u32::MAX.to_be_bytes(),
        scheduler.kernel.state().pid_directory_handle(),
        tokio::runtime::Handle::current(),
    );
    retirement.retire().unwrap();
    let reply = reply.unwrap().unwrap();
    assert_eq!(reply.len(), 3);
    assert_eq!(reply[0], 1);
    u16::from_be_bytes([reply[1], reply[2]])
}
fn close(scheduler: &mut crate::Scheduler, port: &DreamPort) {
    let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
    let mut closed = scheduler.io.port_table.close_port(port).unwrap().unwrap();
    closed.finish_close_callbacks(&reason, &reason);
    closed.into_parts().2.retire().unwrap();
}
fn step(scheduler: &mut crate::Scheduler) {
    assert!(!matches!(
        scheduler.run_one(),
        crate::RunResult::Exception(..)
            | crate::RunResult::Exited(..)
            | crate::RunResult::NodeTerminated(_)
            | crate::RunResult::HaltRequested(_)
    ));
}
// Real completion waits park on the scheduler's original notifier and nearest
// actual timer. Fixed Idle/Pending target-poll loops continue using step().
fn wait_step(scheduler: &mut crate::Scheduler) -> crate::RunResult {
    let outcome = scheduler.run_one();
    if matches!(&outcome, crate::RunResult::Drained) {
        let wait_ms = scheduler.time_until_next_timer().map_or(10, |delay| {
            delay.as_nanos().div_ceil(1_000_000).min(10) as u64
        });
        scheduler.park_for_io_public(wait_ms);
    }
    outcome
}
fn result(scheduler: &mut crate::Scheduler, expected: &DreamPid) -> Term {
    let started = Instant::now();
    let deadline = started + DEADLINE;
    let diagnostics = std::env::var_os("DREAM_CLASSIC_POLL_DIAGNOSTICS").is_some();
    let mut last_report = started;
    let mut calls = 0_u64;
    if diagnostics {
        eprintln!(
            "result_phase=start original_ports={} expected={expected:?}",
            scheduler.io.port_table.len()
        );
    }
    loop {
        assert!(
            Instant::now() < deadline,
            "real interpreted result deadline"
        );
        let outcome = wait_step(scheduler);
        if diagnostics {
            calls += 1;
            let now = Instant::now();
            if now.duration_since(last_report) >= Duration::from_secs(1) {
                eprintln!(
                    "result_phase=progress elapsed_ms={} original_ports={} live={} calls={calls} last={:?}",
                    now.duration_since(started).as_millis(),
                    scheduler.io.port_table.len(),
                    scheduler
                        .kernel
                        .state()
                        .live_set_handle()
                        .contains(expected),
                    std::mem::discriminant(&outcome),
                );
                last_report = now;
            }
        }
        match outcome {
            crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value) => {
                assert_eq!(&pid, expected);
                if diagnostics {
                    eprintln!(
                        "result_phase=complete elapsed_ms={} original_ports={} calls={calls}",
                        started.elapsed().as_millis(),
                        scheduler.io.port_table.len()
                    );
                }
                return dreamvm_etf::owned_to_etf(value).unwrap();
            }
            crate::RunResult::Exception(pid, error) => {
                panic!("fixture exception {pid:?}: {error:?}")
            }
            crate::RunResult::Exited(pid, reason, _) => {
                panic!("unexpected fixture exit {pid:?}: {reason:?}")
            }
            crate::RunResult::NodeTerminated(_) | crate::RunResult::HaltRequested(_) => {
                panic!("workload terminated its VM")
            }
            _ => {}
        }
    }
}
fn send_atom(scheduler: &mut crate::Scheduler, from: &DreamPid, caller: &DreamPid, name: &str) {
    let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
        &Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap()),
        scheduler.vm_identity_domain(),
        dreamvm_etf::SelectedEtfTermBuildLimits::new(16, 1024),
    )
    .unwrap();
    let envelope = dreamvm_resources::OwnedMessageEnvelope::from_etf_recipe(
        recipe,
        dreamvm_resources::StagedToken::Reset,
        false,
        dreamvm_resources::SelectedMessageFrom::Process(from.clone()),
    );
    assert!(
        scheduler
            .kernel
            .publish_selected_message_envelope(caller, envelope, true)
            .unwrap()
            .is_some()
    );
}
fn receipt(
    scheduler: &mut crate::Scheduler,
    caller: &DreamPid,
    listener: &DreamPort,
    reference: u16,
    accepted: Option<&DreamPort>,
) {
    let value = result(scheduler, caller);
    let Term::Tuple(pair) = &value else {
        panic!("real collect2 result")
    };
    assert_eq!(pair.len(), 2);
    assert_eq!(pair[1], Term::Atom(erly_symbols::Atom::known("done")));
    let Term::Tuple(message) = &pair[0] else {
        panic!("original inet_async result")
    };
    assert_eq!(message.len(), 4);
    assert_eq!(
        message[0],
        Term::Atom(erly_symbols::Atom::known("inet_async"))
    );
    assert_eq!(message[1], Term::Port(listener.to_erly()));
    assert!(
        matches!(&message[2], Term::SmallInteger(n) if u16::from(*n)==reference)
            || matches!(&message[2], Term::Integer(n) if *n==i32::from(reference))
    );
    let Term::Tuple(outcome) = &message[3] else {
        panic!("original async outcome")
    };
    assert_eq!(outcome.len(), 2);
    assert_eq!(
        outcome[0],
        Term::Atom(erly_symbols::Atom::known(if accepted.is_some() {
            "ok"
        } else {
            "error"
        }))
    );
    if let Some(port) = accepted {
        assert_eq!(outcome[1], Term::Port(port.to_erly()));
    } else {
        assert_eq!(outcome[1], Term::Atom(erly_symbols::Atom::known("closed")));
    }
}
fn work(
    scheduler: &mut crate::Scheduler,
    controller: &DreamPid,
    which: Work,
    total: usize,
    idle: usize,
) -> usize {
    let deadline = Instant::now() + DEADLINE;
    match which {
        Work::Idle => {
            for _ in 0..total {
                assert!(Instant::now() < deadline);
                step(scheduler);
            }
        }
        Work::Compute => {
            let pid = spawn(
                scheduler,
                "jit_tailchain",
                "run",
                vec![OwnedTerm::portable_small(total as i64).unwrap()],
            );
            let result = result(scheduler, &pid);
            assert!(
                matches!(result, Term::Integer(n) if n==total as i32)
                    || matches!(result, Term::SmallInteger(n) if usize::from(n)==total)
            );
        }
        Work::Pending => {
            let listener = birth(scheduler, controller, true);
            let caller = parked(scheduler, "dreamvm_native_get_state_mailbox", "collect2");
            let reference = accept(scheduler, &listener, &caller);
            for _ in 0..total {
                assert!(Instant::now() < deadline);
                step(scheduler);
            }
            // Keep the real caller alive through all fixed polls. Its exact
            // closed result now proves the original Pending accept survived.
            close(scheduler, &listener);
            step(scheduler);
            send_atom(scheduler, controller, &caller, "done");
            receipt(scheduler, &caller, &listener, reference, None);
        }
        Work::Ready | Work::Canceled | Work::Refused => {
            for _ in 0..total {
                assert!(
                    Instant::now() < deadline,
                    "positive accept fixed-work deadline"
                );
                let listener = birth(scheduler, controller, true);
                let caller = parked(scheduler, "dreamvm_native_get_state_mailbox", "collect2");
                let reference = accept(scheduler, &listener, &caller);
                if which == Work::Canceled {
                    // The owning unit law checks cancellation before close. This
                    // row prices actual halt/drain/close and final conservation.
                    remove(scheduler, &caller);
                    step(scheduler);
                    close(scheduler, &listener);
                    assert_eq!(scheduler.io.port_table.len(), idle);
                    continue;
                }
                let mut accepted_port = None;
                if which == Work::Refused {
                    // Owning structural law only: the original completed source
                    // refuses its actual commit closure, then stays in the FIFO.
                    close(scheduler, &listener);
                    let mut original = scheduler
                        .io
                        .port_table
                        .take_classic_async_accept_front()
                        .unwrap();
                    assert!(!original.operation_mut().commit_ready_with(
                        &mut scheduler.io.port_table,
                        None,
                        |_| false
                    ));
                    scheduler
                        .io
                        .port_table
                        .restore_classic_async_accept_front(original);
                    step(scheduler);
                } else {
                    let (address, activity) = {
                        // The query resolves this canonical listener through
                        // its original VM's scoped registry, like ordinary
                        // service callbacks. A prior run_one restores TLS.
                        let mut drive = scheduler.drive_context();
                        drive
                            .scheduler_mut()
                            .io
                            .port_table
                            .prepare_classic_control_query(&listener, 0x03f1_a305, &[])
                            .unwrap()
                            .unwrap()
                            .into_parts()
                    };
                    assert_eq!(address.len(), 8, "original name control reply: {address:?}");
                    assert_eq!(&address[..2], &[1, 1]);
                    let port = u16::from_be_bytes([address[2], address[3]]);
                    drop(activity);
                    let peer = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
                        .unwrap();
                    while scheduler.io.port_table.len() != idle + 2 {
                        assert!(Instant::now() < deadline);
                        assert!(!matches!(
                            wait_step(scheduler),
                            crate::RunResult::Exception(..)
                                | crate::RunResult::Exited(..)
                                | crate::RunResult::NodeTerminated(_)
                                | crate::RunResult::HaltRequested(_)
                        ));
                    }
                    // collect2 has consumed inet_async but waits for done, keeping
                    // the accepted original Port live long enough to qualify it.
                    let accepted = scheduler
                        .io
                        .port_table
                        .port_ids()
                        .find(|p| {
                            p != &listener
                                && scheduler.io.port_table.owner_snapshot(p).unwrap().as_ref()
                                    == Some(&caller)
                        })
                        .unwrap();
                    assert!(
                        accepted
                            .local_parts(scheduler.vm_identity_domain())
                            .is_some()
                    );
                    assert_eq!(
                        scheduler
                            .io
                            .port_table
                            .selected_port_home(&accepted)
                            .unwrap(),
                        Some(scheduler.io.port_table.original_home())
                    );
                    accepted_port = Some(accepted);
                    drop(peer);
                }
                send_atom(scheduler, controller, &caller, "done");
                receipt(
                    scheduler,
                    &caller,
                    &listener,
                    reference,
                    accepted_port.as_ref(),
                );
                if let Some(accepted) = accepted_port {
                    assert!(
                        scheduler
                            .io
                            .port_table
                            .selected_port_home(&accepted)
                            .unwrap()
                            .is_none()
                    );
                }
                if which == Work::Ready {
                    close(scheduler, &listener);
                }
                assert_eq!(scheduler.io.port_table.len(), idle);
            }
        }
    }
    total
}

pub(crate) fn run_from_env() {
    const {
        assert!(!cfg!(feature = "test-observability"));
    }
    let read = |key| std::env::var(key).unwrap();
    let which = match read("DREAM_CLASSIC_POLL_WORK").as_str() {
        "idle" => Work::Idle,
        "pending" => Work::Pending,
        "ready" => Work::Ready,
        "canceled" => Work::Canceled,
        "refused" => Work::Refused,
        "compute" => Work::Compute,
        _ => panic!("unknown fixed-work row"),
    };
    let sockets: usize = read("DREAM_CLASSIC_POLL_SOCKETS").parse().unwrap();
    let total: usize = read("DREAM_CLASSIC_POLL_TOTAL").parse().unwrap();
    let cpus: Vec<usize> = read("DREAM_CLASSIC_POLL_CPUS")
        .split(',')
        .map(|cpu| cpu.parse().unwrap())
        .collect();
    assert!(matches!(cpus.len(), 1 | 4));
    assert!(sockets <= 4096 && total > 0 && total <= 65536 && total.is_multiple_of(cpus.len()));
    if matches!(which, Work::Ready | Work::Canceled | Work::Refused) {
        assert_eq!(cpus.len(), 1);
        assert!(total <= 256);
    }
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (index, &cpu) in cpus.iter().enumerate() {
        assert!(allowed.is_set(cpu));
        assert!(!cpus[..index].contains(&cpu));
    }
    assert_eq!(
        rustix::process::getrlimit(rustix::process::Resource::Nofile).current,
        Some(8192)
    );
    pin(cpus[0]);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut primary = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
    for bytes in [
        include_bytes!("../../dreamvm-test-fixtures/fixtures/fun_call_test.beam").as_slice(),
        include_bytes!(
            "../../dreamvm-test-fixtures/fixtures/dreamvm_native_get_state_mailbox.beam"
        )
        .as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/jit_tailchain.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erlang.beam").as_slice(),
    ] {
        activate(&mut primary, bytes);
    }
    let live = primary.kernel.state().live_set_handle();
    let directory = primary.kernel.state().pid_directory_handle();
    let ids = primary.port_id_generator();
    let schedulers = crate::SchedulerSet::build(primary, cpus.len()).into_schedulers();
    println!(
        "ordinary_library=true test=false observers=false topology=canonical-birth-production-drain owners={} port_table_bytes={} total_sockets={sockets}",
        cpus.len(),
        std::mem::size_of::<dreamvm_port::PortTable>()
    );
    println!(
        "scope=whole-command runtime_workers=1 runtime_driver_inherits_cpu={} nofile_soft=8192 work={which:?} total={total} cpus={cpus:?}",
        cpus[0]
    );
    let digest = std::thread::scope(|scope| {
        let (report, reports) = mpsc::channel();
        let mut commands = Vec::new();
        let mut workers = Vec::new();
        for (index, (mut scheduler, &cpu)) in schedulers.into_iter().zip(&cpus).enumerate() {
            let (send, receive) = mpsc::channel::<bool>();
            commands.push(send);
            let report = report.clone();
            let live = Arc::clone(&live);
            let directory = Arc::clone(&directory);
            let runtime = &runtime;
            let owners = cpus.len();
            workers.push(
                std::thread::Builder::new()
                    .stack_size(crate::BEAM_INTERP_STACK_SIZE)
                    .spawn_scoped(scope, move || {
                        pin(cpu);
                        let _entered = runtime.handle().enter();
                        scheduler.kernel.claim_resident_home().unwrap();
                        assert_eq!(scheduler.kernel.residents.home(), index);
                        assert_eq!(scheduler.io.port_table.original_home(), index);
                        assert!(Arc::ptr_eq(
                            &live,
                            &scheduler.kernel.state().live_set_handle()
                        ));
                        assert!(Arc::ptr_eq(
                            &directory,
                            &scheduler.kernel.state().pid_directory_handle()
                        ));
                        let controller = parked(&mut scheduler, "fun_call_test", "tail_park");
                        assert!(live.contains(&controller));
                        let own = sockets / owners + usize::from(index < sockets % owners);
                        let mut descriptors = Vec::new();
                        for _ in 0..own {
                            descriptors.push(birth(&mut scheduler, &controller, false));
                        }
                        assert_eq!(scheduler.io.port_table.len(), own);
                        report.send((index, 0)).unwrap();
                        assert!(receive.recv_timeout(DEADLINE).unwrap());
                        let done = work(&mut scheduler, &controller, which, total / owners, own);
                        assert_eq!(scheduler.io.port_table.len(), own);
                        for port in &descriptors {
                            assert_eq!(
                                scheduler
                                    .io
                                    .port_table
                                    .owner_snapshot(port)
                                    .unwrap()
                                    .as_ref(),
                                Some(&controller)
                            );
                            assert_eq!(
                                scheduler.io.port_table.selected_port_home(port).unwrap(),
                                Some(index)
                            );
                        }
                        report.send((index, done)).unwrap();
                        assert!(!receive.recv_timeout(DEADLINE).unwrap());
                        let stop_started = Instant::now();
                        send_atom(&mut scheduler, &controller, &controller, "stop");
                        let result = result(&mut scheduler, &controller);
                        let stop_to_normal_exit_ns = stop_started.elapsed().as_nanos();
                        assert_eq!(result, Term::Atom(erly_symbols::Atom::known("ok")));
                        assert!(!live.contains(&controller));
                        assert!(scheduler.kernel.resident_pid(&controller).is_none());
                        assert!(scheduler.io.port_table.is_empty());
                        for port in descriptors {
                            assert!(
                                scheduler
                                    .io
                                    .port_table
                                    .owner_snapshot(&port)
                                    .unwrap()
                                    .is_none()
                            );
                        }
                        // Canonical scheduler teardown occurs on its final claimed home
                        // while its original admitting runtime is still alive.
                        drop(scheduler);
                        (index, stop_to_normal_exit_ns)
                    })
                    .unwrap(),
            );
        }
        drop(report);
        let mut ready = vec![false; cpus.len()];
        for _ in &cpus {
            let (owner, done) = reports.recv_timeout(DEADLINE).unwrap();
            assert_eq!(done, 0);
            assert!(!std::mem::replace(&mut ready[owner], true));
        }
        assert_eq!(ids.selected_port_count(), sockets);
        for command in &commands {
            command.send(true).unwrap();
        }
        let mut complete = vec![false; cpus.len()];
        let mut sum = 0;
        for _ in &cpus {
            let (owner, done) = reports.recv_timeout(DEADLINE).unwrap();
            assert_eq!(done, total / cpus.len());
            assert!(!std::mem::replace(&mut complete[owner], true));
            sum += done;
        }
        assert_eq!(ids.selected_port_count(), sockets);
        for command in commands {
            command.send(false).unwrap();
        }
        for (expected, worker) in workers.into_iter().enumerate() {
            let (owner, elapsed_ns) = worker.join().unwrap();
            assert_eq!(owner, expected);
            println!("controller_stop_to_normal_exit_ns owner={owner} elapsed_ns={elapsed_ns}");
        }
        assert_eq!(ids.selected_port_count(), 0);
        sum
    });
    assert_eq!(digest, total);
    println!("work_digest={digest}");
}
