//! Integration tests for the signal-drain + scheduler signal-wakeup symmetry.
//!
//! # What these tests cover
//!
//! `Scheduler::run_one` drains `signal_wakeups` from `ProcessBifCtx` after
//! each slot (mirroring `erts_proc_notify_new_sig` in `erl_proc_sig_queue.c`).
//! `dispatch_loop` drains the per-process signal queue at every `LoopRec`
//! boundary (mirroring `erts_proc_sig_receive_helper` at `msg_instrs.tab:88`).
//!
//! Both paths were previously dead in production code: no production path
//! called `Process::push_signal` or populated `signal_wakeups`. These tests
//! exercise the end-to-end cycle:
//!
//! 1. A process enters a receive (`LoopRec` -> `Wait`), parking itself.
//! 2. An `Exit` signal is pushed directly into its signal queue.
//! 3. The process is re-enqueued via `Scheduler::wake_for_signal`.
//! 4. On the next slot the resumed process hits `LoopRec`, drains the signal,
//!    and either dies (trap_exit = false) or converts the signal to a mailbox
//!    message and returns normally (trap_exit = true).
//!
//! # OTP citations
//!
//! - Signal drain at LoopRec: `erts_proc_sig_receive_helper` in
//!   `erl_proc_sig_queue.c:7716`, called from `msg_instrs.tab:88`.
//! - Wakeup on signal enqueue: `erts_proc_notify_new_sig` in
//!   `erl_proc_sig_queue.c`.
//! - Exit signal routing: `handle_exit_signal` in
//!   `erl_proc_sig_queue.c:4633` (trap_exit gate at line 4741).

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_process::{
    ExitReason, ProcessStatus, ResidentSignalExitOrigin, Signal, SpawnIntent, SpawnOpts,
};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Pid};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

fn fixture_entry(
    scheduler: &mut Scheduler,
    function: &str,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    let name = scheduler
        .atom_table()
        .intern("signal_drain_sites")
        .expect("fixture atom");
    if let Some(owner) = scheduler.acquire_current_dispatch_module(&name) {
        return (
            owner,
            scheduler.atom_table().intern(function).expect("entry atom"),
        );
    }
    let repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("signal_drain_sites"))
            .expect("parse signal fixture");
    let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower signal fixture");
    let owner = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate signal fixture");
    (
        owner,
        scheduler.atom_table().intern(function).expect("entry atom"),
    )
}
fn receive_any_module(
    scheduler: &mut Scheduler,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    fixture_entry(scheduler, "receive_any")
}
fn observer_module(
    scheduler: &mut Scheduler,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    let name = scheduler.atom_table().intern("waiting_suspend").unwrap();
    let owner = scheduler
        .acquire_current_dispatch_module(&name)
        .unwrap_or_else(|| {
            let repr =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("waiting_suspend"))
                    .expect("parse selective observer");
            let module =
                dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
                    .expect("lower selective observer");
            scheduler
                .activate_portable_module(std::sync::Arc::new(module))
                .expect("activate selective observer")
        });
    (owner, scheduler.atom_table().intern("watched").unwrap())
}

fn spin_forever_module(
    scheduler: &mut Scheduler,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    fixture_entry(scheduler, "spin")
}

fn dummy_sender_pid(scheduler: &Scheduler, id: u32) -> Pid {
    scheduler
        .vm_identity_domain()
        .mint_pid(id, 0)
        .expect("valid same-VM source identity")
}

/// Build a scheduler with default atom table and BIF table.
fn make_scheduler() -> Scheduler {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    let mut scheduler =
        Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
    {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
            .expect("parse pinned system-task wrapper");
        let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
            .expect("lower pinned system-task wrapper");
        scheduler
            .activate_portable_module(std::sync::Arc::new(module))
            .expect("activate pinned system-task wrapper");
    }
    scheduler
}

fn queue_exit(scheduler: &Scheduler, from: &Pid, target: &Pid, reason: &str) {
    scheduler
        .host_op_sender()
        .send_selected_exit_source(
            from.clone(),
            target.clone(),
            dreamvm_node_substrate::SelectedHostSendSource::from_typed(
                Atom::from_utf8(reason.as_bytes()).expect("exit reason atom"),
            ),
            None,
        )
        .unwrap_or_else(|_| panic!("the exact live BEAM caller admits its exit source"));
}

fn system_task_entry(
    scheduler: &Scheduler,
    function: AtomIndex,
    target: &Pid,
    id: i64,
    tag: &str,
    payload: &str,
) -> EntryPoint {
    let atom =
        |name: &str| erly_etf::Term::Atom(Atom::from_utf8(name.as_bytes()).expect("request atom"));
    let request = erly_etf::Term::Tuple(vec![
        atom(tag),
        erly_etf::Term::Integer(id.try_into().expect("request id")),
        atom(payload),
    ]);
    scheduler
        .prepare_selected_direct_entry(
            function,
            &[
                erly_etf::Term::Pid(target.to_erly()),
                atom("normal"),
                request,
            ],
        )
        .expect("admit exact selected system-task arguments")
}

fn submit_system_task(
    scheduler: &mut Scheduler,
    requester: &Pid,
    target: &Pid,
    request: (i64, &str, &str),
    exit_first: bool,
) {
    let (id, tag, payload) = request;
    let (module, function) = fixture_entry(
        scheduler,
        if exit_first {
            "exit_then_request"
        } else {
            "submit_system_task"
        },
    );
    let atom =
        |name: &str| erly_etf::Term::Atom(Atom::from_utf8(name.as_bytes()).expect("request atom"));
    let entry = scheduler
        .prepare_selected_direct_entry(
            function,
            &[
                erly_etf::Term::Pid(requester.to_erly()),
                erly_etf::Term::Pid(target.to_erly()),
                atom("normal"),
                erly_etf::Term::Tuple(vec![
                    atom(tag),
                    erly_etf::Term::Integer(id.try_into().expect("request id")),
                    atom(payload),
                ]),
            ],
        )
        .expect("admit real forwarding requester");
    let caller = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
    for _ in 0..200 {
        match scheduler.run_one() {
            RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, _)
                if pid == caller =>
            {
                return;
            }
            RunResult::Exception(pid, error) if pid == caller => {
                panic!("system task producer raised: {error:?}")
            }
            RunResult::Drained => scheduler.park_for_io_public(1),
            _ => {}
        }
    }
    panic!("real system-task producer did not finish within the existing drive bound");
}

/// Detach messages through the receiver's selected mailbox transaction.
fn take_messages(scheduler: &mut Scheduler, receiver: &Pid) -> Vec<erly_etf::Term> {
    let mut messages = Vec::new();
    for _ in 0..200 {
        match scheduler.test_take_mailbox_message(receiver) {
            Ok(Some(message)) => messages.push(
                dreamvm_etf::owned_to_etf(message).expect("project selected mailbox message"),
            ),
            Ok(None) => return messages,
            Err(_) => {
                if matches!(scheduler.run_one(), RunResult::Drained) {
                    scheduler.park_for_io_public(1);
                }
            }
        }
    }
    panic!("mailbox detach did not settle within the existing drive bound");
}

fn await_messages(scheduler: &mut Scheduler, receiver: &Pid, count: usize) -> Vec<erly_etf::Term> {
    let mut messages = Vec::new();
    for _ in 0..200 {
        messages.extend(take_messages(scheduler, receiver));
        if messages.len() >= count {
            return messages;
        }
        if matches!(scheduler.run_one(), RunResult::Drained) {
            scheduler.park_for_io_public(1);
        }
    }
    panic!("expected {count} actual mailbox replies, got {messages:?}");
}

fn await_return(scheduler: &mut Scheduler, caller: &Pid) -> erly_etf::Term {
    await_return_with_target(scheduler, caller, None)
}

fn await_return_with_target(
    scheduler: &mut Scheduler,
    caller: &Pid,
    target: Option<&Pid>,
) -> erly_etf::Term {
    let mut last = None;
    for step in 0..200 {
        let outcome = scheduler.run_one();
        if step == 199 {
            last = Some(format!("{outcome:?}"));
        }
        match outcome {
            RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, value)
                if &pid == caller =>
            {
                return dreamvm_etf::owned_to_etf(value).expect("project actual caller result");
            }
            RunResult::Exception(pid, error) if &pid == caller => {
                panic!("real caller raised: {error:?}")
            }
            RunResult::Drained => scheduler.park_for_io_public(1),
            _ => {}
        }
    }
    let state = scheduler.test_with_resident(caller, |process| {
        (
            process.status.clone(),
            process.pending_signal_len(),
            process.has_pending_selected_system_tasks(),
            process.has_pending_owner_exit_reason(),
            process.pending_trap.is_some(),
        )
    });
    let target_state = target.map(|target| {
        (
            scheduler.test_with_resident(target, |process| {
                (
                    process.status.clone(),
                    process.pending_signal_len(),
                    process.has_pending_system_gc(),
                    process.flags.gc_request,
                    process.has_pending_owner_exit_reason(),
                    process.pending_trap.is_some(),
                )
            }),
            scheduler.test_has_resident_yielding_bif(target),
            scheduler.test_has_completed_return(target),
        )
    });
    let next_timer = scheduler.time_until_next_timer();
    panic!(
        "real caller did not return within the existing producer bound: last={last:?} caller_state={state:?} target_state={target_state:?} next_timer={next_timer:?}"
    );
}

fn monitor_target(scheduler: &mut Scheduler, target: &Pid) -> (Pid, dreamvm_term::Ref) {
    let observer = scheduler.test_admit_resident(SpawnOpts::default());
    let reference = scheduler
        .vm_identity_domain()
        .mint_ref([1234, 0, 0])
        .expect("exact local monitor reference");
    let (ack, mut reply) = dreamvm_node_substrate::ProcessEffectAck::channel();
    scheduler
        .host_op_sender()
        .send(dreamvm_node_substrate::HostOp::Monitor {
            from: observer.clone(),
            target: dreamvm_node_substrate::HostMonitorTarget::Pid(target.clone()),
            ref_: reference.clone(),
            deferred: false,
            ack: Some(ack),
        })
        .expect("admit both monitor relationship halves through canonical ingress");
    for _ in 0..200 {
        match reply.try_recv() {
            Ok(Ok(dreamvm_node_substrate::ProcessEffectOutcome::Done)) => {
                return (observer, reference);
            }
            Ok(other) => panic!("monitor admission failed: {other:?}"),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                panic!("monitor admission acknowledgement closed")
            }
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
        }
        if matches!(scheduler.run_one(), RunResult::Drained) {
            scheduler.park_for_io_public(1);
        }
    }
    panic!("monitor admission did not finish within the existing setup bound")
}

fn assert_terminal_reason(
    scheduler: &mut Scheduler,
    target: &Pid,
    observer: &Pid,
    reference: &dreamvm_term::Ref,
    reason: &str,
) {
    let messages = await_messages(scheduler, observer, 1);
    assert_eq!(messages.len(), 1);
    let erly_etf::Term::Tuple(fields) = &messages[0] else {
        panic!("actual DOWN must be a tuple");
    };
    assert_eq!(fields.len(), 5);
    assert_eq!(fields[0], erly_etf::Term::Atom(Atom::known("DOWN")));
    assert_eq!(fields[1], erly_etf::Term::Reference(reference.to_erly()));
    assert_eq!(fields[2], erly_etf::Term::Atom(Atom::known("process")));
    assert_eq!(fields[3], erly_etf::Term::Pid(target.to_erly()));
    assert_eq!(fields[4], erly_etf::Term::Atom(Atom::known(reason)));
    assert!(!scheduler.test_contains_resident(target));
}

fn request_system_task_module(
    scheduler: &mut Scheduler,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    fixture_entry(scheduler, "request_system_task")
}

// ---------------------------------------------------------------------------
// Test 1: trap_exit = false  ->  process dies on Exit signal drain
//
// Scenario:
//   1. Spawn a process running `receive _ -> ok end`.
//   2. Run one slot: the process finds no message, parks (Waiting).
//   3. Push Signal::Exit { from, reason: Abnormal("die"), link_exit: false }
//      into the target's signal queue.
//   4. Call wake_for_signal to re-enqueue the parked process.
//   5. Run one more slot: the process resumes at LoopRec, drains the Exit
//      signal, and dies (deliver_exit_signal returns true for non-trapping
//      abnormal exit -> InterpError::Exception).
//
// Expected: run_one() returns RunResult::Exception for the target PID.
// ---------------------------------------------------------------------------

#[test]
fn signal_drain_exit_kills_non_trapping_waiting_process() {
    let mut sched = make_scheduler();
    let (module, func_idx) = receive_any_module(&mut sched);

    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Slot 1: the process hits LoopRec, finds no message, parks via Wait.
    let slot1 = sched.run_one();
    assert!(
        matches!(slot1, RunResult::Waiting(ref p) if p == &pid),
        "process must park on empty receive; got: {:?}",
        slot1
    );
    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Waiting,
        "process status must be Waiting after parking"
    );

    let (observer, reference) = monitor_target(&mut sched, &pid);

    // Push an abnormal Exit signal directly into the target's signal queue.
    // This simulates what an F1 BIF (erlang:exit/2) would do in production.
    queue_exit(&sched, &pid, &pid, "die");

    // Re-enqueue the parked process as if the signal wakeup path fired.
    // In production this is driven by signal_wakeups from ProcessBifCtx;
    // here we call wake_for_signal directly per Scheduler's public API.
    sched.wake_for_signal(pid.clone());

    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Runnable,
        "process must be Runnable after wake_for_signal"
    );

    // Slot 2: process resumes at LoopRec, drains the Exit signal, dies.
    // The exception must carry the SIGNAL's reason (`die`), not a hardcoded
    // `killed`, otherwise abnormal exits would mislabel link/monitor
    // propagation. (`erl_proc_sig_queue.c:4768-4779` preserves the reason;
    // only `kill` maps to `killed`.)
    assert_terminal_reason(&mut sched, &pid, &observer, &reference, "die");

    // The process must have been removed from the table by run_one's exit path.
    assert!(
        !sched.test_contains_resident(&pid),
        "exited process must be removed from resident storage"
    );
}

// ---------------------------------------------------------------------------
// Test 2: trap_exit = true  ->  Exit signal converts to message; process exits normally
//
// Scenario:
//   1. Spawn a process running `receive _ -> ok end` with trap_exit = true.
//   2. Run one slot: process parks (Waiting).
//   3. Push Signal::Exit { from, reason: Abnormal("die"), link_exit: false }.
//   4. Call wake_for_signal.
//   5. Run one more slot: LoopRec drains the Exit signal; with trap_exit = true
//      the signal is converted to {'EXIT', From, die} in the mailbox instead
//      of killing the process.  LoopRec then finds the message, RemoveMessage
//      consumes it, and the process returns `ok` normally.
//
// Expected: run_one() returns RunResult::Exited (normal) for the target PID.
// ---------------------------------------------------------------------------

#[test]
fn signal_drain_exit_converts_to_message_when_trap_exit_true() {
    let mut sched = make_scheduler();
    let (module, func_idx) = receive_any_module(&mut sched);

    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Enable trap_exit before the first slot.
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.flags.trap_exit = true;
        })
        .expect("target must be resident");

    // Slot 1: process parks, trap_exit does not prevent parking (mailbox
    // is empty; the receive still blocks).
    let slot1 = sched.run_one();
    assert!(
        matches!(slot1, RunResult::Waiting(ref p) if p == &pid),
        "trap_exit process must park on empty receive; got: {:?}",
        slot1
    );

    // Push an abnormal Exit signal.
    queue_exit(&sched, &pid, &pid, "die");

    // Re-enqueue via the signal wakeup path.
    sched.wake_for_signal(pid.clone());

    // Slot 2: process resumes at LoopRec, drains the Exit signal; with
    // trap_exit = true the signal becomes {'EXIT', From, die} in the mailbox.
    // LoopRec then finds the message, RemoveMessage accepts it, and the
    // process returns `ok` normally.
    assert_eq!(
        await_return(&mut sched, &pid),
        erly_etf::Term::Atom(Atom::known("ok"))
    );

    assert!(
        !sched.test_contains_resident(&pid),
        "normally-exited process must be removed from resident storage"
    );
}

// ---------------------------------------------------------------------------
// Test 3 (A.15): a non-trap process in a NON-RECEIVING loop dies on an Exit
// signal handled at the reduction boundary, not only at a receive.
//
// Scenario:
//   1. Spawn a process running `loop -> loop end` (never reaches a receive).
//   2. Run one slot: the process burns its reduction budget and yields
//      (RunResult::Yielded), it never parks and never exits on its own.
//   3. Push a rootless ordinary Exit signal with reason SystemLimit.
//   4. Run more slots: at the next reduction boundary the dispatch loop drains
//      the signal queue (A.15) and, since trap_exit is false and the reason is
//      abnormal, the process dies.
//
// Before A.15 the signal was only drained at LoopRec, so this loop would spin
// forever and never observe the linked-exit. The bounded slot cap turns that
// regression into a test failure rather than a hang.
//
// OTP: `erts_proc_sig_handle_incoming` is invoked from the scheduler's
// reduction accounting (`erl_process.c`), not only from the receive path.
// ---------------------------------------------------------------------------

#[test]
fn signal_drain_at_reduction_boundary_kills_non_receiving_loop() {
    let mut sched = make_scheduler();
    let (module, func_idx) = spin_forever_module(&mut sched);

    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Slot 1: the tight loop exhausts its budget and yields, it never parks.
    let slot1 = sched.run_one();
    assert!(
        matches!(slot1, RunResult::Yielded(ref p) if p == &pid),
        "non-receiving loop must yield at the reduction boundary; got: {:?}",
        slot1
    );

    let (observer, reference) = monitor_target(&mut sched, &pid);

    // This unit starts at the already-queued fatal boundary. SystemLimit is
    // an ordinary abnormal reason with no destination term roots to prepare.
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.push_signal(Signal::Exit {
                origin: ResidentSignalExitOrigin::LocalSource,
                from: pid.clone(),
                reason: ExitReason::SystemLimit,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("target must be resident");
    // The process is already Runnable (it yielded), so no wake is needed.

    // Drive bounded slots: the process must die at a reduction boundary.
    let mut died = false;
    for _ in 0..4 {
        match sched.run_one() {
            RunResult::Exited(ref p, dreamvm_sched::SchedulerExitReason::Abnormal(_), _)
                if p == &pid =>
            {
                died = true;
                break;
            }
            RunResult::Yielded(ref p) if p == &pid => continue,
            RunResult::Waiting(_) => {}
            RunResult::Yielded(ref other) if other != &pid => {}
            RunResult::Drained => sched.park_for_io_public(1),
            other => panic!("unexpected run result: {other:?}"),
        }
    }

    died |= !sched.test_contains_resident(&pid);
    assert!(
        died,
        "a non-trap process in a non-receiving loop must die on a queued \
         abnormal Exit signal (A.15 reduction-boundary signal check); {}",
        sched.render_process_snapshot()
    );
    assert_terminal_reason(&mut sched, &pid, &observer, &reference, "system_limit");
    assert!(
        !sched.test_contains_resident(&pid),
        "exited process must be removed from resident storage"
    );
}

// ---------------------------------------------------------------------------
// Test 4 (A.15): a NORMAL-reason exit to a non-trap process in a loop is a
// no-op, the loop keeps yielding, it does NOT die.
//
// This pins the semantics boundary: only abnormal exits kill a non-trap
// process. A `normal`-reason exit signal is silently consumed (OTP
// `handle_exit_signal` trap_exit gate). The process must therefore keep
// yielding, not terminate.
// ---------------------------------------------------------------------------

#[test]
fn signal_drain_at_reduction_boundary_normal_exit_is_noop() {
    let mut sched = make_scheduler();
    let (module, func_idx) = spin_forever_module(&mut sched);

    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let slot1 = sched.run_one();
    assert!(
        matches!(slot1, RunResult::Yielded(ref p) if p == &pid),
        "loop must yield; got: {:?}",
        slot1
    );

    // Push a NORMAL-reason exit signal, a no-op for a non-trap process.
    let from = dummy_sender_pid(&sched, 996);
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.push_signal(Signal::Exit {
                origin: ResidentSignalExitOrigin::LocalSource,
                from,
                reason: ExitReason::Normal,
                link_exit: false,
                // exit(OtherPid, normal) to a non-trapping process is a no-op
                // (NORMAL_KILLS is only set for the exit(self(), normal) quirk).
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("target must be resident");

    // The process must keep yielding, never dying.
    let mut victim_yielded = false;
    for _ in 0..4 {
        match sched.run_one() {
            RunResult::Yielded(ref p) if p == &pid => victim_yielded = true,
            RunResult::Waiting(_) => {}
            RunResult::Yielded(ref other) if other != &pid => {}
            other => panic!(
                "normal-reason exit must be a no-op; process must keep \
                 yielding, got: {:?}",
                other
            ),
        }
    }

    assert!(
        victim_yielded,
        "the victim must resume yielding within the original four turns"
    );
    assert!(
        sched.test_contains_resident(&pid),
        "process must still be alive after a normal-reason exit signal"
    );
}

// ---------------------------------------------------------------------------
// System GC runs before its success notification.
//
// Scenario:
//   1. Spawn a "requester" process running `receive _ -> ok end` (parks when
//      empty mailbox).
//   2. Spawn a "target" process running `receive _ -> ok end` (parks too).
//   3. Run both once: both park (Waiting).
//   4. Inject a `Signal::SystemTask { request_id: 42, requester: requester_pid,
//      kind: GarbageCollect }` into the target's signal queue.
//   5. Wake the target via `wake_for_signal`.
//   6. Run the target one more slot: LoopRec drains the signal and yields.
//   7. The scheduler collects the target, records the collection, and only
//      then delivers `{garbage_collect, 42, true}`.
//
// OTP source: `erts_proc_sig_handle_rpc_call` in `erl_proc_sig_queue.c`
// delivers a reply to the requester after performing the requested task.
// ---------------------------------------------------------------------------

#[test]
fn system_task_signal_drain_delivers_reply_to_requester() {
    let mut sched = make_scheduler();

    // Build the shared receive-any module (used for both processes).
    let (module, func_idx) = receive_any_module(&mut sched);
    let _ok_idx = sched.atom_table().intern("ok").unwrap();

    let (observer, observer_function) = observer_module(&mut sched);

    // The observer accepts only stop, preserving the actual reply for inspection.
    let requester_pid = sched.spawn_activated_module(
        observer,
        EntryPoint {
            function: observer_function,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Spawn the target: also waits for a message (so the signal lands on a
    // parked process that needs to be woken).
    let target_pid = sched.spawn_activated_module(
        module.clone(),
        EntryPoint {
            function: func_idx.clone(),
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Run both processes once to let them park at Wait.
    for _ in 0..2 {
        sched.run_one();
    }

    // Both must now be Waiting.
    assert!(
        matches!(
            sched.test_with_resident(&requester_pid, |process| process.status.clone()),
            Some(dreamvm_process::ProcessStatus::Waiting)
        ),
        "requester must be parked (Waiting) before signal injection"
    );
    assert!(
        matches!(
            sched.test_with_resident(&target_pid, |process| process.status.clone()),
            Some(dreamvm_process::ProcessStatus::Waiting)
        ),
        "target must be parked (Waiting) before signal injection"
    );

    let collections_before = sched.vm_registries().gc_accounting.totals().0;
    assert!(sched.test_request_major_gc(&target_pid, &requester_pid, 42));

    // Wake the target so it picks up the signal at its next LoopRec.
    sched.wake_for_signal(target_pid.clone());

    // Drive until the target finishes (its receive gets no message; the signal
    // drain delivers the reply to the requester but the target stays parked).
    // We just need the drain to run, one slot is enough.
    // The target stays Waiting (no message for it); that is fine.
    sched.run_one();

    let all_msgs = await_messages(&mut sched, &requester_pid, 1);
    let collections_after = sched.vm_registries().gc_accounting.totals().0;
    assert_eq!(
        collections_after,
        collections_before + 1,
        "the target must be collected before success is observable"
    );

    assert_eq!(all_msgs.len(), 1, "exactly one GC reply is published");
    assert_system_task_reply(&all_msgs[0], "garbage_collect", 42, "true");
    let entry = sched
        .prepare_selected_direct_entry(func_idx, &[erly_etf::Term::Atom(Atom::known("stop"))])
        .expect("restore observed reply for the real receive");
    assert!(sched.test_deliver_owned_message(
        &requester_pid,
        entry.args.into_iter().next().expect("one restored message")
    ));

    // Now wake the requester (it has a message) and run it to completion.
    sched.wake_for_signal(requester_pid.clone());
    let mut requester_exited = false;
    for _ in 0..10 {
        match sched.run_one() {
            RunResult::Exited(ref p, _, _) if p == &requester_pid => {
                requester_exited = true;
                break;
            }
            _ => continue,
        }
    }
    assert!(
        requester_exited,
        "requester must exit after receiving the GC result"
    );
}

#[test]
fn check_process_code_system_task_uses_target_owned_scan_and_tagged_reply() {
    let mut sched = make_scheduler();
    let (module, func_idx) = receive_any_module(&mut sched);
    let (observer, observer_function) = observer_module(&mut sched);
    let requester_pid = sched.spawn_activated_module(
        observer,
        EntryPoint {
            function: observer_function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let target_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    sched.run_one();
    sched.run_one();

    submit_system_task(
        &mut sched,
        &requester_pid,
        &target_pid,
        (77, "check_process_code", "module_without_old_generation"),
        false,
    );

    // The forwarding caller and target-owned scan run on distinct turns.
    // Observe the actual tagged reply after that selected service completes.
    let messages = await_messages(&mut sched, &requester_pid, 1);
    assert_eq!(messages.len(), 1);
    assert_system_task_reply(&messages[0], "check_process_code", 77, "false");
}

#[test]
fn taskless_process_serves_system_tasks_on_its_owner_scheduler() {
    let mut sched = make_scheduler();
    // The test-only resident admission creates the same lifecycle-only shape
    // as a runtime helper or Rust-side process: a live process record with no
    // interpreter Task.
    let requester = sched.test_admit_resident(SpawnOpts::default());
    let target = sched.test_admit_resident(SpawnOpts::default());

    let collections_before = sched.vm_registries().gc_accounting.totals().0;
    let retained_message = erly_etf::Term::List {
        elements: vec![
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::SmallInteger(7),
                erly_etf::Term::SmallInteger(8),
            ]),
            erly_etf::Term::SmallInteger(9),
        ],
        tail: Box::new(erly_etf::Term::Nil),
    };
    let entry = sched
        .prepare_selected_direct_entry(
            sched
                .atom_table()
                .intern("receive_any")
                .expect("entry atom"),
            std::slice::from_ref(&retained_message),
        )
        .expect("build retained mailbox graph");
    let message = entry.args.into_iter().next().expect("one message");
    assert!(sched.test_deliver_owned_message(&target, message));
    submit_system_task(
        &mut sched,
        &requester,
        &target,
        (101, "garbage_collect", "major"),
        false,
    );
    submit_system_task(
        &mut sched,
        &requester,
        &target,
        (102, "check_process_code", "taskless_checked_module"),
        false,
    );

    let messages = await_messages(&mut sched, &requester, 2);

    assert_eq!(
        sched.vm_registries().gc_accounting.totals().0,
        collections_before + 1,
        "GC accounting must change before the success result is observable"
    );
    #[cfg(feature = "test-observability")]
    assert_eq!(
        sched.running_process_gc_root_observation(),
        Default::default(),
        "taskless GC must not be labeled as running-process collection"
    );
    assert_eq!(
        take_messages(&mut sched, &target),
        vec![retained_message],
        "taskless GC preserves the exact compound mailbox graph"
    );
    assert_eq!(messages.len(), 2);
    assert_system_task_reply(&messages[0], "garbage_collect", 101, "true");
    assert_system_task_reply(&messages[1], "check_process_code", 102, "false");
}

#[test]
fn taskless_system_gc_publishes_trace_and_reply() {
    let mut sched = make_scheduler();
    let requester = sched.test_admit_resident(SpawnOpts::default());
    let target = sched.test_admit_resident(SpawnOpts::default());
    let tracer = sched.test_admit_resident(SpawnOpts::default());
    sched
        .test_with_resident_mut_preserving_membership(&target, |process| {
            process.flags.trace_flags |= dreamvm_trace::flags::TRACE_GC;
            process.flags.tracer = Some(tracer.clone());
        })
        .expect("taskless tracee remains present");
    let vm = sched.vm_registries();
    let mut sessions = vm.trace.write().expect("trace sessions");
    let reservation = sessions
        .reserve_selected_tracee(0, 1)
        .expect("reserve tracee");
    drop(
        sessions
            .publish_selected_tracee(
                &reservation,
                target.clone(),
                dreamvm_trace::registry::SelectedTraceePublication::Set {
                    flags: dreamvm_trace::flags::TRACE_GC,
                    association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                        dreamvm_trace::registry::SelectedTraceDestination::Process(tracer.clone()),
                    ),
                },
            )
            .expect("publish tracee"),
    );
    drop(sessions);

    submit_system_task(
        &mut sched,
        &requester,
        &target,
        (105, "garbage_collect", "major"),
        false,
    );
    let events = await_messages(&mut sched, &tracer, 2);
    let tags = events
        .iter()
        .map(|event| {
            let erly_etf::Term::Tuple(fields) = event else {
                panic!("trace must be a tuple");
            };
            let erly_etf::Term::Atom(tag) = &fields[2] else {
                panic!("trace tag must be an atom");
            };
            tag.as_str().to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(tags, ["gc_major_start", "gc_major_end"]);
    let replies = await_messages(&mut sched, &requester, 1);
    assert_system_task_reply(&replies[0], "garbage_collect", 105, "true");
}

/// OTP routes a minor system-task GC through `scheduler_gc_proc`, which runs a
/// major when `GEN_GCS(p) < MAX_GEN_GCS(p)` fails (`erl_gc.c`). With
/// `fullsweep_after` 0 a requested minor is therefore a fullsweep and leaves
/// no minor collection counted.
#[cfg(feature = "test-observability")]
#[test]
fn taskless_minor_system_gc_escalates_at_the_fullsweep_limit() {
    let mut sched = make_scheduler();
    let requester = sched.test_admit_resident(SpawnOpts::default());
    let target = sched.test_admit_resident(SpawnOpts::default());
    sched.test_with_resident_ops(|ops| ops.set_fullsweep_after(&target, 0));
    submit_system_task(
        &mut sched,
        &requester,
        &target,
        (104, "garbage_collect", "minor"),
        false,
    );

    let messages = await_messages(&mut sched, &requester, 1);

    assert_system_task_reply(&messages[0], "garbage_collect", 104, "true");
    let observation = sched
        .test_selected_process_heap_observation(&target)
        .expect("taskless target remains alive");
    assert_eq!(
        observation.minor_gcs, 0,
        "a minor request past fullsweep_after must run as a major collection"
    );
}

#[test]
fn slot_local_signal_wake_serves_a_taskless_targets_system_task() {
    for (request_id, tag, payload, expected) in [
        (201, "garbage_collect", "major", "true"),
        (
            202,
            "check_process_code",
            "taskless_checked_module",
            "false",
        ),
    ] {
        let mut sched = make_scheduler();
        let target = sched.test_admit_resident(SpawnOpts::default());
        let (module, function) = request_system_task_module(&mut sched);
        let entry = system_task_entry(&sched, function, &target, request_id, tag, payload);
        let requester = sched.spawn_activated_module(module, entry, SpawnOpts::default());

        let result = sched.run_one();
        assert!(
            matches!(
                result,
                RunResult::Waiting(ref pid) | RunResult::Yielded(ref pid)
                    if pid == &requester
            ),
            "the requester must remain live after issuing {tag}: {result:?}"
        );
        let reply = await_return(&mut sched, &requester);
        assert_system_task_reply(&reply, tag, request_id, expected);
        assert_eq!(
            sched
                .test_with_resident(&target, |process| process.pending_signal_len())
                .expect("taskless target remains alive"),
            0,
            "the taskless target must drain the signal queued by {tag}"
        );
    }
}

#[test]
fn slot_local_signal_wake_keeps_pending_spawn_work_parked() {
    let mut sched = make_scheduler();
    let erlang = sched.atom_table().intern("erlang").expect("erlang atom");
    let node = sched.atom_table().intern("node").expect("node atom");
    let child = sched
        .test_admit_pending_beam(
            SpawnOpts::default(),
            SpawnIntent::Mfa {
                module: erlang,
                function: node,
                args: Vec::new(),
            },
        )
        .expect("pending BEAM child admission");
    let (module, function) = request_system_task_module(&mut sched);
    let entry = system_task_entry(&sched, function, &child, 203, "garbage_collect", "major");
    let requester = sched.spawn_activated_module(module, entry, SpawnOpts::default());

    let first = sched.run_one();
    assert!(
        matches!(
            first,
            RunResult::Waiting(ref pid) | RunResult::Yielded(ref pid) if pid == &requester
        ),
        "the requester must remain live after issuing the system task: {first:?}"
    );
    let (child_status, pending_signals) = sched
        .test_with_resident(&child, |process| {
            (process.status.clone(), process.pending_signal_len())
        })
        .expect("spawn-intent activation keeps the child alive");
    assert_eq!(child_status, ProcessStatus::Runnable);
    assert_eq!(
        pending_signals, 1,
        "PendingSpawn must retain the system task for its installed interpreter task"
    );
    assert_eq!(
        sched
            .test_with_resident(&requester, |process| process.inbox.message_len())
            .expect("requester remains alive"),
        0,
        "PendingSpawn must not answer through the taskless fallback"
    );

    let reply = await_return_with_target(&mut sched, &requester, Some(&child));
    assert_system_task_reply(&reply, "garbage_collect", 203, "true");
}

#[test]
fn taskless_exit_ahead_of_system_gc_fails_without_collecting() {
    let mut sched = make_scheduler();
    let requester = sched.test_admit_resident(SpawnOpts::default());
    let target = sched.test_admit_resident(SpawnOpts::default());
    let collections_before = sched.vm_registries().gc_accounting.totals().0;
    submit_system_task(
        &mut sched,
        &requester,
        &target,
        (103, "garbage_collect", "major"),
        true,
    );

    let messages = await_messages(&mut sched, &requester, 1);

    assert!(!sched.test_contains_resident(&target));
    assert_eq!(
        sched.vm_registries().gc_accounting.totals().0,
        collections_before,
        "an older fatal exit must prevent the later GC task from running"
    );
    assert_eq!(messages.len(), 1);
    assert_system_task_reply(&messages[0], "garbage_collect", 103, "false");
}

fn assert_system_task_reply(message: &erly_etf::Term, tag: &str, id: i64, result: &str) {
    let erly_etf::Term::Tuple(reply) = message else {
        panic!("system-task reply must be a tuple: {message:?}");
    };
    assert_eq!(reply.len(), 3);
    assert!(matches!(&reply[0], erly_etf::Term::Atom(atom) if atom.as_str() == tag));
    let actual_id = match &reply[1] {
        erly_etf::Term::SmallInteger(value) => i64::from(*value),
        erly_etf::Term::Integer(value) => i64::from(*value),
        other => panic!("request id must be an integer: {other:?}"),
    };
    assert_eq!(actual_id, id);
    assert!(matches!(&reply[2], erly_etf::Term::Atom(atom) if atom.as_str() == result));
}

// ---------------------------------------------------------------------------
// A completed system task drops its reply when the requester has died.
//
// The target must still perform the work, but delivering its result to a pid
// that is no longer live is an ordinary dropped send. The dead-target contract
// is covered separately at the request-system-task BIF boundary.
// ---------------------------------------------------------------------------

#[test]
fn system_task_reply_to_dead_requester_is_dropped() {
    let mut sched = make_scheduler();

    // Spawn a requester that waits for a message.
    let (module, func_idx) = receive_any_module(&mut sched);
    let requester_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Park the requester.
    sched.run_one();

    let dead_requester = sched
        .vm_identity_domain()
        .mint_pid(9999, 0)
        .expect("valid absent local requester");
    submit_system_task(
        &mut sched,
        &dead_requester,
        &requester_pid,
        (99, "garbage_collect", "major"),
        false,
    );

    // The requester's mailbox must remain empty (no self-delivery).
    assert_eq!(
        sched
            .test_with_resident(&requester_pid, |process| process.inbox.message_len())
            .expect("requester still alive"),
        0,
        "dead-requester system task must not put any message in the requester's mailbox"
    );
}

// ---------------------------------------------------------------------------
// Test 6 (BL-STDLIB-01): `kill` reason bypasses trap_exit.
//
// Scenario:
//   1. Spawn a process running `receive _ -> ok end` with trap_exit = true.
//   2. Run one slot: process parks (Waiting).
//   3. Push Signal::Exit { reason: ExitReason::Kill, link_exit: false }.
//      ExitReason::Kill maps from the atom `kill`; the scheduler's drain
//      must NOT convert this to a mailbox message even though trap_exit = true.
//   4. Call wake_for_signal.
//   5. Run one more slot: LoopRec drains the Kill signal; despite trap_exit,
//      the process dies with reason `killed` (OTP maps Kill -> killed at the
//      exception-raise site).
//
// OTP: `handle_exit_signal` in `erl_proc_sig_queue.c:4633`, the Kill branch
// at line 4741 is taken BEFORE the `trap_exit` check at line 4741 so that
// `kill` is untrappable.  The exit reason in the resulting exception is `killed`
// (the atom), not `kill`.
// OTP `bif.c` `exit_2` line 1862; `erl_proc_sig_queue.c` `am_kill` handling.
// ---------------------------------------------------------------------------

#[test]
fn signal_drain_kill_bypasses_trap_exit() {
    let mut sched = make_scheduler();
    let (module, func_idx) = receive_any_module(&mut sched);

    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Enable trap_exit, the Kill signal must bypass it.
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.flags.trap_exit = true;
        })
        .expect("target must be resident");

    // Slot 1: process parks, trap_exit does not prevent parking.
    let slot1 = sched.run_one();
    assert!(
        matches!(slot1, RunResult::Waiting(ref p) if p == &pid),
        "trap_exit process must park on empty receive; got: {:?}",
        slot1
    );

    let (observer, reference) = monitor_target(&mut sched, &pid);

    // Push a Kill exit signal: reason `kill` atom -> ExitReason::Kill.
    let from = dummy_sender_pid(&sched, 994);
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.push_signal(Signal::Exit {
                origin: ResidentSignalExitOrigin::LocalSource,
                from,
                reason: ExitReason::Kill,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("target must be resident");

    sched.wake_for_signal(pid.clone());

    // Slot 2: LoopRec drains the Kill signal; despite trap_exit = true,
    // the process must die.  OTP maps ExitReason::Kill -> reason `killed`
    // at the exception site.
    assert_terminal_reason(&mut sched, &pid, &observer, &reference, "killed");

    assert!(
        !sched.test_contains_resident(&pid),
        "kill-signalled process must be removed from resident storage"
    );
}
