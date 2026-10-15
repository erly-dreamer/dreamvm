// Real selected-interpreter slot calls against one original shared ETS table.
use super::*;
use dreamvm_nif::{Decode, OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession};
use erly_etf::Term;
use std::collections::HashSet;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

const PREP: Duration = Duration::from_secs(600);
const WORK: Duration = Duration::from_secs(180);
const TEARDOWN: Duration = Duration::from_secs(600);

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::known(name))
}
fn integer(value: usize) -> Term {
    u8::try_from(value).map_or_else(
        |_| Term::Integer(i32::try_from(value).unwrap()),
        Term::SmallInteger,
    )
}

fn decode<T: Decode>(source: OwnedTerm) -> T {
    let mut progress = OwnedDecodeSession::<T>::new(source).resume(64);
    let mut refusals = 0;
    for _ in 0..1_048_576 {
        progress = match progress {
            OwnedDecodeProgress::Pending { session, .. } => session.resume(64),
            OwnedDecodeProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => session
                .reserve_cursor_capacity(required)
                .unwrap_or_else(|_| panic!("output cursor allocation refused"))
                .resume(64),
            OwnedDecodeProgress::NeedCapacity { session, .. } => {
                refusals += 1;
                assert!(refusals <= 64, "persistent result allocation refusal");
                session.resume(64)
            }
            OwnedDecodeProgress::Ready { source, value, .. } => {
                drop(source);
                return value;
            }
            OwnedDecodeProgress::Failed { rejection, .. } => {
                panic!("real fixture result: {rejection:?}")
            }
        };
    }
    panic!("fixed result decoding did not complete")
}

enum Command {
    Verify(Arc<HashSet<DreamPid>>),
    Go(Instant),
    Finish(Instant),
    Release,
}
enum Event {
    Born(usize, Vec<DreamPid>),
    OwnerReady(DreamPid),
    Prepared(usize),
    WorkDone(usize, Term),
    Done(usize, usize),
    Failed(usize),
}

struct Worker {
    scheduler: crate::Scheduler,
    home: usize,
    caller: DreamPid,
    result: DreamPid,
    owner: Option<DreamPid>,
    ready: Option<DreamPid>,
    births: HashSet<DreamPid>,
    all: Option<Arc<HashSet<DreamPid>>>,
    exited: HashSet<DreamPid>,
    size: usize,
    calls: usize,
    walks: usize,
    case: String,
    prepared: bool,
    work_done: bool,
    steps: usize,
    parks: usize,
    caller_yields: usize,
}

impl Worker {
    fn spawn(
        scheduler: &mut crate::Scheduler,
        module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
        function: &str,
        args: &[Term],
    ) -> DreamPid {
        let entry = scheduler
            .prepare_selected_direct_entry(scheduler.atom_table().intern(function).unwrap(), args)
            .unwrap();
        let pid = scheduler
            .try_spawn_activated_module(Arc::clone(module), entry, SpawnOpts::default())
            .unwrap();
        assert!(
            scheduler.kernel.contains_resident(&pid),
            "original direct admission is on this home"
        );
        pid
    }

    fn send(&mut self, target: &DreamPid, message: &str) {
        let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
            &atom(message),
            self.scheduler.vm_identity_domain(),
            dreamvm_etf::SelectedEtfTermBuildLimits::new(64, 1024),
        )
        .unwrap();
        let envelope = dreamvm_resources::OwnedMessageEnvelope::from_etf_recipe(
            recipe,
            dreamvm_resources::StagedToken::Reset,
            false,
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                "ets_slot_bench",
            )),
        );
        assert!(
            self.scheduler
                .kernel
                .publish_selected_message_envelope(target, envelope, true)
                .unwrap()
                .is_some()
        );
    }

    fn physically_absent(&self, cohort: &HashSet<DreamPid>) -> bool {
        let mut found = false;
        self.scheduler
            .kernel
            .residents
            .visit_residents(|process| found |= cohort.contains(&process.pid));
        !found
    }

    fn step(&mut self, report: &Sender<Event>) {
        self.steps += 1;
        match self.scheduler.run_one() {
            crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value) => {
                assert!(
                    self.births.contains(&pid),
                    "no unaccounted fixture children"
                );
                assert!(
                    self.exited.insert(pid.clone()),
                    "original completion occurs once"
                );
                if self.ready.as_ref() == Some(&pid) {
                    let (tag, owner, size) = decode::<(erly_symbols::Atom, DreamPid, usize)>(value);
                    assert_eq!(tag.as_str(), "owner_ready");
                    assert_eq!(self.owner.as_ref(), Some(&owner));
                    assert_eq!(size, self.size);
                    report.send(Event::OwnerReady(owner)).unwrap();
                } else if pid == self.result {
                    let paths = (0..5)
                        .map(|index| {
                            dreamvm_term::OwnedTermRolePath::root()
                                .tuple_field(index)
                                .unwrap()
                        })
                        .collect::<Vec<_>>();
                    let mut fields = value
                        .select_same_backing_roles(paths.into_boxed_slice())
                        .unwrap()
                        .into_roles()
                        .into_iter();
                    assert_eq!(
                        decode::<erly_symbols::Atom>(fields.next().unwrap()).as_str(),
                        "slot_work_done"
                    );
                    assert_eq!(decode::<DreamPid>(fields.next().unwrap()), self.caller);
                    assert_eq!(decode::<usize>(fields.next().unwrap()), self.calls);
                    assert_eq!(decode::<usize>(fields.next().unwrap()), self.walks);
                    let vector = dreamvm_etf::owned_to_etf(fields.next().unwrap()).unwrap();
                    assert!(fields.next().is_none());
                    if self.case == "hashslot" {
                        assert!(
                            matches!(&vector, Term::List { elements, tail } if elements.len() == 16 && matches!(tail.as_ref(), Term::Nil))
                        );
                    } else {
                        assert_eq!(vector, Term::Nil);
                    }
                    assert!(!self.work_done);
                    self.work_done = true;
                    report.send(Event::WorkDone(self.home, vector)).unwrap();
                } else {
                    assert_eq!(decode::<erly_symbols::Atom>(value).as_str(), "ok");
                }
            }
            crate::RunResult::Exception(pid, failure) => {
                panic!("real fixture {pid:?} exception: {failure:?}")
            }
            crate::RunResult::Exited(pid, reason, _) => {
                panic!("real fixture {pid:?} abnormal exit: {reason:?}")
            }
            crate::RunResult::NodeTerminated(_) | crate::RunResult::HaltRequested(_) => {
                panic!("fixture terminated VM")
            }
            crate::RunResult::Yielded(pid) if pid == self.caller => self.caller_yields += 1,
            crate::RunResult::Drained => {
                self.parks += 1;
                self.scheduler.park_for_io_public(1);
            }
            _ => {}
        }
    }

    fn run(
        mut self,
        commands: Receiver<Command>,
        report: Sender<Event>,
        prep_deadline: Instant,
    ) -> String {
        let mut deadline = prep_deadline;
        let mut finishing = false;
        let mut announced = false;
        loop {
            match commands.try_recv() {
                Ok(Command::Verify(all)) => {
                    assert!(self.all.replace(all).is_none());
                }
                Ok(Command::Go(work_deadline)) => {
                    assert!(self.prepared);
                    deadline = work_deadline;
                    self.send(&self.caller.clone(), "go");
                }
                Ok(Command::Finish(teardown_deadline)) => {
                    assert!(self.work_done);
                    deadline = teardown_deadline;
                    finishing = true;
                    self.send(&self.caller.clone(), "finish");
                    if let Some(owner) = self.owner.clone() {
                        self.send(&owner, "stop");
                    }
                }
                Ok(Command::Release) => {
                    assert!(announced);
                    let all = self.all.as_ref().unwrap();
                    let live = self.scheduler.kernel.state().live_set_handle();
                    assert!(
                        all.iter().all(|pid| !live.contains(pid)
                            && !self.scheduler.kernel.contains_resident(pid))
                    );
                    assert!(self.physically_absent(all));
                    assert_eq!(self.scheduler.kernel.pending_owner_exit_retry_len(), 0);
                    assert_eq!(self.scheduler.kernel.pending_resident_service_len(), 0);
                    assert_eq!(self.scheduler.kernel.pending_resident_action_len(), 0);
                    assert_eq!(self.scheduler.env.resident_ets_registry.table_count(), 0);
                    return format!(
                        "home={} calls={} walks={} terminal_calls={} normal_exits={} service_steps={} caller_yields={} drained_parks={} full_graphs_verified=true physical_retirement=true registry_empty=true",
                        self.scheduler.id.0,
                        self.calls,
                        self.walks,
                        self.walks,
                        self.exited.len(),
                        self.steps,
                        self.caller_yields,
                        self.parks
                    );
                }
                Err(TryRecvError::Disconnected) => panic!("controller stopped"),
                Err(TryRecvError::Empty) => {}
            }
            assert!(
                Instant::now() < deadline,
                "home {} absolute phase deadline",
                self.home
            );
            self.step(&report);
            if !self.prepared && self.all.is_some() {
                let waiting = |pid: &DreamPid| {
                    self.scheduler
                        .kernel
                        .with_resident(pid, |process| {
                            process.status == dreamvm_process::ProcessStatus::Waiting
                                && process.inbox.message_len() == 0
                        })
                        .unwrap_or(false)
                };
                if waiting(&self.caller) && self.owner.as_ref().is_none_or(waiting) {
                    assert_eq!(self.scheduler.env.resident_ets_registry.table_count(), 1);
                    self.prepared = true;
                    report.send(Event::Prepared(self.home)).unwrap();
                }
            }
            if finishing
                && !announced
                && self.exited.len() == self.births.len()
                && self.physically_absent(&self.births)
                && !self.scheduler.kernel.has_beam_tasks()
                && self.scheduler.kernel.pending_owner_exit_retry_len() == 0
                && self.scheduler.kernel.pending_resident_service_len() == 0
                && self.scheduler.kernel.pending_resident_action_len() == 0
            {
                announced = true;
                report
                    .send(Event::Done(self.home, self.exited.len()))
                    .unwrap();
            }
        }
    }
}

fn activate(
    scheduler: &mut crate::Scheduler,
    bytes: &[u8],
) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
    let repr = dreamvm_loader::parse_beam(bytes).unwrap();
    let module = dreamvm_ir::lower(&repr, scheduler.env.bifs.bif_table.as_ref()).unwrap();
    scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap()
}

fn receive(events: &Receiver<Event>, deadline: Instant) -> Event {
    let event = events
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .expect("global absolute phase deadline");
    if let Event::Failed(home) = event {
        panic!("home {home} failed");
    }
    event
}

pub(crate) fn run_from_env() {
    let prep_deadline = Instant::now() + PREP;
    let read = |name: &str| std::env::var(name).unwrap();
    let case = read("DREAM_ETS_SLOT_CASE");
    let size: usize = read("DREAM_ETS_SLOT_SIZE").parse().unwrap();
    let total: usize = read("DREAM_ETS_SLOT_CALLS").parse().unwrap();
    let cpus = read("DREAM_ETS_SLOT_CPUS")
        .split(',')
        .map(|cpu| cpu.parse::<usize>().unwrap())
        .collect::<Vec<_>>();
    let homes = cpus.len();
    assert!(matches!(homes, 1 | 4));
    let reads = matches!(
        case.as_str(),
        "lookup_same" | "lookup_cycle" | "keywalk" | "hashlookup" | "mutation_churn"
    );
    if reads {
        assert!(matches!(size, 0 | 1 | 8 | 1024));
        assert!(size > 1 || case == "lookup_same");
        assert!(!matches!(case.as_str(), "hashlookup" | "mutation_churn") || size == 1024);
        assert!(
            total > 0
                && total
                    <= if case == "mutation_churn" {
                        4096
                    } else {
                        65536
                    }
        );
    } else {
        assert!(matches!(size, 8 | 1024));
        assert!(matches!(
            case.as_str(),
            "first" | "middle" | "final" | "fullwalk" | "lookup" | "hashslot"
        ));
        assert!(!matches!(case.as_str(), "lookup" | "hashslot") || size == 1024);
        assert!(total > 0 && total <= 4096);
    }
    assert!(total.is_multiple_of(homes));
    let walks = if matches!(case.as_str(), "fullwalk" | "keywalk") {
        assert!(total.is_multiple_of(size * homes));
        total / size
    } else {
        0
    };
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
    assert_eq!(primary.env.resident_ets_registry.table_count(), 0);
    for bytes in [
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erlang.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erts_internal.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/lists.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/ets.beam").as_slice(),
    ] {
        activate(&mut primary, bytes);
    }
    let module = activate(
        &mut primary,
        include_bytes!("../../dreamvm-test-fixtures/fixtures/ets_slot_rank_perf.beam"),
    );
    let domain = primary.vm_identity_domain().clone();
    let directory = primary.kernel.state().pid_directory_handle();
    let live = primary.kernel.state().live_set_handle();
    let registry = Arc::clone(&primary.env.resident_ets_registry);
    let schedulers = crate::SchedulerSet::build(primary, homes).into_schedulers();
    let (report, events) = mpsc::channel();
    let receipts = std::thread::scope(|scope| {
        let mut commands = Vec::new();
        let mut workers = Vec::new();
        for (home, (mut scheduler, &cpu)) in schedulers.into_iter().zip(&cpus).enumerate() {
            let module = Arc::clone(&module);
            let domain = domain.clone();
            let report = report.clone();
            let case = case.clone();
            let directory = Arc::clone(&directory);
            let live = Arc::clone(&live);
            let registry = Arc::clone(&registry);
            let (command, receiver) = mpsc::channel();
            commands.push(command);
            workers.push(
                std::thread::Builder::new()
                    .name(format!("ets-slot-{home}"))
                    .stack_size(crate::BEAM_INTERP_STACK_SIZE)
                    .spawn_scoped(scope, move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let mut mask = rustix::thread::CpuSet::new();
                            mask.set(cpu);
                            rustix::thread::sched_setaffinity(None, &mask).unwrap();
                            assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), mask);
                            scheduler.kernel.claim_resident_home().unwrap();
                            assert_eq!(scheduler.id.0 as usize, home + 1);
                            assert!(scheduler.vm_identity_domain().same_vm(&domain));
                            assert!(Arc::ptr_eq(
                                &scheduler.kernel.state().pid_directory_handle(),
                                &directory
                            ));
                            assert!(Arc::ptr_eq(
                                &scheduler.kernel.state().live_set_handle(),
                                &live
                            ));
                            assert!(Arc::ptr_eq(&scheduler.env.resident_ets_registry, &registry));
                            let result = Worker::spawn(&mut scheduler, &module, "await_one", &[]);
                            let caller = Worker::spawn(
                                &mut scheduler,
                                &module,
                                if reads { "reads" } else { "queries" },
                                &[
                                    Term::Pid(result.to_erly()),
                                    atom(&case),
                                    integer(size),
                                    integer(total / homes),
                                    integer(walks / homes),
                                ],
                            );
                            let ready = (home == 0)
                                .then(|| Worker::spawn(&mut scheduler, &module, "await_one", &[]));
                            let owner = ready.as_ref().map(|ready| {
                                Worker::spawn(
                                    &mut scheduler,
                                    &module,
                                    if reads { "read_owner" } else { "owner" },
                                    &[
                                        Term::Pid(ready.to_erly()),
                                        integer(size),
                                        atom(
                                            if matches!(case.as_str(), "hashslot" | "hashlookup") {
                                                "set"
                                            } else {
                                                "ordered_set"
                                            },
                                        ),
                                    ],
                                )
                            });
                            let births = [
                                Some(caller.clone()),
                                Some(result.clone()),
                                ready.clone(),
                                owner.clone(),
                            ]
                            .into_iter()
                            .flatten()
                            .collect::<HashSet<_>>();
                            assert_eq!(births.len(), if home == 0 { 4 } else { 2 });
                            report
                                .send(Event::Born(home, births.iter().cloned().collect()))
                                .unwrap();
                            Worker {
                                scheduler,
                                home,
                                caller,
                                result,
                                owner,
                                ready,
                                births,
                                all: None,
                                exited: HashSet::new(),
                                size,
                                calls: total / homes,
                                walks: walks / homes,
                                case,
                                prepared: false,
                                work_done: false,
                                steps: 0,
                                parks: 0,
                                caller_yields: 0,
                            }
                            .run(
                                receiver,
                                report.clone(),
                                prep_deadline,
                            )
                        }));
                        match result {
                            Ok(receipt) => receipt,
                            Err(panic) => {
                                let _ = report.send(Event::Failed(home));
                                std::panic::resume_unwind(panic)
                            }
                        }
                    })
                    .unwrap(),
            );
        }
        let mut born = vec![false; homes];
        let mut all = HashSet::new();
        let mut owner = None;
        for _ in 0..homes + 1 {
            match receive(&events, prep_deadline) {
                Event::Born(home, pids) => {
                    assert!(!born[home]);
                    born[home] = true;
                    for pid in pids {
                        assert!(all.insert(pid));
                    }
                }
                Event::OwnerReady(pid) => assert!(owner.replace(pid).is_none()),
                _ => panic!("unexpected table preparation event"),
            }
        }
        assert!(all.contains(owner.as_ref().unwrap()));
        assert_eq!(all.len(), homes * 2 + 2);
        let all = Arc::new(all);
        for command in &commands {
            command.send(Command::Verify(Arc::clone(&all))).unwrap();
        }
        let phase = |project: fn(Event) -> Option<usize>, deadline| {
            let mut seen = vec![false; homes];
            for _ in 0..homes {
                let home = project(receive(&events, deadline)).unwrap();
                assert!(!seen[home]);
                seen[home] = true;
            }
        };
        phase(
            |event| match event {
                Event::Prepared(home) => Some(home),
                _ => None,
            },
            prep_deadline,
        );
        let work_deadline = Instant::now() + WORK;
        for command in &commands {
            command.send(Command::Go(work_deadline)).unwrap();
        }
        let mut vectors = vec![None; homes];
        for _ in 0..homes {
            let Event::WorkDone(home, vector) = receive(&events, work_deadline) else {
                panic!("expected full work completion")
            };
            assert!(vectors[home].replace(vector).is_none());
        }
        let vectors = vectors.into_iter().map(Option::unwrap).collect::<Vec<_>>();
        for vector in &vectors {
            assert_eq!(
                vector, &vectors[0],
                "every original home sees the identical frozen table/order"
            );
        }
        println!("slot_vector={:?}", vectors[0]);
        let teardown_deadline = Instant::now() + TEARDOWN;
        for command in &commands {
            command.send(Command::Finish(teardown_deadline)).unwrap();
        }
        let mut done = vec![false; homes];
        let mut exits = 0;
        for _ in 0..homes {
            let Event::Done(home, count) = receive(&events, teardown_deadline) else {
                panic!("expected physical retirement")
            };
            assert!(!done[home]);
            done[home] = true;
            exits += count;
        }
        assert_eq!(exits, all.len());
        for command in &commands {
            command.send(Command::Release).unwrap();
        }
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    for receipt in receipts {
        println!("{receipt}");
    }
    if reads {
        let calls = match case.as_str() {
            "keywalk" => total * 2 + walks,
            "mutation_churn" => total * 5,
            _ => total,
        };
        println!(
            "ordinary_library=true test=false observers=false topology=same-vm-scheduler-homes homes={homes} table_rows={size} logical_units={total} actual_work_bif_calls={calls} walks={walks} base_table_verified=true worker_stack_bytes={} prep_seconds=600 work_seconds=180 teardown_seconds=600",
            crate::BEAM_INTERP_STACK_SIZE
        );
    } else {
        println!(
            "ordinary_library=true test=false observers=false topology=same-vm-scheduler-homes homes={homes} table_rows={size} point_or_walk_object_calls={total} additional_terminal_calls={walks} slot_cursor_bytes={} worker_stack_bytes={} prep_seconds=600 work_seconds=180 teardown_seconds=600",
            std::mem::size_of::<dreamvm_ets::ResidentEtsSlotCursor>(),
            crate::BEAM_INTERP_STACK_SIZE
        );
    }
    println!("work_digest={case}:{size}:{total}:{homes}");
}
