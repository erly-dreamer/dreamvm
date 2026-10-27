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

fn selected_bif_table() -> BifTable {
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    table
}
use dreamvm_ir::lower;
use dreamvm_node_substrate::{
    HostOp, ProcessEffectAck, ProcessEffectError, QuiescenceAck, SendDest, SubstrateQuery,
};
use dreamvm_node_substrate::{SelectedHostSendSource, SelectedNativeExitSource};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, HaltKind, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, OwnedTerm, Pid as DreamPid};
use erly_etf::Term;
use erly_symbols::{Atom, Pid as ErlPid};

type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}

const SENDER_SCHED: usize = 0;
const RECEIVER_SCHED: usize = 1;
const THIRD_SCHED: usize = 2;

struct IdleHost;
impl dreamvm_rust_process::RustProcess for IdleHost {
    fn handle_message_owned(&mut self, _message: OwnedTerm) {}
}

fn spawn_host(scheduler: &mut Scheduler) -> DreamPid {
    let pid = scheduler
        .admit_root_rust_host(
            IdleHost,
            dreamvm_sched::RootRustHostConfig::new(SpawnOpts::default(), "host_op_sender"),
        )
        .expect("admit actual native sender");
    for _ in 0..16 {
        if matches!(scheduler.run_one(), RunResult::Drained) {
            break;
        }
    }
    pid
}

fn spawn_parked(scheduler: &mut Scheduler, _suffix: &str) -> DreamPid {
    spawn_actor(scheduler, "watched")
}

fn spawn_actor(scheduler: &mut Scheduler, function: &str) -> DreamPid {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("waiting_suspend"))
        .expect("parse committed parked receiver");
    let module = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower committed parked receiver");
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("intern receiver");
    let name = scheduler.atom_table().intern("waiting_suspend").unwrap();
    let module = scheduler
        .acquire_current_dispatch_module(&name)
        .unwrap_or_else(|| {
            scheduler
                .activate_portable_module(Arc::new(module))
                .expect("activate exact receive owner")
        });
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
    pinned_pair_with("watched", "watched")
}

fn pinned_pair_with(
    sender_function: &str,
    receiver_function: &str,
) -> (Vec<Scheduler>, DreamPid, DreamPid) {
    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), selected_bif_table())
        .expect("qualified test VM clock");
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

    let sender = spawn_host(&mut schedulers[SENDER_SCHED]);
    placement.lock().expect("placement map poisoned").insert(
        local_pid_key(&sender, schedulers[SENDER_SCHED].vm_identity_domain()),
        SENDER_SCHED,
    );
    let receiver = spawn_actor(&mut schedulers[RECEIVER_SCHED], receiver_function);
    placement.lock().expect("placement map poisoned").insert(
        local_pid_key(&receiver, schedulers[RECEIVER_SCHED].vm_identity_domain()),
        RECEIVER_SCHED,
    );

    if matches!(
        sender_function,
        "traced_wait" | "traced_compound_wait" | "traced_dynamic_wait"
    ) {
        seed_host_token(&mut schedulers[SENDER_SCHED], &sender, sender_function);
    }

    assert!(!schedulers[SENDER_SCHED].test_contains_resident(&receiver));
    assert!(schedulers[RECEIVER_SCHED].test_contains_resident(&receiver));
    (schedulers, sender, receiver)
}

fn seed_host_token(scheduler: &mut Scheduler, host: &DreamPid, seed_function: &str) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("waiting_suspend"))
        .unwrap();
    let module = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let name = scheduler.atom_table().intern("waiting_suspend").unwrap();
    let module = scheduler
        .acquire_current_dispatch_module(&name)
        .unwrap_or_else(|| {
            scheduler
                .activate_portable_module(Arc::new(module))
                .unwrap()
        });
    let function = scheduler.atom_table().intern(seed_function).unwrap();
    let entry = scheduler
        .prepare_selected_direct_entry(function, &[Term::Pid(host.to_erly())])
        .unwrap();
    scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
    for _ in 0..16 {
        scheduler.run_one();
        if scheduler.test_with_resident(host, |process| process.has_selected_seq_trace_token())
            == Some(true)
        {
            return;
        }
    }
    panic!("the real BEAM token seed did not reach its native sender");
}

fn pinned_trio() -> (Vec<Scheduler>, DreamPid, DreamPid, DreamPid) {
    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), selected_bif_table())
        .expect("qualified test VM clock");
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
    // Drained can precede completion of a retained selected owner service.
    // Drive the existing bounded slots rather than treating it as a fence.
    let mut drained = false;
    for _ in 0..64 {
        drained |= matches!(scheduler.run_one(), RunResult::Drained);
    }
    assert!(drained, "scheduler did not drain within the test budget");
}

fn complete_fence(schedulers: &mut [Scheduler], fence: &QuiescenceAck) {
    for _ in 0..64 {
        for scheduler in schedulers.iter_mut() {
            scheduler.run_one();
        }
        if fence.is_acknowledged() {
            assert!(fence.wait(), "the complete owner round applies quiescence");
            return;
        }
    }
    panic!("the scheduler-set fence did not settle within the existing drive bound");
}

fn queue_send(scheduler: &mut Scheduler, from: DreamPid, dest: SendDest, value: &Term) {
    let source = SelectedHostSendSource::from_etf(value, scheduler.vm_identity_domain()).unwrap();
    scheduler
        .host_op_sender()
        .send_selected_host_source(from, dest, source)
        .unwrap_or_else(|_| panic!("the live sender admits its exact semantic source"));
    drain(scheduler);
}

fn queue_exit(
    scheduler: &mut Scheduler,
    from: DreamPid,
    to: DreamPid,
    value: &Term,
    ack: Option<ProcessEffectAck>,
) {
    let source = SelectedHostSendSource::from_etf(value, scheduler.vm_identity_domain()).unwrap();
    scheduler
        .host_op_sender()
        .send_selected_exit_source(from, to, source, ack)
        .unwrap_or_else(|_| panic!("the live sender admits its exact exit source"));
    drain(scheduler);
}

fn exit_ack(
    schedulers: &mut [Scheduler],
    mut reply: tokio::sync::oneshot::Receiver<
        Result<dreamvm_node_substrate::ProcessEffectOutcome, ProcessEffectError>,
    >,
) -> Result<dreamvm_node_substrate::ProcessEffectOutcome, ProcessEffectError> {
    for _ in 0..64 {
        match reply.try_recv() {
            Ok(outcome) => return outcome,
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            Err(error) => panic!("exit acknowledgement closed: {error:?}"),
        }
        for scheduler in schedulers.iter_mut() {
            scheduler.run_one();
        }
    }
    panic!("exit acknowledgement did not settle within the existing drain bound");
}

fn delivered_messages(scheduler: &mut Scheduler, receiver: &DreamPid) -> Vec<Term> {
    // Routed intake nominates the destination owner service. That service
    // imports the retained arrival before a mailbox observation can take it.
    drain(scheduler);
    let mut messages = Vec::new();
    for _ in 0..64 {
        match scheduler.test_take_mailbox_message(receiver) {
            Ok(Some(value)) => messages.push(dreamvm_etf::owned_to_etf(value).unwrap()),
            Ok(None) => return messages,
            Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending,
            )) => {}
            Err(error) => panic!("selected mailbox take failed: {error:?}"),
        }
    }
    panic!("mailbox observation exceeded the existing drain bound");
}

#[test]
fn host_reply_reaches_a_sibling_owned_caller() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    let reply = Term::Tuple(vec![Term::SmallInteger(7), Term::SmallInteger(42)]);

    let reference = schedulers[SENDER_SCHED].eval_handle().mint_alias().unwrap();
    let capability = dreamvm_messaging::ReplyTo::from_selected_parts(
        receiver.clone(),
        reference,
        OwnedTerm::portable_small(7).unwrap(),
        false,
    );
    let (target, source) = capability
        .into_unscoped_node_reply_source(42i64)
        .unwrap_or_else(|_| panic!("prepare exact reply source"));
    schedulers[SENDER_SCHED]
        .host_op_sender()
        .send_selected_reply_source(sender, target, source)
        .unwrap_or_else(|_| panic!("admit exact reply source"));
    drain(&mut schedulers[SENDER_SCHED]);

    assert_eq!(
        delivered_messages(&mut schedulers[RECEIVER_SCHED], &receiver),
        vec![reply]
    );
}

#[test]
fn host_pid_send_reaches_a_sibling_owned_process() {
    let (mut schedulers, sender, receiver) = pinned_pair();

    queue_send(
        &mut schedulers[SENDER_SCHED],
        sender,
        SendDest::LocalPid(receiver.clone()),
        &Term::SmallInteger(42),
    );

    assert_eq!(
        delivered_messages(&mut schedulers[RECEIVER_SCHED], &receiver),
        vec![Term::SmallInteger(42)]
    );
}

#[test]
fn host_copy_receipts_match_otp_word_threshold() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    // The tuple header adds one copied word. The existing pinned-OTP send
    // oracle establishes the strict 64-word threshold for these cases.
    for (elements, expected_debit) in [(62, 0), (63, 0), (64, 1)] {
        let message = Term::Tuple(vec![Term::SmallInteger(7); elements]);
        let _ = dreamvm_sched::effect_counters::take();
        queue_send(
            &mut schedulers[SENDER_SCHED],
            sender.clone(),
            SendDest::LocalPid(receiver.clone()),
            &message,
        );
        let receipt = dreamvm_sched::effect_counters::take();
        assert_eq!(receipt.native_copy_receipts, 1);
        assert_eq!(receipt.native_copy_reductions, expected_debit);
        assert_eq!(
            delivered_messages(&mut schedulers[RECEIVER_SCHED], &receiver),
            vec![message]
        );
    }
}

#[test]
fn dead_host_send_settles_zero_without_advancing_seq_token() {
    let (mut schedulers, sender, receiver) = pinned_pair_with("traced_wait", "watched");
    let next_serial = |scheduler: &mut Scheduler| {
        scheduler
            .test_with_resident(&sender, |process| {
                process
                    .prepare_selected_seq_trace_spawn()
                    .expect("the host retains its token")
                    .selected_metadata()
                    .selected_serial_pair()
            })
            .expect("the original host remains resident")
    };
    let before = next_serial(&mut schedulers[SENDER_SCHED]);
    schedulers[RECEIVER_SCHED].terminate_process(&receiver, dreamvm_process::ExitReason::Normal);
    drain(&mut schedulers[RECEIVER_SCHED]);
    assert!(!schedulers[RECEIVER_SCHED].test_contains_resident(&receiver));
    let _ = dreamvm_sched::effect_counters::take();
    queue_send(
        &mut schedulers[SENDER_SCHED],
        sender.clone(),
        SendDest::LocalPid(receiver),
        &Term::Tuple(vec![Term::SmallInteger(7); 64]),
    );
    let receipt = dreamvm_sched::effect_counters::take();
    assert_eq!(receipt.native_copy_receipts, 1);
    assert_eq!(receipt.native_copy_reductions, 0);
    assert_eq!(next_serial(&mut schedulers[SENDER_SCHED]), before);
}

#[test]
fn native_send_close_on_either_side_of_lookup_keeps_its_receipt() {
    for after_lookup in [false, true] {
        let (mut schedulers, sender, receiver) = pinned_pair_with("traced_wait", "watched");
        let next_serial = |scheduler: &mut Scheduler| {
            scheduler
                .test_with_resident(&sender, |process| {
                    process
                        .prepare_selected_seq_trace_spawn()
                        .expect("the host retains its token")
                        .selected_metadata()
                        .selected_serial_pair()
                })
                .expect("the original host remains resident")
        };
        let before = next_serial(&mut schedulers[SENDER_SCHED]);
        let message = Term::Tuple(vec![Term::SmallInteger(7); 64]);
        let source = SelectedHostSendSource::from_etf(
            &message,
            schedulers[SENDER_SCHED].vm_identity_domain(),
        )
        .unwrap();
        let _ = dreamvm_sched::effect_counters::take();
        if after_lookup {
            dreamvm_sched::effect_counters::pause_next_native_send_after_lookup();
        } else {
            dreamvm_sched::effect_counters::pause_next_native_send_before_lookup();
        }
        schedulers[SENDER_SCHED]
            .host_op_sender()
            .send_selected_host_source(sender.clone(), SendDest::LocalPid(receiver.clone()), source)
            .unwrap_or_else(|_| panic!("the live host admits the selected source"));
        let mut paused = false;
        for _ in 0..128 {
            let _ = schedulers[SENDER_SCHED].run_one();
            if dreamvm_sched::effect_counters::take().native_lookup_pauses == 1 {
                paused = true;
                break;
            }
        }
        assert!(
            paused,
            "the actual selected send reaches its lookup boundary"
        );
        schedulers[RECEIVER_SCHED]
            .terminate_process(&receiver, dreamvm_process::ExitReason::Normal);
        drain(&mut schedulers[RECEIVER_SCHED]);
        assert!(!schedulers[RECEIVER_SCHED].test_contains_resident(&receiver));
        let _ = dreamvm_sched::effect_counters::take();
        drain(&mut schedulers[SENDER_SCHED]);
        let receipt = dreamvm_sched::effect_counters::take();
        assert_eq!(receipt.native_copy_receipts, 1);
        assert_eq!(receipt.native_copy_reductions, u64::from(after_lookup));
        let after = next_serial(&mut schedulers[SENDER_SCHED]);
        assert_eq!(after.1, before.1 + i64::from(after_lookup));
    }
}

#[test]
fn native_send_reset_before_lookup_discards_compound_token_label() {
    let (mut schedulers, sender, receiver) =
        pinned_pair_with("traced_compound_wait", "token_receiver");
    let alias = schedulers[SENDER_SCHED]
        .vm_identity_domain()
        .mint_ref([127, 0, 0])
        .unwrap();
    schedulers[SENDER_SCHED].test_with_resident_ops(|residents| {
        assert!(residents.insert_alias(alias.clone(), receiver.clone()));
    });
    let source = SelectedHostSendSource::from_etf(
        &Term::SmallInteger(42),
        schedulers[SENDER_SCHED].vm_identity_domain(),
    )
    .unwrap();
    let _ = dreamvm_sched::effect_counters::take();
    dreamvm_sched::effect_counters::pause_next_native_send_before_lookup();
    schedulers[SENDER_SCHED]
        .host_op_sender()
        .send_selected_host_source(
            sender.clone(),
            SendDest::LocalAliasRef { alias_ref: alias },
            source,
        )
        .unwrap_or_else(|_| panic!("the native host admits the selected alias send"));
    let mut paused = false;
    for _ in 0..128 {
        let _ = schedulers[SENDER_SCHED].run_one();
        if dreamvm_sched::effect_counters::take().native_lookup_pauses == 1 {
            paused = true;
            break;
        }
    }
    assert!(
        paused,
        "the original native send reaches its lookup boundary"
    );

    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("seq_trace_events"))
        .unwrap();
    let module = lower(
        &repr,
        schedulers[RECEIVER_SCHED]
            .arc_environment()
            .bifs
            .bif_table
            .as_ref(),
    )
    .unwrap();
    let module = schedulers[RECEIVER_SCHED]
        .activate_portable_module(Arc::new(module))
        .unwrap();
    let function = schedulers[RECEIVER_SCHED]
        .atom_table()
        .intern("run_serial_state")
        .unwrap();
    let resetter = schedulers[RECEIVER_SCHED].spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let mut reset = false;
    for _ in 0..256 {
        if let RunResult::Exception(pid, error) = schedulers[RECEIVER_SCHED].run_one()
            && pid == resetter
        {
            panic!("the real reset fixture raised: {error:?}");
        }
        if schedulers[SENDER_SCHED]
            .test_with_resident(&sender, |process| !process.has_selected_seq_trace_token())
            == Some(true)
        {
            reset = true;
            break;
        }
    }
    assert!(
        reset,
        "the real BEAM system_flag reset invalidates the captured token"
    );
    let _ = dreamvm_sched::effect_counters::take();
    let mut receipts = 0;
    let mut reductions = 0;
    let mut receiver_result = None;
    // The reset is a VM-wide barrier. Both scheduler owners must continue
    // until the resetter and the retained sender can acknowledge it.
    for _ in 0..512 {
        let _ = schedulers[SENDER_SCHED].run_one();
        match schedulers[RECEIVER_SCHED].run_one() {
            RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, value)
                if pid == receiver =>
            {
                receiver_result = Some(dreamvm_etf::owned_to_etf(value).unwrap());
            }
            RunResult::Exception(pid, error) if pid == receiver || pid == resetter => {
                panic!("the reset or receiving process raised: {error:?}");
            }
            _ => {}
        }
        let receipt = dreamvm_sched::effect_counters::take();
        receipts += receipt.native_copy_receipts;
        reductions += receipt.native_copy_reductions;
        if receipts == 1 && receiver_result.is_some() {
            break;
        }
    }
    assert_eq!(receipts, 1, "the original send settles exactly once");
    assert_eq!(reductions, 0);
    assert_eq!(receiver_result, Some(Term::Nil));
}

#[test]
fn host_exit_reaches_a_sibling_owned_process() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    let (ack, rx) = ProcessEffectAck::channel();

    queue_exit(
        &mut schedulers[SENDER_SCHED],
        sender,
        receiver.clone(),
        &Term::Atom(Atom::known("boom")),
        Some(ack),
    );
    assert!(matches!(
        exit_ack(&mut schedulers, rx),
        Ok(dreamvm_node_substrate::ProcessEffectOutcome::ExitAccepted { fatal_self: false })
    ));

    drain(&mut schedulers[RECEIVER_SCHED]);
    assert!(
        !schedulers[RECEIVER_SCHED]
            .test_with_resident_ops(|residents| residents.is_alive(&receiver)),
        "the sibling owner must apply the fatal direct exit"
    );
}

#[test]
fn host_exit_to_remote_pid_queues_exit2() {
    let mut scheduler = Scheduler::new(AtomTable::default(), selected_bif_table())
        .expect("qualified test VM clock");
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
    let reason = Term::Tuple(vec![
        Term::Atom(Atom::known("shutdown")),
        Term::SmallInteger(7),
    ]);
    let (ack, rx) = ProcessEffectAck::channel();

    queue_exit(
        &mut scheduler,
        sender.clone(),
        remote.clone(),
        &reason,
        Some(ack),
    );
    assert!(matches!(
        exit_ack(std::slice::from_mut(&mut scheduler), rx),
        Ok(dreamvm_node_substrate::ProcessEffectOutcome::ExitAccepted { fatal_self: false })
    ));

    let pending = scheduler.dist_outbox().take_exits();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].from, sender);
    assert_eq!(pending[0].to, dreamvm_process::DistExitTarget::Pid(remote));
    assert_eq!(
        dreamvm_etf::owned_to_etf(pending[0].reason.clone()).unwrap(),
        reason
    );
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

    queue_send(
        &mut schedulers[SENDER_SCHED],
        sender,
        SendDest::LocalName(name),
        &Term::SmallInteger(84),
    );

    assert_eq!(
        delivered_messages(&mut schedulers[RECEIVER_SCHED], &receiver),
        vec![Term::SmallInteger(84)]
    );
}

#[test]
fn host_alias_send_reaches_a_sibling_owned_process() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    let alias = schedulers[SENDER_SCHED]
        .vm_identity_domain()
        .mint_ref([126, 0, 0])
        .expect("mint exact VM process alias identity");
    schedulers[SENDER_SCHED].test_with_resident_ops(|residents| {
        assert!(residents.insert_alias(alias.clone(), receiver.clone()));
    });

    queue_send(
        &mut schedulers[SENDER_SCHED],
        sender,
        SendDest::LocalAliasRef { alias_ref: alias },
        &Term::SmallInteger(126),
    );

    schedulers[RECEIVER_SCHED].test_drain_scheduler_inbox();
    assert!(
        schedulers[RECEIVER_SCHED]
            .test_with_resident(&receiver, |process| { process.pending_signal_len() > 0 })
            .unwrap(),
        "the alias remains an ordered staged signal before owner consumption"
    );
    assert_eq!(
        delivered_messages(&mut schedulers[RECEIVER_SCHED], &receiver),
        vec![Term::SmallInteger(126)]
    );
}

fn token_receive_result(scheduler: &mut Scheduler, receiver: &DreamPid) -> Term {
    for _ in 0..64 {
        match scheduler.run_one() {
            RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, value)
                if &pid == receiver =>
            {
                return dreamvm_etf::owned_to_etf(value).unwrap();
            }
            RunResult::Exception(pid, error) if &pid == receiver => {
                panic!("token receiver raised: {error:?}")
            }
            _ => {}
        }
    }
    panic!("token receiver did not finish within the original drain bound");
}

#[test]
fn tokenless_host_send_marks_the_sibling_message_with_a_nil_token() {
    let (mut schedulers, sender, receiver) = pinned_pair_with("watched", "token_receiver");
    queue_send(
        &mut schedulers[SENDER_SCHED],
        sender,
        SendDest::LocalPid(receiver.clone()),
        &Term::SmallInteger(1),
    );
    // OTP erl_bif_trace.c seq_trace_info returns [] for label without a token.
    assert_eq!(
        token_receive_result(&mut schedulers[RECEIVER_SCHED], &receiver),
        Term::Nil
    );
}

#[test]
fn traced_host_send_installs_the_senders_token_on_a_sibling_receiver() {
    let (mut schedulers, sender, receiver) = pinned_pair_with("traced_wait", "token_receiver");
    assert!(
        schedulers[SENDER_SCHED]
            .test_with_resident(&sender, |process| process.has_selected_seq_trace_token())
            .unwrap()
    );
    queue_send(
        &mut schedulers[SENDER_SCHED],
        sender,
        SendDest::LocalPid(receiver.clone()),
        &Term::SmallInteger(2),
    );
    let result = token_receive_result(&mut schedulers[RECEIVER_SCHED], &receiver);
    assert!(
        matches!(result, Term::Tuple(ref fields) if fields.len() == 2
        && fields[0] == Term::Atom(Atom::known("label"))
        && matches!(fields[1], Term::SmallInteger(88) | Term::Integer(88)))
    );
}

#[test]
fn native_label_detach_restarts_after_child_work_refusal() {
    let (mut schedulers, sender, receiver) =
        pinned_pair_with("traced_dynamic_wait", "token_receiver");
    dreamvm_term::storage_access_observation::refuse_next_detach_child_work_allocation();
    queue_send(
        &mut schedulers[SENDER_SCHED],
        sender.clone(),
        SendDest::LocalPid(receiver.clone()),
        &Term::SmallInteger(2),
    );
    assert!(
        dreamvm_term::storage_access_observation::take_detach_child_work_refusal(),
        "the real label traversal reaches the injected allocation failure"
    );
    assert_eq!(
        token_receive_result(&mut schedulers[RECEIVER_SCHED], &receiver),
        Term::Tuple(vec![
            Term::Atom(Atom::known("label")),
            Term::Tuple(vec![
                Term::Atom(Atom::known("compound")),
                Term::List {
                    elements: vec![
                        Term::SmallInteger(7),
                        Term::SmallInteger(8),
                        Term::Pid(sender.to_erly())
                    ],
                    tail: Box::new(Term::Nil)
                },
            ])
        ]),
    );
}

#[test]
fn link_to_an_already_closed_sibling_reports_no_process_without_a_stale_half() {
    let (mut schedulers, sender, receiver) = pinned_pair();
    schedulers[RECEIVER_SCHED].terminate_process(&receiver, dreamvm_process::ExitReason::Normal);
    drain(&mut schedulers[RECEIVER_SCHED]);
    assert!(
        !schedulers[RECEIVER_SCHED].test_contains_resident(&receiver),
        "the target close completes before link preparation"
    );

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

    assert!(matches!(
        rx.blocking_recv().expect("link acknowledgement"),
        Err(ProcessEffectError::NoProcess)
    ));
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

    schedulers[RECEIVER_SCHED]
        .host_op_sender()
        .send_selected_native_exit_source(
            receiver,
            SelectedNativeExitSource::from_typed(Atom::known("boom")),
        )
        .unwrap_or_else(|_| panic!("admit target's exact terminal source"));
    drain(&mut schedulers[RECEIVER_SCHED]);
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
    assert!(matches!(
        rx.blocking_recv().expect("link prepare acknowledgement"),
        Ok(dreamvm_node_substrate::ProcessEffectOutcome::LinkPrepared { commit: true })
    ));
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
    drain(&mut schedulers[RECEIVER_SCHED]);
    assert!(
        !schedulers[RECEIVER_SCHED].test_contains_resident(&receiver),
        "the post-prepare target close completes before link commit"
    );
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
    let mut scheduler = Scheduler::new(AtomTable::default(), selected_bif_table())
        .expect("qualified test VM clock");
    let source = spawn_parked(&mut scheduler, "ordered_link_source");
    let target = spawn_parked(&mut scheduler, "ordered_link_target");
    let watcher = spawn_parked(&mut scheduler, "ordered_link_watcher");
    let reference = scheduler
        .vm_identity_domain()
        .mint_ref([97, 0, 0])
        .expect("mint exact local monitor identity");
    let (monitor_ack, mut monitor_reply) = ProcessEffectAck::channel();
    queue_and_drain(
        &mut scheduler,
        HostOp::Monitor {
            from: watcher.clone(),
            target: dreamvm_node_substrate::HostMonitorTarget::Pid(source.clone()),
            ref_: reference.clone(),
            deferred: false,
            ack: Some(monitor_ack),
        },
    );
    drain(&mut scheduler);
    assert!(matches!(
        monitor_reply.try_recv(),
        Ok(Ok(dreamvm_node_substrate::ProcessEffectOutcome::Done))
    ));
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
    assert!(matches!(
        rx.blocking_recv().expect("link prepare acknowledgement"),
        Ok(dreamvm_node_substrate::ProcessEffectOutcome::LinkPrepared { commit: true })
    ));

    // The host-op drain applies both operations before it runs either process.
    // The target record therefore still exists when CommitLink observes the
    // older fatal signal queued by Exit.
    let ingress = scheduler.host_op_sender();
    ingress
        .send_selected_exit_source(
            source.clone(),
            target.clone(),
            SelectedHostSendSource::from_typed(Atom::known("boom")),
            None,
        )
        .expect("scheduler holds the host-operation receiver");
    ingress
        .send(HostOp::CommitLink {
            from: source.clone(),
            to: target.clone(),
        })
        .expect("scheduler holds the host-operation receiver");
    // Owner service can finish the exit without a bytecode-slot Exited result.
    // The watcher observes the same public terminal reason through DOWN.
    drain(&mut scheduler);
    assert!(
        !scheduler.test_contains_resident(&source),
        "linked source is physically retired"
    );
    assert!(
        !scheduler.test_contains_resident(&target),
        "older fatal target is physically retired"
    );
    let messages = delivered_messages(&mut scheduler, &watcher);
    let expected = Term::Tuple(vec![
        Term::Atom(Atom::known("DOWN")),
        Term::Reference(reference.to_erly()),
        Term::Atom(Atom::known("process")),
        Term::Pid(source.to_erly()),
        Term::Atom(Atom::known("noproc")),
    ]);
    assert_eq!(
        messages,
        vec![expected],
        "the exact linked noproc is delivered once"
    );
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
    assert!(matches!(
        rx.blocking_recv().expect("link prepare acknowledgement"),
        Ok(dreamvm_node_substrate::ProcessEffectOutcome::LinkPrepared { commit: false })
    ));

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
    let mut scheduler = Scheduler::new(AtomTable::default(), selected_bif_table())
        .expect("qualified test VM clock");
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
    assert!(matches!(
        rx.blocking_recv().expect("remote link validation"),
        Ok(dreamvm_node_substrate::ProcessEffectOutcome::LinkPrepared { commit: true })
    ));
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
        .send_selected_native_exit_source(
            sender,
            SelectedNativeExitSource::from_typed(Atom::known("boom")),
        )
        .unwrap_or_else(|_| panic!("source scheduler remains alive"));
    ingress
        .send(HostOp::QuiescenceFence { ack: fence.clone() })
        .unwrap_or_else(|_| panic!("source scheduler remains alive"));

    drain(&mut schedulers[SENDER_SCHED]);
    assert!(
        !fence.is_acknowledged(),
        "the marker must not complete while the sibling still holds the linked exit"
    );

    drain(&mut schedulers[RECEIVER_SCHED]);
    complete_fence(&mut schedulers, &fence);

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
        .send_selected_native_exit_source(
            sender,
            SelectedNativeExitSource::from_typed(Atom::known("aggregate_boom")),
        )
        .unwrap_or_else(|_| panic!("source scheduler remains alive"));
    ingress
        .send(HostOp::QuiescenceFence { ack: fence.clone() })
        .unwrap_or_else(|_| panic!("source scheduler remains alive"));

    drain(&mut schedulers[SENDER_SCHED]);
    assert!(
        !fence.is_acknowledged(),
        "the fence cannot publish while the delayed sibling still holds the routed exit"
    );
    drain(&mut schedulers[RECEIVER_SCHED]);
    complete_fence(&mut schedulers, &fence);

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
    let mut scheduler = Scheduler::new(AtomTable::default(), selected_bif_table())
        .expect("qualified test VM clock");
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
        .send_selected_native_exit_source(
            first,
            SelectedNativeExitSource::from_typed(Atom::known("local_boom")),
        )
        .unwrap_or_else(|_| panic!("scheduler remains alive"));
    ingress
        .send(HostOp::QuiescenceFence { ack: fence.clone() })
        .unwrap_or_else(|_| panic!("scheduler remains alive"));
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
        .unwrap_or_else(|_| panic!("source scheduler remains alive"));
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
        .send_selected_native_exit_source(
            first,
            SelectedNativeExitSource::from_typed(Atom::known("chain_boom")),
        )
        .unwrap_or_else(|_| panic!("source scheduler remains alive"));
    ingress
        .send(HostOp::QuiescenceFence { ack: fence.clone() })
        .unwrap_or_else(|_| panic!("source scheduler remains alive"));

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
    complete_fence(&mut schedulers, &fence);

    let (reply, reply_rx) = mpsc::channel();
    schedulers[SENDER_SCHED]
        .substrate_query_sender()
        .send(SubstrateQuery::IsProcessAlive { pid: third, reply })
        .expect("query ingress remains alive");
    let _ = schedulers[SENDER_SCHED].run_one();
    let _ = schedulers[THIRD_SCHED].run_one();
    assert!(!reply_rx.recv().expect("third scheduler answers the query"));
}
