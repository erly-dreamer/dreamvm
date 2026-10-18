// Owning empty-drive and real bytecode/Port controls. Four-owner effect rows
// run one producer plus three fixed compute peers in the same VM, not four
// global system-monitor setters that would replace one another's recipient.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(60);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Empty,
    Compute,
    Monitor,
    Port,
    PortRead,
}
#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Ready,
    Done,
}

struct WorkerDiagnostic {
    enabled: bool,
    owner: usize,
    service_steps: Cell<usize>,
    service_exits: Cell<usize>,
    service_exceptions: Cell<usize>,
}

impl WorkerDiagnostic {
    fn observe_service(&self, step: &crate::RunResult) {
        if !self.enabled {
            return;
        }
        self.service_steps.set(self.service_steps.get() + 1);
        match step {
            crate::RunResult::Exited(pid, reason, _) => {
                self.service_exits.set(self.service_exits.get() + 1);
                eprintln!(
                    "diagnostic owner={} external-service exit pid={pid:?} reason={reason:?}",
                    self.owner
                );
            }
            crate::RunResult::Exception(pid, error) => {
                self.service_exceptions
                    .set(self.service_exceptions.get() + 1);
                eprintln!(
                    "diagnostic owner={} external-service exception pid={pid:?} error={error:?}",
                    self.owner
                );
            }
            _ => {}
        }
    }
}

impl Drop for WorkerDiagnostic {
    fn drop(&mut self) {
        if self.enabled {
            // run_entry drives internally; these counts cover only the explicit
            // post-result/peer service calls observed by this harness.
            eprintln!(
                "diagnostic owner={} external-service-only steps={} exits={} exceptions={}",
                self.owner,
                self.service_steps.get(),
                self.service_exits.get(),
                self.service_exceptions.get()
            );
        }
    }
}

fn pin(cpu: usize) {
    let mut affinity = rustix::thread::CpuSet::new();
    affinity.set(cpu);
    rustix::thread::sched_setaffinity(None, &affinity).unwrap();
    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
}

fn activate(scheduler: &mut crate::Scheduler, name: &str) {
    let bytes: &[u8] = match name {
        "jit_tailchain" => {
            include_bytes!("../../dreamvm-test-fixtures/fixtures/jit_tailchain.beam")
        }
        "system_monitor_large_heap" => {
            include_bytes!("../../dreamvm-test-fixtures/fixtures/system_monitor_large_heap.beam")
        }
        "trace_port_lifecycle" => {
            include_bytes!("../../dreamvm-test-fixtures/fixtures/trace_port_lifecycle.beam")
        }
        "otp/erlang" => include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erlang.beam"),
        "otp/erts_internal" => {
            include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erts_internal.beam")
        }
        "otp/lists" => include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/lists.beam"),
        _ => panic!("unknown frozen fixture"),
    };
    let parsed = dreamvm_loader::parse_beam(bytes).unwrap();
    let module = dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
    scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap();
}

fn run_fixture(
    scheduler: &mut crate::Scheduler,
    entry: (&str, &str),
    count: Option<usize>,
    second_arg: Option<usize>,
    service_polls: &mut usize,
    diagnostic: &WorkerDiagnostic,
    round: Option<usize>,
) -> erly_etf::Term {
    let (module, function) = entry;
    let name = scheduler.atom_table().intern(module).unwrap();
    let activated = scheduler
        .env
        .modules
        .acquire_current_dispatch(&name)
        .unwrap();
    let args = count
        .into_iter()
        .chain(second_arg)
        .map(|n| OwnedTerm::portable_small(n as i64).unwrap())
        .collect();
    let entry = crate::EntryPoint {
        function: scheduler.atom_table().intern(function).unwrap(),
        args,
    };
    let pid = scheduler.spawn_activated_module(activated, entry, SpawnOpts::default());
    if diagnostic.enabled {
        eprintln!(
            "diagnostic owner={} fixture={module}:{function} round={round:?} start pid={pid:?}",
            diagnostic.owner
        );
    }
    let value = scheduler.run_entry(&pid).unwrap_or_else(|error| match error {
        dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
            if diagnostic.enabled {
                eprintln!("diagnostic owner={} fixture={module}:{function} round={round:?} failed snapshot={}",
                    diagnostic.owner, scheduler.render_process_snapshot());
            }
            let (class, flags, reason, stack) = exception.into_parts();
            panic!(
                "fixture {module}:{function} round={round:?}: raised {class:?}, flags={flags:?}, reason={:?}, stack={:?}",
                dreamvm_etf::owned_to_etf(reason),
                dreamvm_etf::owned_to_etf(stack),
            );
        }
        other => panic!("fixture {module}:{function}: entry fault: {other:?}"),
    });
    let result = dreamvm_etf::owned_to_etf(value).unwrap();
    if diagnostic.enabled {
        eprintln!(
            "diagnostic owner={} fixture={module} round={round:?} returned {result:?}",
            diagnostic.owner
        );
    }
    // The monitor parent can return before its child finishes. Complete that
    // original computation before installing another global monitor recipient.
    let deadline = Instant::now() + DEADLINE;
    while scheduler.kernel.has_beam_tasks() {
        assert!(Instant::now() < deadline, "fixture child drain deadline");
        let step = scheduler.run_one();
        diagnostic.observe_service(&step);
        *service_polls += 1;
        assert!(!matches!(step, crate::RunResult::Exception(..)), "{step:?}");
    }
    result
}

fn compute(
    scheduler: &mut crate::Scheduler,
    count: usize,
    service_polls: &mut usize,
    diagnostic: &WorkerDiagnostic,
) {
    let result = run_fixture(
        scheduler,
        ("jit_tailchain", "run"),
        Some(count),
        None,
        service_polls,
        diagnostic,
        None,
    );
    assert!(
        matches!(result, erly_etf::Term::Integer(n) if i64::from(n)==count as i64)
            || matches!(result, erly_etf::Term::SmallInteger(n) if usize::from(n)==count)
    );
}

pub(crate) fn run_from_env() {
    println!(
        "ordinary_library=true test=false observers=false lazy=true scope_bytes={} eager_sender_bytes={}",
        std::mem::size_of::<ActiveBeamKernelResidentScope<'static>>(),
        std::mem::size_of::<dreamvm_node_substrate::HostOpSender>()
    );
    println!(
        "capture_bytes={} lazy_capture_and_cell_bytes={}",
        std::mem::size_of::<HostOpSenderCapture<'static>>(),
        std::mem::size_of::<LazyHostOpSender<'static>>()
    );
    let read = |key: &str| std::env::var(key).unwrap();
    let diagnostics = std::env::var_os("DREAM_HOST_CAPTURE_DIAGNOSTIC").is_some();
    let work = match read("DREAM_HOST_CAPTURE_WORK").as_str() {
        "empty" => Work::Empty,
        "compute" => Work::Compute,
        "monitor" => Work::Monitor,
        "port" => Work::Port,
        "port-read" => Work::PortRead,
        _ => panic!("unknown sender capture workload"),
    };
    let port_trace_mode =
        (work == Work::PortRead).then(|| match read("DREAM_HOST_CAPTURE_PORT_TRACE").as_str() {
            "none" => 0,
            "send" => 1,
            "receive" => 2,
            "receive-schedule" => 3,
            other => panic!("unknown port read trace mode: {other}"),
        });
    let total: usize = read("DREAM_HOST_CAPTURE_TOTAL").parse().unwrap();
    let peer_total: usize = read("DREAM_HOST_CAPTURE_PEER_TOTAL").parse().unwrap();
    let cpus: Vec<usize> = read("DREAM_HOST_CAPTURE_CPUS")
        .split(',')
        .map(|cpu| cpu.parse().unwrap())
        .collect();
    assert!(matches!(cpus.len(), 1 | 4));
    assert!(total > 0 && total <= 16_777_216 && total.is_multiple_of(cpus.len()));
    assert!(peer_total > 0 && peer_total <= 16_777_216);
    if matches!(work, Work::Monitor | Work::Port) {
        assert!(total <= 64);
    }
    if work == Work::PortRead {
        assert_eq!(cpus.len(), 1, "the original Port read owns one scheduler");
        assert!(total <= 4096, "bound the fixed real Port echo count");
    }
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (index, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..index].contains(&cpu));
    }
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut primary = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
    if work != Work::Empty {
        activate(&mut primary, "jit_tailchain");
        if matches!(work, Work::Monitor | Work::Port | Work::PortRead) {
            for name in ["otp/erlang", "otp/erts_internal", "otp/lists"] {
                activate(&mut primary, name);
            }
            activate(
                &mut primary,
                if work == Work::Monitor {
                    "system_monitor_large_heap"
                } else {
                    "trace_port_lifecycle"
                },
            );
        }
    }
    let schedulers = crate::SchedulerSet::build(primary, cpus.len()).into_schedulers();
    let owners = cpus.len();
    let producer_done = AtomicBool::new(false);
    let (report, ready) = mpsc::channel();
    // Match the synchronous VM facade: drive the reactor as well as entering
    // its handle on every scheduler thread. An entered handle alone cannot
    // service original host work. The runtime outlives every scheduler.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    println!(
        "runtime=current-thread driver_cpu={} driver_threads=1",
        cpus[0]
    );
    let results = std::thread::scope(|scope| {
        // This sender drops on unwind too, before the scope joins its driver.
        let (stop_runtime, runtime_stop) = tokio::sync::oneshot::channel::<()>();
        let (driver_ready, driver_started) = mpsc::sync_channel(0);
        let driver_runtime = &runtime;
        let driver_cpu = cpus[0];
        let driver = scope.spawn(move || {
            pin(driver_cpu);
            driver_runtime.block_on(async {
                driver_ready.send(()).unwrap();
                let _ = runtime_stop.await;
            });
        });
        driver_started.recv_timeout(DEADLINE).unwrap();
        let mut commands = Vec::new();
        let mut workers = Vec::new();
        for (index, (scheduler, &cpu)) in schedulers.into_iter().zip(&cpus).enumerate() {
            let (send, start) = mpsc::channel();
            commands.push(send);
            let report = report.clone();
            let producer_done = &producer_done;
            let runtime = &runtime;
            workers.push(scope.spawn(move || {
                pin(cpu);
                let _runtime = runtime.handle().enter();
                // Keep the entered handle through scheduler destruction on
                // both normal return and unwind.
                let mut scheduler = scheduler;
                let diagnostic = WorkerDiagnostic {
                    enabled: diagnostics,
                    owner: index,
                    service_steps: Cell::new(0),
                    service_exits: Cell::new(0),
                    service_exceptions: Cell::new(0),
                };
                scheduler.kernel.claim_resident_home().unwrap();
                report.send(Phase::Ready).unwrap();
                start.recv_timeout(DEADLINE).unwrap();
                let before = scheduler.logical_slot_clock;
                let mut service_polls = 0;
                let mut port_trace_counts = None;
                let digest = match work {
                    Work::Empty => {
                        let restore = Cell::new(false);
                        let limit = std::sync::atomic::AtomicU64::new(u64::MAX);
                        for _ in 0..total / owners {
                            // The actual owning function captures before dequeue;
                            // this control always reaches that named boundary.
                            let driven: Option<DrivenBeam<()>> = scheduler.kernel.drive_selected_beam(
                                None, owners, None, false, &restore, &limit, None,
                                |_| panic!("an empty owner cannot enter a resident"),
                                |_, _, _| panic!("an empty owner cannot close a resident"),
                            ).unwrap();
                            assert!(driven.is_none());
                        }
                        format!("owner={index}:empty-drives={}", total / owners)
                    }
                    Work::Compute => {
                        compute(&mut scheduler, total / owners, &mut service_polls, &diagnostic);
                        format!("owner={index}:compute={}", total / owners)
                    }
                    Work::Monitor | Work::Port | Work::PortRead if index != 0 => {
                        compute(&mut scheduler, peer_total, &mut service_polls, &diagnostic);
                        format!("owner={index}:peer-compute={peer_total}")
                    }
                    Work::Monitor => {
                        for round in 0..total {
                            assert!(matches!(run_fixture(&mut scheduler, ("system_monitor_large_heap", "run"), None, None, &mut service_polls, &diagnostic, Some(round)),
                                erly_etf::Term::Atom(ref atom) if atom.as_str()=="pass"));
                        }
                        format!("owner=0:monitor-receipts={total}")
                    }
                    Work::Port => {
                        for round in 0..total {
                            let result = run_fixture(&mut scheduler, ("trace_port_lifecycle", "run"), None, None, &mut service_polls, &diagnostic, Some(round));
                            assert!(matches!(&result, erly_etf::Term::Tuple(items) if items.len()==7 && items.iter().all(|item|
                                matches!(item, erly_etf::Term::Atom(atom) if atom.as_str()=="true"))));
                        }
                        format!("owner=0:port-open-control-close-receipts={total}")
                    }
                    Work::PortRead => {
                        let result = run_fixture(
                            &mut scheduler,
                            ("trace_port_lifecycle", "read_probe"),
                            Some(total),
                            port_trace_mode,
                            &mut service_polls,
                            &diagnostic,
                            None,
                        );
                        match (port_trace_mode.unwrap(), &result) {
                            (0 | 1, erly_etf::Term::Integer(count)) => {
                                assert_eq!(*count, total as i32);
                            }
                            (0 | 1, erly_etf::Term::SmallInteger(count)) => {
                                assert_eq!(usize::from(*count), total);
                            }
                            (2 | 3, erly_etf::Term::Tuple(items)) => {
                                assert_eq!(items.len(), 4, "the fixture returns trace counts");
                                let count = term_usize(&items[0]);
                                let receives = term_usize(&items[1]);
                                let schedule_ins = term_usize(&items[2]);
                                let schedule_outs = term_usize(&items[3]);
                                assert_eq!(count, total, "exact Port echo receipts");
                                assert_eq!(receives, total, "exact Port RECEIVE messages");
                                assert_eq!(schedule_ins, schedule_outs, "balanced SCHEDULE events");
                                if port_trace_mode == Some(2) {
                                    assert_eq!(schedule_ins, 0, "receive-only mode");
                                } else {
                                    assert!(schedule_ins > 0, "active Port SCHEDULE events");
                                }
                                port_trace_counts = Some((receives, schedule_ins, schedule_outs));
                            }
                            (_, other) => panic!(
                                "the real Port echo/trace consumer returns the expected count shape: {other:?}"
                            ),
                        }
                        format!("owner=0:port-command-echo-receipts={total}")
                    }
                };
                if matches!(work, Work::Monitor | Work::Port | Work::PortRead) {
                    if index == 0 { producer_done.store(true, Ordering::Release); }
                    // Spawn placement may put the real producer's child here.
                    // Keep servicing this actual sibling after fixed compute,
                    // then finish every admitted local child before the barrier.
                    let deadline = Instant::now() + DEADLINE;
                    while !producer_done.load(Ordering::Acquire) || scheduler.kernel.has_beam_tasks() {
                        assert!(Instant::now() < deadline, "peer service deadline");
                        let step = scheduler.run_one();
                        diagnostic.observe_service(&step);
                        service_polls += 1;
                        assert!(!matches!(step, crate::RunResult::Exception(..)), "{step:?}");
                    }
                }
                let slots = scheduler.logical_slot_clock.wrapping_sub(before);
                report.send(Phase::Done).unwrap();
                // No sibling drops its original routing receivers while another
                // producer or peer is still completing actual service.
                start.recv_timeout(DEADLINE).unwrap();
                (digest, slots, service_polls, port_trace_counts)
            }));
        }
        drop(report);
        for _ in 0..commands.len() {
            assert_eq!(ready.recv_timeout(DEADLINE).unwrap(), Phase::Ready);
        }
        for command in &commands {
            command.send(()).unwrap();
        }
        for _ in 0..commands.len() {
            assert_eq!(ready.recv_timeout(DEADLINE).unwrap(), Phase::Done);
        }
        for command in commands {
            command.send(()).unwrap();
        }
        let results = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>();
        drop(stop_runtime);
        driver.join().unwrap();
        results
    });
    println!(
        "work={work:?} owners={} total={total} peer_total={peer_total}",
        cpus.len()
    );
    if let Some(trace_mode) = port_trace_mode {
        println!(
            "port_trace_mode={}",
            match trace_mode {
                0 => "none",
                1 => "send",
                2 => "receive",
                3 => "receive-schedule",
                _ => unreachable!("validated port trace mode"),
            }
        );
    }
    println!(
        "slots_and_service_polls={:?}",
        results
            .iter()
            .map(|(_, slots, polls, _)| (*slots, *polls))
            .collect::<Vec<_>>()
    );
    println!(
        "port_trace_counts={:?}",
        results
            .iter()
            .map(|(_, _, _, counts)| *counts)
            .collect::<Vec<_>>()
    );
    println!(
        "work_digest={}",
        results
            .iter()
            .map(|(digest, _, _, _)| digest.as_str())
            .collect::<Vec<_>>()
            .join(";")
    );
}

fn term_usize(term: &erly_etf::Term) -> usize {
    match term {
        erly_etf::Term::Integer(value) => usize::try_from(*value).expect("nonnegative trace count"),
        erly_etf::Term::SmallInteger(value) => usize::from(*value),
        other => panic!("trace count must be a small integer: {other:?}"),
    }
}
