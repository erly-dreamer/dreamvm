//! A process parked on a BARE `receive` (no `after`) wakes when a sibling
//! scheduler sends it a message (multi-scheduler R2/R6 wakeup machinery).
//!
//! # What this pins
//!
//! The cross-scheduler delivery + wakeup path for a plain message to a
//! bare-`receive`-parked target owned by another scheduler:
//!
//! 1. **Sender side (the "poke").** A selected callback send or default
//!    `!` / `erlang:send` to a sibling-owned pid resolves the target's home and
//!    publishes through the profile's process-delivery authority. The selected
//!    path posts one exact [`dreamvm_process::ArrivalWakeNotice`]; the default
//!    path posts its legacy cross-scheduler send record. Both poke the
//!    destination's scheduler-inbox notification.
//! 2. **Receiver side (the "park-honor").** The owning scheduler drains the
//!    inbox at its slot boundary (`drain_scheduler_inbox`), delivers the message
//!    into the parked target's mailbox, pushes it onto `pending_wakeups`, and the
//!    slot's second `drain_table_signal_wakeups` flips it `Waiting -> Runnable`
//!    and re-enqueues it -- so the target runs and consumes the message.
//!
//! # Why this is a regression guard, not a bug fix
//!
//! This machinery is already correct. A 2026-06-28 investigation of the
//! contended-`mnesia`-transaction wedge under `>=2` schedulers
//! (`dreamvm-cli/tests/dream_mnesia_concurrency_diff.rs`,
//! `dream_mnesia_contended_txn_multi_scheduler_matches_otp`) confirmed the wedge
//! is not a cross-scheduler wakeup loss. A process parked on a bare `receive`
//! is woken by a sibling send and re-dispatched on its fixed admission scheduler.
//! This test pins that path directly so a later delivery change cannot silently
//! strand a message behind a parked resident.
//!
//! # Why it is deterministic
//!
//! Two real `Scheduler`s over one shared `Environment`, built by
//! `SchedulerSet::build_with_home_of` with an explicit placement
//! resolver pinning P to scheduler 0 and Q to scheduler 1. Every step is an
//! explicit `run_one`, with no thread races. A second test below moves the
//! owner into the real multithreaded runtime park and routes an actual sibling
//! message while it sleeps. Together they pin both delivery and event wakeup.

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
use std::any::{Any, TypeId};
use std::collections::HashMap;
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
use dreamvm_bif_traits::NifCallTermDocument;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::BifVisibility;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage, Register,
};
use dreamvm_process::{ExitReason, ProcessStatus, SpawnOpts};
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
use dreamvm_sched::ProcessKernel;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid as DreamPid, VmIdentityDomain};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    BifResolver, NativeResourceAllocationLease, NativeResourceAllocationManifest,
    NativeResourceBinaryLease, OwnedTerm, Ref,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

const SCHED_P: usize = 0;
const SCHED_Q: usize = 1;

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
struct ArrivalRetirementAllocation {
    bytes: Vec<u8>,
    reference: Ref,
    drops: Arc<AtomicUsize>,
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
impl NativeResourceAllocationManifest for ArrivalRetirementAllocation {
    fn reference(&self) -> &Ref {
        &self.reference
    }

    fn value_type_id(&self) -> TypeId {
        TypeId::of::<Self>()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
impl Drop for ArrivalRetirementAllocation {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn retirement_document(drops: Arc<AtomicUsize>, serial: u32) -> Arc<NifCallTermDocument> {
    let reference = Ref::external(
        erly_symbols::Ref::new(
            erly_symbols::Atom::known("nonode@nohost"),
            0,
            &[serial, 0, 0],
        )
        .expect("test native resource reference"),
    );
    let allocation =
        NativeResourceAllocationLease::from_manifest(Arc::new(ArrivalRetirementAllocation {
            bytes: vec![u8::try_from(serial).unwrap_or(0); 8],
            reference,
            drops,
        }));
    Arc::new(NifCallTermDocument::NativeResourceBinary(
        NativeResourceBinaryLease::from_selector(allocation, |manifest| {
            &manifest
                .as_any()
                .downcast_ref::<ArrivalRetirementAllocation>()
                .expect("test native resource allocation")
                .bytes
        }),
    ))
}

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> (u32, u32) {
    pid.local_parts(domain)
        .expect("placement only tracks pids owned by this VM")
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn fixture_bif_table() -> BifTable {
    BifTable::new()
}

#[cfg(feature = "term-heap-kernel-migration")]
fn fixture_bif_table() -> BifTable {
    fn unexpected_fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> dreamvm_bif_traits::NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|&(module, function, arity)| {
            let module = Atom::from_utf8(module.as_bytes()).expect("canonical module atom");
            let function = Atom::from_utf8(function.as_bytes()).expect("canonical function atom");
            table.resolve_bif(&module, &function, arity).is_none()
        })
        .map(|(module, function, arity)| BifRegistration {
            module,
            function,
            arity,
            cost_model: BifCostModel::Constant(1),
            func: unexpected_fixture_bif,
            cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        })
        .collect::<Vec<_>>();
    table.extend_entries(missing);
    table
}

/// A module that receives exactly one message and RETURNS it, so the scheduler's
/// `Exited(_, Normal, value)` carries the message the process actually consumed.
///
/// ```text
/// Label(1)
///   LoopRec { fail: Label(2), dst: X(0) }   <- peek; X(0) <- matched message
///   RemoveMessage                            <- consume it
///   Return                                   <- return X(0) (the message)
/// Label(2)
///   Wait { start: Label(1) }                 <- park on a BARE receive if empty
/// ```
fn receive_return_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, AtomIndex) {
    let module_atom: Atom = format!("xs_wake_recv_{suffix}")
        .parse()
        .expect("module atom");
    let function_atom: Atom = "run".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let func = atoms.intern("run").expect("intern function name");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }
    let module = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func)
}

/// Spawn a `receive_return` process on `sched` and drive until it parks on its
/// bare `receive` (run queue drained, process `Waiting`, mailbox empty).
fn spawn_parked_receiver(sched: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, func) = receive_return_module(sched.atom_table(), suffix);
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact receive owner");
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if let RunResult::Drained = sched.run_one() {
            break;
        }
    }
    pid
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom_idx(s: &str) -> AtomIndex {
    AtomIndex::pack(Atom::from_utf8(s.as_bytes()).expect("ascii atom"), 0, 0)
}

/// Drive `sched` until `pid` exits, returning its normal-exit value. Bounded so a
/// regression (the target never wakes) fails as a panic rather than hanging.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn run_until_exit_value(sched: &mut Scheduler, pid: &DreamPid) -> Term {
    for _ in 0..64 {
        match sched.run_one() {
            RunResult::Exited(p, _reason, value) if &p == pid => return value,
            RunResult::Drained => {
                // Idle with the target still alive => it never woke. Keep a few
                // more trips in case a drain is pending, but the bound below
                // catches a genuine wakeup loss.
            }
            _ => {}
        }
    }
    panic!(
        "target {pid:?} never exited: a cross-scheduler send to a bare-receive \
         process did not wake it (wakeup machinery regressed)"
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
fn run_until_exit_value(sched: &mut Scheduler, pid: &DreamPid) -> OwnedTerm {
    for _ in 0..64 {
        match sched.run_one() {
            RunResult::Exited(p, _reason, value) if &p == pid => return value,
            RunResult::Drained => {}
            _ => {}
        }
    }
    panic!(
        "target {pid:?} never exited: a cross-scheduler send to a bare-receive \
         process did not wake it (wakeup machinery regressed)"
    );
}

/// P parked on a bare `receive` on scheduler 0 wakes and consumes a message sent
/// by Q from scheduler 1.
#[test]
#[cfg(any(
    not(feature = "term-heap-kernel-migration"),
    feature = "test-observability"
))]
fn bare_receive_process_wakes_on_cross_scheduler_send() {
    const N: usize = 2;
    let placement: Arc<Mutex<HashMap<(u32, u32), usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);

    let primary = Scheduler::new(AtomTable::default(), fixture_bif_table());
    let resolver_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        N,
        Arc::new(move |pid: &DreamPid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &resolver_domain))
                .unwrap_or(&0)
        }),
    );
    let mut scheds = set.into_schedulers();

    // P: the bare-receive target on scheduler 0. Q: the sender on scheduler 1.
    let p = spawn_parked_receiver(&mut scheds[SCHED_P], "p");
    let p_erly = p.clone();
    placement.lock().unwrap().insert(
        local_pid_key(&p_erly, scheds[SCHED_P].vm_identity_domain()),
        SCHED_P,
    );
    let q = spawn_parked_receiver(&mut scheds[SCHED_Q], "q");
    let q_erly = q;
    placement.lock().unwrap().insert(
        local_pid_key(&q_erly, scheds[SCHED_Q].vm_identity_domain()),
        SCHED_Q,
    );

    // Each process lives on its own scheduler only.
    assert!(scheds[SCHED_P].test_contains_resident(&p_erly));
    assert!(!scheds[SCHED_P].test_contains_resident(&q_erly));
    assert!(scheds[SCHED_Q].test_contains_resident(&q_erly));
    assert!(!scheds[SCHED_Q].test_contains_resident(&p_erly));

    // Pre-send: P is parked on its bare receive with an empty mailbox.
    scheds[SCHED_P]
        .test_with_resident(&p_erly, |p_proc| {
            assert_eq!(
                p_proc.status,
                ProcessStatus::Waiting,
                "P must be parked on its bare receive before the send"
            );
            assert!(
                p_proc.inbox.message_is_empty(),
                "P's mailbox must be empty before the send"
            );
        })
        .expect("P on sched 0");

    assert!(
        scheds[SCHED_P].cross_sched_inbox_is_empty(),
        "the owner starts with no pending arrival notice"
    );

    // Q (scheduler 1) sends P (scheduler 0) one plain atom. The default build
    // retains its raw-Term compatibility seam. The selected build enters the
    // production NIF callback delivery route, which owns a detached document
    // until P's ArrivalIngress and exact resident Action install it.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let routed = {
        let payload = Term::atom_indexed(atom_idx("cross_sched_wake"));
        scheds[SCHED_Q]
            .test_with_resident_ops(|residents| {
                residents.deliver_send(&q_erly, &Term::pid(p_erly.clone()), &payload, true)
            })
            .expect("deliver_send resolves the target")
            .is_some_and(|resolved| resolved == p_erly)
    };
    #[cfg(feature = "term-heap-kernel-migration")]
    let routed = ProcessKernel::test_selected_nif_callback_send(
        &mut scheds[SCHED_Q],
        &p_erly,
        Arc::new(NifCallTermDocument::Atom(Atom::known("cross_sched_wake"))),
    );
    assert!(
        routed,
        "the send must resolve to P through its exact sibling ingress"
    );
    assert!(
        !scheds[SCHED_P].cross_sched_inbox_is_empty(),
        "one accepted selected arrival retains its owner notice before drain"
    );

    // The message went through the cross-scheduler inbox: scheduler 0 has not run,
    // so P is still parked with an empty mailbox (no bare local-table delivery).
    scheds[SCHED_P]
        .test_with_resident(&p_erly, |p_proc| {
            assert_eq!(
                p_proc.status,
                ProcessStatus::Waiting,
                "the cross-scheduler send must not deliver into P's Store directly; \
             P stays parked until its owning scheduler drains the inbox"
            );
            assert!(
                p_proc.inbox.message_is_empty(),
                "the message must sit in scheduler 0's cross-scheduler inbox, not yet \
             in P's mailbox, until scheduler 0 runs"
            );
        })
        .expect("P on sched 0");

    // Under selected, force the first Action installation to remain pending for
    // one exact owner turn. This exposes notice consumption, claim-backed
    // Action retention, and the fact that P's mailbox is still untouched.
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        ProcessKernel::test_force_next_selected_resident_action_install_retry();
        let first = scheds[SCHED_P].run_one();
        assert!(
            matches!(first, RunResult::ResidentActionWait(ref waiting) if waiting == &p_erly),
            "the first owner turn must retain the exact arrival Action: {first:?}"
        );
        assert!(scheds[SCHED_P].cross_sched_inbox_is_empty());
        scheds[SCHED_P]
            .test_with_resident(&p_erly, |process| {
                assert!(process.has_staged_arrival());
                assert_eq!(process.inbox.message_len(), 0);
            })
            .expect("P retains the exact arrival claim");
        let summary = scheds[SCHED_P]
            .test_with_resident_ops(|residents| residents.process_summary(&p_erly))
            .expect("the exact claimed resident has a process summary");
        assert_eq!(summary.message_queue_len, 0);
        assert_eq!(summary.pending_message_count, 1);
        assert_eq!(summary.pending_signal_count, 0);
    }

    // Scheduler 0 drains the claim, wakes P, and P consumes the message,
    // returning it as its normal-exit value.
    let value = run_until_exit_value(&mut scheds[SCHED_P], &p);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    match value.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "cross_sched_wake",
            "P must wake and consume the exact message Q sent from the sibling \
             scheduler"
        ),
        other => panic!("P returned an unexpected value (expected the sent atom): {other:?}"),
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    assert_eq!(
        value.as_portable_atom().map(Atom::as_str),
        Some("cross_sched_wake"),
        "P must wake and consume the exact selected message"
    );
    assert!(
        scheds[SCHED_P].cross_sched_inbox_is_empty(),
        "the accepted arrival leaves no stranded notice after target exit"
    );
}

/// Selected shutdown owns both forms of accepted arrival work: a notice still
/// in the typed transport and a batch already claimed by the resident. Native
/// resource allocation drops make retirement observable without lending the
/// ingress queue or its frontier counters to the scheduler test.
#[test]
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn selected_close_and_shutdown_retire_posted_and_claimed_arrivals() {
    let placement: Arc<Mutex<HashMap<(u32, u32), usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), fixture_bif_table());
    let resolver_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        2,
        Arc::new(move |pid: &DreamPid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &resolver_domain))
                .unwrap_or(&SCHED_P)
        }),
    );
    let mut scheds = set.into_schedulers();
    let mut owner = scheds.remove(SCHED_P);
    let mut source = scheds.remove(0);
    assert!(scheds.is_empty());

    let claimed_target = owner.test_admit_resident(SpawnOpts::default());
    let posted_target = owner.test_admit_resident(SpawnOpts::default());
    for target in [&claimed_target, &posted_target] {
        placement
            .lock()
            .expect("placement poisoned")
            .insert(local_pid_key(target, owner.vm_identity_domain()), SCHED_P);
    }

    let activity_before = source
        .cross_scheduler_activity_observation()
        .expect("a two-scheduler set installs source activity")
        .source_advances()
        .to_vec();
    let claimed_drops = Arc::new(AtomicUsize::new(0));
    assert!(ProcessKernel::test_selected_nif_callback_send(
        &mut source,
        &claimed_target,
        retirement_document(Arc::clone(&claimed_drops), 41),
    ));
    let activity_after_claimed = source
        .cross_scheduler_activity_observation()
        .expect("source activity remains installed")
        .source_advances()
        .to_vec();
    assert_eq!(
        activity_after_claimed[SCHED_Q],
        activity_before[SCHED_Q] + 1,
        "the source generation advances after the first notice is durable"
    );
    assert!(!owner.cross_sched_inbox_is_empty());

    ProcessKernel::test_force_next_selected_resident_action_install_retry();
    let first = owner.run_one();
    assert!(
        matches!(first, RunResult::ResidentActionWait(ref waiting) if waiting == &claimed_target),
        "the first target retains the claimed batch and its Action: {first:?}"
    );
    assert!(owner.cross_sched_inbox_is_empty());
    owner
        .test_with_resident(&claimed_target, |process| {
            assert!(process.has_staged_arrival());
            assert_eq!(process.pending_message_len(), 1);
            assert_eq!(process.pending_signal_len(), 0);
        })
        .expect("the claimed target remains resident");
    assert_eq!(claimed_drops.load(Ordering::SeqCst), 0);

    let posted_drops = Arc::new(AtomicUsize::new(0));
    assert!(ProcessKernel::test_selected_nif_callback_send(
        &mut source,
        &posted_target,
        retirement_document(Arc::clone(&posted_drops), 42),
    ));
    let activity_after_posted = source
        .cross_scheduler_activity_observation()
        .expect("source activity remains installed")
        .source_advances()
        .to_vec();
    assert_eq!(
        activity_after_posted[SCHED_Q],
        activity_after_claimed[SCHED_Q] + 1,
        "the second source generation cannot precede its posted notice"
    );
    assert!(!owner.cross_sched_inbox_is_empty());
    assert_eq!(posted_drops.load(Ordering::SeqCst), 0);

    drop(owner);
    assert_eq!(
        claimed_drops.load(Ordering::SeqCst),
        1,
        "resident shutdown purpose-retires the claimed native source"
    );
    assert_eq!(
        posted_drops.load(Ordering::SeqCst),
        1,
        "transport shutdown drains and purpose-retires the posted native source"
    );
    assert!(source.test_resolve_resident_route(&claimed_target).is_err());
    assert!(source.test_resolve_resident_route(&posted_target).is_err());

    let late_drops = Arc::new(AtomicUsize::new(0));
    assert!(
        !ProcessKernel::test_selected_nif_callback_send(
            &mut source,
            &posted_target,
            retirement_document(Arc::clone(&late_drops), 43),
        ),
        "the closed exact cell rejects late admission"
    );
    assert_eq!(
        late_drops.load(Ordering::SeqCst),
        1,
        "late rejection returns and retires the unpublished source"
    );
    assert!(source.cross_sched_inbox_is_empty());
}

#[test]
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn selected_taskless_pending_limit_counts_owner_local_claim() {
    let set = SchedulerSet::build(Scheduler::new(AtomTable::default(), fixture_bif_table()), 1);
    let mut schedulers = set.into_schedulers();
    assert_eq!(schedulers.len(), 1);
    let mut scheduler = schedulers.remove(0);
    let target = scheduler
        .try_test_admit_resident(SpawnOpts {
            pending_work_limits: dreamvm_process::PendingWorkLimits::new().with_pending_messages(
                dreamvm_process::PendingWorkLimit::new(1).expect("valid pending-work limit"),
            ),
            ..SpawnOpts::default()
        })
        .expect("the taskless target is admitted");
    assert_eq!(
        scheduler.test_resolve_resident_route(&target),
        Err(dreamvm_process::PidMigrationError::RoutesDisabled)
    );
    let message = Arc::new(NifCallTermDocument::Atom(Atom::known(
        "owner_local_pending_limit",
    )));

    assert!(ProcessKernel::test_selected_nif_callback_send(
        &mut scheduler,
        &target,
        message,
    ));
    scheduler
        .test_with_resident(&target, |process| {
            assert_eq!(process.inbox.message_len(), 0);
            assert_eq!(process.pending_message_len(), 1);
            assert_eq!(process.pending_signal_len(), 0);
            assert!(process.has_staged_arrival());
        })
        .expect("the target retains its owner-local claim before Action fold");

    assert_eq!(
        scheduler.test_taskless_pending_limit_reached(
            &target,
            dreamvm_process::PendingWorkKind::PendingMessages,
        ),
        Some(
            dreamvm_process::PendingWorkLimit::new(1)
                .expect("the taskless cap remains a valid positive limit"),
        ),
        "the production taskless cap consumer counts the claimed arrival"
    );
    scheduler
        .test_with_resident(&target, |process| {
            assert_eq!(process.inbox.message_len(), 0);
            assert_eq!(process.pending_message_len(), 1);
            assert!(process.has_staged_arrival());
        })
        .expect("the cap observation does not fold or retire the claim");
}

/// An actual sibling route must interrupt the owning scheduler's idle park.
///
/// The launcher boot process currently owns every BEAM child it admits, so a
/// command-line timing probe cannot manufacture this split under fixed
/// residency. This owner-aware test gives scheduler 0 the parked victim and
/// scheduler 1 the sender, then parks scheduler 0 with a deliberately large
/// cap. The real routed send must poke `sched_inbox_notify` and return well
/// before that cap. OTP's corresponding route wakes `scheduler_wait` through
/// `smp_notify_inc_runq` and `erts_sched_finish_poke`.
#[test]
#[cfg(any(
    not(feature = "term-heap-kernel-migration"),
    feature = "test-observability"
))]
fn idle_owner_park_wakes_on_actual_sibling_route() {
    use std::time::{Duration, Instant};

    let placement: Arc<Mutex<HashMap<(u32, u32), usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), fixture_bif_table());
    let resolver_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        2,
        Arc::new(move |pid: &DreamPid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &resolver_domain))
                .unwrap_or(&0)
        }),
    );
    let mut scheds = set.into_schedulers();
    let owner = scheds.remove(SCHED_P);
    let sibling = scheds.remove(0);

    let (victim_tx, victim_rx) = std::sync::mpsc::channel();
    let (owner_go_tx, owner_go_rx) = std::sync::mpsc::channel();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let owner_placement = Arc::clone(&placement);
    let parked = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("owner runtime");
        let _runtime = runtime.enter();
        let mut owner = owner;
        let victim = spawn_parked_receiver(&mut owner, "parked_event_victim");
        let victim_key = local_pid_key(&victim, owner.vm_identity_domain());
        owner_placement.lock().unwrap().insert(victim_key, SCHED_P);
        victim_tx
            .send(victim.clone())
            .expect("coordinator receives victim pid");
        owner_go_rx.recv().expect("coordinator releases owner park");
        let started = Instant::now();
        started_tx
            .send(())
            .expect("coordinator observes park start");
        owner.park_for_io_public(2_000);
        let elapsed = started.elapsed();
        let value = run_until_exit_value(&mut owner, &victim);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let consumed_exact_message = matches!(
            value.view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "park_event_wake"
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        let consumed_exact_message = value
            .as_portable_atom()
            .is_some_and(|atom| atom.as_str() == "park_event_wake");
        assert!(!owner.test_contains_resident(&victim));
        assert_eq!(owner.migration_override().get(&victim), None);
        owner_placement.lock().unwrap().remove(&victim_key);
        drop(owner);
        (elapsed, consumed_exact_message)
    });

    let victim = victim_rx.recv().expect("owner publishes victim pid");
    let (sibling_ready_tx, sibling_ready_rx) = std::sync::mpsc::channel();
    let (send_go_tx, send_go_rx) = std::sync::mpsc::channel();
    let sibling_placement = Arc::clone(&placement);
    let routed_victim = victim.clone();
    let sender_worker = std::thread::spawn(move || {
        let mut sibling = sibling;
        let sender = spawn_parked_receiver(&mut sibling, "parked_event_sender");
        let sender_key = local_pid_key(&sender, sibling.vm_identity_domain());
        sibling_placement
            .lock()
            .unwrap()
            .insert(sender_key, SCHED_Q);
        sibling_ready_tx
            .send(())
            .expect("coordinator observes sibling readiness");
        send_go_rx
            .recv()
            .expect("coordinator releases sibling send");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let routed = sibling
            .test_with_resident_ops(|residents| {
                let payload = Term::atom_indexed(atom_idx("park_event_wake"));
                residents.deliver_send(&sender, &Term::pid(routed_victim.clone()), &payload, true)
            })
            .expect("sibling send has a valid target")
            .is_some_and(|resolved| resolved == routed_victim);
        #[cfg(feature = "term-heap-kernel-migration")]
        let routed = ProcessKernel::test_selected_nif_callback_send(
            &mut sibling,
            &routed_victim,
            Arc::new(NifCallTermDocument::Atom(Atom::known("park_event_wake"))),
        );
        sibling.terminate_process(&sender, ExitReason::Kill);
        #[cfg(feature = "term-heap-kernel-migration")]
        for _ in 0..64 {
            if !sibling.test_contains_resident(&sender) {
                break;
            }
            let _ = sibling.run_one();
        }
        assert!(!sibling.test_contains_resident(&sender));
        assert_eq!(sibling.migration_override().get(&sender), None);
        sibling_placement.lock().unwrap().remove(&sender_key);
        drop(sibling);
        routed
    });

    sibling_ready_rx
        .recv()
        .expect("sibling has parked its sender");
    owner_go_tx.send(()).expect("owner begins its idle park");
    started_rx.recv().expect("owner entered its park");
    std::thread::sleep(Duration::from_millis(20));
    send_go_tx
        .send(())
        .expect("sibling sends after owner parks");
    assert!(
        sender_worker.join().expect("sibling owner thread joins"),
        "the sibling publication must resolve the exact parked victim"
    );

    let (elapsed, consumed_exact_message) =
        parked.join().expect("owner park thread must not panic");
    assert!(
        elapsed < Duration::from_millis(1_000),
        "the routed sibling event took {elapsed:?} to wake its owner"
    );
    assert!(
        consumed_exact_message,
        "the woken owner must apply the exact routed event"
    );
    assert!(placement.lock().unwrap().is_empty());
}
