//! Differential oracle: `erlang:system_profile(_, [scheduler])` emission is a
//! scheduler-thread SLEEP/WAKE edge, not a per-reduction-slot event.
//!
//! # OTP semantics
//!
//! `profile_scheduler(no, active|inactive)` (`erts/emulator/beam/erl_trace.c`
//! `:1957`) fires only when a scheduler THREAD transitions between running work
//! and the idle wait: `sched_active` (`erl_process.c:2946`) on resume from the
//! wait, `sched_waiting` (`erl_process.c:2941`) when the run queue goes out of
//! work. It does NOT fire per process context switch, a scheduler that runs
//! many back-to-back slots stays `active` and emits nothing between the wake and
//! the next park. The message is
//! `{profile, scheduler, SchedulerId, Activity, NoOfActiveSchedulers, Ts}`
//! (TUPLE6), where `NoOfActiveSchedulers` is OTP's global `active_sched` counter
//! (incremented on `active`, decremented on `inactive`).
//!
//! # What this pins
//!
//! DREAM previously emitted the scheduler `active`/`inactive` pair PER dispatch
//! slot (a known approximation). This oracle drives a real CPU-bound
//! `fairness_balanced:spin/1` worker that spans MANY scheduler slots through the
//! real scheduler with a `[scheduler]` profiler attached, and asserts the
//! scheduler goes `active` exactly ONCE (when it picks up the backlog) and
//! `inactive` exactly ONCE (when the run queue drains), regardless of how many
//! slots the worker's countdown spans. A per-slot emitter would inflate both
//! counts to one-per-slot. The `NoOfActiveSchedulers` element is the single
//! active scheduler on `active` (1) and zero after it parks (0).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{OwnedTerm, Pid as DreamPid};
use erly_etf::Term;

/// Build a scheduler with the `fairness_balanced` fixture (the `spin/1`
/// CPU-bound countdown) loaded.
fn build_sched() -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("fairness_balanced");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");
    (sched, module)
}

/// Spawn the real selective receiver, which rejects profile messages and
/// advances its save cursor before parking without consuming them.
fn spawn_parked(sched: &mut Scheduler) -> dreamvm_term::Pid {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("waiting_suspend"))
        .expect("parse real parked receiver");
    let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = sched.activate_portable_module(Arc::new(module)).unwrap();
    let function = sched.atom_table().intern("watched").unwrap();
    sched.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    )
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
fn profile_call(sched: &mut Scheduler, name: &str, args: Vec<OwnedTerm>) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "runtime_authority_routes",
    ))
    .unwrap();
    let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = sched.activate_portable_module(Arc::new(module)).unwrap();
    let function = sched.atom_table().intern(name).unwrap();
    let caller =
        sched.spawn_activated_module(module, EntryPoint { function, args }, SpawnOpts::default());
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, _)
                if pid == caller =>
            {
                return;
            }
            RunResult::Exception(pid, error) => {
                panic!("profile producer {pid:?} raised: {error:?}")
            }
            _ => {}
        }
    }
    panic!("selected profile call exceeded its budget");
}

fn take_profiles(sched: &mut Scheduler, profiler: &dreamvm_term::Pid) -> Vec<Term> {
    assert!(sched.test_with_resident_ops(|ops| ops.reset_receive_save(profiler)));
    let mut messages = Vec::new();
    for _ in 0..50_000 {
        match sched.test_take_mailbox_message(profiler) {
            Ok(Some(message)) => messages.push(dreamvm_etf::owned_to_etf(message).unwrap()),
            Ok(None) => return messages,
            Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(error) => panic!("profile mailbox take failed: {error:?}"),
        }
    }
    panic!("profile mailbox take exceeded its budget");
}

/// Extract the `(Activity, NoScheds)` of a `{profile, scheduler, Id, Activity,
/// NoScheds, Ts}` 6-tuple; `None` for any other message.
fn scheduler_profile(t: &Term) -> Option<(String, i64)> {
    let Term::Tuple(e) = t else {
        return None;
    };
    if e.len() != 6
        || e[0] != Term::Atom(erly_symbols::Atom::known("profile"))
        || e[1] != Term::Atom(erly_symbols::Atom::known("scheduler"))
    {
        return None;
    }
    let Term::Atom(activity) = &e[3] else {
        return None;
    };
    let count = match &e[4] {
        Term::SmallInteger(n) => i64::from(*n),
        Term::Integer(n) => i64::from(*n),
        _ => return None,
    };
    Some((activity.as_str().to_owned(), count))
}

#[test]
fn system_profile_scheduler_emits_on_sleep_wake_edge_not_per_slot() {
    let (mut sched, module) = build_sched();
    let profiler = spawn_parked(&mut sched);

    let profiler_input = owned_pid(&mut sched, profiler.clone());
    profile_call(&mut sched, "profile", vec![profiler_input]);
    // Reach the idle edge and discard setup events before the measured backlog.
    for _ in 0..16 {
        if matches!(sched.run_one(), RunResult::Drained) {
            break;
        }
    }
    sched.park_for_io_public(1);
    let _ = take_profiles(&mut sched, &profiler);

    // A CPU-bound countdown that spans many scheduler slots (20_000 recursions
    // >> the 4_000-reduction slot budget), then exits.
    let spin = sched.atom_table().intern("spin").expect("intern");
    let worker = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: spin,
            args: vec![OwnedTerm::portable_small(20_000).unwrap()],
        },
        SpawnOpts::default(),
    );

    // Drive until the worker exits, then a few extra slots so the drained run
    // queue triggers the idle (park) edge.
    let mut worker_exited = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    for _ in 0..100_000 {
        if std::time::Instant::now() >= deadline {
            panic!(
                "profile worker drive exceeded its deadline, worker_exited={worker_exited}: {}",
                sched.render_process_snapshot()
            );
        }
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == worker => worker_exited = true,
            RunResult::Exception(pid, err) if pid == worker => panic!("worker raised: {err:?}"),
            RunResult::Drained if worker_exited => {
                sched.park_for_io_public(1);
                break;
            }
            _ => {}
        }
    }
    assert!(worker_exited, "spin worker must run to completion");

    let msgs = take_profiles(&mut sched, &profiler);
    profile_call(&mut sched, "clear_profile", vec![]);

    let sched_msgs: Vec<(String, i64)> = msgs.iter().filter_map(scheduler_profile).collect();
    let actives: Vec<i64> = sched_msgs
        .iter()
        .filter(|(a, _)| a == "active")
        .map(|(_, n)| *n)
        .collect();
    let inactives: Vec<i64> = sched_msgs
        .iter()
        .filter(|(a, _)| a == "inactive")
        .map(|(_, n)| *n)
        .collect();

    // The scheduler picks up the backlog once and parks once, no matter how many
    // slots the countdown spans, a per-slot emitter would inflate these.
    assert_eq!(
        actives.len(),
        1,
        "scheduler must go `active` exactly once (sleep/wake edge, not per slot); \
         got {sched_msgs:?}"
    );
    assert_eq!(
        inactives.len(),
        1,
        "scheduler must go `inactive` exactly once (run-queue drain / park edge); \
         got {sched_msgs:?}"
    );
    // NoOfActiveSchedulers: one active scheduler on the busy edge, zero after park.
    assert_eq!(actives[0], 1, "active must report NoOfActiveSchedulers = 1");
    assert_eq!(
        inactives[0], 0,
        "inactive must report NoOfActiveSchedulers = 0"
    );
}
