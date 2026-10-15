// Genuine bytecode admission and ordinary service for the owning await workload.
// This source checkpoint is not wired into a benchmark until its boundaries
// have been reviewed; no selected recipe or inbox authority is fabricated.
use super::*;
use erly_etf::Term;
use std::collections::HashMap;
use std::num::NonZeroU64;
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(60);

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
                let value = dreamvm_etf::owned_to_etf(value).unwrap();
                assert!(self.completed.insert(pid, value).is_none());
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
}
