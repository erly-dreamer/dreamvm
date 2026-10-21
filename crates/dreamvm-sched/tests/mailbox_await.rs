//! Selected native mailbox awaits use their production-minted alias and monitor.
//!
//! Real BEAM calls a selected native recipe. Owned ingress exercises matched
//! replies, unmatched messages, DOWN, linked EXIT, timeout and receive tracing.
//! Arbitrary caller-supplied watched references belonged to the retired API.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{
    BifArgs, BifCostMetadata, BifCostModel, BifRegistration, BifVisibility, NativeCall,
    NativeOutcome,
};
use dreamvm_error::{
    MailboxAwaitStart, MailboxMessagePath, MailboxMessageResumeContext, MailboxResumeContext,
    MailboxResumeDisposition, MailboxResumeRecipe, ResumeFailure,
};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use dreamvm_term::{OwnedTerm, Pid, Ref};
use erly_etf::Term;
use std::sync::Arc;

struct AwaitRecipe;
fn wrap_message<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    roots: dreamvm_term::TermBuildRootCohort<'build>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    let message = builder.existing(
        roots
            .get(0)
            .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
    )?;
    let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
    let result = builder.tuple(&[ok, message])?;
    builder.select_result(result)
}
fn timeout<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    _: dreamvm_term::TermBuildRootCohort<'build>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    let result = builder.atom(erly_symbols::Atom::known("timeout"))?;
    builder.select_result(result)
}
fn interrupted<'build>(
    builder: &mut dreamvm_term::TermBuilder<'build>,
    _: dreamvm_term::TermBuildRootCohort<'build>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    let result = builder.atom(erly_symbols::Atom::known("interrupted"))?;
    builder.select_result(result)
}
impl MailboxResumeRecipe for AwaitRecipe {
    fn resume_message(
        self: Box<Self>,
        context: &mut MailboxMessageResumeContext<'_>,
    ) -> Result<MailboxResumeDisposition, ResumeFailure> {
        context.return_message_role_build(self, MailboxMessagePath::root(), wrap_message)
    }
    fn resume_timed_out(
        self: Box<Self>,
        context: &mut MailboxResumeContext<'_>,
    ) -> Result<MailboxResumeDisposition, ResumeFailure> {
        context.return_rootless(self, timeout)
    }
    fn resume_interrupted(
        self: Box<Self>,
        context: &mut MailboxResumeContext<'_>,
    ) -> Result<MailboxResumeDisposition, ResumeFailure> {
        context.return_rootless(self, interrupted)
    }
}
fn await_bif<'call>(_call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    let target = args
        .with_term_ref(0, |term| {
            term.with_pid(Clone::clone)
                .expect("qualified PID")
                .expect("target PID")
        })
        .expect("target argument");
    let deadline = args
        .with_term_ref(1, |term| {
            term.as_small()
                .map(|value| u64::try_from(value).expect("nonnegative deadline"))
        })
        .expect("deadline argument");
    NativeOutcome::MailboxAwaitStart(MailboxAwaitStart::new(
        target,
        deadline,
        Box::new(AwaitRecipe),
    ))
}
fn atom(name: &str) -> Term {
    Term::Atom(name.parse().unwrap())
}
fn tuple(values: Vec<Term>) -> Term {
    Term::Tuple(values)
}
struct Scenario {
    sched: Scheduler,
    module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
    pid: Pid,
    target: Pid,
    reply: Ref,
    monitor: Ref,
    peer_terminal: Option<String>,
}
impl Scenario {
    fn new(deadline: Term, cross_module: bool) -> Self {
        let mut table = BifTable::new();
        table.extend_process_bif_resolver();
        table.extend_entries([BifRegistration {
            module: "test_await",
            function: "await",
            arity: 2,
            cost_model: BifCostModel::Constant(1),
            func: await_bif,
            cost_metadata: BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        }]);
        let mut sched =
            Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
        let mut module = None;
        for name in ["dreamvm_native_get_state_mailbox", "mailbox_await_selected"] {
            let repr =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
            let lowered =
                dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).unwrap();
            let owner = sched.activate_portable_module(Arc::new(lowered)).unwrap();
            if name == "mailbox_await_selected" {
                module = Some(owner);
            }
        }
        let module = module.unwrap();
        let worker = sched.atom_table().intern("worker").unwrap();
        let entry = sched.prepare_selected_direct_entry(worker, &[]).unwrap();
        let target = sched.spawn_activated_module(Arc::clone(&module), entry, SpawnOpts::default());
        for _ in 0..10 {
            sched.run_one();
            if sched.test_with_resident(&target, |p| p.status.clone())
                == Some(ProcessStatus::Waiting)
            {
                break;
            }
        }
        let function = sched
            .atom_table()
            .intern(if cross_module { "cross_module" } else { "run" })
            .unwrap();
        let entry = sched
            .prepare_selected_direct_entry(function, &[Term::Pid(target.to_erly()), deadline])
            .unwrap();
        let pid = sched.spawn_activated_module(Arc::clone(&module), entry, SpawnOpts::default());
        for _ in 0..10 {
            sched.run_one();
            if sched.test_with_resident(&pid, |p| p.status.clone())
                == Some(ProcessStatus::TrapWaiting)
            {
                break;
            }
        }
        assert_eq!(
            sched.test_with_resident(&pid, |p| p.status.clone()),
            Some(ProcessStatus::TrapWaiting)
        );
        let (reply, monitor, _) = sched
            .test_with_resident(&pid, |p| {
                let (generation, _) = p
                    .selected_mailbox_await_status()
                    .expect("selected await installed");
                p.selected_mailbox_await_scan_snapshot(generation)
                    .expect("exact scanning generation")
            })
            .unwrap();
        Self {
            sched,
            module,
            pid,
            target,
            reply,
            monitor,
            peer_terminal: None,
        }
    }
    fn linked_peer(&mut self) -> Pid {
        let function = self.sched.atom_table().intern("worker").unwrap();
        let entry = self
            .sched
            .prepare_selected_direct_entry(function, &[])
            .unwrap();
        let peer = self.sched.spawn_activated_module(
            Arc::clone(&self.module),
            entry,
            SpawnOpts::default(),
        );
        for _ in 0..10 {
            self.sched.run_one();
            if self.sched.test_with_resident(&peer, |p| p.status.clone())
                == Some(ProcessStatus::Waiting)
            {
                break;
            }
        }
        assert_eq!(
            self.sched.test_with_resident(&peer, |p| p.status.clone()),
            Some(ProcessStatus::Waiting)
        );
        assert!(
            self.sched
                .test_with_resident_ops(|r| r.link(&self.pid, &peer))
        );
        for target in [&self.pid, &peer] {
            let other = if target == &peer { &self.pid } else { &peer };
            assert!(
                self.sched
                    .test_with_resident(target, |p| p
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(other)))
                    .unwrap()
            );
        }
        peer
    }
    fn tag(&self) -> Term {
        Term::List {
            elements: vec![atom("alias")],
            tail: Box::new(Term::Reference(self.reply.to_erly())),
        }
    }
    fn send(&mut self, target: &Pid, value: Term) {
        let function = self.sched.atom_table().intern("run").unwrap();
        let mut cohort = self
            .sched
            .prepare_selected_direct_entry(function.clone(), &[value])
            .unwrap();
        assert!(
            self.sched
                .test_deliver_owned_message(target, cohort.args.pop().unwrap())
        );
    }
    fn reply(&mut self, payload: &str) {
        let value = tuple(vec![self.tag(), atom(payload)]);
        let pid = self.pid.clone();
        self.send(&pid, value);
    }
    fn observe_peer_terminal(&mut self, result: RunResult) {
        let observation = match result {
            RunResult::Exited(pid, SchedulerExitReason::Normal, _) => {
                Some(format!("{pid:?}: normal exit"))
            }
            RunResult::Exited(pid, SchedulerExitReason::Abnormal(reason), _) => Some(format!(
                "{pid:?}: abnormal exit {:?}",
                dreamvm_etf::owned_to_etf(reason)
            )),
            RunResult::Exception(
                pid,
                dreamvm_interp::InterpError::OwnedUncaughtException(error),
            ) => {
                let (class, _, reason, _) = error.into_parts();
                Some(format!(
                    "{pid:?}: {class:?} {:?}",
                    dreamvm_etf::owned_to_etf(reason)
                ))
            }
            RunResult::Exception(pid, error) => {
                Some(format!("{pid:?}: framework exception {error:?}"))
            }
            _ => None,
        };
        if let Some(observation) = observation {
            self.peer_terminal = Some(observation);
        }
    }
    fn complete(&mut self, slots: usize) -> (SchedulerExitReason, Term) {
        for _ in 0..slots {
            match self.sched.run_one() {
                RunResult::Exited(pid, reason, value) if pid == self.pid => {
                    return (reason, dreamvm_etf::owned_to_etf(value).unwrap());
                }
                RunResult::Exception(pid, error) if pid == self.pid => {
                    panic!("await failed: {error:?}")
                }
                RunResult::Drained => std::thread::sleep(std::time::Duration::from_millis(2)),
                other => self.observe_peer_terminal(other),
            }
        }
        panic!(
            "await did not complete within original slot budget; peer={:?}",
            self.peer_terminal
        )
    }
    fn assert_reply(&self, value: &Term, payload: &str) {
        assert_eq!(
            value,
            &tuple(vec![atom("ok"), tuple(vec![self.tag(), atom(payload)])])
        );
    }
}
#[test]
fn plain_send_of_watched_reply_resolves_the_await() {
    let mut s = Scenario::new(atom("infinity"), false);
    s.reply("pong");
    let (reason, value) = s.complete(200);
    assert!(matches!(reason, SchedulerExitReason::Normal));
    s.assert_reply(&value, "pong");
}
#[test]
fn unwatched_message_does_not_resolve_reparks() {
    let mut s = Scenario::new(atom("infinity"), false);
    let pid = s.pid.clone();
    s.send(&pid, atom("unrelated"));
    for _ in 0..20 {
        if let RunResult::Exited(pid, _, value) = s.sched.run_one() {
            assert_ne!(pid, s.pid, "unmatched message resolved await: {value:?}");
        }
    }
    assert_eq!(
        s.sched.test_with_resident(&s.pid, |p| p.status.clone()),
        Some(ProcessStatus::TrapWaiting)
    );
    assert_eq!(
        s.sched
            .test_with_resident(&s.pid, |p| p.inbox.message_len()),
        Some(1),
        "the unmatched message stays buffered after the await scan"
    );
    s.reply("pong");
    let (_, value) = s.complete(200);
    s.assert_reply(&value, "pong");
}
#[test]
fn monitor_down_of_watched_ref_resolves_the_await() {
    let mut s = Scenario::new(atom("infinity"), false);
    let target = s.target.clone();
    s.send(&target, atom("boom"));
    let (reason, value) = s.complete(200);
    assert!(matches!(reason, SchedulerExitReason::Normal));
    assert_eq!(
        value,
        tuple(vec![
            atom("ok"),
            tuple(vec![
                atom("DOWN"),
                Term::Reference(s.monitor.to_erly()),
                atom("process"),
                Term::Pid(s.target.to_erly()),
                atom("boom")
            ])
        ])
    );
}
#[test]
fn await_timeout_resolves_with_timeout() {
    let mut s = Scenario::new(Term::Integer(20), false);
    let (reason, value) = s.complete(500);
    assert!(matches!(reason, SchedulerExitReason::Normal));
    assert_eq!(value, atom("timeout"));
}
#[test]
fn unresolved_await_resumes_in_the_module_that_issued_the_await() {
    let mut s = Scenario::new(atom("infinity"), true);
    let pid = s.pid.clone();
    let payload = tuple(vec![s.tag(), tuple(vec![atom("ok"), atom("done")])]);
    s.send(&pid, payload);
    let (reason, value) = s.complete(500);
    assert!(matches!(reason, SchedulerExitReason::Normal));
    assert_eq!(value, atom("done"));
}
#[test]
fn message_before_deadline_wins_stale_timeout_is_inert() {
    let mut s = Scenario::new(Term::Integer(50), false);
    s.reply("early");
    let (reason, value) = s.complete(100);
    assert!(matches!(reason, SchedulerExitReason::Normal));
    s.assert_reply(&value, "early");
    std::thread::sleep(std::time::Duration::from_millis(60));
    for _ in 0..20 {
        s.sched.run_one();
    }
    assert!(!s.sched.test_contains_resident(&s.pid));
}
#[test]
fn link_exit_terminates_the_awaiting_process() {
    let mut s = Scenario::new(atom("infinity"), false);
    let target = s.linked_peer();
    s.send(&target, atom("boom"));
    for _ in 0..100 {
        match s.sched.run_one() {
            RunResult::Drained => {
                s.sched.park_for_io_public(1);
            }
            other => s.observe_peer_terminal(other),
        }
    }
    assert!(
        !s.sched.test_contains_resident(&s.pid),
        "linked abnormal exit must terminate awaiter: terminal={:?}, await={:?}, peer={:?}",
        s.peer_terminal,
        s.sched.test_with_resident(&s.pid, |p| (
            p.status.clone(),
            p.selected_mailbox_await_status(),
            p.inbox.signal_len(),
            p.inbox.message_len(),
            p.has_staged_arrival(),
            p.has_pending_owner_exit_reason(),
            p.flags.trap_exit
        )),
        s.sched.test_with_resident(&target, |p| (
            p.status.clone(),
            p.inbox.signal_len(),
            p.inbox.message_len(),
            p.has_staged_arrival()
        ))
    );
}
#[test]
fn trap_exit_link_exit_interrupts_the_await() {
    let mut s = Scenario::new(atom("infinity"), false);
    s.sched
        .test_with_resident_mut_preserving_membership(&s.pid, |p| p.flags.trap_exit = true)
        .unwrap();
    let target = s.linked_peer();
    s.send(&target, atom("boom"));
    let (reason, value) = s.complete(200);
    assert!(matches!(reason, SchedulerExitReason::Normal));
    assert_eq!(
        value,
        atom("interrupted"),
        "peer terminal: {:?}",
        s.peer_terminal
    );
}
#[test]
fn watched_reply_applies_seq_trace_receive_semantics() {
    let mut s = Scenario::new(atom("infinity"), false);
    let tracer = s.sched.test_admit_resident(SpawnOpts::default());
    let vm = s.sched.vm_registries();
    assert!(
        vm.system_seq_tracer
            .write()
            .unwrap()
            .replace(tracer.clone())
            .is_none()
    );
    let function = s.sched.atom_table().intern("run").unwrap();
    for (value, label, previous, current) in [
        (atom("unmatched"), 11, 0, 1),
        (tuple(vec![s.tag(), atom("pong")]), 91, 2, 3),
    ] {
        let mut cohort = s
            .sched
            .prepare_selected_direct_entry(function.clone(), &[value])
            .unwrap();
        let token = dreamvm_resources::OwnedSeqTraceToken::from_scalars(
            OwnedTerm::portable_small(label).unwrap(),
            previous,
            current,
            false,
            true,
            false,
            false,
            false,
            false,
            Some(tracer.clone().into()),
        );
        s.sched
            .dist_inbox_sender()
            .push(dreamvm_resources::DistEvent::Send {
                to: s.pid.clone(),
                message: dreamvm_resources::OwnedMessageEnvelope::new(
                    cohort.args.pop().unwrap(),
                    dreamvm_resources::StagedToken::Install(token),
                    false,
                    dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                        "peer@host",
                    )),
                ),
            });
    }
    // Distribution intake publishes the owned envelope and its canonical wake.
    // No separate raw wake may resume the still-parked native call.
    let (_, value) = s.complete(100);
    s.assert_reply(&value, "pong");
    assert!(
        s.sched
            .test_with_resident_ops(|r| r.reset_receive_save(&tracer))
    );
    let mut events = Vec::new();
    for _ in 0..100 {
        match s.sched.test_take_mailbox_message(&tracer) {
            Ok(Some(value)) => events.push(dreamvm_etf::owned_to_etf(value).unwrap()),
            Ok(None) => break,
            Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(error) => panic!("trace detach failed: {error:?}"),
        }
    }
    assert!(events.iter().any(|event| matches!(event, Term::Tuple(top) if top.len() >= 3 && top[0] == atom("seq_trace") && matches!(top[1], Term::Integer(91) | Term::SmallInteger(91)) && matches!(&top[2], Term::Tuple(info) if info[0] == atom("receive")))), "matched token receive event missing: {events:?}");
    *vm.system_seq_tracer.write().unwrap() = None;
}
