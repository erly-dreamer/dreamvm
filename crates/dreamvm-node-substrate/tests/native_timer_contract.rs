//! Scheduler-backed `NodeSubstrate` timer contract.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::lower;
use dreamvm_node_substrate::DreamSubstrateTx;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{OwnedTermVisitEvent, OwnedTermVisitor, Pid as DreamPid};
use erly_etf::Term as EtfTerm;
use erly_node_substrate::NodeSubstrate;
use erly_symbols::Atom;

const OWNER_HOME: usize = 0;
const DEST_HOME: usize = 1;

fn spawn_waiting(scheduler: &mut Scheduler) -> DreamPid {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("waiting_suspend"))
        .expect("committed receive fixture");
    let module = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower real receive fixture");
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact receive-loop owner");
    let function = scheduler.atom_table().intern("watched").unwrap();
    let pid = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: Vec::new(),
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

#[derive(Default)]
struct TimerMessageVisitor(Vec<OwnedTermVisitEvent>);
impl OwnedTermVisitor for TimerMessageVisitor {
    type Error = core::convert::Infallible;
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        self.0.push(event);
        Ok(())
    }
}

fn two_schedulers() -> (Vec<Scheduler>, DreamPid, DreamPid) {
    let placement = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    // This contract observes arming-wheel placement and explicit expiry. Freeze
    // the existing VM test clock so unrelated host correction deadlines cannot
    // be mistaken for a timer installed on the destination's wheel.
    primary.enable_virtual_clock().freeze();
    let set = SchedulerSet::build_with_home_of(
        primary,
        2,
        Arc::new(move |pid: &DreamPid| {
            *resolver_placement
                .lock()
                .expect("placement mutex poisoned")
                .get(pid)
                .unwrap_or(&OWNER_HOME)
        }),
    );
    let mut schedulers = set.into_schedulers();
    let owner = spawn_waiting(&mut schedulers[OWNER_HOME]);
    let dest = spawn_waiting(&mut schedulers[DEST_HOME]);
    {
        let mut placement = placement.lock().expect("placement mutex poisoned");
        placement.insert(owner.clone(), OWNER_HOME);
        placement.insert(dest.clone(), DEST_HOME);
    }
    (schedulers, owner, dest)
}

#[test]
fn cancellation_uses_the_arming_wheel_from_a_sibling_host_lane() {
    let (mut schedulers, owner, dest) = two_schedulers();
    let mut substrate = substrate_on_destination(&schedulers);
    let (arm_tx, arm_rx) = std::sync::mpsc::channel();
    let owner_for_arm = owner.clone();
    let arm = std::thread::spawn(move || {
        let result = substrate.start_timer(
            owner_for_arm.to_erly(),
            dest.to_erly(),
            60_000,
            EtfTerm::Atom(Atom::known("cross_scheduler")),
            true,
        );
        arm_tx
            .send((substrate, result))
            .expect("test receiver alive");
    });
    let (mut substrate, timer) = drive_until(&mut schedulers, &arm_rx);
    arm.join().expect("timer caller thread");
    let timer = timer.expect("timer arm succeeds");
    let timer_identity = schedulers[OWNER_HOME]
        .vm_identity_domain()
        .classify_ref(timer.clone(), None)
        .expect("the scheduler domain classifies its timer reference");
    assert_eq!(
        dreamvm_timer::arming_home_of_ref(&timer_identity),
        Some(OWNER_HOME)
    );

    assert!(schedulers[OWNER_HOME].test_contains_resident(&owner));
    assert!(!schedulers[DEST_HOME].test_contains_resident(&owner));

    let (cancel_tx, cancel_rx) = std::sync::mpsc::channel();
    let cancel = std::thread::spawn(move || {
        let result = substrate.cancel_timer(owner.to_erly(), &timer);
        cancel_tx.send(result).expect("test receiver alive");
    });
    let remaining = drive_until(&mut schedulers, &cancel_rx);
    cancel.join().expect("timer caller thread");
    assert!(
        remaining
            .expect("timer cancellation succeeds")
            .is_some_and(|ms| ms > 0 && ms <= 60_000)
    );
    assert!(schedulers[OWNER_HOME].time_until_next_timer().is_none());
}

fn drive_until<T>(schedulers: &mut [Scheduler], reply: &Receiver<T>) -> T {
    for _ in 0..10_000 {
        for scheduler in schedulers.iter_mut() {
            let _ = scheduler.run_one();
        }
        match reply.try_recv() {
            Ok(value) => return value,
            Err(TryRecvError::Empty) => std::thread::yield_now(),
            Err(TryRecvError::Disconnected) => panic!("timer caller stopped without a reply"),
        }
    }
    panic!("timer operation did not complete after 10,000 scheduler turns")
}

fn substrate_on_destination(schedulers: &[Scheduler]) -> DreamSubstrateTx {
    DreamSubstrateTx::new(
        schedulers[DEST_HOME].host_op_sender(),
        schedulers[DEST_HOME].arc_pid_gen(),
        schedulers[DEST_HOME].arc_atom_table(),
    )
}

#[test]
fn synchronous_timer_ack_completes_on_a_borrowed_current_thread_runtime() {
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let owner = scheduler.test_admit_resident(SpawnOpts::default());
    let dest = scheduler.test_admit_resident(SpawnOpts::default());
    let mut substrate = DreamSubstrateTx::new(
        scheduler.host_op_sender(),
        scheduler.arc_pid_gen(),
        scheduler.arc_atom_table(),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let driver_stop = Arc::clone(&stop);
    let driver = std::thread::spawn(move || {
        while !driver_stop.load(Ordering::Acquire) {
            let _ = scheduler.run_one();
            std::thread::yield_now();
        }
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    runtime.block_on(async {
        let timer = substrate
            .start_timer(
                owner.to_erly(),
                dest.to_erly(),
                60_000,
                EtfTerm::Atom(Atom::known("current_thread")),
                true,
            )
            .expect("arm through scheduler thread");
        assert!(
            substrate
                .cancel_timer(owner.to_erly(), &timer)
                .expect("cancel through scheduler thread")
                .is_some()
        );
    });
    stop.store(true, Ordering::Release);
    driver.join().expect("scheduler driver thread");
}

#[test]
fn owner_routes_wheel_access_while_distinct_destination_receives_the_fire() {
    let (mut schedulers, owner, dest) = two_schedulers();
    let mut substrate = substrate_on_destination(&schedulers);
    let wake = EtfTerm::Atom(Atom::known("wake"));

    // The transmitter enters through scheduler 1, but the owner lives on
    // scheduler 0. Arming must reach the owner's wheel, and that wheel must mint
    // the ref so later access can recover its home.
    let (call_tx, call_rx) = std::sync::mpsc::channel();
    let owner_for_arm = owner.clone();
    let dest_for_arm = dest.clone();
    let arm = std::thread::spawn(move || {
        let result = substrate.start_timer(
            owner_for_arm.to_erly(),
            dest_for_arm.to_erly(),
            60_000,
            wake,
            true,
        );
        call_tx
            .send((substrate, result))
            .expect("test receiver alive");
    });
    let (mut substrate, timer) = drive_until(&mut schedulers, &call_rx);
    let timer = timer.expect("timer arm succeeds");
    arm.join().expect("timer caller thread");

    let timer_identity = schedulers[OWNER_HOME]
        .vm_identity_domain()
        .classify_ref(timer.clone(), None)
        .expect("the scheduler domain classifies its timer reference");
    assert_eq!(
        dreamvm_timer::arming_home_of_ref(&timer_identity),
        Some(OWNER_HOME)
    );
    assert!(schedulers[OWNER_HOME].time_until_next_timer().is_some());
    assert!(schedulers[DEST_HOME].time_until_next_timer().is_none());

    let (cancel_tx, cancel_rx) = std::sync::mpsc::channel();
    let owner_for_cancel = owner.clone();
    let timer_for_cancel = timer.clone();
    let cancel = std::thread::spawn(move || {
        let result = substrate.cancel_timer(owner_for_cancel.to_erly(), &timer_for_cancel);
        cancel_tx
            .send((substrate, result))
            .expect("test receiver alive");
    });
    let (mut substrate, remaining) = drive_until(&mut schedulers, &cancel_rx);
    cancel.join().expect("timer caller thread");
    let remaining = remaining.expect("timer cancellation succeeds");
    assert!(remaining.is_some_and(|ms| ms > 0 && ms <= 60_000));
    assert!(schedulers[OWNER_HOME].time_until_next_timer().is_none());

    // Unknown references and already-fired timers both return OTP's `false`
    // shape (`None`), but an active timer above returned its actual duration.
    let unknown = substrate.local_ref();
    let (unknown_tx, unknown_rx) = std::sync::mpsc::channel();
    let owner_for_unknown = owner.clone();
    let unknown_call = std::thread::spawn(move || {
        let result = substrate.cancel_timer(owner_for_unknown.to_erly(), &unknown);
        unknown_tx
            .send((substrate, result))
            .expect("test receiver alive");
    });
    let (mut substrate, missing) = drive_until(&mut schedulers, &unknown_rx);
    unknown_call.join().expect("timer caller thread");
    assert_eq!(missing.expect("unknown cancellation succeeds"), None);

    let (fire_tx, fire_rx) = std::sync::mpsc::channel();
    let owner_for_fire = owner.clone();
    let dest_for_fire = dest.clone();
    let fire_call = std::thread::spawn(move || {
        let result = substrate.start_timer(
            owner_for_fire.to_erly(),
            dest_for_fire.to_erly(),
            60_000,
            EtfTerm::Atom(Atom::known("delivered")),
            true,
        );
        fire_tx
            .send((substrate, result))
            .expect("test receiver alive");
    });
    let (mut substrate, fired_ref) = drive_until(&mut schedulers, &fire_rx);
    fire_call.join().expect("timer caller thread");
    let fired_ref = fired_ref.expect("timer arm succeeds");
    // Expiry must use the same frozen VM coordinate as timer admission, not
    // the standalone clock of this test thread between scheduler slots.
    let virtual_now = schedulers[OWNER_HOME]
        .vm_registries()
        .virtual_clock
        .mono_ns();
    let expiry = u64::try_from(virtual_now / 1_000_000)
        .expect("the frozen VM clock is nonnegative")
        .checked_add(60_001)
        .expect("the test expiry fits the timer coordinate");
    assert_eq!(schedulers[OWNER_HOME].test_expire_timers(expiry), 1);
    for _ in 0..8 {
        let _ = schedulers[DEST_HOME].run_one();
    }
    assert!(schedulers[DEST_HOME].test_with_resident_ops(|ops| ops.reset_receive_save(&dest)));
    let mut received = None;
    for _ in 0..10_000 {
        match schedulers[DEST_HOME].test_take_mailbox_message(&dest) {
            Ok(Some(message)) => {
                received = Some(message);
                break;
            }
            Ok(None) => panic!("destination has no fired timer message"),
            Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(failure) => panic!("timer message detach failed: {failure:?}"),
        }
    }
    let mut visitor = TimerMessageVisitor::default();
    received
        .expect("timer message detach completes within 10000 steps")
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("timer message projection failed"));
    assert!(matches!(visitor.0.as_slice(), [
        OwnedTermVisitEvent::BeginTuple { arity: 3 },
        OwnedTermVisitEvent::Atom(tag),
        OwnedTermVisitEvent::Reference(reference),
        OwnedTermVisitEvent::Atom(payload),
        OwnedTermVisitEvent::End,
    ] if tag.as_str() == "timeout" && reference.to_erly() == fired_ref
        && payload.as_str() == "delivered"));

    let (spent_tx, spent_rx) = std::sync::mpsc::channel();
    let spent_call = std::thread::spawn(move || {
        let result = substrate.cancel_timer(owner.to_erly(), &fired_ref);
        spent_tx.send(result).expect("test receiver alive");
    });
    let spent = drive_until(&mut schedulers, &spent_rx);
    spent_call.join().expect("timer caller thread");
    assert_eq!(spent.expect("spent cancellation succeeds"), None);
}
