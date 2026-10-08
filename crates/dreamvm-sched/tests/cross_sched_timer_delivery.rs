//! Cross-scheduler timer delivery (multi-scheduler K-A cluster sweep).
//!
//! # The bug
//!
//! The timer wheel (`erlang:start_timer/3,4`, `erlang:send_after`) is
//! per-scheduler: a timer fires on whatever scheduler armed it. But timer
//! delivery once resolved the destination via a bare send against the arming
//! scheduler's Store. At N=1 every local pid is self-owned so the send
//! always hits; at N>1 the target may be owned by a SIBLING and the timeout is
//! silently dropped. `send_after(T, Pid, Msg)` / `start_timer(T, Pid, Msg)`
//! where `Pid` (or a
//!    registered name) is a process homed on another scheduler: the timer goes
//!    into the ARMING process's home wheel, fires there, and the bare `send`
//!    misses the sibling-owned target.
//!
//! The fix routes the fire-time delivery through `deliver_to_local_pid_routed`
//! (the same cross-scheduler send seam `!` / `op_send` use). At N=1 (no outbox)
//! the delivery takes the same local resident-operation path.
//!
//! # Determinism
//!
//! Two real `Scheduler`s over one shared `Environment`, with Q fixed on
//! scheduler 1. A due-now timer targeting Q is armed by committed bytecode in scheduler 0's
//! wheel; the arming scheduler expires the timer; scheduler 1
//! drains its inbox and Q observes the timeout. No thread races.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::lower;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{
    OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid as DreamPid, Ref as DreamRef,
};
use erly_etf::Term as EtfTerm;

type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}

const SCHED_P: usize = 0;
const SCHED_Q: usize = 1;

fn spawn_parked_receiver(sched: &mut Scheduler, _suffix: &str) -> DreamPid {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("waiting_suspend"))
        .unwrap();
    let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = sched.activate_portable_module(Arc::new(module)).unwrap();
    let function = sched.atom_table().intern("watched").unwrap();
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if matches!(sched.run_one(), RunResult::Drained) {
            break;
        }
    }
    pid
}
fn owned_pid(sched: &mut Scheduler, identity: DreamPid) -> OwnedTerm {
    let coroutine = dreamvm_fiber::TestCoroutine::new(move |_yielder, ()| {
        dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(move |builder| {
            let value = builder.pid(identity)?;
            builder.select_result(value)
        }))
    });
    let pid = dreamvm_sched::fiber::spawn_fiber(
        sched,
        dreamvm_fiber::FiberFuture::new(coroutine, "route-pid-input".to_owned()),
    );
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(exited, dreamvm_sched::SchedulerExitReason::Normal, value)
                if exited == pid =>
            {
                return value;
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("PID producer raised: {error:?}")
            }
            _ => {}
        }
    }
    panic!("PID producer exceeded 2000 slots")
}
fn route_call(sched: &mut Scheduler, name: &str, args: Vec<OwnedTerm>) -> OwnedTerm {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "runtime_authority_routes",
    ))
    .unwrap();
    let module = dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = sched.activate_portable_module(Arc::new(module)).unwrap();
    let function = sched.atom_table().intern(name).unwrap();
    let pid =
        sched.spawn_activated_module(module, EntryPoint { function, args }, SpawnOpts::default());
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(exited, dreamvm_sched::SchedulerExitReason::Normal, value)
                if exited == pid =>
            {
                return value;
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("{name} raised: {error:?}")
            }
            _ => {}
        }
    }
    panic!("route producer {name} exceeded 2000 slots")
}
fn take_messages(sched: &mut Scheduler, pid: &DreamPid) -> Vec<OwnedTerm> {
    assert!(sched.test_with_resident_ops(|ops| ops.reset_receive_save(pid)));
    let mut messages = Vec::new();
    for _ in 0..50_000 {
        match sched.test_take_mailbox_message(pid) {
            Ok(Some(message)) => messages.push(message),
            Ok(None) => return messages,
            Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(failure) => panic!("mailbox detach failed: {failure:?}"),
        }
    }
    panic!("mailbox detach exceeded 50000 steps")
}
fn load_erlang(sched: &mut Scheduler) {
    let repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang")).unwrap();
    let module = dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).unwrap();
    sched.activate_portable_module(Arc::new(module)).unwrap();
}

#[derive(Default)]
struct ReferenceVisitor(Option<DreamRef>);
impl OwnedTermVisitor for ReferenceVisitor {
    type Error = core::convert::Infallible;
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        if let OwnedTermVisitEvent::Reference(reference) = event {
            self.0 = Some(reference);
        }
        Ok(())
    }
}
fn reference(value: &OwnedTerm) -> DreamRef {
    let mut visitor = ReferenceVisitor::default();
    value
        .clone()
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("reference projection"));
    visitor.0.expect("one exact timer reference")
}
fn two_scheds_with_pinned_pair() -> (Vec<Scheduler>, DreamPid, DreamPid) {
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
        Arc::new(move |pid: &DreamPid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &identity_domain))
                .unwrap_or(&0)
        }),
    );
    let mut scheds = set.into_schedulers();

    let p = spawn_parked_receiver(&mut scheds[SCHED_P], "p");
    placement.lock().unwrap().insert(
        local_pid_key(&p, scheds[SCHED_P].vm_identity_domain()),
        SCHED_P,
    );
    let q = spawn_parked_receiver(&mut scheds[SCHED_Q], "q");
    placement.lock().unwrap().insert(
        local_pid_key(&q, scheds[SCHED_Q].vm_identity_domain()),
        SCHED_Q,
    );

    assert!(scheds[SCHED_Q].test_contains_resident(&q));
    assert!(!scheds[SCHED_P].test_contains_resident(&q));

    (scheds, p, q)
}

fn settle(sched: &mut Scheduler) {
    for _ in 0..8 {
        let _ = sched.run_one();
    }
}

/// A due-now timer armed in scheduler 0's wheel but targeting Q (homed on
/// scheduler 1) must deliver `{timeout, Ref, 99}` into Q's mailbox. Pre-fix the
/// bare owner-local send against scheduler 0's Store missed and the timeout
/// dropped.
#[test]
fn timer_delivers_to_sibling_scheduler_target() {
    let (mut scheds, _p, q) = two_scheds_with_pinned_pair();

    // Arm a due-now timer in scheduler 0's wheel addressed to Q (sibling-owned).
    load_erlang(&mut scheds[SCHED_P]);
    let target = owned_pid(&mut scheds[SCHED_P], q.clone());
    let timer_ref = reference(&route_call(&mut scheds[SCHED_P], "timer", vec![target]));
    // Due-now timers may fire while the real producer completes its slot.
    scheds[SCHED_P].test_expire_timers(dreamvm_timer::now_ms() + 1);

    // Scheduler 1 drains its inbox; Q observes the timeout.
    settle(&mut scheds[SCHED_Q]);

    let messages = take_messages(&mut scheds[SCHED_Q], &q);
    let got_timeout = messages.iter().any(|message| {
        let value = dreamvm_etf::owned_to_etf(message.clone()).unwrap();
        matches!(&value, EtfTerm::Tuple(t) if t.len()==3 && matches!(&t[0], EtfTerm::Atom(a) if a.as_str()=="timeout") && matches!(&t[2], EtfTerm::SmallInteger(99)|EtfTerm::Integer(99))) && reference(message)==timer_ref
    });
    assert_eq!(
        messages.len(),
        1,
        "one timer publication reaches Q exactly once"
    );
    assert!(
        got_timeout,
        "a timer armed on scheduler 0 targeting a sibling-owned process must \
         deliver {{timeout, Ref, 99}} across schedulers; the cross-scheduler \
         timer delivery dropped it"
    );
}
