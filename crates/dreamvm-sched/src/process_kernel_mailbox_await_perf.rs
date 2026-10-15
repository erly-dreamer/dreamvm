// Genuine bytecode admission and ordinary service for the owning await workload.
// No selected recipe, inbox, cursor, or cleanup authority is fabricated.
use super::*;
use erly_etf::Term;
use std::collections::HashMap;
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Empty,
    Ordinary,
    Alias,
    Down,
    Nonmatch,
    TimedOut,
    DeadlineLive,
    DeadlineMismatch,
    DeadlineRetired,
}

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::known(name))
}

fn integer(value: usize) -> Term {
    u8::try_from(value).map_or_else(
        |_| Term::Integer(i32::try_from(value).unwrap()),
        Term::SmallInteger,
    )
}

fn tuple(fields: impl IntoIterator<Item = Term>) -> Term {
    Term::Tuple(fields.into_iter().collect())
}

struct Await {
    caller: DreamPid,
    target: DreamPid,
    result_observer: DreamPid,
    generation: NonZeroU64,
    cleanup: dreamvm_process::SelectedMailboxAwaitCleanupSnapshot,
    unrelated: DreamRef,
    nonmatches: usize,
}

#[derive(Debug, Default)]
struct Diagnostic {
    phase: &'static str,
    peers: Vec<(String, DreamPid)>,
    transitions: Vec<String>,
    // Drained, Yielded, Waiting, Exited, Exception, and other outcomes.
    counts: [usize; 6],
}

struct Worker {
    scheduler: crate::Scheduler,
    module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
    owner: usize,
    completed: HashMap<DreamPid, Term>,
    service_steps: usize,
    observed_caller: Option<DreamPid>,
    scanning_timeout_seen: bool,
    expected_normal_exit: Option<DreamPid>,
    reply_receipts: usize,
    down_receipts: usize,
    timeout_receipts: usize,
    token_receipts: usize,
    diagnostic: Option<Diagnostic>,
}

impl Worker {
    fn spawn(&mut self, function: &str, arguments: &[Term]) -> DreamPid {
        let name = self.scheduler.atom_table().intern(function).unwrap();
        let entry = self
            .scheduler
            .prepare_selected_direct_entry(name, arguments)
            .unwrap();
        let pid = self.scheduler.spawn_activated_module(
            Arc::clone(&self.module),
            entry,
            SpawnOpts::default(),
        );
        assert!(self.scheduler.kernel.contains_resident(&pid));
        assert!(
            pid.local_parts(self.scheduler.vm_identity_domain())
                .is_some()
        );
        if let Some(diagnostic) = &mut self.diagnostic {
            diagnostic.peers.push((function.to_owned(), pid.clone()));
        }
        pid
    }

    fn observe_scanning_timeout(&mut self) {
        if self.scanning_timeout_seen {
            return;
        }
        let Some(caller) = &self.observed_caller else {
            return;
        };
        self.scanning_timeout_seen |= self
            .scheduler
            .kernel
            .with_resident(caller, |process| {
                let Some((generation, dreamvm_process::SelectedMailboxAwaitPhase::Scanning)) =
                    process.selected_mailbox_await_status()
                else {
                    return false;
                };
                process
                    .selected_mailbox_await_scan_snapshot(generation)
                    .is_some_and(|(_, _, timed_out)| timed_out)
            })
            .unwrap_or(false);
    }

    fn step(&mut self) {
        self.observe_scanning_timeout();
        let result = self.scheduler.run_one();
        self.service_steps += 1;
        self.observe_scanning_timeout();
        if let Some(diagnostic) = &mut self.diagnostic {
            let category = match &result {
                crate::RunResult::Drained => 0,
                crate::RunResult::Yielded(_) => 1,
                crate::RunResult::Waiting(_) => 2,
                crate::RunResult::Exited(..) => 3,
                crate::RunResult::Exception(..) => 4,
                _ => 5,
            };
            diagnostic.counts[category] += 1;
            if diagnostic.transitions.len() < 64 && (category != 0 || diagnostic.counts[0] == 1) {
                diagnostic.transitions.push(format!(
                    "step={} phase={} result={result:?}",
                    self.service_steps, diagnostic.phase
                ));
            }
        }
        match result {
            crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value) => {
                if self.expected_normal_exit.as_ref() == Some(&pid) {
                    self.expected_normal_exit = None;
                }
                let value = dreamvm_etf::owned_to_etf(value).unwrap();
                assert!(self.completed.insert(pid, value).is_none());
            }
            crate::RunResult::Exception(
                pid,
                dreamvm_interp::InterpError::OwnedUncaughtException(error),
            ) if self.expected_normal_exit.as_ref() == Some(&pid) => {
                let (class, _, reason, _) = error.into_parts();
                assert_eq!(class, dreamvm_error::Class::Exit);
                assert_eq!(dreamvm_etf::owned_to_etf(reason).unwrap(), atom("normal"));
                self.expected_normal_exit = None;
                assert!(self.completed.insert(pid, atom("normal")).is_none());
            }
            crate::RunResult::Exited(pid, reason, _) => {
                panic!("unexpected exit {pid:?}: {reason:?}")
            }
            crate::RunResult::Exception(pid, error) => {
                panic!("fixture exception {pid:?}: {error:?}")
            }
            crate::RunResult::NodeTerminated(_) | crate::RunResult::HaltRequested(_) => {
                panic!("await workload terminated its VM")
            }
            _ => {}
        }
    }

    fn result(&mut self, pid: &DreamPid, phase: &'static str) -> Term {
        if let Some(diagnostic) = &mut self.diagnostic {
            diagnostic.phase = phase;
        }
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Some(result) = self.completed.remove(pid) {
                return result;
            }
            if Instant::now() >= deadline {
                let mut states = Vec::new();
                // This existing owner-local visit includes retained closing
                // bodies; resident_pids deliberately excludes prepared closes.
                self.scheduler.kernel.residents.visit_residents(|process| {
                    states.push((
                        process.pid.clone(),
                        process.status.clone(),
                        process.trap_wants_mailbox,
                        process.inbox.message_len(),
                        process.selected_mailbox_await_status(),
                    ));
                });
                let peers = self.diagnostic.as_ref().map(|diagnostic| {
                    diagnostic
                        .peers
                        .iter()
                        .map(|(role, pid)| {
                            (
                                role,
                                pid,
                                self.scheduler.kernel.contains_resident(pid),
                                self.scheduler.kernel.residents.observe(pid),
                                self.scheduler
                                    .kernel
                                    .residents
                                    .resident_has_pending_owner_exit(pid),
                                self.scheduler
                                    .kernel
                                    .residents
                                    .has_deferred_selected_close(pid),
                                self.scheduler
                                    .kernel
                                    .residents
                                    .pending_owner_exit_schedule_state(pid),
                            )
                        })
                        .collect::<Vec<_>>()
                });
                panic!(
                    "completion deadline phase={phase} pid={pid:?}; owner={} service_steps={} queued={} residents={states:?} peers={peers:?} completed={:?} diagnostic={:?} service_front={:?} exit_front={:?} exit_front_closing={:?}",
                    self.owner,
                    self.service_steps,
                    self.scheduler.kernel.runnable_resident_count(),
                    self.completed,
                    self.diagnostic,
                    self.scheduler.kernel.residents.pending_service_front(),
                    self.scheduler.kernel.residents.pending_owner_exit_front(),
                    self.scheduler
                        .kernel
                        .residents
                        .pending_owner_exit_front_is_closing()
                );
            }
            self.step();
        }
    }

    fn wait_for_status(&mut self, pid: &DreamPid, wanted: dreamvm_process::ProcessStatus) {
        let deadline = Instant::now() + DEADLINE;
        while !self
            .scheduler
            .kernel
            .with_resident(pid, |process| process.status == wanted)
            .unwrap_or(false)
        {
            assert!(
                !self.completed.contains_key(pid),
                "fixture completed before {wanted:?}"
            );
            assert!(
                Instant::now() < deadline,
                "status deadline for {pid:?}: {wanted:?}"
            );
            self.step();
        }
    }

    fn send(&mut self, from: &DreamPid, target: &DreamPid, message: &Term) {
        let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
            message,
            self.scheduler.vm_identity_domain(),
            dreamvm_etf::SelectedEtfTermBuildLimits::new(4096, 1024 * 1024),
        )
        .unwrap();
        let envelope = dreamvm_resources::OwnedMessageEnvelope::from_etf_recipe(
            recipe,
            dreamvm_resources::StagedToken::Reset,
            false,
            dreamvm_resources::SelectedMessageFrom::Process(from.clone()),
        );
        assert!(
            self.scheduler
                .kernel
                .publish_selected_message_envelope(target, envelope, true)
                .unwrap()
                .is_some()
        );
    }

    fn ordinary_reply(&mut self, awaiting: &Await, round: usize) {
        // Keep the admitted VM-local capability through the ordinary typed
        // builder; wire projection is for receipts, not the reply source.
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let reference = builder.reference(awaiting.cleanup.reply_alias.clone())?;
            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
            let round = builder.signed_integer(i64::try_from(round).unwrap())?;
            let payload = builder.tuple(&[ok, round])?;
            let reply = builder.tuple(&[reference, payload])?;
            builder.select_result(reply)
        })
        .unwrap();
        assert!(
            self.scheduler
                .kernel
                .publish_selected_mailbox_payload(
                    &awaiting.caller,
                    SelectedMailboxPayload::Build(plan),
                    dreamvm_process::InboxMessageTokenPurpose::Reset,
                    false,
                    true,
                    Some(dreamvm_resources::SelectedMessageFrom::Process(
                        awaiting.target.clone()
                    )),
                    None,
                )
                .unwrap()
                .is_some()
        );
    }

    fn admit(&mut self, round: usize, nonmatches: usize, timeout: Term) -> Await {
        if let Some(diagnostic) = &mut self.diagnostic {
            *diagnostic = Diagnostic {
                phase: "admission",
                ..Diagnostic::default()
            };
        }
        let observe_timeout = timeout == integer(0);
        let observer = self.spawn("collect2", &[]);
        let target = self.spawn("target", &[Term::Pid(observer.to_erly())]);
        self.wait_for_status(&target, dreamvm_process::ProcessStatus::Waiting);
        let result_observer = self.spawn("collect1", &[]);
        let caller = self.spawn(
            "waiting_caller_many",
            &[
                Term::Pid(target.to_erly()),
                timeout,
                Term::Pid(result_observer.to_erly()),
                integer(nonmatches),
            ],
        );
        let unrelated = self
            .scheduler
            .vm_identity_domain()
            .mint_ref(dreamvm_term::ref_counter_words(
                dreamvm_term::next_ref_counter(),
            ))
            .unwrap();
        // Prestage through original publication before the caller's first slot.
        // Zero-timeout rows then use the real BIF and ordinary timer service.
        for index in 0..nonmatches {
            self.send(
                &target,
                &caller,
                &tuple([
                    Term::Reference(unrelated.to_erly()),
                    tuple([
                        atom("unrelated"),
                        integer(self.owner),
                        integer(round),
                        integer(index),
                    ]),
                ]),
            );
        }
        self.observed_caller = observe_timeout.then(|| caller.clone());
        self.scanning_timeout_seen = false;
        let deadline = Instant::now() + DEADLINE;
        let (generation, cleanup) = loop {
            if let Some(snapshot) = self
                .scheduler
                .kernel
                .with_resident(&caller, |process| {
                    let (generation, phase) = process.selected_mailbox_await_status()?;
                    assert_eq!(phase, dreamvm_process::SelectedMailboxAwaitPhase::Scanning);
                    Some((
                        generation,
                        process
                            .selected_mailbox_await_cleanup_snapshot(generation)
                            .unwrap(),
                    ))
                })
                .flatten()
            {
                break snapshot;
            }
            assert!(
                !self.completed.contains_key(&caller),
                "caller never admitted a scanning await"
            );
            assert!(
                Instant::now() < deadline,
                "genuine await admission deadline"
            );
            self.step();
        };
        assert_eq!(cleanup.target, target);
        assert_ne!(cleanup.reply_alias, cleanup.monitor);
        assert_ne!(cleanup.reply_alias, unrelated);
        assert_ne!(cleanup.monitor, unrelated);
        assert_eq!(
            self.scheduler
                .kernel
                .state
                .resolve_alias(&cleanup.reply_alias),
            Some(caller.clone())
        );
        self.wait_for_status(&target, dreamvm_process::ProcessStatus::Waiting);
        assert_eq!(
            self.result(&observer, "admit observer"),
            tuple([
                tuple([atom("target_ready"), Term::Pid(target.to_erly())]),
                tuple([
                    atom("request_seen"),
                    Term::Pid(target.to_erly()),
                    integer(1)
                ]),
            ])
        );
        Await {
            caller,
            target,
            result_observer,
            generation,
            cleanup,
            unrelated,
            nonmatches,
        }
    }

    fn assert_cleanup(&self, awaiting: &Await) {
        assert!(
            self.scheduler
                .kernel
                .with_resident(&awaiting.caller, |process| {
                    process.selected_mailbox_await_status().is_none()
                        && process.rare_opt().is_none_or(|rare| {
                            !rare.monitors_out.contains_key(&awaiting.cleanup.monitor)
                        })
                })
                .unwrap()
        );
        assert!(
            self.scheduler
                .kernel
                .state
                .resolve_alias(&awaiting.cleanup.reply_alias)
                .is_none()
        );
        if let Some(timer) = &awaiting.cleanup.timeout_ref {
            assert!(
                self.scheduler
                    .kernel
                    .state
                    .timers()
                    .read(timer, dreamvm_timer::now_ms())
                    .is_none()
            );
        }
        if let Some(clean) = self
            .scheduler
            .kernel
            .with_resident(&awaiting.target, |process| {
                process
                    .rare_opt()
                    .is_none_or(|rare| !rare.monitors_in.contains_key(&awaiting.cleanup.monitor))
            })
        {
            assert!(clean)
        }
    }

    fn deadline_observation(&self, awaiting: &Await, work: Work, calls: usize) {
        let timer = awaiting.cleanup.timeout_ref.as_ref().unwrap();
        let query = if work == Work::DeadlineMismatch {
            &awaiting.unrelated
        } else {
            timer
        };
        let expected = (work == Work::DeadlineLive).then_some(awaiting.generation);
        self.scheduler
            .kernel
            .with_resident(&awaiting.caller, |process| {
                for _ in 0..calls {
                    assert_eq!(
                        ProcessKernel::observe_selected_mailbox_await_timeout(
                            std::hint::black_box(process),
                            std::hint::black_box(query),
                        ),
                        expected,
                    );
                }
            })
            .unwrap();
    }

    fn run_round(&mut self, round: usize, nonmatches: usize, work: Work, calls: usize) -> usize {
        let finite = matches!(
            work,
            Work::DeadlineLive | Work::DeadlineMismatch | Work::DeadlineRetired
        );
        let timeout = if work == Work::TimedOut {
            integer(0)
        } else if finite {
            integer(600_000)
        } else {
            atom("infinity")
        };
        let awaiting = self.admit(round, nonmatches, timeout);
        if finite {
            let timer = awaiting.cleanup.timeout_ref.as_ref().unwrap();
            assert!(
                self.scheduler
                    .kernel
                    .state
                    .timers()
                    .read(timer, dreamvm_timer::now_ms())
                    .is_some_and(|remaining| remaining > 0)
            );
        }
        match work {
            Work::Empty => {
                for _ in 0..calls {
                    assert!(matches!(
                        self.scheduler.kernel.drive_selected_mailbox_await_for(
                            std::hint::black_box(&awaiting.caller),
                        ),
                        SelectedMailboxAwaitDrive::Parked
                    ));
                }
            }
            Work::DeadlineLive | Work::DeadlineMismatch => {
                self.deadline_observation(&awaiting, work, calls);
            }
            _ => {}
        }
        // Ordinary replies use the real admitted alias identity in a normal
        // envelope. Alias replies are sent by the original bytecode target.
        // Normal target exit drives the real installed monitor's DOWN.
        match work {
            Work::TimedOut => {}
            Work::Down => {
                self.expected_normal_exit = Some(awaiting.target.clone());
                self.send(
                    &awaiting.caller,
                    &awaiting.target,
                    &tuple([atom("exit"), atom("normal")]),
                );
            }
            Work::Alias => self.send(
                &awaiting.caller,
                &awaiting.target,
                &tuple([
                    atom("reply_traced"),
                    tuple([atom("ok"), integer(round)]),
                    integer(53127),
                ]),
            ),
            Work::Nonmatch => self.send(
                &awaiting.caller,
                &awaiting.target,
                &tuple([atom("reply"), tuple([atom("ok"), integer(round)])]),
            ),
            _ => self.ordinary_reply(&awaiting, round),
        }
        let expected = match work {
            Work::TimedOut => atom("$busy"),
            Work::Down => atom("undefined"),
            _ => integer(round),
        };
        let result = self.result(&awaiting.result_observer, "result observer");
        let Term::Tuple(fields) = &result else {
            panic!("real result/token receipt")
        };
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0], atom("result_token"));
        assert_eq!(fields[1], Term::Pid(awaiting.caller.to_erly()));
        assert_eq!(fields[2], expected);
        let token = fields[3].clone();
        let Term::Tuple(observations) = &token else {
            panic!("label/serial observations")
        };
        assert_eq!(observations.len(), 2);
        if work == Work::Alias {
            assert_eq!(observations[0], tuple([atom("label"), integer(53127)]));
            let Term::Tuple(serial) = &observations[1] else {
                panic!("serial observation")
            };
            assert_eq!(serial.len(), 2);
            assert_eq!(serial[0], atom("serial"));
            let Term::Tuple(pair) = &serial[1] else {
                panic!("serial pair")
            };
            assert_eq!(pair.len(), 2);
            // The fresh target installs a fresh label before its single send.
            assert_eq!(pair, &[integer(0), integer(1)]);
        } else {
            assert_eq!(observations, &[Term::Nil, Term::Nil]);
        }
        self.wait_for_status(&awaiting.caller, dreamvm_process::ProcessStatus::Waiting);
        self.assert_cleanup(&awaiting);
        assert_eq!(
            self.scheduler.kernel.with_resident(
                &awaiting.caller,
                dreamvm_process::Process::has_selected_seq_trace_token
            ),
            Some(work == Work::Alias)
        );
        if work == Work::TimedOut {
            assert!(
                self.scanning_timeout_seen,
                "zero deadline must actually fire while its genuine holder is Scanning"
            );
        }
        if work == Work::DeadlineRetired {
            self.deadline_observation(&awaiting, work, calls);
        }
        self.send(
            &awaiting.target,
            &awaiting.caller,
            &tuple([
                atom("finish"),
                integer(round),
                integer(self.owner),
                integer(round),
                Term::Reference(awaiting.unrelated.to_erly()),
            ]),
        );
        assert_eq!(
            self.result(&awaiting.caller, "final caller"),
            tuple([
                atom("done"),
                expected,
                integer(round),
                integer(awaiting.nonmatches),
                integer(self.owner),
                integer(round),
                token,
            ])
        );
        assert!(!self.scheduler.kernel.contains_resident(&awaiting.caller));
        if work != Work::Down {
            self.send(&awaiting.target, &awaiting.target, &atom("stop"));
        }
        // Every actual target is retired before the next admission. No opaque
        // state reset substitutes for normal continuation and cleanup.
        let _ = self.result(&awaiting.target, "target retirement");
        assert!(!self.scheduler.kernel.contains_resident(&awaiting.target));
        self.observed_caller = None;
        assert!(self.completed.is_empty());
        assert!(self.expected_normal_exit.is_none());
        match work {
            Work::TimedOut => self.timeout_receipts += 1,
            Work::Down => self.down_receipts += 1,
            _ => self.reply_receipts += 1,
        }
        self.token_receipts += usize::from(work == Work::Alias);
        nonmatches
    }
}

fn activate(
    scheduler: &mut crate::Scheduler,
    bytes: &[u8],
) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
    let parsed = dreamvm_loader::parse_beam(bytes).unwrap();
    let module = dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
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

#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Ready,
    Done,
    Failed,
}

pub(crate) fn run_from_env() {
    let read = |name: &str| std::env::var(name).unwrap();
    let work = match read("DREAM_AWAIT_WORK").as_str() {
        "empty" => Work::Empty,
        "ordinary" => Work::Ordinary,
        "alias" => Work::Alias,
        "down" => Work::Down,
        "nonmatch" => Work::Nonmatch,
        "timedout" => Work::TimedOut,
        "deadline-live" => Work::DeadlineLive,
        "deadline-mismatch" => Work::DeadlineMismatch,
        "deadline-retired" => Work::DeadlineRetired,
        _ => panic!("unknown await workload"),
    };
    let diagnostic = std::env::var_os("DREAM_AWAIT_DIAGNOSTIC").is_some();
    let total: usize = read("DREAM_AWAIT_TOTAL").parse().unwrap();
    let nonmatches: usize = read("DREAM_AWAIT_NONMATCHES").parse().unwrap();
    let cpus: Vec<usize> = read("DREAM_AWAIT_CPUS")
        .split(',')
        .map(|cpu| cpu.parse().unwrap())
        .collect();
    assert!(matches!(cpus.len(), 1 | 4));
    assert!(total > 0 && total <= 16_777_216 && total.is_multiple_of(cpus.len()));
    assert!(matches!(nonmatches, 0 | 1 | 256));
    assert_eq!(
        nonmatches > 0,
        matches!(work, Work::Nonmatch | Work::TimedOut)
    );
    assert!(work != Work::TimedOut || nonmatches == 256);
    if cpus.len() == 4 {
        assert!(work == Work::Ordinary || (work == Work::Nonmatch && nonmatches == 256));
    }
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (index, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..index].contains(&cpu));
    }
    let helper = matches!(
        work,
        Work::Empty | Work::DeadlineLive | Work::DeadlineMismatch | Work::DeadlineRetired
    );
    println!(
        "ordinary_library=true test=false observers=false borrowed_watch={} topology=shared-vm-scheduler-homes helper={helper} diagnostic={diagnostic} worker_stack_bytes={}",
        cfg!(feature = "mailbox-await-borrowed-watch"),
        crate::BEAM_INTERP_STACK_SIZE
    );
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
        include_bytes!(
            "../../dreamvm-test-fixtures/fixtures/dreamvm_native_get_state_mailbox.beam"
        ),
    );
    let domain = primary.vm_identity_domain().clone();
    let schedulers = crate::SchedulerSet::build(primary, cpus.len()).into_schedulers();
    let (report, events) = std::sync::mpsc::channel();
    let owners = cpus.len();
    let digests = std::thread::scope(|scope| {
        let mut commands = Vec::new();
        let mut workers = Vec::new();
        for (owner, (scheduler, &cpu)) in schedulers.into_iter().zip(&cpus).enumerate() {
            let module = Arc::clone(&module);
            let domain = domain.clone();
            let report = report.clone();
            let (send, command) = std::sync::mpsc::channel();
            commands.push(send);
            workers.push(std::thread::Builder::new()
                .name(format!("mailbox-await-{owner}"))
                .stack_size(crate::BEAM_INTERP_STACK_SIZE)
                .spawn_scoped(scope, move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    pin(cpu);
                    let mut worker = Worker {
                        scheduler, module, owner, completed: HashMap::new(), service_steps: 0,
                        observed_caller: None, scanning_timeout_seen: false, expected_normal_exit: None,
                        reply_receipts: 0, down_receipts: 0, timeout_receipts: 0, token_receipts: 0,
                        diagnostic: diagnostic.then(Diagnostic::default),
                    };
                    worker.scheduler.kernel.claim_resident_home().unwrap();
                    assert!(worker.scheduler.vm_identity_domain().same_vm(&domain));
                    report.send((Phase::Ready, owner)).unwrap();
                    command.recv_timeout(DEADLINE).unwrap();
                    let rounds = if helper { 1 } else { total / owners };
                    let calls = if helper { total } else { 0 };
                    let mut sources = 0;
                    for round in 0..rounds {
                        sources += worker.run_round(round, nonmatches, work, calls);
                    }
                    assert_eq!(sources, rounds * nonmatches);
                    assert_eq!(worker.reply_receipts + worker.down_receipts + worker.timeout_receipts, rounds);
                    assert_eq!(worker.down_receipts, if work == Work::Down { rounds } else { 0 });
                    assert_eq!(worker.timeout_receipts, if work == Work::TimedOut { rounds } else { 0 });
                    assert_eq!(worker.token_receipts, if work == Work::Alias { rounds } else { 0 });
                    assert!(!worker.scheduler.kernel.has_beam_tasks());
                    let result = format!("owner={owner} home={} awaits={rounds} helper_calls={calls} sources={sources} reply={} down={} busy={} live_token={} service_steps={} logical_slots={}",
                        worker.scheduler.id.0, worker.reply_receipts, worker.down_receipts,
                        worker.timeout_receipts, worker.token_receipts, worker.service_steps,
                        worker.scheduler.logical_slot_clock);
                    report.send((Phase::Done, owner)).unwrap();
                    // Every genuine sibling stays alive until all other homes
                    // have completed their normal target/caller retirement.
                    command.recv_timeout(DEADLINE).unwrap();
                    drop(worker);
                    (if helper { calls } else { rounds }, result)
                }));
                match outcome {
                    Ok(result) => result,
                    Err(panic) => {
                        let _ = report.send((Phase::Failed, owner));
                        std::panic::resume_unwind(panic)
                    }
                }
            }).unwrap());
        }
        for phase in [Phase::Ready, Phase::Done] {
            let mut seen = vec![false; owners];
            for _ in 0..owners {
                let (observed, owner) = events.recv_timeout(DEADLINE).unwrap();
                assert_eq!(observed, phase);
                assert!(!seen[owner]);
                seen[owner] = true;
            }
            for command in &commands {
                command.send(()).unwrap();
            }
        }
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    let mut digest = 0;
    for (count, receipt) in digests {
        digest += count;
        println!("{receipt}");
    }
    assert_eq!(digest, total);
    println!("work={work:?} total={total} nonmatches={nonmatches} owners={owners} cpus={cpus:?}");
    println!("work_digest={digest}");
}
