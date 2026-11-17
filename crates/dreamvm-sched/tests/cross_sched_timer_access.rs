//! Cross-scheduler `erlang:cancel_timer/1,2` + `read_timer/1,2` of a timer armed
//! on a SIBLING scheduler (#126, the cancel/read routing leg).
//!
//! # The gap this guards
//!
//! The timer wheel is per-scheduler: a timer armed by `erlang:start_timer` /
//! `send_after` lives in the wheel of whatever scheduler ran the arming process.
//! Another process on a sibling scheduler may receive the timer ref and call
//! `cancel_timer(Ref)` / `read_timer(Ref)`. The pre-#126 code consulted that
//! sibling's wheel, missed the ref, and returned `false`, so the timer still
//! fired. C BEAM finds the timer wherever it lives because the ref encodes the
//! arming scheduler. This was a semantic BEAM-compat divergence, not a data
//! race.
//!
//! Fire-time DELIVERY was already routed cross-scheduler (the sibling
//! `cross_sched_timer_delivery` harness); this guards the cancel/read ROUTING.
//!
//! # The primitive
//!
//! The wheel stamps the arming scheduler's home into every minted ref (its third
//! id word), so the BIF recovers the arming scheduler from the ref alone
//! (`dreamvm_timer::arming_home_of_ref`) and routes a
//! `CrossSchedSignal::SelectedTimerAccess` to that home through the by-home control
//! router. The owner consults its wheel under `&mut` using the same
//! `TimerWheel::cancel` / `read` operations as the local path and replies via the
//! selected timer completion leg. This is
//! OTP's `esdp->no`-in-the-ref discipline (`erl_hl_timer.c` `access_bif_timer`).
//!
//! # Determinism
//!
//! Two real `Scheduler`s over one shared `Environment`, with the caller A fixed
//! on scheduler 0 and the timer armed by real BEAM code on scheduler 1's wheel
//! (encoding arming-home 1 into the ref). A calls `cancel_timer` / `read_timer`;
//! driving both schedulers a bounded number of slots settles the
//! request -> consult-wheel -> ack -> resume round-trip. No thread races.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::lower;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::Pid as DreamPid;

type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Ref as DreamRef};
use erly_etf::Term as EtfTerm;

const SCHED_A: usize = 0; // the caller's fixed admission home
const SCHED_B: usize = 1; // the arming scheduler (its wheel holds the timer)

const FIXTURE: &str = "selected_inbox_timer_authority";

fn spawn_entry(scheduler: &mut Scheduler, function: &str, args: Vec<OwnedTerm>) -> DreamPid {
    let name = scheduler.atom_table().intern(FIXTURE).unwrap();
    let module = if let Some(module) = scheduler.acquire_current_dispatch_module(&name) {
        module
    } else {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
            .expect("parse real timer fixture");
        let environment = scheduler.arc_environment();
        let module =
            lower(&repr, environment.bifs.bif_table.as_ref()).expect("lower real timer fixture");
        scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate real timer fixture")
    };
    let function = scheduler.atom_table().intern(function).expect("entry atom");
    scheduler.spawn_activated_module(module, EntryPoint { function, args }, SpawnOpts::default())
}

fn run_entry(
    scheds: &mut [Scheduler],
    home: usize,
    function: &str,
    args: Vec<OwnedTerm>,
) -> OwnedTerm {
    let pid = spawn_entry(&mut scheds[home], function, args);
    for _ in 0..400 {
        if let RunResult::Exited(exited, reason, value) = scheds[home].run_one()
            && exited == pid
        {
            assert!(
                matches!(reason, dreamvm_sched::SchedulerExitReason::Normal),
                "unexpected exit: {reason:?}"
            );
            return value;
        }
        let _ = scheds[1 - home].run_one();
    }
    panic!("real timer fixture {function} did not finish within 400 slots");
}

#[derive(Default)]
struct ReferenceVisitor(Option<DreamRef>);
impl OwnedTermVisitor for ReferenceVisitor {
    type Error = &'static str;
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::Reference(reference) if self.0.is_none() => {
                self.0 = Some(reference)
            }
            _ => return Err("expected one reference"),
        }
        Ok(())
    }
}
fn reference(value: &OwnedTerm) -> DreamRef {
    let mut visitor = ReferenceVisitor::default();
    value
        .clone()
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("timer returns an exact reference"));
    visitor.0.expect("reference event")
}
fn remaining_ms(value: OwnedTerm, delay: u64) {
    let value = dreamvm_etf::owned_to_etf(value).expect("export timer answer");
    match value {
        EtfTerm::SmallInteger(ms) => assert!(ms > 0 && u64::from(ms) <= delay),
        EtfTerm::Integer(ms) => assert!(ms > 0 && ms as u64 <= delay),
        other => panic!("timer must return positive remaining milliseconds, got {other:?}"),
    }
}

fn two_scheds() -> (Vec<Scheduler>, Arc<Mutex<HashMap<LocalPidKey, usize>>>) {
    const N: usize = 2;
    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let primary = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    let identity_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        N,
        Arc::new(move |pid: &dreamvm_term::Pid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &identity_domain))
                .unwrap_or(&0)
        }),
    );
    (set.into_schedulers(), placement)
}

/// Arm through the ordinary BEAM producer on the selected wheel home.
fn arm_on(scheds: &mut [Scheduler], home: usize, delay_ms: u64) -> OwnedTerm {
    run_entry(
        scheds,
        home,
        "arm",
        vec![OwnedTerm::portable_small(delay_ms as i64).unwrap()],
    )
}
fn run_access(scheds: &mut [Scheduler], op: &str, timer: &OwnedTerm) -> OwnedTerm {
    run_entry(scheds, SCHED_A, op, vec![timer.clone()])
}

/// `read_timer/1` on a sibling-armed timer returns the remaining ms (NOT `false`),
/// and the timer stays live in the sibling's wheel (read is non-destructive).
#[test]
fn read_timer_finds_sibling_armed_timer() {
    let (mut scheds, _placement) = two_scheds();
    let delay = 60_000;
    let timer = arm_on(&mut scheds, SCHED_B, delay);
    let timer_ref = reference(&timer);

    // Sanity: the ref carries arming-home B (scheduler 1), so it will route.
    assert_eq!(
        dreamvm_timer::arming_home_of_ref(&timer_ref),
        Some(SCHED_B),
        "the timer ref must encode its arming scheduler for cross-sched routing"
    );

    let value = run_access(&mut scheds, "read_timer", &timer);
    remaining_ms(value, delay);

    // Non-destructive: the timer is still live in B's wheel.
    assert!(
        scheds[SCHED_B].test_with_resident_ops(|residents| {
            residents
                .access_local_timer(&timer_ref, dreamvm_timer::now_ms(), false)
                .is_some()
        }),
        "read_timer must not remove the sibling-armed timer"
    );
}

/// `cancel_timer/1` on a sibling-armed timer returns the remaining ms (NOT
/// `false`), REMOVES it from the sibling's wheel, and the timer does NOT fire.
#[test]
fn cancel_timer_removes_sibling_armed_timer() {
    let (mut scheds, _placement) = two_scheds();
    let delay = 60_000;
    let timer = arm_on(&mut scheds, SCHED_B, delay);
    let timer_ref = reference(&timer);

    assert!(
        scheds[SCHED_B].test_with_resident_ops(|residents| {
            residents
                .access_local_timer(&timer_ref, dreamvm_timer::now_ms(), false)
                .is_some()
        }),
        "the timer is armed in B's wheel before the cancel"
    );

    let value = run_access(&mut scheds, "cancel_timer", &timer);
    remaining_ms(value, delay);

    // The timer was removed from B's wheel -> it will NOT fire. Firing the wheel
    // past the (now-cancelled) deadline yields zero deliveries.
    assert!(
        scheds[SCHED_B].test_with_resident_ops(|residents| {
            residents
                .access_local_timer(&timer_ref, dreamvm_timer::now_ms(), false)
                .is_none()
        }),
        "cancel_timer must remove the sibling-armed timer from its wheel"
    );
    let fired = scheds[SCHED_B].test_expire_timers(dreamvm_timer::now_ms() + delay + 1);
    assert_eq!(
        fired, 0,
        "a cancelled sibling-armed timer must NOT fire (it was removed cross-scheduler)"
    );
}

/// The LOCAL path is unaffected: a timer armed on the SAME scheduler as the caller
/// still reads via the byte-identical fast path (no cross-scheduler round-trip).
#[test]
fn read_timer_local_same_scheduler_fast_path() {
    let (mut scheds, _placement) = two_scheds();
    let delay = 60_000;
    let timer = arm_on(&mut scheds, SCHED_A, delay);
    let timer_ref = reference(&timer);
    // The ref encodes arming-home A (scheduler 0) == the caller's home -> local.
    assert_eq!(dreamvm_timer::arming_home_of_ref(&timer_ref), Some(SCHED_A));

    let value = run_access(&mut scheds, "read_timer", &timer);
    remaining_ms(value, delay);
}

/// `cancel_timer/2` with `[{async, true}]` on a sibling-armed timer returns `ok`
/// immediately, removes the timer from the sibling's wheel, and delivers a
/// `{cancel_timer, Ref, RemainingMs}` info message to the (still-alive) caller --
/// matching OTP `access_bif_timer`'s async remote arm.
#[test]
fn async_cancel_timer_of_sibling_delivers_info_message() {
    let (mut scheds, _placement) = two_scheds();
    let delay = 60_000;
    let timer = arm_on(&mut scheds, SCHED_B, delay);
    let timer_ref = reference(&timer);
    assert_eq!(dreamvm_timer::arming_home_of_ref(&timer_ref), Some(SCHED_B));

    let reply = run_entry(&mut scheds, SCHED_A, "async_cancel", vec![timer.clone()]);

    // The timer was cancelled on B's wheel.
    assert!(
        scheds[SCHED_B].test_with_resident_ops(|residents| {
            residents
                .access_local_timer(&timer_ref, dreamvm_timer::now_ms(), false)
                .is_none()
        }),
        "async cancel_timer must remove the sibling-armed timer"
    );

    let expected_ref = dreamvm_etf::owned_to_etf(timer).expect("export reference");
    let reply = dreamvm_etf::owned_to_etf(reply).expect("export asynchronous reply");
    let EtfTerm::Tuple(fields) = &reply else {
        panic!("async timer reply must be a tuple")
    };
    assert_eq!(fields.len(), 3);
    assert_eq!(
        fields[0],
        EtfTerm::Atom(erly_symbols::Atom::known("cancel_timer"))
    );
    assert_eq!(fields[1], expected_ref);
    assert!(
        matches!(fields[2], EtfTerm::SmallInteger(ms) if ms > 0)
            || matches!(fields[2], EtfTerm::Integer(ms) if ms > 0)
    );
}

/// A timer armed by a FIBER carries its arming scheduler's home, so the same
/// cross-scheduler cancel/read routing works on a fiber-armed ref.
///
/// A fiber mints nothing itself: it records an `ArmTimer` desire and the owning
/// scheduler's wheel mints the reference, which is the only place the arming
/// home is known. Before that, `Fiber::arm_timer` minted the ref with
/// `ref_counter_words` (thread id 0), so `arming_home_of_ref` read `None`; a
/// `cancel_timer` issued from BEAM code that the fiber had handed the ref to
/// would consult the CALLER's wheel, miss, and report `false` while the timer
/// still fired.
///
/// The timer also has to still work: the assertion that the fiber exits normally
/// is the guard that the `{timeout, Ref, Msg}` message actually arrived, not
/// merely that it would have had the right shape.
#[test]
fn a_fiber_armed_timer_encodes_its_arming_scheduler() {
    use dreamvm_fiber::{
        DEFAULT_STACK_BYTES, Fiber, FiberBuild, FiberFuture, selected_normal_completion,
    };
    use dreamvm_messaging::Delivery;

    let (mut scheds, placement) = two_scheds();
    let armed: Arc<Mutex<Option<DreamRef>>> = Arc::new(Mutex::new(None));
    let armed_in_body = Arc::clone(&armed);

    let body = move |fiber: &mut Fiber| -> dreamvm_error::TrapCompletion {
        let own = fiber.self_pid();
        let timer = fiber
            .send_after(own, std::time::Duration::from_millis(1), 7_u64)
            .expect("a self-addressed fiber timer is local");
        *armed_in_body.lock().expect("armed slot poisoned") = Some(timer);
        // Block until the timer message lands. A lost timer hangs here and the
        // drive loop below fails on "fiber never exited", which is the point.
        loop {
            if matches!(fiber.recv::<u64>(), Delivery::Info(7)) {
                break;
            }
        }
        selected_normal_completion()
    };

    let fiber = dreamvm_sched::fiber::spawn_fiber(
        &mut scheds[SCHED_B],
        FiberFuture::from_body(
            FiberBuild {
                label: "fiber-timer-home".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            body,
        )
        .expect("stack alloc"),
    );
    let identity_domain = scheds[SCHED_B].vm_identity_domain().clone();
    placement
        .lock()
        .expect("placement poisoned")
        .insert(local_pid_key(&fiber, &identity_domain), SCHED_B);

    let mut exited = false;
    for _ in 0..4_000 {
        if let RunResult::Exited(pid, reason, _) = scheds[SCHED_B].run_one()
            && pid == fiber
        {
            assert!(
                matches!(reason, dreamvm_sched::SchedulerExitReason::Normal),
                "the fiber must exit normally once its timer message arrives: {reason:?}"
            );
            exited = true;
            break;
        }
        let _ = scheds[SCHED_A].run_one();
    }
    assert!(
        exited,
        "the fiber never exited: its own timer message never reached its mailbox"
    );

    let timer_ref = armed
        .lock()
        .expect("armed slot poisoned")
        .clone()
        .expect("the fiber armed a timer");
    assert_eq!(
        dreamvm_timer::arming_home_of_ref(&timer_ref),
        Some(SCHED_B),
        "a fiber-armed timer ref must encode the scheduler whose wheel holds it"
    );
}

#[test]
fn sibling_access_routes_unstamped_boot_timer_to_original_wheel() {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut primary = Scheduler::new(AtomTable::default(), bifs).unwrap();
    let delay = 600_000;
    let owner = spawn_entry(
        &mut primary,
        "arm",
        vec![OwnedTerm::portable_small(delay).unwrap()],
    );
    let mut timer = None;
    for _ in 0..64 {
        if let RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, value) =
            primary.run_one()
            && pid == owner
        {
            timer = Some(value);
            break;
        }
    }
    let timer = timer.expect("the boot timer arms before sibling wiring");
    assert_eq!(dreamvm_timer::arming_home_of_ref(&reference(&timer)), None);
    let mut scheds = SchedulerSet::build(primary, 2).into_schedulers();
    remaining_ms(
        run_entry(&mut scheds, 1, "read_timer", vec![timer.clone()]),
        delay as u64,
    );
    remaining_ms(
        run_entry(&mut scheds, 1, "cancel_timer", vec![timer.clone()]),
        delay as u64,
    );
    assert_eq!(
        dreamvm_etf::owned_to_etf(run_entry(&mut scheds, 1, "read_timer", vec![timer.clone()]))
            .unwrap(),
        EtfTerm::Atom(erly_symbols::Atom::known("false"))
    );
    assert_eq!(dreamvm_timer::arming_home_of_ref(&reference(&timer)), None);
}
