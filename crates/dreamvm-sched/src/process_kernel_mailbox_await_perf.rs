// Genuine bytecode admission and ordinary service for the owning await workload.
// This source checkpoint is not wired into a benchmark until its boundaries
// have been reviewed; no selected recipe or inbox authority is fabricated.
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
    round: usize,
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
}

impl Worker {
    fn spawn(&mut self, function: &str, arguments: &[Term]) -> DreamPid {
        let name = self.scheduler.atom_table().intern(function).unwrap();
        let entry = self.scheduler.prepare_selected_direct_entry(name, arguments).unwrap();
        let pid = self.scheduler.spawn_activated_module(
            Arc::clone(&self.module), entry, SpawnOpts::default(),
        );
        assert!(self.scheduler.kernel.contains_resident(&pid));
        assert!(pid.local_parts(self.scheduler.vm_identity_domain()).is_some());
        pid
    }

    fn observe_scanning_timeout(&mut self) {
        if self.scanning_timeout_seen { return }
        let Some(caller) = &self.observed_caller else { return };
        self.scanning_timeout_seen |= self.scheduler.kernel.with_resident(caller, |process| {
            let Some((generation, dreamvm_process::SelectedMailboxAwaitPhase::Scanning)) =
                process.selected_mailbox_await_status()
            else { return false };
            process.selected_mailbox_await_scan_snapshot(generation)
                .is_some_and(|(_, _, timed_out)| timed_out)
        }).unwrap_or(false);
    }

    fn step(&mut self) {
        self.observe_scanning_timeout();
        let result = self.scheduler.run_one();
        self.service_steps += 1;
        self.observe_scanning_timeout();
        match result {
            crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value) => {
                if self.expected_normal_exit.as_ref() == Some(&pid) {
                    self.expected_normal_exit = None;
                }
                let value = dreamvm_etf::owned_to_etf(value).unwrap();
                assert!(self.completed.insert(pid, value).is_none());
            }
            crate::RunResult::Exception(pid, dreamvm_interp::InterpError::OwnedUncaughtException(error))
                if self.expected_normal_exit.as_ref() == Some(&pid) =>
            {
                let (class, _, reason, _) = error.into_parts();
                assert_eq!(class, dreamvm_error::Class::Exit);
                assert_eq!(dreamvm_etf::owned_to_etf(reason).unwrap(), atom("normal"));
                self.expected_normal_exit = None;
                assert!(self.completed.insert(pid, atom("normal")).is_none());
            }
            crate::RunResult::Exited(pid, reason, _) => panic!("unexpected exit {pid:?}: {reason:?}"),
            crate::RunResult::Exception(pid, error) => panic!("fixture exception {pid:?}: {error:?}"),
            crate::RunResult::NodeTerminated(_) | crate::RunResult::HaltRequested(_) => {
                panic!("await workload terminated its VM")
            }
            _ => {}
        }
    }

    fn result(&mut self, pid: &DreamPid) -> Term {
        let deadline = Instant::now() + DEADLINE;
        loop {
            if let Some(result) = self.completed.remove(pid) { return result }
            assert!(Instant::now() < deadline, "completion deadline for {pid:?}");
            self.step();
        }
    }

    fn wait_for_status(&mut self, pid: &DreamPid, wanted: dreamvm_process::ProcessStatus) {
        let deadline = Instant::now() + DEADLINE;
        while !self.scheduler.kernel.with_resident(pid, |process| process.status == wanted)
            .unwrap_or(false)
        {
            assert!(!self.completed.contains_key(pid), "fixture completed before {wanted:?}");
            assert!(Instant::now() < deadline, "status deadline for {pid:?}: {wanted:?}");
            self.step();
        }
    }

    fn send(&mut self, from: &DreamPid, target: &DreamPid, message: &Term) {
        let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
            message, self.scheduler.vm_identity_domain(),
            dreamvm_etf::SelectedEtfTermBuildLimits::new(4096, 1024 * 1024),
        ).unwrap();
        let envelope = dreamvm_resources::OwnedMessageEnvelope::from_etf_recipe(
            recipe, dreamvm_resources::StagedToken::Reset, false,
            dreamvm_resources::SelectedMessageFrom::Process(from.clone()),
        );
        assert!(self.scheduler.kernel.publish_selected_message_envelope(target, envelope, true)
            .unwrap().is_some());
    }

    fn admit(&mut self, round: usize, nonmatches: usize, timeout: Term) -> Await {
        let observe_timeout = timeout == integer(0);
        let observer = self.spawn("collect2", &[]);
        let target = self.spawn("target", &[Term::Pid(observer.to_erly())]);
        self.wait_for_status(&target, dreamvm_process::ProcessStatus::Waiting);
        let result_observer = self.spawn("collect1", &[]);
        let caller = self.spawn("waiting_caller_many", &[
            Term::Pid(target.to_erly()), timeout,
            Term::Pid(result_observer.to_erly()), integer(nonmatches),
        ]);
        let unrelated = self.scheduler.vm_identity_domain().mint_ref(
            dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter()),
        ).unwrap();
        // Prestage through original publication before the caller's first slot.
        // Zero-timeout rows then use the real BIF and ordinary timer service.
        for index in 0..nonmatches {
            self.send(&target, &caller, &tuple([
                Term::Reference(unrelated.to_erly()),
                tuple([atom("unrelated"), integer(self.owner), integer(round), integer(index)]),
            ]));
        }
        self.observed_caller = observe_timeout.then(|| caller.clone());
        self.scanning_timeout_seen = false;
        let deadline = Instant::now() + DEADLINE;
        let (generation, cleanup) = loop {
            if let Some(snapshot) = self.scheduler.kernel.with_resident(&caller, |process| {
                let (generation, phase) = process.selected_mailbox_await_status()?;
                assert_eq!(phase, dreamvm_process::SelectedMailboxAwaitPhase::Scanning);
                Some((generation, process.selected_mailbox_await_cleanup_snapshot(generation).unwrap()))
            }).flatten() { break snapshot }
            assert!(!self.completed.contains_key(&caller), "caller never admitted a scanning await");
            assert!(Instant::now() < deadline, "genuine await admission deadline");
            self.step();
        };
        assert_eq!(cleanup.target, target);
        assert_ne!(cleanup.reply_alias, cleanup.monitor);
        assert_ne!(cleanup.reply_alias, unrelated);
        assert_ne!(cleanup.monitor, unrelated);
        assert_eq!(self.scheduler.kernel.state.resolve_alias(&cleanup.reply_alias), Some(caller.clone()));
        self.wait_for_status(&target, dreamvm_process::ProcessStatus::Waiting);
        assert_eq!(self.result(&observer), tuple([
            tuple([atom("target_ready"), Term::Pid(target.to_erly())]),
            tuple([atom("request_seen"), Term::Pid(target.to_erly()), integer(1)]),
        ]));
        Await { caller, target, result_observer, generation, cleanup, unrelated, nonmatches, round }
    }

    fn assert_cleanup(&self, awaiting: &Await) {
        assert!(self.scheduler.kernel.with_resident(&awaiting.caller, |process| {
            process.selected_mailbox_await_status().is_none()
                && process.rare_opt().is_none_or(|rare| !rare.monitors_out.contains_key(&awaiting.cleanup.monitor))
        }).unwrap());
        assert!(self.scheduler.kernel.state.resolve_alias(&awaiting.cleanup.reply_alias).is_none());
        if let Some(timer) = &awaiting.cleanup.timeout_ref {
            assert!(self.scheduler.kernel.state.timers().read(timer, dreamvm_timer::now_ms()).is_none());
        }
        if let Some(clean) = self.scheduler.kernel.with_resident(&awaiting.target, |process| {
            process.rare_opt().is_none_or(|rare| !rare.monitors_in.contains_key(&awaiting.cleanup.monitor))
        }) { assert!(clean) }
    }

    fn deadline_observation(&self, awaiting: &Await, work: Work, calls: usize) {
        let timer = awaiting.cleanup.timeout_ref.as_ref().unwrap();
        let query = if work == Work::DeadlineMismatch { &awaiting.unrelated } else { timer };
        let expected = (work == Work::DeadlineLive).then_some(awaiting.generation);
        self.scheduler.kernel.with_resident(&awaiting.caller, |process| {
            for _ in 0..calls {
                assert_eq!(
                    ProcessKernel::observe_selected_mailbox_await_timeout(
                        std::hint::black_box(process), std::hint::black_box(query),
                    ),
                    expected,
                );
            }
        }).unwrap();
    }

    fn run_round(&mut self, round: usize, nonmatches: usize, work: Work, calls: usize) -> usize {
        let finite = matches!(work, Work::DeadlineLive | Work::DeadlineMismatch | Work::DeadlineRetired);
        let timeout = if work == Work::TimedOut { integer(0) }
            else if finite { integer(600_000) } else { atom("infinity") };
        let awaiting = self.admit(round, nonmatches, timeout);
        if finite {
            let timer = awaiting.cleanup.timeout_ref.as_ref().unwrap();
            assert!(self.scheduler.kernel.state.timers().read(timer, dreamvm_timer::now_ms())
                .is_some_and(|remaining| remaining > 0));
        }
        match work {
            Work::Empty => {
                for _ in 0..calls {
                    assert!(matches!(self.scheduler.kernel.drive_selected_mailbox_await_for(
                        std::hint::black_box(&awaiting.caller),
                    ), SelectedMailboxAwaitDrive::Parked));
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
                self.send(&awaiting.caller, &awaiting.target,
                    &tuple([atom("exit"), atom("normal")]));
            }
            Work::Alias => self.send(&awaiting.caller, &awaiting.target, &tuple([
                atom("reply_traced"), tuple([atom("ok"), integer(round)]), integer(53127),
            ])),
            Work::Nonmatch => self.send(&awaiting.caller, &awaiting.target,
                &tuple([atom("reply"), tuple([atom("ok"), integer(round)])])),
            _ => self.send(&awaiting.target, &awaiting.caller, &tuple([
                Term::Reference(awaiting.cleanup.reply_alias.to_erly()),
                tuple([atom("ok"), integer(round)]),
            ])),
        }
        let expected = match work {
            Work::TimedOut => atom("$busy"),
            Work::Down => atom("undefined"),
            _ => integer(round),
        };
        let result = self.result(&awaiting.result_observer);
        let Term::Tuple(fields) = &result else { panic!("real result/token receipt") };
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0], atom("result_token"));
        assert_eq!(fields[1], Term::Pid(awaiting.caller.to_erly()));
        assert_eq!(fields[2], expected);
        let token = fields[3].clone();
        let Term::Tuple(observations) = &token else { panic!("label/serial observations") };
        assert_eq!(observations.len(), 2);
        if work == Work::Alias {
            assert_eq!(observations[0], tuple([atom("label"), integer(53127)]));
            let Term::Tuple(serial) = &observations[1] else { panic!("serial observation") };
            assert_eq!(serial.len(), 2);
            assert_eq!(serial[0], atom("serial"));
            let Term::Tuple(pair) = &serial[1] else { panic!("serial pair") };
            assert_eq!(pair.len(), 2);
            // The fresh target installs a fresh label before its single send.
            assert_eq!(pair, &[integer(0), integer(1)]);
        } else {
            assert_eq!(observations, &[Term::Nil, Term::Nil]);
        }
        self.wait_for_status(&awaiting.caller, dreamvm_process::ProcessStatus::Waiting);
        self.assert_cleanup(&awaiting);
        assert_eq!(self.scheduler.kernel.with_resident(&awaiting.caller,
            dreamvm_process::Process::has_selected_seq_trace_token), Some(work == Work::Alias));
        if work == Work::TimedOut {
            assert!(self.scanning_timeout_seen,
                "zero deadline must actually fire while its genuine holder is Scanning");
        }
        if work == Work::DeadlineRetired {
            self.deadline_observation(&awaiting, work, calls);
        }
        self.send(&awaiting.target, &awaiting.caller, &tuple([
            atom("finish"), integer(round), integer(self.owner), integer(round),
            Term::Reference(awaiting.unrelated.to_erly()),
        ]));
        assert_eq!(self.result(&awaiting.caller), tuple([
            atom("done"), expected, integer(round), integer(awaiting.nonmatches),
            integer(self.owner), integer(round), token,
        ]));
        assert!(!self.scheduler.kernel.contains_resident(&awaiting.caller));
        if work != Work::Down {
            self.send(&awaiting.target, &awaiting.target, &atom("stop"));
        }
        // Every actual target is retired before the next admission. No opaque
        // state reset substitutes for normal continuation and cleanup.
        let _ = self.result(&awaiting.target);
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
