//! Differential oracle: a self-registered `[runnable_procs]` profiler never
//! receives `{profile, Self, ...}` messages about its OWN runnable transitions.
//!
//! # OTP semantics
//!
//! OTP's system-profile messages are enqueued to a global system-message queue
//! (`enqueue_sys_msg_unlocked(SYS_MSG_TYPE_SYSPROF, from, ...)`,
//! `erts/emulator/beam/erl_trace.c:2405`) and delivered by the dedicated
//! `sys_msg_dispatcher` thread. At DELIVERY the dispatcher resolves the receiver
//! (`receiver = erts_get_system_profile()`, `erl_trace.c:2766`) and applies the
//! `from == receiver` drop (`erl_trace.c:2769`, `goto drop_sys_msg`): a message
//! whose `from` (the profiled process) equals the profiler is discarded. For
//! `runnable_procs`, `from = p->common.id`, so a process that registered ITSELF
//! as the profiler never receives profile messages about its own
//! runnable<->non-runnable transitions.
//!
//! Empirically confirmed against OTP 29.0.5 (mise-pinned): a self-registered
//! `[runnable_procs]` profiler that spawns a busy worker collects only
//! `{profile, Worker, ...}` messages -- `self_msgs = 0`.
//!
//! # What this pins
//!
//! DREAM retains ordered profile messages and routes them to the receiver owner,
//! which enqueues onto the profiler's mailbox (delivered on the profiler's own
//! schedule -- the OTP `erts_queue_message` final step). This oracle pins the
//! missing dispatcher semantic: the emit must be SUPPRESSED when the profiled
//! process is itself the registered profiler, so DREAM's profile message SET
//! matches OTP's (no self-messages) rather than looping the profiler's own wakes
//! back into its mailbox.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid};
use erly_etf::Term as EtfTerm;

/// Build a scheduler with the `fairness_balanced` fixture (the `spin/1`
/// CPU-bound countdown) loaded.
fn build_sched() -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("fairness_balanced");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");
    (sched, module)
}

/// Spawn a process that parks immediately (an infinite `receive`) so its mailbox
/// accumulates every profile message delivered to it without being consumed. It
/// is woken (Waiting -> Runnable -> scheduled) each time a profile message is
/// delivered, so it undergoes its OWN runnable transitions -- exactly the case
/// OTP's `from == receiver` drop suppresses.
fn spawn_parked(sched: &mut Scheduler) -> Pid {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("node_eval_probe"))
        .unwrap();
    let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = sched.activate_portable_module(Arc::new(module)).unwrap();
    let function = sched.atom_table().intern("stuck").unwrap();
    sched.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    )
}

#[derive(Default)]
struct PidVisitor(Vec<Pid>);
impl OwnedTermVisitor for PidVisitor {
    type Error = core::convert::Infallible;
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        if let OwnedTermVisitEvent::Pid(pid) = event {
            self.0.push(pid);
        }
        Ok(())
    }
}

/// Select only process profile 5-tuples and preserve the exact local PID.
fn runnable_proc_pid(message: &OwnedTerm) -> Option<Pid> {
    let shape = dreamvm_etf::owned_to_etf(message.clone()).expect("profile shape");
    if !matches!(&shape, EtfTerm::Tuple(e) if e.len() == 5
        && matches!(&e[0], EtfTerm::Atom(a) if a.as_str() == "profile")
        && matches!(&e[1], EtfTerm::Pid(_)))
    {
        return None;
    }
    let mut visitor = PidVisitor::default();
    message
        .clone()
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("profile identity projection failed"));
    visitor.0.into_iter().next()
}

fn owned_pid(sched: &mut Scheduler, identity: Pid) -> OwnedTerm {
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
fn take_messages(sched: &mut Scheduler, pid: &Pid) -> Vec<OwnedTerm> {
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

#[test]
fn system_profile_runnable_procs_drops_self_messages() {
    let (mut sched, module) = build_sched();
    let profiler = spawn_parked(&mut sched);

    for _ in 0..16 {
        if matches!(sched.run_one(), RunResult::Drained) {
            break;
        }
    }
    load_erlang(&mut sched);
    let target = owned_pid(&mut sched, profiler.clone());
    drop(route_call(&mut sched, "profile", vec![target]));

    // A CPU-bound worker whose runnable transitions generate `{profile, Worker,
    // ...}` messages to the profiler. Delivering those wakes the profiler, which
    // is then scheduled in -- the moment a naive emitter would fire a
    // `{profile, Profiler, active}` self-message.
    let spin = sched.atom_table().intern("spin").expect("intern");
    let worker = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: spin,
            args: vec![OwnedTerm::portable_small(20_000).unwrap()],
        },
        SpawnOpts::default(),
    );

    let mut worker_exited = false;
    let mut msgs = Vec::new();
    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == worker => worker_exited = true,
            RunResult::Exception(pid, err) if pid == worker => panic!("worker raised: {err:?}"),
            RunResult::Drained if worker_exited => {
                msgs.extend(take_messages(&mut sched, &profiler));
                if msgs
                    .iter()
                    .filter_map(runnable_proc_pid)
                    .any(|pid| pid == worker)
                {
                    break;
                }
            }
            _ => {}
        }
    }
    assert!(worker_exited, "spin worker must run to completion");

    // Detach accepted events while their registered receiver remains current.
    msgs.extend(take_messages(&mut sched, &profiler));
    drop(route_call(&mut sched, "clear_profile", vec![]));
    msgs.extend(take_messages(&mut sched, &profiler));

    let profile_pids: Vec<dreamvm_term::Pid> = msgs.iter().filter_map(runnable_proc_pid).collect();
    let self_msgs = profile_pids.iter().filter(|p| *p == &profiler).count();
    let worker_msgs = profile_pids.iter().filter(|p| *p == &worker).count();

    // OTP's `from == receiver` drop: a self-registered profiler receives ZERO
    // profile messages about its own runnable transitions.
    assert_eq!(
        self_msgs, 0,
        "a self-registered [runnable_procs] profiler must NOT receive \
         {{profile, Self, ...}} messages about its own transitions (OTP \
         from == receiver drop, erl_trace.c:2769); got {self_msgs} self-messages"
    );
    // Sanity: the profiler DOES observe the worker (proves emission is live and
    // the self-drop did not over-suppress).
    assert!(
        worker_msgs >= 1,
        "the profiler must still observe the worker's runnable transitions; \
         got {worker_msgs} worker messages"
    );
}
