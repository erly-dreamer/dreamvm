//! Real BEAM fixation producers and selected natural-exit fixed work.
use super::*;
use erly_etf::Term;
use std::collections::HashSet;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

const PREPARE: Duration = Duration::from_secs(600);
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
fn number(term: &Term) -> usize {
    match term {
        Term::SmallInteger(value) => usize::from(*value),
        Term::Integer(value) => usize::try_from(*value).unwrap(),
        _ => panic!("expected bounded integer"),
    }
}
fn tuple(term: &Term) -> &[Term] {
    match term {
        Term::Tuple(fields) => fields,
        _ => panic!("expected actual fixture tuple"),
    }
}
fn list(term: &Term) -> &[Term] {
    match term {
        Term::Nil => &[],
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements,
        _ => panic!("expected complete actual fixture list"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Targets,
    Pairs,
}
#[derive(Clone, Copy)]
struct Input {
    work: Work,
    tables: usize,
    fixers: usize,
    nesting: usize,
    total: usize,
}
enum Command {
    SpawnFixers,
    Inspect(u8, Arc<Vec<DreamPid>>),
    Go(Instant),
    BeginTeardown(Instant),
    StopFixers,
    StopOwner,
    Release(Arc<HashSet<DreamPid>>),
}
enum Event {
    HomeReady(usize),
    OwnerReady,
    FixersReady(usize, Vec<DreamPid>),
    Inspected(u8),
    WorkDone(usize, usize, Vec<DreamPid>),
    FixersGone(usize),
    Done(usize, Vec<DreamPid>),
    Failed(usize),
}

struct Worker {
    scheduler: crate::Scheduler,
    module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
    home: usize,
    homes: usize,
    names: Vec<Term>,
    input: Input,
    deadline: Instant,
    owner: Option<DreamPid>,
    owner_report: Option<DreamPid>,
    fixers: Vec<DreamPid>,
    fixer_report: Option<DreamPid>,
    births: HashSet<DreamPid>,
    exited: HashSet<DreamPid>,
    work_done: bool,
    teardown: bool,
    stopping_fixers: bool,
    fixers_gone: bool,
    stopping_owner: bool,
    done: bool,
    steps: usize,
    parks: usize,
}

impl Worker {
    fn names_term(&self) -> Term {
        Term::List {
            elements: self.names.clone(),
            tail: Box::new(Term::Nil),
        }
    }

    fn spawn(&mut self, function: &str, args: &[Term]) -> DreamPid {
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(
                self.scheduler.atom_table().intern(function).unwrap(),
                args,
            )
            .unwrap();
        let pid = self
            .scheduler
            .try_spawn_activated_module(Arc::clone(&self.module), entry, SpawnOpts::default())
            .unwrap();
        assert!(self.scheduler.kernel.contains_resident(&pid));
        assert!(
            self.scheduler
                .kernel
                .state()
                .live_set_handle()
                .contains(&pid)
        );
        assert!(self.births.insert(pid.clone()));
        pid
    }

    fn send(&mut self, pid: &DreamPid, message: &str) {
        let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
            &atom(message),
            self.scheduler.vm_identity_domain(),
            dreamvm_etf::SelectedEtfTermBuildLimits::new(16, 1024),
        )
        .unwrap();
        let envelope = dreamvm_resources::OwnedMessageEnvelope::from_etf_recipe(
            recipe,
            dreamvm_resources::StagedToken::Reset,
            false,
            dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                "fixation_bench",
            )),
        );
        assert!(
            self.scheduler
                .kernel
                .publish_selected_message_envelope(pid, envelope, true)
                .unwrap()
                .is_some()
        );
    }

    fn physically_absent(&self, cohort: &HashSet<DreamPid>) -> bool {
        let mut retained = false;
        self.scheduler
            .kernel
            .residents
            .visit_residents(|process| retained |= cohort.contains(&process.pid));
        !retained
    }

    fn assert_returned(&self, pid: &DreamPid) {
        assert!(!self.scheduler.kernel.contains_resident(pid));
        assert!(
            !self
                .scheduler
                .kernel
                .state()
                .live_set_handle()
                .contains(pid)
        );
        assert!(!self.scheduler.kernel.resident_has_pending_owner_exit(pid));
        assert!(!self.scheduler.kernel.resident_has_pending_service(pid));
        assert!(!self.physically_present(pid));
        assert_eq!(self.scheduler.kernel.pending_owner_exit_retry_len(), 0);
        assert_eq!(self.scheduler.kernel.pending_resident_action_len(), 0);
    }

    fn physically_present(&self, pid: &DreamPid) -> bool {
        let mut present = false;
        self.scheduler
            .kernel
            .residents
            .visit_residents(|process| present |= process.pid == *pid);
        present
    }

    fn run_fixture(
        &mut self,
        function: &str,
        args: &[Term],
        report: &Sender<Event>,
    ) -> (DreamPid, Term) {
        let pid = self.spawn(function, args);
        let value = dreamvm_etf::owned_to_etf(self.scheduler.run_entry(&pid).unwrap()).unwrap();
        assert!(
            self.exited.insert(pid.clone()),
            "the exact original normal completion occurs once"
        );
        while self.physically_present(&pid)
            || self.scheduler.kernel.pending_owner_exit_retry_len() != 0
            || self.scheduler.kernel.pending_resident_service_len() != 0
            || self.scheduler.kernel.pending_resident_action_len() != 0
        {
            assert!(
                Instant::now() < self.deadline,
                "same-phase physical close deadline"
            );
            self.step(report);
        }
        self.assert_returned(&pid);
        (pid, value)
    }

    fn inspect(&mut self, fixers: &[DreamPid], report: &Sender<Event>) {
        let (pid, value) = self.run_fixture("inspect", &[self.names_term()], report);
        let fields = tuple(&value);
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0], atom("fixation_inspection"));
        assert_eq!(fields[1], Term::Pid(pid.to_erly()));
        let tables = list(&fields[2]);
        assert_eq!(tables.len(), self.names.len());
        let expected: HashSet<_> = fixers.iter().map(DreamPid::to_erly).collect();
        assert_eq!(expected.len(), fixers.len());
        for (table, name) in tables.iter().zip(&self.names) {
            let fields = tuple(table);
            assert_eq!(fields.len(), 3);
            assert_eq!(&fields[0], name);
            if expected.is_empty() {
                assert_eq!(fields[1], atom("false"));
                assert_eq!(fields[2], atom("false"));
            } else {
                assert_eq!(fields[1], atom("true"));
                let fixed = tuple(&fields[2]);
                assert_eq!(fixed.len(), 2);
                let clock = tuple(&fixed[0]);
                assert_eq!(clock.len(), 3);
                for part in clock {
                    let _ = number(part);
                }
                let entries = list(&fixed[1]);
                assert_eq!(entries.len(), expected.len());
                let actual = entries
                    .iter()
                    .map(|entry| {
                        let entry = tuple(entry);
                        assert_eq!(entry.len(), 2);
                        assert_eq!(number(&entry[1]), 1);
                        let Term::Pid(pid) = &entry[0] else {
                            panic!("actual fixer identity")
                        };
                        pid.clone()
                    })
                    .collect::<HashSet<_>>();
                assert_eq!(actual, expected);
            }
        }
    }

    fn work(&mut self, report: &Sender<Event>) {
        let count = self.input.total / self.homes;
        let mut originals = Vec::new();
        match self.input.work {
            Work::Targets => {
                for _ in 0..count {
                    assert!(Instant::now() < self.deadline, "fixed target work deadline");
                    let (pid, value) = self.run_fixture(
                        "target",
                        &[self.names_term(), integer(self.input.nesting)],
                        report,
                    );
                    assert_eq!(
                        value,
                        Term::Tuple(vec![
                            atom("target_done"),
                            Term::Pid(pid.to_erly()),
                            integer(self.input.nesting),
                            integer(self.input.tables)
                        ])
                    );
                    originals.push(pid);
                }
            }
            Work::Pairs => {
                let (pid, value) =
                    self.run_fixture("pairs", &[self.names_term(), integer(count)], report);
                assert_eq!(
                    value,
                    Term::Tuple(vec![
                        atom("pairs_done"),
                        Term::Pid(pid.to_erly()),
                        integer(count),
                        integer(self.input.tables)
                    ])
                );
                originals.push(pid);
            }
        }
        assert!(
            Instant::now() < self.deadline,
            "work finishes within shared absolute budget"
        );
        self.work_done = true;
        report
            .send(Event::WorkDone(self.home, count, originals))
            .unwrap();
    }

    fn step(&mut self, report: &Sender<Event>) {
        self.steps += 1;
        match self.scheduler.run_one() {
            crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value) => {
                assert!(self.births.contains(&pid), "no unaccounted fixture child");
                assert!(self.exited.insert(pid.clone()));
                let value = dreamvm_etf::owned_to_etf(value).unwrap();
                if self.owner_report.as_ref() == Some(&pid) {
                    assert_eq!(
                        value,
                        Term::Tuple(vec![
                            atom("owner_ready"),
                            Term::Pid(self.owner.as_ref().unwrap().to_erly()),
                            integer(self.input.tables)
                        ])
                    );
                    report.send(Event::OwnerReady).unwrap();
                } else if self.fixer_report.as_ref() == Some(&pid) {
                    let fields = tuple(&value);
                    assert_eq!(fields.len(), 2);
                    assert_eq!(fields[0], atom("fixers_ready"));
                    let entries = list(&fields[1]);
                    assert_eq!(entries.len(), self.fixers.len());
                    let expected = self
                        .fixers
                        .iter()
                        .map(DreamPid::to_erly)
                        .collect::<HashSet<_>>();
                    let actual = entries
                        .iter()
                        .map(|entry| {
                            let fields = tuple(entry);
                            assert_eq!(fields.len(), 2);
                            assert_eq!(number(&fields[1]), self.input.tables);
                            let Term::Pid(pid) = &fields[0] else {
                                panic!("actual prepared fixer")
                            };
                            pid.clone()
                        })
                        .collect::<HashSet<_>>();
                    assert_eq!(actual, expected);
                    report
                        .send(Event::FixersReady(self.home, self.fixers.clone()))
                        .unwrap();
                } else {
                    assert_eq!(value, atom("ok"));
                }
            }
            crate::RunResult::Exception(pid, failure) => {
                panic!("actual fixation fixture {pid:?}: {failure:?}")
            }
            crate::RunResult::Exited(_, reason, _) => panic!("abnormal fixture exit {reason:?}"),
            crate::RunResult::NodeTerminated(_) | crate::RunResult::HaltRequested(_) => {
                panic!("fixture terminated VM")
            }
            crate::RunResult::Drained => {
                self.parks += 1;
                self.scheduler.park_for_io_public(1);
            }
            crate::RunResult::Yielded(pid) | crate::RunResult::Waiting(pid) => {
                assert!(self.births.contains(&pid) && !self.exited.contains(&pid));
            }
            crate::RunResult::ResidentActionWait(pid) => assert!(self.births.contains(&pid)),
            other => panic!("unexpected fixation service outcome: {other:?}"),
        }
    }

    fn run(mut self, commands: Receiver<Command>, report: Sender<Event>) -> String {
        loop {
            match commands.try_recv() {
                Ok(Command::SpawnFixers) => {
                    assert!(self.fixer_report.is_none());
                    let count = (self.home..self.input.fixers).step_by(self.homes).count();
                    let observer = self.spawn("await_fixers", &[integer(count)]);
                    self.fixer_report = Some(observer.clone());
                    for _ in 0..count {
                        let pid = self
                            .spawn("fixer", &[Term::Pid(observer.to_erly()), self.names_term()]);
                        self.fixers.push(pid);
                    }
                }
                Ok(Command::Inspect(tag, fixers)) => {
                    assert_eq!(self.home, 0);
                    self.inspect(&fixers, &report);
                    report.send(Event::Inspected(tag)).unwrap();
                }
                Ok(Command::Go(deadline)) => {
                    assert!(!self.work_done);
                    self.deadline = deadline;
                    self.work(&report);
                }
                Ok(Command::BeginTeardown(deadline)) => {
                    assert!(self.work_done && !self.teardown);
                    self.teardown = true;
                    self.deadline = deadline;
                }
                Ok(Command::StopFixers) => {
                    assert!(self.teardown && !self.stopping_fixers);
                    self.stopping_fixers = true;
                    for pid in self.fixers.clone() {
                        self.send(&pid, "stop");
                    }
                }
                Ok(Command::StopOwner) => {
                    assert!(self.fixers_gone && !self.stopping_owner);
                    self.stopping_owner = true;
                    if let Some(owner) = self.owner.clone() {
                        self.send(&owner, "stop");
                    }
                }
                Ok(Command::Release(all)) => {
                    assert!(self.done);
                    let live = self.scheduler.kernel.state().live_set_handle();
                    assert!(
                        all.iter().all(|pid| !live.contains(pid)
                            && !self.scheduler.kernel.contains_resident(pid))
                    );
                    assert!(self.physically_absent(&all));
                    assert_eq!(self.scheduler.env.resident_ets_registry.table_count(), 0);
                    return format!(
                        "home={} background_fixers={} normal_exits={} steps={} drained_parks={} physical_retirement=true pending_empty=true",
                        self.home + 1,
                        self.fixers.len(),
                        self.exited.len(),
                        self.steps,
                        self.parks
                    );
                }
                Err(TryRecvError::Disconnected) => panic!("fixation controller stopped"),
                Err(TryRecvError::Empty) => {}
            }
            assert!(
                Instant::now() < self.deadline,
                "home {} absolute phase deadline",
                self.home
            );
            self.step(&report);
            if self.stopping_fixers && !self.fixers_gone {
                let cohort = self.fixers.iter().cloned().collect::<HashSet<_>>();
                if cohort.iter().all(|pid| self.exited.contains(pid))
                    && self.physically_absent(&cohort)
                {
                    for pid in &cohort {
                        self.assert_returned(pid);
                    }
                    self.fixers_gone = true;
                    report.send(Event::FixersGone(self.home)).unwrap();
                }
            }
            if self.stopping_owner
                && !self.done
                && self.exited.len() == self.births.len()
                && self.physically_absent(&self.births)
                && !self.scheduler.kernel.has_beam_tasks()
            {
                assert_eq!(self.scheduler.kernel.pending_owner_exit_retry_len(), 0);
                assert_eq!(self.scheduler.kernel.pending_resident_service_len(), 0);
                assert_eq!(self.scheduler.kernel.pending_resident_action_len(), 0);
                self.done = true;
                report
                    .send(Event::Done(
                        self.home,
                        self.births.iter().cloned().collect(),
                    ))
                    .unwrap();
            }
        }
    }
}

pub(crate) fn run_from_env() {
    let prepare = Instant::now() + PREPARE;
    let read = |key: &str| std::env::var(key).unwrap();
    let input = Input {
        work: match read("DREAM_FIXATION_WORK").as_str() {
            "targets" => Work::Targets,
            "pairs" => Work::Pairs,
            _ => panic!("unknown fixation workload"),
        },
        tables: read("DREAM_FIXATION_TABLES").parse().unwrap(),
        fixers: read("DREAM_FIXATION_FIXERS").parse().unwrap(),
        nesting: read("DREAM_FIXATION_NESTING").parse().unwrap(),
        total: read("DREAM_FIXATION_TOTAL").parse().unwrap(),
    };
    let cpus = read("DREAM_FIXATION_CPUS")
        .split(',')
        .map(|cpu| cpu.parse::<usize>().unwrap())
        .collect::<Vec<_>>();
    let homes = cpus.len();
    assert!(matches!(homes, 1 | 4));
    assert!(matches!(input.total, 4 | 1024) && input.total.is_multiple_of(homes));
    assert!(matches!(input.tables, 1 | 64));
    assert!(matches!(input.fixers, 0 | 1 | 64 | 1024));
    assert!(matches!(input.nesting, 0 | 1 | 3));
    assert!(
        input.tables == 1
            || (input.fixers == 1 && input.nesting == 0 && input.work == Work::Targets)
    );
    assert!(input.nesting != 3 || input.fixers == 0);
    assert!(
        input.work != Work::Pairs || (input.tables == 1 && input.fixers == 1 && input.nesting == 0)
    );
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
    let mut module = None;
    for bytes in [
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erlang.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erts_internal.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/lists.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/ets.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/ets_fixation_exit_perf.beam")
            .as_slice(),
    ] {
        let repr = dreamvm_loader::parse_beam(bytes).unwrap();
        let lowered = dreamvm_ir::lower(&repr, primary.env.bifs.bif_table.as_ref()).unwrap();
        module = Some(primary.activate_portable_module(Arc::new(lowered)).unwrap());
    }
    let module = module.unwrap();
    let names = (0..input.tables)
        .map(|index| atom(&format!("fixation_exit_table_{index}")))
        .collect::<Vec<_>>();
    let environment = primary.arc_environment();
    let directory = primary.kernel.state().pid_directory_handle();
    let live = primary.kernel.state().live_set_handle();
    let domain = primary.vm_identity_domain().clone();
    let schedulers = crate::SchedulerSet::build(primary, homes).into_schedulers();
    let (report, events) = mpsc::channel();
    let receive = |deadline: Instant| {
        let event = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if let Event::Failed(home) = event {
            panic!("fixation owner {home} failed");
        }
        event
    };
    let receipts = std::thread::scope(|scope| {
        let mut commands = Vec::new();
        let mut workers = Vec::new();
        for (home, (scheduler, &cpu)) in schedulers.into_iter().zip(&cpus).enumerate() {
            let (send, receiver) = mpsc::channel();
            commands.push(send);
            let report = report.clone();
            let module = Arc::clone(&module);
            let names = names.clone();
            let environment = Arc::clone(&environment);
            let directory = Arc::clone(&directory);
            let live = Arc::clone(&live);
            let domain = domain.clone();
            workers.push(
                std::thread::Builder::new()
                    .name(format!("fixation-exit-{home}"))
                    .stack_size(crate::BEAM_INTERP_STACK_SIZE)
                    .spawn_scoped(scope, move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let mut affinity = rustix::thread::CpuSet::new();
                            affinity.set(cpu);
                            rustix::thread::sched_setaffinity(None, &affinity).unwrap();
                            assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
                            let mut state = Worker {
                                scheduler,
                                module,
                                home,
                                homes,
                                names,
                                input,
                                deadline: prepare,
                                owner: None,
                                owner_report: None,
                                fixers: Vec::new(),
                                fixer_report: None,
                                births: HashSet::new(),
                                exited: HashSet::new(),
                                work_done: false,
                                teardown: false,
                                stopping_fixers: false,
                                fixers_gone: false,
                                stopping_owner: false,
                                done: false,
                                steps: 0,
                                parks: 0,
                            };
                            state.scheduler.kernel.claim_resident_home().unwrap();
                            assert_eq!(state.scheduler.scheduler_id().0 as usize, home + 1);
                            assert!(state.scheduler.vm_identity_domain().same_vm(&domain));
                            assert!(Arc::ptr_eq(
                                &state.scheduler.arc_environment(),
                                &environment
                            ));
                            assert!(Arc::ptr_eq(
                                &state.scheduler.kernel.state().pid_directory_handle(),
                                &directory
                            ));
                            assert!(Arc::ptr_eq(
                                &state.scheduler.kernel.state().live_set_handle(),
                                &live
                            ));
                            if home == 0 {
                                let observer = state.spawn("await_one", &[]);
                                let owner = state.spawn(
                                    "owner",
                                    &[Term::Pid(observer.to_erly()), state.names_term()],
                                );
                                state.owner = Some(owner);
                                state.owner_report = Some(observer);
                            }
                            report.send(Event::HomeReady(home)).unwrap();
                            state.run(receiver, report.clone())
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
        let mut ready = vec![false; homes];
        let mut owner_ready = false;
        for _ in 0..homes + 1 {
            match receive(prepare) {
                Event::HomeReady(home) => assert!(!std::mem::replace(&mut ready[home], true)),
                Event::OwnerReady => assert!(!std::mem::replace(&mut owner_ready, true)),
                _ => panic!("original table preparation phase"),
            }
        }
        for command in &commands {
            command.send(Command::SpawnFixers).unwrap();
        }
        ready.fill(false);
        let mut fixers = Vec::new();
        for _ in 0..homes {
            let Event::FixersReady(home, originals) = receive(prepare) else {
                panic!("fixer readiness")
            };
            assert!(!std::mem::replace(&mut ready[home], true));
            assert_eq!(originals.len(), (home..input.fixers).step_by(homes).count());
            fixers.extend(originals);
        }
        assert_eq!(fixers.len(), input.fixers);
        assert_eq!(fixers.iter().collect::<HashSet<_>>().len(), input.fixers);
        let fixers = Arc::new(fixers);
        commands[0]
            .send(Command::Inspect(0, Arc::clone(&fixers)))
            .unwrap();
        assert!(matches!(receive(prepare), Event::Inspected(0)));
        let work_deadline = Instant::now() + WORK;
        for command in &commands {
            command.send(Command::Go(work_deadline)).unwrap();
        }
        ready.fill(false);
        let mut completed = 0;
        let mut original_targets = HashSet::new();
        let mut target_numbers = HashSet::new();
        for _ in 0..homes {
            let Event::WorkDone(home, count, originals) = receive(work_deadline) else {
                panic!("exact original work completion")
            };
            assert!(!std::mem::replace(&mut ready[home], true));
            assert_eq!(count, input.total / homes);
            assert_eq!(
                originals.len(),
                if input.work == Work::Targets {
                    count
                } else {
                    1
                }
            );
            for pid in originals {
                assert!(target_numbers.insert((pid.id(), pid.serial())));
                assert!(original_targets.insert(pid));
            }
            completed += count;
        }
        assert_eq!(completed, input.total);
        let expected_targets = if input.work == Work::Targets {
            input.total
        } else {
            homes
        };
        assert_eq!(original_targets.len(), expected_targets);
        let teardown = Instant::now() + TEARDOWN;
        for command in &commands {
            command.send(Command::BeginTeardown(teardown)).unwrap();
        }
        commands[0]
            .send(Command::Inspect(1, Arc::clone(&fixers)))
            .unwrap();
        assert!(matches!(receive(teardown), Event::Inspected(1)));
        for command in &commands {
            command.send(Command::StopFixers).unwrap();
        }
        ready.fill(false);
        for _ in 0..homes {
            let Event::FixersGone(home) = receive(teardown) else {
                panic!("actual fixer selected retirement")
            };
            assert!(!std::mem::replace(&mut ready[home], true));
        }
        commands[0]
            .send(Command::Inspect(2, Arc::new(Vec::new())))
            .unwrap();
        assert!(matches!(receive(teardown), Event::Inspected(2)));
        for command in &commands {
            command.send(Command::StopOwner).unwrap();
        }
        ready.fill(false);
        let mut all = HashSet::new();
        for _ in 0..homes {
            let Event::Done(home, births) = receive(teardown) else {
                panic!("all original physical retirement")
            };
            assert!(!std::mem::replace(&mut ready[home], true));
            for pid in births {
                assert!(all.insert(pid));
            }
        }
        assert_eq!(all.len(), input.fixers + homes + 5 + expected_targets);
        assert!(original_targets.iter().all(|pid| all.contains(pid)));
        assert!(fixers.iter().all(|pid| all.contains(pid)));
        assert!(all.iter().all(|pid| !live.contains(pid)));
        let all = Arc::new(all);
        for command in &commands {
            command.send(Command::Release(Arc::clone(&all))).unwrap();
        }
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    for receipt in receipts {
        println!("{receipt}");
    }
    println!(
        "ordinary_library=true test=false observers=false shared_vm=true shared_environment=true shared_directory=true shared_liveset=true homes={homes} work={:?} tables={} rows_per_table=64 background_fixers={} nesting={} aggregate_logical_work={} actual_work_targets={} stable_fixation_sets_verified=true complete_rows_verified=true owner_deleted_last=true prep_seconds=600 work_seconds=180 teardown_seconds=600 outer_seconds=1500 outer_kill_after_seconds=10 stack_bytes={} work_digest={:?}:{}:{}:{}:{}:{}",
        input.work,
        input.tables,
        input.fixers,
        input.nesting,
        input.total,
        if input.work == Work::Targets {
            input.total
        } else {
            homes
        },
        crate::BEAM_INTERP_STACK_SIZE,
        input.work,
        input.tables,
        input.fixers,
        input.nesting,
        input.total,
        homes
    );
}
