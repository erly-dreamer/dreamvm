//! Host-originated messages use the same cross-scheduler route as BEAM sends.
//!
//! Native process homes queue `HostOp` values on the scheduler that owns the
//! sending process. The destination may live on another scheduler, so a local
//! table lookup is not sufficient. These tests pin a sender and receiver to
//! different schedulers and exercise the public host-operation ingress.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage, Register,
};
use dreamvm_node_substrate::{
    HostOp, ProcessEffectAck, ProcessEffectError, QuiescenceAck, SendDest, SubstrateQuery,
};
use dreamvm_process::{MsgToken, SeqTraceToken, SpawnOpts, signal_queue::Signal};
use dreamvm_sched::{EntryPoint, HaltKind, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, OffHeapTerm, Pid as DreamPid, Term};
use erly_symbols::{Atom, Pid as ErlPid};

type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}

const SENDER_SCHED: usize = 0;
const RECEIVER_SCHED: usize = 1;
const THIRD_SCHED: usize = 2;

fn recv_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let module_atom: Atom = format!("host_op_receiver_{suffix}")
        .parse()
        .expect("module atom");
    let function_atom: Atom = "loop".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let module = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let function = atoms.intern("loop").expect("intern function name");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::Wait { start: Label(2) },
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    for (offset, instruction) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instruction {
            label_offsets.insert(Label(*n), offset);
        }
    }
    (
        DreamModule::with_defaults(
            atom_image,
            module,
            vec![FunctionIr {
                name: function_locus,
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            label_offsets,
        ),
        function,
    )
}

fn spawn_parked(scheduler: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, function) = recv_loop_module(scheduler.atom_table(), suffix);
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact receive owner");
    let pid = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if matches!(scheduler.run_one(), RunResult::Drained) {
            break;
        }
    }
    pid
}

fn pinned_pair() -> (Vec<Scheduler>, DreamPid, DreamPid) {
    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let identity_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        2,
        Arc::new(move |pid| {
            *resolver_placement
                .lock()
                .expect("placement map poisoned")
                .get(&local_pid_key(pid, &identity_domain))
                .unwrap_or(&SENDER_SCHED)
        }),
    );
    let mut schedulers = set.into_schedulers();

    let sender = spawn_parked(&mut schedulers[SENDER_SCHED], "sender");
    placement.lock().expect("placement map poisoned").insert(
        local_pid_key(&sender, schedulers[SENDER_SCHED].vm_identity_domain()),
        SENDER_SCHED,
    );
    let receiver = spawn_parked(&mut schedulers[RECEIVER_SCHED], "receiver");
    placement.lock().expect("placement map poisoned").insert(
        local_pid_key(&receiver, schedulers[RECEIVER_SCHED].vm_identity_domain()),
        RECEIVER_SCHED,
    );

    assert!(!schedulers[SENDER_SCHED].test_contains_resident(&receiver));
    assert!(schedulers[RECEIVER_SCHED].test_contains_resident(&receiver));
    (schedulers, sender, receiver)
}

fn pinned_trio() -> (Vec<Scheduler>, DreamPid, DreamPid, DreamPid) {
    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let identity_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        3,
        Arc::new(move |pid| {
            *resolver_placement
                .lock()
                .expect("placement map poisoned")
                .get(&local_pid_key(pid, &identity_domain))
                .unwrap_or(&SENDER_SCHED)
        }),
    );
    let mut schedulers = set.into_schedulers();
    let first = spawn_parked(&mut schedulers[SENDER_SCHED], "chain_first");
    let second = spawn_parked(&mut schedulers[RECEIVER_SCHED], "chain_second");
    let third = spawn_parked(&mut schedulers[THIRD_SCHED], "chain_third");
    let mut placement = placement.lock().expect("placement map poisoned");
    placement.insert(
        local_pid_key(&first, schedulers[SENDER_SCHED].vm_identity_domain()),
        SENDER_SCHED,
    );
    placement.insert(
        local_pid_key(&second, schedulers[RECEIVER_SCHED].vm_identity_domain()),
        RECEIVER_SCHED,
    );
    placement.insert(
        local_pid_key(&third, schedulers[THIRD_SCHED].vm_identity_domain()),
        THIRD_SCHED,
    );
    drop(placement);
    (schedulers, first, second, third)
}

fn queue_and_drain(scheduler: &mut Scheduler, op: HostOp) {
    scheduler
        .host_op_sender()
        .send(op)
        .expect("scheduler holds the host-operation receiver");
    let _ = scheduler.run_one();
}

fn drain(scheduler: &mut Scheduler) {
    for _ in 0..64 {
        if matches!(scheduler.run_one(), RunResult::Drained) {
            return;
        }
    }
    panic!("scheduler did not drain within the test budget");
}

fn owned(term: &Term) -> OffHeapTerm {
    OffHeapTerm::detach(term)
}

fn delivered_messages(scheduler: &mut Scheduler, receiver: &DreamPid) -> Vec<Term> {
    scheduler.test_with_resident_ops(|residents| residents.ingest(receiver));
    scheduler
        .test_with_resident(receiver, |process| process.inbox.peek_all())
        .expect("receiver remains resident")
}

#[test]
fn host_reply_reaches_a_sibling_owned_caller() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    let reply = Term::tuple2(Term::int(7), Term::int(42));

    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Reply {
            from: sender,
            to: receiver.clone(),
            msg: owned(&reply),
        },
    );

    assert_eq!(
        delivered_messages(&mut schedulers[RECEIVER_SCHED], &receiver),
        vec![reply]
    );
}

#[test]
fn host_pid_send_reaches_a_sibling_owned_process() {
    let (mut schedulers, sender, receiver) = pinned_pair();

    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Send {
            from: sender,
            dest: SendDest::LocalPid(receiver.clone()),
            msg: owned(&Term::int(42)),
        },
    );

    assert_eq!(
        delivered_messages(&mut schedulers[RECEIVER_SCHED], &receiver),
        vec![Term::int(42)]
    );
}

#[test]
fn host_exit_reaches_a_sibling_owned_process() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    let (ack, rx) = ProcessEffectAck::channel();

    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Exit {
            from: sender,
            to: receiver.clone(),
            reason: owned(&Term::atom(Atom::known("boom"))),
            ack: Some(ack),
        },
    );
    assert_eq!(
        rx.blocking_recv().expect("exit acknowledgement"),
        Ok(dreamvm_node_substrate::ProcessEffectOutcome::Done)
    );

    drain(&mut schedulers[RECEIVER_SCHED]);
    assert!(
        !schedulers[RECEIVER_SCHED]
            .test_with_resident_ops(|residents| residents.is_alive(&receiver)),
        "the sibling owner must apply the fatal direct exit"
    );
}

#[test]
fn host_exit_to_remote_pid_queues_exit2() {
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let token = scheduler
        .vm_identity_domain()
        .begin_distribution_incarnation()
        .expect("reserve distribution incarnation");
    let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
        erly_symbols::NodeName::parse("sender@127.0.0.1").expect("valid node name"),
        0,
    )
    .expect("reserve wire identity");
    scheduler
        .vm_identity_domain()
        .activate_distribution(&token, &mut reservation)
        .expect("activate distribution");
    let sender = spawn_parked(&mut scheduler, "remote_exit_sender");
    let remote_node = Atom::from_utf8(b"peer@127.0.0.1").expect("valid node atom");
    let remote = DreamPid::external(ErlPid::new(remote_node, 17, 0, 1));
    let reason = Term::tuple2(Term::atom(Atom::known("shutdown")), Term::int(7));
    let (ack, rx) = ProcessEffectAck::channel();

    queue_and_drain(
        &mut scheduler,
        HostOp::Exit {
            from: sender.clone(),
            to: remote.clone(),
            reason: owned(&reason),
            ack: Some(ack),
        },
    );
    assert_eq!(
        rx.blocking_recv().expect("exit acknowledgement"),
        Ok(dreamvm_node_substrate::ProcessEffectOutcome::Done)
    );

    let pending = scheduler.dist_outbox().take_exits();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].from, sender);
    assert_eq!(pending[0].to, dreamvm_process::DistExitTarget::Pid(remote));
    assert_eq!(pending[0].reason, owned(&reason));
}

#[test]
fn host_name_send_reaches_a_sibling_owned_process() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    let name = Atom::known("host_op_named_receiver");
    schedulers[RECEIVER_SCHED]
        .test_with_resident_ops(|residents| {
            residents.register_name(AtomIndex::pack(name.clone(), 0, 0), receiver.clone())
        })
        .expect("register receiver name");

    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Send {
            from: sender,
            dest: SendDest::LocalName(name),
            msg: owned(&Term::int(84)),
        },
    );

    assert_eq!(
        delivered_messages(&mut schedulers[RECEIVER_SCHED], &receiver),
        vec![Term::int(84)]
    );
}

#[test]
fn host_alias_send_reaches_a_sibling_owned_process() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    let alias = schedulers[SENDER_SCHED]
        .eval_handle()
        .mint_alias()
        .expect("mint live eval alias");
    schedulers[SENDER_SCHED].test_with_resident_ops(|residents| {
        residents.insert_alias(alias.clone(), receiver.clone());
    });

    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Send {
            from: sender,
            dest: SendDest::LocalAliasRef { alias_ref: alias },
            msg: owned(&Term::int(126)),
        },
    );

    schedulers[RECEIVER_SCHED].test_with_resident_ops(|residents| residents.ingest(&receiver));
    schedulers[RECEIVER_SCHED]
        .test_with_resident(&receiver, |process| {
            assert!(process.inbox.peek_all().is_empty());
            match process.inbox.signal_iter().next() {
                Some(Signal::AliasMsg { msg, .. }) => assert_eq!(*msg, Term::int(126)),
                other => panic!("host alias send did not reach the sibling inbox: {other:?}"),
            }
        })
        .expect("receiver remains resident");
}

#[test]
fn tokenless_host_send_marks_the_sibling_message_with_a_nil_token() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Send {
            from: sender,
            dest: SendDest::LocalPid(receiver.clone()),
            msg: owned(&Term::int(1)),
        },
    );

    schedulers[RECEIVER_SCHED].test_with_resident_ops(|residents| residents.ingest(&receiver));
    assert_eq!(
        schedulers[RECEIVER_SCHED]
            .test_with_resident_mut_preserving_membership(&receiver, |process| {
                process.inbox.consume_current_message()
            })
            .expect("receiver remains resident"),
        Some(MsgToken::Nil)
    );
}

#[test]
fn traced_host_send_installs_the_senders_token_on_a_sibling_receiver() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    let token = SeqTraceToken {
        label: Term::int(88),
        ..Default::default()
    };
    schedulers[SENDER_SCHED]
        .test_with_resident_mut_preserving_membership(&sender, |process| {
            process.flags.seq_trace_token = Some(token);
        })
        .expect("sender remains resident");

    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Send {
            from: sender,
            dest: SendDest::LocalPid(receiver.clone()),
            msg: owned(&Term::int(2)),
        },
    );

    schedulers[RECEIVER_SCHED].test_with_resident_ops(|residents| residents.ingest(&receiver));
    match schedulers[RECEIVER_SCHED]
        .test_with_resident_mut_preserving_membership(&receiver, |process| {
            process.inbox.consume_current_message()
        })
        .expect("receiver remains resident")
    {
        Some(MsgToken::Token(token)) => assert_eq!(token.label, Term::int(88)),
        other => panic!("host send did not carry the sender token: {other:?}"),
    }
}

#[test]
fn link_to_an_already_closed_sibling_reports_no_process_without_a_stale_half() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    schedulers[RECEIVER_SCHED].terminate_process(&receiver, dreamvm_process::ExitReason::Normal);

    let (ack, rx) = ProcessEffectAck::channel();
    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Link {
            from: sender.clone(),
            to: receiver.clone(),
            deferred: false,
            ack: Some(ack),
        },
    );

    assert_eq!(
        rx.blocking_recv().expect("link acknowledgement"),
        Err(ProcessEffectError::NoProcess)
    );
    assert!(
        schedulers[SENDER_SCHED]
            .test_with_resident(&sender, |process| {
                !process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&receiver))
            })
            .unwrap_or(true),
        "a rejected cross-scheduler link must not leave a source half"
    );
}

#[test]
fn sibling_exit_accounts_for_a_link_admitted_before_inbox_closure() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Link {
            from: sender.clone(),
            to: receiver.clone(),
            deferred: false,
            ack: None,
        },
    );

    schedulers[RECEIVER_SCHED].terminate_process(
        &receiver,
        dreamvm_process::ExitReason::Abnormal(Term::atom(Atom::known("boom"))),
    );
    drain(&mut schedulers[SENDER_SCHED]);

    assert!(
        !schedulers[SENDER_SCHED].test_with_resident_ops(|residents| residents.is_alive(&sender)),
        "the target exit must propagate through the link admitted before closure"
    );
}

#[test]
fn deferred_sibling_link_turns_post_prepare_exit_into_noproc_link_exit() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    let (ack, rx) = ProcessEffectAck::channel();
    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Link {
            from: sender.clone(),
            to: receiver.clone(),
            deferred: true,
            ack: Some(ack),
        },
    );
    assert_eq!(
        rx.blocking_recv().expect("link prepare acknowledgement"),
        Ok(dreamvm_node_substrate::ProcessEffectOutcome::LinkPrepared { commit: true })
    );
    assert!(
        schedulers[SENDER_SCHED]
            .test_with_resident(&sender, |process| {
                process
                    .rare_opt()
                    .is_none_or(|rare| !rare.links.contains(&receiver))
            })
            .unwrap_or(true),
        "prepare must not publish a source half"
    );

    schedulers[RECEIVER_SCHED].terminate_process(&receiver, dreamvm_process::ExitReason::Normal);
    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::CommitLink {
            from: sender.clone(),
            to: receiver,
        },
    );
    drain(&mut schedulers[SENDER_SCHED]);

    assert!(
        !schedulers[SENDER_SCHED].test_with_resident_ops(|residents| residents.is_alive(&sender)),
        "the committed race must deliver noproc to a non-trapping source"
    );
}

#[test]
fn deferred_local_link_commit_does_not_overtake_an_older_fatal_exit() {
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let source = spawn_parked(&mut scheduler, "ordered_link_source");
    let target = spawn_parked(&mut scheduler, "ordered_link_target");
    let (ack, rx) = ProcessEffectAck::channel();
    queue_and_drain(
        &mut scheduler,
        HostOp::Link {
            from: source.clone(),
            to: target.clone(),
            deferred: true,
            ack: Some(ack),
        },
    );
    assert_eq!(
        rx.blocking_recv().expect("link prepare acknowledgement"),
        Ok(dreamvm_node_substrate::ProcessEffectOutcome::LinkPrepared { commit: true })
    );

    // The host-op drain applies both operations before it runs either process.
    // The target record therefore still exists when CommitLink observes the
    // older fatal signal queued by Exit.
    let ingress = scheduler.host_op_sender();
    ingress
        .send(HostOp::Exit {
            from: source.clone(),
            to: target.clone(),
            reason: owned(&Term::atom(Atom::known("boom"))),
            ack: None,
        })
        .expect("scheduler holds the host-operation receiver");
    ingress
        .send(HostOp::CommitLink {
            from: source.clone(),
            to: target.clone(),
        })
        .expect("scheduler holds the host-operation receiver");
    let _ = scheduler.run_one();

    scheduler
        .test_with_resident(&source, |source_process| {
            assert!(matches!(
                source_process.inbox.signal_iter().next(),
                Some(Signal::Exit {
                    from,
                    reason: dreamvm_process::ExitReason::Abnormal(reason),
                    link_exit: true,
                    ..
                }) if from == &target && *reason == Term::atom(Atom::known("noproc"))
            ));
        })
        .expect("source has not drained the linked exit yet");
}

#[test]
fn abandoned_deferred_prepare_preserves_a_preexisting_sibling_link() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Link {
            from: sender.clone(),
            to: receiver.clone(),
            deferred: false,
            ack: None,
        },
    );
    drain(&mut schedulers[RECEIVER_SCHED]);

    let (ack, rx) = ProcessEffectAck::channel();
    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Link {
            from: sender.clone(),
            to: receiver.clone(),
            deferred: true,
            ack: Some(ack),
        },
    );
    assert_eq!(
        rx.blocking_recv().expect("link prepare acknowledgement"),
        Ok(dreamvm_node_substrate::ProcessEffectOutcome::LinkPrepared { commit: false })
    );

    assert!(
        schedulers[SENDER_SCHED]
            .test_with_resident(&sender, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&receiver))
            })
            .unwrap_or(false)
    );
    assert!(
        schedulers[RECEIVER_SCHED]
            .test_with_resident(&receiver, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&sender))
            })
            .unwrap_or(false)
    );
}

#[test]
fn deferred_remote_link_publishes_only_when_committed() {
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let token = scheduler
        .vm_identity_domain()
        .begin_distribution_incarnation()
        .expect("reserve distribution incarnation");
    let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
        erly_symbols::NodeName::parse("embedded@host").expect("valid node name"),
        0,
    )
    .expect("reserve wire identity");
    scheduler
        .vm_identity_domain()
        .activate_distribution(&token, &mut reservation)
        .expect("activate distribution");
    let source = spawn_parked(&mut scheduler, "remote_link_source");
    let remote = DreamPid::external(ErlPid::new(Atom::known("peer@host"), 42, 0, 1));
    let (ack, rx) = ProcessEffectAck::channel();

    queue_and_drain(
        &mut scheduler,
        HostOp::Link {
            from: source.clone(),
            to: remote.clone(),
            deferred: true,
            ack: Some(ack),
        },
    );
    assert_eq!(
        rx.blocking_recv().expect("remote link validation"),
        Ok(dreamvm_node_substrate::ProcessEffectOutcome::LinkPrepared { commit: true })
    );
    assert!(!scheduler.dist_outbox().has_pending_relationship_work());
    assert!(
        scheduler
            .test_with_resident(&source, |process| {
                process
                    .rare_opt()
                    .is_none_or(|rare| !rare.links.contains(&remote))
            })
            .unwrap_or(true)
    );

    queue_and_drain(
        &mut scheduler,
        HostOp::CommitLink {
            from: source.clone(),
            to: remote.clone(),
        },
    );
    assert!(scheduler.dist_outbox().has_pending_relationship_work());
    assert_eq!(scheduler.dist_outbox().take_links().len(), 1);
    assert!(
        scheduler
            .test_with_resident(&source, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.links.contains(&remote))
            })
            .unwrap_or(false)
    );
}

#[test]
fn quiescence_fence_waits_for_a_sibling_routed_exit_to_apply() {
    let (mut schedulers, sender, receiver) = pinned_pair();

    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Link {
            from: sender.clone(),
            to: receiver.clone(),
            deferred: false,
            ack: None,
        },
    );
    drain(&mut schedulers[RECEIVER_SCHED]);

    let fence = QuiescenceAck::new();
    let ingress = schedulers[SENDER_SCHED].host_op_sender();
    ingress
        .send(HostOp::TerminateLocal {
            pid: sender,
            reason: Some(owned(&Term::atom(Atom::known("boom")))),
        })
        .expect("source scheduler remains alive");
    ingress
        .send(HostOp::QuiescenceFence { ack: fence.clone() })
        .expect("source scheduler remains alive");

    drain(&mut schedulers[SENDER_SCHED]);
    assert!(
        !fence.is_acknowledged(),
        "the marker must not complete while the sibling still holds the linked exit"
    );

    drain(&mut schedulers[RECEIVER_SCHED]);
    assert!(fence.wait(), "both scheduler fence parts completed");

    let (reply, reply_rx) = mpsc::channel();
    schedulers[SENDER_SCHED]
        .substrate_query_sender()
        .send(SubstrateQuery::IsProcessAlive {
            pid: receiver,
            reply,
        })
        .expect("query ingress remains alive");
    let _ = schedulers[SENDER_SCHED].run_one();
    let _ = schedulers[RECEIVER_SCHED].run_one();
    assert!(
        !reply_rx
            .recv()
            .expect("resident scheduler answers the query"),
        "a query admitted after the fence must see the routed exit"
    );
}

#[test]
fn quiescence_fence_orders_sibling_work_before_a_node_wide_memory_read() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    let process_count_before: usize = schedulers.iter().map(Scheduler::test_resident_count).sum();

    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Link {
            from: sender.clone(),
            to: receiver,
            deferred: false,
            ack: None,
        },
    );
    drain(&mut schedulers[RECEIVER_SCHED]);

    let fence = QuiescenceAck::new();
    let ingress = schedulers[SENDER_SCHED].host_op_sender();
    ingress
        .send(HostOp::TerminateLocal {
            pid: sender,
            reason: Some(owned(&Term::atom(Atom::known("aggregate_boom")))),
        })
        .expect("source scheduler remains alive");
    ingress
        .send(HostOp::QuiescenceFence { ack: fence.clone() })
        .expect("source scheduler remains alive");

    drain(&mut schedulers[SENDER_SCHED]);
    assert!(
        !fence.is_acknowledged(),
        "the fence cannot publish while the delayed sibling still holds the routed exit"
    );
    drain(&mut schedulers[RECEIVER_SCHED]);
    assert!(
        fence.is_acknowledged(),
        "the sibling applied the work before the read"
    );

    let (reply, reply_rx) = mpsc::channel();
    schedulers[SENDER_SCHED]
        .substrate_query_sender()
        .send(SubstrateQuery::Memory {
            reply: reply.into(),
        })
        .expect("query ingress remains alive");
    let _ = schedulers[SENDER_SCHED].run_one();
    let _ = schedulers[SENDER_SCHED].run_one();
    assert!(
        matches!(reply_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "one scheduler contribution must not become a plausible partial aggregate"
    );

    drain(&mut schedulers[RECEIVER_SCHED]);
    let memory = reply_rx
        .try_recv()
        .expect("the delayed sibling completes the aggregate");
    assert_eq!(
        memory.process_count + 2,
        process_count_before,
        "the complete aggregate sees both linked processes removed before the read"
    );
}

#[test]
fn quiescence_fence_orders_local_ingress_before_a_liveness_query() {
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let first = spawn_parked(&mut scheduler, "local_first");
    let second = spawn_parked(&mut scheduler, "local_second");
    queue_and_drain(
        &mut scheduler,
        HostOp::Link {
            from: first.clone(),
            to: second.clone(),
            deferred: false,
            ack: None,
        },
    );
    drain(&mut scheduler);

    let fence = QuiescenceAck::new();
    let ingress = scheduler.host_op_sender();
    ingress
        .send(HostOp::TerminateLocal {
            pid: first,
            reason: Some(owned(&Term::atom(Atom::known("local_boom")))),
        })
        .expect("scheduler remains alive");
    ingress
        .send(HostOp::QuiescenceFence { ack: fence.clone() })
        .expect("scheduler remains alive");
    drain(&mut scheduler);
    assert!(fence.wait(), "local causal work reached applied quiescence");

    let (reply, reply_rx) = mpsc::channel();
    scheduler
        .substrate_query_sender()
        .send(SubstrateQuery::IsProcessAlive { pid: second, reply })
        .expect("query ingress remains alive");
    let _ = scheduler.run_one();
    assert!(!reply_rx.recv().expect("scheduler answers the query"));
}

#[test]
fn quiescence_fence_fails_when_a_participating_scheduler_has_stopped() {
    let (mut schedulers, _, _) = pinned_pair();
    let stopped = schedulers.pop().expect("pair has a sibling");
    drop(stopped);

    let fence = QuiescenceAck::new();
    schedulers[SENDER_SCHED]
        .host_op_sender()
        .send(HostOp::QuiescenceFence { ack: fence.clone() })
        .expect("source scheduler remains alive");
    drain(&mut schedulers[SENDER_SCHED]);

    assert!(
        !fence.wait(),
        "a dropped scheduler must fail the fence rather than strand the waiter"
    );
}

#[test]
fn quiescence_fence_applies_after_global_halt_is_requested() {
    let (mut schedulers, _, _) = pinned_pair();
    assert!(
        schedulers[SENDER_SCHED].request_global_halt(17, HaltKind::Drain),
        "the first VM-wide halt request wins"
    );

    // The fence is deliberately admitted after the halt became visible to
    // every scheduler. Runtime owners may observe HaltRequested while they are
    // still coordinating teardown, so keep driving both workers after that
    // outcome until the already-admitted fence reaches applied quiescence.
    let fence = QuiescenceAck::new();
    schedulers[SENDER_SCHED]
        .host_op_sender()
        .send(HostOp::QuiescenceFence { ack: fence.clone() })
        .expect("source scheduler remains alive during halt coordination");

    let mut saw_halt = [false; 2];
    for _ in 0..64 {
        for (index, scheduler) in schedulers.iter_mut().enumerate() {
            match scheduler.run_one() {
                RunResult::HaltRequested(17) => saw_halt[index] = true,
                RunResult::Drained => {}
                other => panic!("halt/fence drive produced an unexpected result: {other:?}"),
            }
        }
        if fence.is_acknowledged() {
            break;
        }
    }

    assert!(
        saw_halt.into_iter().all(|observed| observed),
        "both schedulers must observe the shared halt request"
    );
    assert!(
        fence.is_acknowledged(),
        "an admitted cross-scheduler fence must reach Applied within the bounded drive"
    );
    assert!(
        fence.wait(),
        "the completed fence reports applied quiescence"
    );
}

#[test]
fn quiescence_fence_repeats_when_exit_propagation_crosses_an_arrived_scheduler() {
    let (mut schedulers, first, second, third) = pinned_trio();
    queue_and_drain(
        &mut schedulers[SENDER_SCHED],
        HostOp::Link {
            from: first.clone(),
            to: second.clone(),
            deferred: false,
            ack: None,
        },
    );
    drain(&mut schedulers[RECEIVER_SCHED]);
    queue_and_drain(
        &mut schedulers[RECEIVER_SCHED],
        HostOp::Link {
            from: second,
            to: third.clone(),
            deferred: false,
            ack: None,
        },
    );
    drain(&mut schedulers[THIRD_SCHED]);

    let fence = QuiescenceAck::new();
    let ingress = schedulers[SENDER_SCHED].host_op_sender();
    ingress
        .send(HostOp::TerminateLocal {
            pid: first,
            reason: Some(owned(&Term::atom(Atom::known("chain_boom")))),
        })
        .expect("source scheduler remains alive");
    ingress
        .send(HostOp::QuiescenceFence { ack: fence.clone() })
        .expect("source scheduler remains alive");

    drain(&mut schedulers[SENDER_SCHED]);
    drain(&mut schedulers[THIRD_SCHED]);
    drain(&mut schedulers[RECEIVER_SCHED]);
    assert!(
        !fence.is_acknowledged(),
        "the second exit crossed after scheduler three arrived, so the fence needs another round"
    );

    drain(&mut schedulers[SENDER_SCHED]);
    drain(&mut schedulers[RECEIVER_SCHED]);
    drain(&mut schedulers[THIRD_SCHED]);
    assert!(fence.wait(), "a stable scheduler-set round completes");

    let (reply, reply_rx) = mpsc::channel();
    schedulers[SENDER_SCHED]
        .substrate_query_sender()
        .send(SubstrateQuery::IsProcessAlive { pid: third, reply })
        .expect("query ingress remains alive");
    let _ = schedulers[SENDER_SCHED].run_one();
    let _ = schedulers[THIRD_SCHED].run_one();
    assert!(!reply_rx.recv().expect("third scheduler answers the query"));
}
