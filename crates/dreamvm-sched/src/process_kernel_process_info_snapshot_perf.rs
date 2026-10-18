// Owning real-BEAM process_info consumer; no synthetic Task or relationship writes.
#![allow(
    clippy::mutable_key_type,
    reason = "this benchmark stores only local PIDs from one VM identity domain; equality short-circuits there and hashing uses immutable serial/id"
)]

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
fn tuple(fields: Vec<Term>) -> Term {
    Term::Tuple(fields)
}
fn list(fields: Vec<Term>) -> Term {
    Term::List {
        elements: fields,
        tail: Box::new(Term::Nil),
    }
}

fn decode<T: Decode>(source: OwnedTerm) -> T {
    let mut progress = OwnedDecodeSession::<T>::new(source).resume(64);
    let mut allocation_refusals = 0;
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
            OwnedDecodeProgress::NeedCapacity {
                session, request, ..
            } => {
                // DocumentWork/TypedOutput retry their original fallible reserve
                // in resume; neither requires a separate capacity API. Bound a
                // persistent allocator refusal instead of spinning to slice cap.
                allocation_refusals += 1;
                assert!(
                    allocation_refusals <= 64,
                    "persistent output storage refusal: {request:?}"
                );
                session.resume(64)
            }
            OwnedDecodeProgress::Ready { source, value, .. } => {
                drop(source);
                return value;
            }
            OwnedDecodeProgress::Failed { rejection, .. } => {
                panic!("actual fixture result: {rejection:?}")
            }
        };
    }
    panic!("fixed authored fixture output did not finish decoding")
}

#[derive(Clone)]
struct Birth {
    caller: DreamPid,
    ready: DreamPid,
    work: DreamPid,
}
#[derive(Clone)]
struct Ready {
    caller: DreamPid,
    target: DreamPid,
    peers: Vec<DreamPid>,
}

enum Command {
    Setup {
        caller: DreamPid,
    },
    Verify {
        own: Ready,
        all_births: Arc<HashSet<DreamPid>>,
    },
    Go(Instant),
    Finish(Instant),
    Release,
}
enum Event {
    Born(usize, Birth),
    Target(usize, DreamPid),
    Ready(usize, Ready),
    Prepared(usize),
    WorkDone(usize),
    Done(usize, usize),
    Failed(usize),
}

struct Worker {
    scheduler: crate::Scheduler,
    module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
    home: usize,
    count: usize,
    population: usize,
    capture_stack: bool,
    birth: Birth,
    target: Option<DreamPid>,
    requested: Option<Ready>,
    own: Option<Ready>,
    all_births: Option<Arc<HashSet<DreamPid>>>,
    local_births: HashSet<DreamPid>,
    exited: HashSet<DreamPid>,
    steps: usize,
    idle: usize,
    parks: usize,
    prepared: bool,
    work_done: bool,
    caller_done: bool,
    last_result_etf_hex: Option<String>,
}

impl Worker {
    fn spawn(
        scheduler: &mut crate::Scheduler,
        module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
        function: &str,
        args: &[Term],
    ) -> DreamPid {
        let name = scheduler.atom_table().intern(function).unwrap();
        let entry = scheduler.prepare_selected_direct_entry(name, args).unwrap();
        let pid = scheduler
            .try_spawn_activated_module(Arc::clone(module), entry, SpawnOpts::default())
            .unwrap();
        assert!(scheduler.kernel.contains_resident(&pid));
        pid
    }

    fn send_control(&mut self, message: &str) {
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
                "process_info_bench",
            )),
        );
        assert!(
            self.scheduler
                .kernel
                .publish_selected_message_envelope(&self.birth.caller, envelope, true)
                .unwrap()
                .is_some()
        );
    }

    fn step(&mut self, report: &Sender<Event>) {
        self.steps += 1;
        match self.scheduler.run_one() {
            crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value) => {
                assert!(
                    self.exited.insert(pid.clone()),
                    "each real original completion observed once"
                );
                if pid == self.birth.ready {
                    let (tag, caller, target, peers) =
                        decode::<(erly_symbols::Atom, DreamPid, DreamPid, Vec<DreamPid>)>(value);
                    assert_eq!(tag.as_str(), "snapshot_queries_ready");
                    assert_eq!(caller, self.birth.caller);
                    assert_eq!(peers.len(), self.population);
                    assert!(peers.iter().all(|pid| {
                        pid.local_parts(self.scheduler.vm_identity_domain())
                            .is_some()
                    }));
                    let unique = peers.iter().collect::<HashSet<_>>();
                    assert_eq!(unique.len(), peers.len());
                    let ready = Ready {
                        caller,
                        target,
                        peers,
                    };
                    report.send(Event::Ready(self.home, ready.clone())).unwrap();
                    self.requested = Some(ready);
                } else if pid == self.birth.work {
                    let (tag, caller, target, count) =
                        decode::<(erly_symbols::Atom, DreamPid, DreamPid, usize)>(value);
                    assert_eq!(tag.as_str(), "snapshot_work_done");
                    assert_eq!(caller, self.birth.caller);
                    assert_eq!(target, self.requested.as_ref().unwrap().target);
                    assert_eq!(count, self.count);
                    assert!(!self.work_done);
                    self.work_done = true;
                    report.send(Event::WorkDone(self.home)).unwrap();
                } else if pid == self.birth.caller {
                    let mut fields = value
                        .select_same_backing_roles(
                            (0..5)
                                .map(|index| {
                                    dreamvm_term::OwnedTermRolePath::root()
                                        .tuple_field(index)
                                        .unwrap()
                                })
                                .collect::<Vec<_>>()
                                .into_boxed_slice(),
                        )
                        .unwrap()
                        .into_roles()
                        .into_iter();
                    assert_eq!(
                        decode::<erly_symbols::Atom>(fields.next().unwrap()).as_str(),
                        "snapshot_done"
                    );
                    let target = decode::<DreamPid>(fields.next().unwrap());
                    let count = decode::<usize>(fields.next().unwrap());
                    let peers = decode::<Vec<DreamPid>>(fields.next().unwrap());
                    assert_eq!(target, self.requested.as_ref().unwrap().target);
                    assert_eq!(count, self.count);
                    assert_eq!(peers, self.requested.as_ref().unwrap().peers);
                    // Every result was already inspected by the real BEAM loop.
                    // Convert the complete last output as an additional physical
                    // graph check; no opaque suffix is replaced by a digest.
                    let last = dreamvm_etf::owned_to_etf(fields.next().unwrap()).unwrap();
                    assert_ne!(last, atom("undefined"));
                    if self.capture_stack {
                        let mut encoded = Vec::new();
                        erly_etf::encode_term(&last, &mut encoded);
                        self.last_result_etf_hex =
                            Some(encoded.iter().map(|byte| format!("{byte:02x}")).collect());
                    }
                    std::hint::black_box(last);
                    assert!(fields.next().is_none());
                    assert!(self.work_done && !self.caller_done);
                    self.caller_done = true;
                } else {
                    assert!(
                        pid == *self.target.as_ref().unwrap()
                            || self
                                .all_births
                                .as_ref()
                                .is_some_and(|all| all.contains(&pid)),
                        "unexpected normal completion {pid:?}"
                    );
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
                panic!("process-info workload terminated VM")
            }
            crate::RunResult::Drained => {
                self.parks += 1;
                self.scheduler.park_for_io_public(1);
            }
            _ => self.idle += 1,
        }
    }

    fn preparation_complete(&self) -> bool {
        let Some(own) = &self.own else { return false };
        self.scheduler
            .kernel
            .with_resident(&own.target, |process| {
                if process.status != dreamvm_process::ProcessStatus::Waiting {
                    return false;
                }
                assert_eq!(process.group_leader.as_ref(), Some(&own.target));
                assert_eq!(process.inbox.message_len(), 0);
                assert!(process.pending_trap.is_none());
                let mut peers = own.peers.clone();
                peers.sort();
                let Some(rare) = process.rare_opt() else {
                    assert_eq!(self.population, 0);
                    return true;
                };
                assert!(rare.pending_introspect.is_empty());
                assert_eq!(rare.links.sorted_values(), peers);
                assert_eq!(rare.monitors_out.len(), self.population);
                let mut outgoing = rare
                    .monitors_out
                    .values()
                    .map(|target| match target {
                        dreamvm_process::OutgoingMonitorTarget::Pid(pid) => pid.clone(),
                        _ => panic!("actual peer PID monitor expected"),
                    })
                    .collect::<Vec<_>>();
                outgoing.sort();
                assert_eq!(outgoing, peers);
                assert!(rare.port_monitors_out.is_empty());
                let mut incoming = rare.monitors_in.values().cloned().collect::<Vec<_>>();
                incoming.sort();
                assert_eq!(incoming, peers);
                assert_eq!(rare.suspending.len(), self.population);
                assert_eq!(rare.active_suspends.len(), self.population);
                for peer in &peers {
                    assert_eq!(rare.suspending.get(peer), Some(&1));
                    assert!(rare.active_suspends.contains(peer));
                }
                assert_eq!(rare.last_calls.len(), self.population);
                for event in &rare.last_calls {
                    let dreamvm_process::SavedCallEvent::Mfa(module, function, arity) = event
                    else {
                        panic!("the original prepared history contains only marker calls");
                    };
                    assert_eq!(
                        (module.as_str(), function.as_str(), *arity),
                        ("process_info_selected_transport", "snapshot_mark", 1)
                    );
                }
                true
            })
            .unwrap_or(false)
    }

    fn physically_absent(&self, originals: &HashSet<DreamPid>) -> bool {
        let mut retained = false;
        // The complete Store visit includes retained closing bodies that a
        // live-only directory/kernel observation might no longer expose.
        self.scheduler.kernel.residents.visit_residents(|process| {
            retained |= originals.contains(&process.pid);
        });
        !retained
    }

    fn retired(&self) -> bool {
        if !self.caller_done {
            return false;
        }
        self.exited.len() == self.local_births.len()
            && self
                .local_births
                .iter()
                .all(|pid| !self.scheduler.kernel.contains_resident(pid))
            && self.physically_absent(&self.local_births)
            && !self.scheduler.kernel.has_beam_tasks()
    }

    fn run(
        mut self,
        commands: Receiver<Command>,
        report: Sender<Event>,
        prep_deadline: Instant,
    ) -> String {
        let mut deadline = prep_deadline;
        let mut finishing = false;
        let mut announced_done = false;
        loop {
            match commands.try_recv() {
                Ok(Command::Setup { caller }) => {
                    assert!(self.target.is_none());
                    let target_function = if self.capture_stack {
                        "snapshot_stack_target"
                    } else {
                        "snapshot_target"
                    };
                    let target = Self::spawn(
                        &mut self.scheduler,
                        &self.module,
                        target_function,
                        &[Term::Pid(caller.to_erly()), integer(self.population)],
                    );
                    report
                        .send(Event::Target(self.home, target.clone()))
                        .unwrap();
                    self.target = Some(target);
                }
                Ok(Command::Verify { own, all_births }) => {
                    assert_eq!(self.target.as_ref(), Some(&own.target));
                    self.scheduler.kernel.residents.visit_residents(|process| {
                        if all_births.contains(&process.pid) {
                            self.local_births.insert(process.pid.clone());
                        }
                    });
                    self.local_births.extend(self.exited.iter().cloned());
                    assert!(self.local_births.contains(&self.birth.caller));
                    assert!(self.local_births.contains(&self.birth.work));
                    assert!(self.local_births.contains(&own.target));
                    self.own = Some(own);
                    self.all_births = Some(all_births);
                }
                Ok(Command::Go(work_deadline)) => {
                    assert!(self.prepared);
                    deadline = work_deadline;
                    self.send_control("snapshot_go");
                }
                Ok(Command::Finish(teardown_deadline)) => {
                    assert!(self.work_done);
                    deadline = teardown_deadline;
                    finishing = true;
                    self.send_control("snapshot_finish");
                }
                Ok(Command::Release) => {
                    assert!(announced_done);
                    let live = self.scheduler.kernel.state().live_set_handle();
                    assert!(
                        self.all_births
                            .as_ref()
                            .unwrap()
                            .iter()
                            .all(|pid| !live.contains(pid)
                                && !self.scheduler.kernel.contains_resident(pid)),
                        "global LiveSet and every actual home retire all original births"
                    );
                    assert!(self.physically_absent(self.all_births.as_ref().unwrap()));
                    let receipt = format!(
                        "home={} queries={} peers={} service_steps={} other_run_results={} drained_parks={} all_originals_retired=true results_verified=true",
                        self.scheduler.id.0,
                        self.count,
                        self.population,
                        self.steps,
                        self.idle,
                        self.parks
                    );
                    if self.capture_stack {
                        let last_result_etf_hex = self
                            .last_result_etf_hex
                            .as_deref()
                            .expect("the actual BEAM loop returned a fully inspected result");
                        return format!("{receipt} last_result_etf_hex={last_result_etf_hex}");
                    }
                    return receipt;
                }
                Err(TryRecvError::Disconnected) => {
                    panic!("controller stopped; no sibling waits forever")
                }
                Err(TryRecvError::Empty) => {}
            }
            assert!(
                Instant::now() < deadline,
                "home {} absolute phase deadline expired",
                self.home
            );
            self.step(&report);
            if !self.prepared && self.own.is_some() && self.preparation_complete() {
                self.prepared = true;
                report.send(Event::Prepared(self.home)).unwrap();
            }
            if finishing && !announced_done && self.retired() {
                announced_done = true;
                report
                    .send(Event::Done(self.home, self.exited.len()))
                    .unwrap();
            }
            // Even after local completion, this actual home continues ordinary
            // service until every sibling has proved physical/global cleanup.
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

fn pin(cpu: usize) {
    let mut mask = rustix::thread::CpuSet::new();
    mask.set(cpu);
    rustix::thread::sched_setaffinity(None, &mask).unwrap();
    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), mask);
}

fn receive(events: &Receiver<Event>, deadline: Instant) -> Event {
    let event = events
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .expect("shared absolute controller phase deadline");
    if let Event::Failed(home) = event {
        panic!("owning worker {home} failed")
    }
    event
}

pub(crate) fn run_from_env() {
    let prep_deadline = Instant::now() + PREP;
    let read = |name: &str| std::env::var(name).unwrap();
    let name = read("DREAM_PROCESS_INFO_CASE");
    let capture_stack = matches!(
        name.as_str(),
        "capture-status" | "current-stacktrace" | "backtrace" | "stacktrace-and-backtrace"
    );
    let population: usize = read("DREAM_PROCESS_INFO_POPULATION").parse().unwrap();
    let total: usize = read("DREAM_PROCESS_INFO_TOTAL").parse().unwrap();
    let cpus = read("DREAM_PROCESS_INFO_CPUS")
        .split(',')
        .map(|cpu| cpu.parse::<usize>().unwrap())
        .collect::<Vec<_>>();
    let owners = cpus.len();
    assert!(matches!(owners, 1 | 4));
    assert!(matches!(population, 0 | 64 | 4096));
    assert!(total > 0 && total <= 4096 && total.is_multiple_of(owners));
    assert!(owners == 1 || (name == "status" && population == 4096));
    assert!(
        !capture_stack || (owners == 1 && population == 0 && total == 4096),
        "fixed demand-capture rows use one owner, no related peers, and 4096 actual BIF queries"
    );
    let items = match name.as_str() {
        "capture-status" | "status" => atom("status"),
        "current-stacktrace" => atom("current_stacktrace"),
        "backtrace" => atom("backtrace"),
        "stacktrace-and-backtrace" => list(vec![atom("current_stacktrace"), atom("backtrace")]),
        "message_queue_len" => atom("message_queue_len"),
        "all-collections" => list(
            [
                "links",
                "monitors",
                "monitored_by",
                "suspending",
                "last_calls",
                "status",
                "message_queue_len",
            ]
            .into_iter()
            .map(atom)
            .collect(),
        ),
        "default" => atom("default"),
        "dictionary" => tuple(vec![atom("dictionary"), atom("snapshot_payload")]),
        _ => panic!("fixed process-info case"),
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
    for bytes in [
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erlang.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erts_internal.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/lists.beam").as_slice(),
    ] {
        activate(&mut primary, bytes);
    }
    let module = activate(
        &mut primary,
        include_bytes!("../../dreamvm-test-fixtures/fixtures/process_info_selected_transport.beam"),
    );
    let domain = primary.vm_identity_domain().clone();
    let schedulers = crate::SchedulerSet::build(primary, owners).into_schedulers();
    let (report, events) = mpsc::channel();
    let (receipts, births_count) = std::thread::scope(|scope| {
        let mut commands = Vec::new();
        let mut workers = Vec::new();
        for (home, (mut scheduler, &cpu)) in schedulers.into_iter().zip(&cpus).enumerate() {
            let module = Arc::clone(&module);
            let domain = domain.clone();
            let report = report.clone();
            let items = items.clone();
            let (command, receiver) = mpsc::channel();
            commands.push(command);
            workers.push(
                std::thread::Builder::new()
                    .name(format!("process-info-{home}"))
                    .stack_size(crate::BEAM_INTERP_STACK_SIZE)
                    .spawn_scoped(scope, move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            pin(cpu);
                            scheduler.kernel.claim_resident_home().unwrap();
                            assert_eq!(scheduler.id.0 as usize, home + 1);
                            assert!(scheduler.vm_identity_domain().same_vm(&domain));
                            let ready = Worker::spawn(&mut scheduler, &module, "await_one", &[]);
                            let work = Worker::spawn(&mut scheduler, &module, "await_one", &[]);
                            let caller = Worker::spawn(
                                &mut scheduler,
                                &module,
                                "snapshot_queries",
                                &[
                                    Term::Pid(ready.to_erly()),
                                    Term::Pid(work.to_erly()),
                                    items,
                                    integer(total / owners),
                                ],
                            );
                            let birth = Birth {
                                caller,
                                ready,
                                work,
                            };
                            report.send(Event::Born(home, birth.clone())).unwrap();
                            Worker {
                                scheduler,
                                module,
                                home,
                                count: total / owners,
                                population,
                                capture_stack,
                                birth,
                                target: None,
                                requested: None,
                                own: None,
                                all_births: None,
                                local_births: HashSet::new(),
                                exited: HashSet::new(),
                                steps: 0,
                                idle: 0,
                                parks: 0,
                                prepared: false,
                                work_done: false,
                                caller_done: false,
                                last_result_etf_hex: None,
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
        let mut births = vec![None; owners];
        for _ in 0..owners {
            let Event::Born(home, birth) = receive(&events, prep_deadline) else {
                panic!("expected genuine caller admission")
            };
            assert!(births[home].replace(birth).is_none());
        }
        let births = births.into_iter().map(Option::unwrap).collect::<Vec<_>>();
        for home in 0..owners {
            commands[home]
                .send(Command::Setup {
                    caller: births[(home + owners - 1) % owners].caller.clone(),
                })
                .unwrap();
        }
        let mut targets = vec![None; owners];
        let mut ready = vec![None; owners];
        for _ in 0..owners * 2 {
            match receive(&events, prep_deadline) {
                Event::Target(home, target) => assert!(targets[home].replace(target).is_none()),
                Event::Ready(home, observed) => assert!(ready[home].replace(observed).is_none()),
                _ => panic!("unexpected source preparation event"),
            }
        }
        let targets = targets.into_iter().map(Option::unwrap).collect::<Vec<_>>();
        let ready = ready.into_iter().map(Option::unwrap).collect::<Vec<_>>();
        let mut all = HashSet::new();
        for home in 0..owners {
            assert_eq!(ready[home].caller, births[home].caller);
            assert_eq!(ready[home].target, targets[(home + 1) % owners]);
            assert!(all.insert(births[home].caller.clone()));
            assert!(all.insert(births[home].ready.clone()));
            assert!(all.insert(births[home].work.clone()));
            assert!(all.insert(targets[home].clone()));
            for peer in &ready[home].peers {
                assert!(all.insert(peer.clone()));
            }
        }
        assert_eq!(all.len(), owners * (population + 4));
        let all = Arc::new(all);
        for home in 0..owners {
            commands[home]
                .send(Command::Verify {
                    own: ready[(home + owners - 1) % owners].clone(),
                    all_births: Arc::clone(&all),
                })
                .unwrap();
        }
        let await_phase = |done: fn(Event) -> Option<usize>, deadline| {
            let mut seen = vec![false; owners];
            for _ in 0..owners {
                let home =
                    done(receive(&events, deadline)).expect("unexpected actual service phase");
                assert!(!seen[home]);
                seen[home] = true;
            }
        };
        await_phase(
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
        await_phase(
            |event| match event {
                Event::WorkDone(home) => Some(home),
                _ => None,
            },
            work_deadline,
        );
        let teardown_deadline = Instant::now() + TEARDOWN;
        for command in &commands {
            command.send(Command::Finish(teardown_deadline)).unwrap();
        }
        let mut seen = vec![false; owners];
        let mut terminal_count = 0;
        for _ in 0..owners {
            let Event::Done(home, count) = receive(&events, teardown_deadline) else {
                panic!("expected physical original retirement")
            };
            assert!(!seen[home]);
            seen[home] = true;
            terminal_count += count;
        }
        assert_eq!(terminal_count, all.len());
        for command in &commands {
            command.send(Command::Release).unwrap();
        }
        (
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect::<Vec<_>>(),
            all.len(),
        )
    });
    for receipt in receipts {
        println!("{receipt}");
    }
    // Process-info snapshots now always derive collections from parsed keys.
    println!(
        "ordinary_library=true test=false observers=false topology=same-vm-scheduler-homes owners={owners} population_per_target={population} aggregate_peers={} queries={total} normal_exits={births_count} worker_stack_bytes={} prep_seconds=600 work_seconds=180 teardown_seconds=600 selected_fields=true",
        owners * population,
        crate::BEAM_INTERP_STACK_SIZE
    );
    println!("work_digest={name}:{population}:{total}:{owners}");
}
