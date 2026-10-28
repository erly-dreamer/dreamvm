//! Fiber processes integrated with the production scheduler.
//!
//! These tests drive the token-keyed
//! bootstrap registry + synthetic `dreamvm_fiber:boot/1` entry
//! (`dreamvm_sched::fiber`), the fiber-aware branch of `resume_completed_traps`
//! (the ambient channel + `fiber_park` gating), and the shared trap-resolution
//! tail. A fiber body is a raw corosensei coroutine that speaks the ambient
//! channel directly; every proof keeps a CPU-bound co-runner sibling alive.
//!
//! Coverage:
//! - `fiber_sleeps_scheduler_moves_on_then_resumes_with_heap_term`: park on a
//!   sleep, the sibling runs during the park, resume builds + returns a heap term.
//! - `killing_a_parked_fiber_runs_stack_destructors`: the real `exit_process`
//!   kill path drops the trap and force-unwinds the suspended stack.
//! - `fiber_body_panic_is_isolated_as_rust_panic_exit`: a body panic surfaces as
//!   a `{rust_panic, Msg}` abnormal exit; the scheduler survives.
//! - `fiber_missing_park_desire_is_isolated_as_process_exit`: a malformed raw
//!   test coroutine cannot unwind the scheduler when it yields without a park.
//! - `fiber_recv_any_resolves_on_message_arrival`: a `MailboxAny` park resolved
//!   by a real send (head-of-queue, bare term).
//! - `in_slot_beam_send_resumes_the_fiber_instead_of_its_bytecode_tail`: a real
//!   `.beam` sender wakes a long-lived fiber without scheduling its synthetic
//!   return instruction.
//! - `fiber_recv_refs_resolves_on_watched_reply`: a `MailboxRefs` park resolved
//!   through the A5 machinery, with the `{ok, Msg}` wrap unwrapped at the boundary.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_error::TrapCompletion;
use dreamvm_fiber::{
    DEFAULT_STACK_BYTES, Desire, FiberBuild, FiberFuture, Resume, TestCoroutine, channel,
};
use dreamvm_ir::lower;
use dreamvm_process::{ExitReason, FiberPark, ProcessPriority, ProcessStatus, SpawnOpts};
use dreamvm_sched::fiber::spawn_fiber;
use dreamvm_sched::{
    ChildConfig, ChildPlan, EntryPoint, RunResult, Scheduler, SchedulerExitReason,
    SchedulerRunError,
};
use dreamvm_term::OwnedTerm;
use erly_etf::Term as EtfTerm;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn test_fiber(coroutine: TestCoroutine, label: &str) -> FiberFuture {
    FiberFuture::new(coroutine, label.to_owned())
}

/// A scheduler with the `fairness_balanced:spin/1` fixture loaded as the
/// co-runner. The fiber tier (bootstrap BIF + synthetic `dreamvm_fiber:boot/1`
/// module) is baked into every `Scheduler` at construction, so no explicit
/// wiring is needed. Returns `(scheduler, sibling_module)`.
fn build_fiber_sched() -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let atom_table = AtomTable::default();
    let bytes = dreamvm_test_fixtures::fixture_bytes("fairness_balanced");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let sibling = lower(&repr, &bif_table).expect("lower fairness_balanced");

    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    let sibling = sched
        .activate_portable_module(Arc::new(sibling))
        .expect("fairness sibling activates");
    (sched, sibling)
}

/// A fiber scheduler plus a real `.beam` sender. `trace_events:send_msg/2`
/// executes the ordinary `!` opcode inside a scheduler slot, exercising the
/// in-slot wake drain rather than the host/table delivery path used by most
/// fiber tests.
fn build_fiber_sched_with_sender() -> (
    Scheduler,
    Arc<ActivatedExecutionModule>,
    Arc<ActivatedExecutionModule>,
) {
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let atom_table = AtomTable::default();

    let sibling_repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fairness_balanced"))
            .expect("parse fairness_balanced beam");
    let sibling = lower(&sibling_repr, &bif_table).expect("lower fairness_balanced");

    let sender_repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("trace_events"))
            .expect("parse trace_events beam");
    let sender = lower(&sender_repr, &bif_table).expect("lower trace_events");

    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    let sibling = sched
        .activate_portable_module(Arc::new(sibling))
        .expect("fairness sibling activates");
    let sender = sched
        .activate_portable_module(Arc::new(sender))
        .expect("BEAM sender activates");
    (sched, sibling, sender)
}

/// Spawn the CPU-bound `fairness_balanced:spin/1` sibling so the run queue stays
/// non-empty and `resume_completed_traps` keeps polling the fiber's trap.
fn spawn_sibling(
    sched: &mut Scheduler,
    sibling: &Arc<ActivatedExecutionModule>,
    count: i64,
) -> dreamvm_term::Pid {
    let spin = sched.atom_table().intern("spin").expect("intern spin");
    sched.spawn_activated_module(
        Arc::clone(sibling),
        EntryPoint {
            function: spin,
            args: vec![OwnedTerm::portable_small(count).unwrap()],
        },
        SpawnOpts::default(),
    )
}

fn atom(s: &[u8]) -> OwnedTerm {
    OwnedTerm::portable_atom(erly_symbols::Atom::from_utf8(s).expect("ascii atom"))
}

/// Build the compound result in the actual destination heap at resume.
fn fiber_ok_99() -> TrapCompletion {
    TrapCompletion::Resume(dreamvm_error::resume::return_build(|builder| {
        let tag = builder.atom(erly_symbols::Atom::known("fiber_ok"))?;
        let value = builder.small(99)?;
        let result = builder.tuple(&[tag, value])?;
        builder.select_result(result)
    }))
}

fn term_is_fiber_ok_99(t: &EtfTerm) -> bool {
    let EtfTerm::Tuple(e) = t else {
        return false;
    };
    e.len() == 2
        && matches!(&e[0], EtfTerm::Atom(a) if a.as_str() == "fiber_ok")
        && matches!(&e[1], EtfTerm::SmallInteger(99))
}

fn term_is_rust_panic(t: &EtfTerm) -> bool {
    let EtfTerm::Tuple(e) = t else {
        return false;
    };
    e.len() == 2 && matches!(&e[0], EtfTerm::Atom(a) if a.as_str() == "rust_panic")
}

fn project(value: OwnedTerm) -> EtfTerm {
    dreamvm_etf::owned_to_etf(value).expect("project canonical owned result")
}

fn install_receive_trace(
    sched: &mut Scheduler,
    tracee: &dreamvm_term::Pid,
    tracer: &dreamvm_term::Pid,
) {
    let flags = dreamvm_trace::flags::TRACE_RECEIVE;
    sched
        .test_with_resident_mut_preserving_membership(tracee, |process| {
            process.flags.trace_flags |= flags;
            process.flags.tracer = Some(tracer.clone());
        })
        .expect("receive tracee is resident");
    let vm = sched.vm_registries();
    let mut trace = vm.trace.write().expect("canonical trace registry");
    let reservation = trace
        .reserve_selected_tracee(0, 1)
        .expect("admit receive association");
    drop(
        trace
            .publish_selected_tracee(
                &reservation,
                tracee.clone(),
                dreamvm_trace::registry::SelectedTraceePublication::Set {
                    flags,
                    association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                        dreamvm_trace::registry::SelectedTraceDestination::Process(tracer.clone()),
                    ),
                },
            )
            .expect("publish original receive association"),
    );
}

fn take_events(sched: &mut Scheduler, pid: &dreamvm_term::Pid) -> Vec<EtfTerm> {
    let mut events = Vec::new();
    while let Some(event) = sched
        .test_take_mailbox_message(pid)
        .expect("take traced message")
    {
        events.push(project(event));
    }
    events
}

/// Publish compound test input through this scheduler's actual fiber resume
/// destination. The result retains this VM's provenance without another owner.
fn owned_input(sched: &mut Scheduler, completion: TrapCompletion) -> OwnedTerm {
    let coroutine = TestCoroutine::new(move |_yielder, ()| completion);
    let pid = spawn_fiber(sched, test_fiber(coroutine, "input-producer"));
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(exited, SchedulerExitReason::Normal, value) if exited == pid => {
                return value;
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("input producer raised: {error:?}");
            }
            _ => {}
        }
    }
    panic!("canonical input producer did not complete in 2000 slots");
}

// ===========================================================================
// (1) sleep-park-resume-complete: the scheduler moves on during the park, then
//     the resume builds a heap term that survives to the exit value.
// ===========================================================================
#[test]
fn fiber_sleeps_scheduler_moves_on_then_resumes_with_heap_term() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let sibling = spawn_sibling(&mut sched, &sibling_mod, 2_000_000);

    // compute -> sleep 5ms -> resume -> build {fiber_ok, 99} -> return.
    let coroutine = TestCoroutine::new(|yielder, ()| -> TrapCompletion {
        assert!(matches!(channel::take_resume(), Resume::Start));
        channel::record_desire(Desire::SleepMs(5));
        yielder.suspend(());
        assert!(matches!(channel::take_resume(), Resume::TimerFired));
        fiber_ok_99()
    });
    let fiber_pid = spawn_fiber(&mut sched, test_fiber(coroutine, "sleeper"));

    let mut parked = false;
    let mut sibling_slots_during_park = 0usize;
    let mut exit_val: Option<EtfTerm> = None;

    for _ in 0..200_000 {
        if !parked
            && sched
                .test_with_resident(&fiber_pid, |p| {
                    p.status == ProcessStatus::TrapWaiting && p.fiber_park().is_some()
                })
                .unwrap_or(false)
        {
            parked = true;
        }
        match sched.run_one() {
            RunResult::Exited(p, reason, val) if p == fiber_pid => {
                assert!(
                    matches!(reason, SchedulerExitReason::Normal),
                    "fiber must exit normally; got {reason:?}"
                );
                exit_val = Some(project(val));
                break;
            }
            RunResult::Yielded(p) | RunResult::Exited(p, _, _)
                if p == sibling && parked && exit_val.is_none() =>
            {
                sibling_slots_during_park += 1;
            }
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            _ => {}
        }
    }

    assert!(parked, "fiber never parked on the sleep");
    // The non-blocking claim needs AT LEAST ONE sibling slot during the park
    // (a scheduler blocked by the parked fiber gives it ZERO). Requiring >=2
    // coupled SLOT COUNT to WALL TIME: under full-sweep CPU starvation the
    // wall-clock sleep deadline expires before the sibling's second slot and
    // the stronger assertion flakes (caught on the 2026-07-12 integration
    // sweep; passes isolated).
    assert!(
        sibling_slots_during_park >= 1,
        "scheduler did not move on: sibling ran {sibling_slots_during_park} slots during the park"
    );
    let val = exit_val.expect("fiber never exited");
    assert!(
        term_is_fiber_ok_99(&val),
        "fiber result must be the heap term {{fiber_ok, 99}} built at resume; got {val:?}"
    );
}

// ===========================================================================
// (2) kill-mid-suspend: the real exit_process kill path drops pending_trap ->
//     FiberFuture::Drop force-unwinds the suspended stack -> destructors run.
// ===========================================================================
static DROPS: AtomicUsize = AtomicUsize::new(0);
static GUARD_ENTERED: AtomicBool = AtomicBool::new(false);

struct DropProbe;
impl Drop for DropProbe {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

struct CapturedDrop(Arc<AtomicBool>);

impl Drop for CapturedDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn reaping_before_fiber_bootstrap_drops_the_deposited_future() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let spin = sched.atom_table().intern("spin").expect("intern spin");
    let sibling = sched.spawn_activated_module(
        sibling_mod,
        EntryPoint {
            function: spin,
            args: vec![OwnedTerm::portable_small(2_000_000).unwrap()],
        },
        SpawnOpts {
            priority: Some(ProcessPriority::High),
            ..SpawnOpts::default()
        },
    );

    // Complete cold entry materialization before observing priority service.
    let mut sibling_ready = false;
    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::Yielded(pid) if pid == sibling => {
                sibling_ready = true;
                break;
            }
            RunResult::Waiting(pid) if pid == sibling => {}
            RunResult::Drained => std::thread::yield_now(),
            other => panic!("sibling startup failed: {other:?}"),
        }
    }
    assert!(sibling_ready, "high-priority sibling never became ready");

    let dropped = Arc::new(AtomicBool::new(false));
    let captured = CapturedDrop(Arc::clone(&dropped));
    let (pid_tx, pid_rx) = std::sync::mpsc::channel();
    let (continue_tx, continue_rx) = std::sync::mpsc::channel();
    let plan = ChildPlan::new(
        SpawnOpts::default(),
        Box::new(move |admission, mut runtime_receiver| {
            let coroutine = TestCoroutine::new(move |_yielder, ()| -> TrapCompletion {
                let _runtime = runtime_receiver
                    .take_if_active()
                    .expect("a fiber body starts only after exact activation");
                let _captured = captured;
                let _ = channel::take_resume();
                TrapCompletion::Resume(dreamvm_error::resume::return_owned(atom(b"never_polled")))
            });
            let seat = admission.seat_fiber(
                test_fiber(coroutine, "cancelled-before-bootstrap"),
                ChildConfig::new("test-fiber"),
            )?;
            pid_tx
                .send(seat.pid().clone())
                .expect("test receives fiber pid");
            continue_rx.recv().expect("reply-drop barrier remains live");
            Ok(seat)
        }),
    );
    let (request, reply) = dreamvm_sched::SpawnChildRequest::new_blocking(plan);
    sched
        .spawn_child_sender()
        .send(request)
        .expect("scheduler holds spawn receiver");

    let dropper = std::thread::spawn(move || {
        let pid = pid_rx.recv().expect("factory reports fiber pid");
        drop(reply);
        continue_tx
            .send(())
            .expect("builder still waits for reply cancellation");
        pid
    });

    // The request is owner-accepted before its receiver disappears. Failed
    // delivery closes the exact Pending generation in this same drain, before
    // strict priority gives the slot to the existing high-priority process.
    let slot = sched.run_one();
    let fiber_pid = dropper.join().expect("reply dropper does not panic");

    assert!(
        !sched.test_with_resident_ops(|residents| residents.is_alive(&fiber_pid)),
        "cancelled child must close in the acceptance drain: fiber={fiber_pid:?}, sibling={sibling:?}, slot={slot:?}"
    );
    assert!(
        dropped.load(Ordering::SeqCst),
        "reaping an unbootstrapped fiber must drop its captured resources: fiber={fiber_pid:?}, sibling={sibling:?}, slot={slot:?}"
    );
    assert!(
        matches!(&slot, RunResult::Yielded(pid) if pid == &sibling),
        "the high-priority sibling must run after same-drain startup close: sibling={sibling:?}, fiber={fiber_pid:?}, slot={slot:?}"
    );
}

#[test]
fn killing_a_parked_fiber_runs_stack_destructors() {
    DROPS.store(0, Ordering::SeqCst);
    GUARD_ENTERED.store(false, Ordering::SeqCst);

    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 4_000_000);

    // Park with a Drop-instrumented local live across the suspend.
    let coroutine = TestCoroutine::new(|yielder, ()| -> TrapCompletion {
        GUARD_ENTERED.store(true, Ordering::SeqCst);
        let _guard = DropProbe;
        let _ = channel::take_resume();
        channel::record_desire(Desire::MailboxAny { deadline_ms: None });
        yielder.suspend(());
        unreachable!("the test kills the fiber while it is parked");
    });
    let fiber_pid = spawn_fiber(&mut sched, test_fiber(coroutine, "guarded"));

    // Drive until the body has actually run (its DropProbe is live on the parked
    // stack): merely installing the trap is not enough; the body first runs
    // inside the first fiber poll, one or more slots later.
    let mut ready = false;
    for _ in 0..2_000 {
        let _ = sched.run_one();
        let entered = GUARD_ENTERED.load(Ordering::SeqCst);
        let parked = sched
            .test_with_resident(&fiber_pid, |p| {
                p.status == ProcessStatus::TrapWaiting && p.pending_trap.is_some()
            })
            .unwrap_or(false);
        if entered && parked {
            ready = true;
            break;
        }
    }
    assert!(
        ready,
        "fiber body never ran while parked (guard not yet on the stack)"
    );
    assert_eq!(
        DROPS.load(Ordering::SeqCst),
        0,
        "guard must still be alive on the parked fiber stack"
    );

    // THE REAL KILL PATH: exit_process removes the process, dropping its
    // pending_trap -> the FiberFuture -> the corosensei coroutine. Dropping a
    // suspended coroutine force-unwinds its stack, running the DropProbe.
    sched.terminate_process(&fiber_pid, ExitReason::Kill);
    // The close transaction can retain the parked stack until its next drive.
    for _ in 0..200_000 {
        if !sched.test_contains_resident(&fiber_pid) {
            break;
        }
        let _ = sched.run_one();
    }

    assert!(
        !sched.test_contains_resident(&fiber_pid),
        "process must be gone after exit_process"
    );
    assert_eq!(
        DROPS.load(Ordering::SeqCst),
        1,
        "killing the parked fiber must force-unwind its stack and run the DropProbe"
    );
}

#[test]
fn killing_a_fiber_that_catches_unwind_in_a_loop_does_not_spin_scheduler() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let sibling = spawn_sibling(&mut sched, &sibling_mod, 4_000_000);

    let entered = Arc::new(AtomicBool::new(false));
    let entered_body = Arc::clone(&entered);
    let build = FiberBuild {
        label: "catch-unwind-worker-loop".to_owned(),
        stack_bytes: DEFAULT_STACK_BYTES,
        on_init_ack: None,
        on_pre_ack_fault: None,
    };
    let future = FiberFuture::from_body(build, move |fiber| {
        entered_body.store(true, Ordering::SeqCst);
        loop {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                fiber.sleep(Duration::from_secs(100));
            }));
        }
    })
    .expect("the fiber stack allocates");

    let fiber_pid = spawn_fiber(&mut sched, future);

    // Drive until the fiber has run and parked in sleep.
    let mut ready = false;
    for _ in 0..2_000 {
        let _ = sched.run_one();
        let body_ran = entered.load(Ordering::SeqCst);
        let parked = sched
            .test_with_resident(&fiber_pid, |p| {
                p.status == ProcessStatus::TrapWaiting && p.pending_trap.is_some()
            })
            .unwrap_or(false);
        if body_ran && parked {
            ready = true;
            break;
        }
    }
    assert!(ready, "fiber never reached parked state in sleep");

    // Terminating the fiber via kill drops pending_trap. The fiber body swallows
    // teardown unwinds in a loop, but FiberFuture::drop bounds re-park attempts,
    // leaks the coroutine stack, and returns rather than spinning the scheduler thread.
    sched.terminate_process(&fiber_pid, ExitReason::Kill);

    // The scheduler must cleanly reclaim the process and continue scheduling the sibling.
    let mut sibling_ran_after_kill = false;
    for _ in 0..200_000 {
        if !sched.test_contains_resident(&fiber_pid) {
            match sched.run_one() {
                RunResult::Yielded(pid) if pid == sibling => {
                    sibling_ran_after_kill = true;
                    break;
                }
                RunResult::Waiting(pid) if pid == sibling => {}
                RunResult::Drained => std::thread::yield_now(),
                _ => {}
            }
        } else {
            let _ = sched.run_one();
        }
    }

    assert!(
        !sched.test_contains_resident(&fiber_pid),
        "process must be gone after exit_process"
    );
    assert!(
        sibling_ran_after_kill,
        "the sibling process must keep scheduling after rogue fiber teardown"
    );
}

// ===========================================================================
// (3) body-panic: FiberFuture::poll catches it -> {rust_panic, Msg} abnormal
//     exit; the scheduler SURVIVES (the drive loop keeps running).
// ===========================================================================
#[test]
fn fiber_body_panic_is_isolated_as_rust_panic_exit() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 4_000_000);

    // compute -> sleep 1ms -> resume -> panic.
    let coroutine = TestCoroutine::new(|yielder, ()| -> TrapCompletion {
        let _ = channel::take_resume();
        channel::record_desire(Desire::SleepMs(1));
        yielder.suspend(());
        let _ = channel::take_resume();
        panic!("smoke me a kipper");
    });
    let fiber_pid = spawn_fiber(&mut sched, test_fiber(coroutine, "panicky"));

    // The abnormal exit reason -- observed either as the process exiting Abnormal
    // (through the shared trap tail) or as the exception surfacing out of the
    // slot. Either way, reaching here proves run_one did not itself unwind.
    let mut reason_term: Option<EtfTerm> = None;
    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::Exited(p, SchedulerExitReason::Abnormal(r), _) if p == fiber_pid => {
                reason_term = Some(project(r));
                break;
            }
            RunResult::Exited(p, reason, _) if p == fiber_pid => {
                panic!("fiber panic must exit ABNORMALLY, got {reason:?}");
            }
            RunResult::Exception(p, SchedulerRunError::OwnedUncaughtException(exc))
                if p == fiber_pid =>
            {
                reason_term = Some(project(exc.into_parts().2));
                break;
            }
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            _ => {}
        }
    }

    let reason = reason_term.expect("fiber never exited with a reason");
    assert!(
        term_is_rust_panic(&reason),
        "panic must surface as {{rust_panic, Msg}}; got {reason:?}"
    );
    assert!(
        !sched.test_contains_resident(&fiber_pid),
        "panicked fiber process must be gone from the table"
    );
}

#[test]
fn fiber_missing_park_desire_is_isolated_as_process_exit() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let sibling = spawn_sibling(&mut sched, &sibling_mod, 4_000_000);

    // Only the doc-hidden raw test constructor can yield outside a `Fiber`
    // verb. Production bodies record a Desire before every suspension.
    let coroutine = TestCoroutine::new(|yielder, ()| -> TrapCompletion {
        assert!(matches!(channel::take_resume(), Resume::Start));
        yielder.suspend(());
        unreachable!("the malformed yield must terminate the fiber")
    });
    let fiber_pid = spawn_fiber(&mut sched, test_fiber(coroutine, "missing-park"));

    let mut reason_term = None;
    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::Exited(p, SchedulerExitReason::Abnormal(reason), _) if p == fiber_pid => {
                reason_term = Some(project(reason));
                break;
            }
            RunResult::Exited(p, reason, _) if p == fiber_pid => {
                panic!("malformed fiber must exit abnormally, got {reason:?}");
            }
            RunResult::Exception(p, SchedulerRunError::OwnedUncaughtException(exc))
                if p == fiber_pid =>
            {
                reason_term = Some(project(exc.into_parts().2));
                break;
            }
            _ => {}
        }
    }

    let reason = reason_term.expect("malformed fiber never exited");
    assert!(
        term_is_rust_panic(&reason),
        "protocol fault must use the bounded native-fault reason; got {reason:?}"
    );
    assert!(
        !sched.test_contains_resident(&fiber_pid),
        "malformed fiber process must be removed"
    );
    let mut sibling_ran_after_fault = false;
    for _ in 0..8 {
        if matches!(sched.run_one(), RunResult::Yielded(p) if p == sibling) {
            sibling_ran_after_fault = true;
            break;
        }
    }
    assert!(
        sibling_ran_after_fault,
        "the scheduler must keep driving its sibling after the malformed fiber"
    );
}

// ===========================================================================
// (4) recv-any: a MailboxAny park resolved by a real message arrival. Head of
//     queue, BARE term (the take-first arm, not A5's ref-scan).
// ===========================================================================
#[test]
fn fiber_recv_any_resolves_on_message_arrival() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 4_000_000);

    let coroutine = TestCoroutine::new(|yielder, ()| -> TrapCompletion {
        let _ = channel::take_resume();
        channel::record_desire(Desire::MailboxAny { deadline_ms: None });
        yielder.suspend(());
        match channel::take_resume() {
            Resume::Message(t) => TrapCompletion::Resume(dreamvm_error::resume::return_owned(t)), // echo the received message as the result
            other => panic!("expected a message, got {other:?}"),
        }
    });
    let fiber_pid = spawn_fiber(&mut sched, test_fiber(coroutine, "receiver"));
    let tracer_pid = sched.test_admit_resident(SpawnOpts::default());
    install_receive_trace(&mut sched, &fiber_pid, &tracer_pid);

    // Drive until parked on recv-any.
    let mut parked = false;
    for _ in 0..2_000 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&fiber_pid, |p| {
                p.status == ProcessStatus::TrapWaiting
                    && matches!(p.fiber_park(), Some(FiberPark::RecvAny { .. }))
            })
            .unwrap_or(false)
        {
            parked = true;
            break;
        }
    }
    assert!(parked, "fiber never parked on recv-any");
    // The first post-yield publication gives the scheduler one immediate
    // readiness check for a message that may already have been queued. After
    // that check finds nothing, the fiber must become event-driven.
    let _ = sched.run_one();
    assert!(
        !sched.has_pollable_traps(),
        "an idle mailbox-parked fiber must leave the trap poll set until an event wakes it"
    );
    assert!(
        !sched.has_pollable_traps(),
        "an idle mailbox-parked fiber must not keep the outer scheduler drive loop busy"
    );

    // A real send lands in the fiber's mailbox.
    let msg = atom(b"hello_fiber");
    assert!(
        sched.test_deliver_owned_message(&fiber_pid, msg),
        "send to the parked fiber must succeed"
    );

    let mut val: Option<EtfTerm> = None;
    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::Exited(p, reason, v) if p == fiber_pid => {
                assert!(
                    matches!(reason, SchedulerExitReason::Normal),
                    "got {reason:?}"
                );
                val = Some(project(v));
                break;
            }
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            _ => {}
        }
    }
    let val = val.expect("fiber never exited after the message arrived");
    assert!(
        matches!(&val, EtfTerm::Atom(a) if a.as_str() == "hello_fiber"),
        "fiber must echo the received message (bare term); got {val:?}"
    );
    let trace_events = take_events(&mut sched, &tracer_pid);
    assert!(
        trace_events.iter().any(|event| {
            matches!(event, EtfTerm::Tuple(e)
                if e.len() == 4
                    && matches!(&e[2], EtfTerm::Atom(a)
                        if a.as_str() == "receive")
                    && matches!(&e[3], EtfTerm::Atom(a)
                        if a.as_str() == "hello_fiber"))
        }),
        "fiber receive trace event missing: {trace_events:?}"
    );
}

#[test]
fn in_slot_beam_send_resumes_the_fiber_instead_of_its_bytecode_tail() {
    let (mut sched, sibling_mod, sender_mod) = build_fiber_sched_with_sender();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 4_000_000);

    // Stay alive across the first message. The production doc watcher has this
    // shape: receive, handle, and park on the next receive.
    let coroutine = TestCoroutine::new(|yielder, ()| -> TrapCompletion {
        assert!(matches!(channel::take_resume(), Resume::Start));
        channel::record_desire(Desire::MailboxAny { deadline_ms: None });
        yielder.suspend(());
        assert!(matches!(channel::take_resume(), Resume::Message(_)));

        channel::record_desire(Desire::MailboxAny { deadline_ms: None });
        yielder.suspend(());
        match channel::take_resume() {
            Resume::Message(message) => {
                TrapCompletion::Resume(dreamvm_error::resume::return_owned(message))
            }
            other => panic!("expected the second message, got {other:?}"),
        }
    });
    let fiber_pid = spawn_fiber(&mut sched, test_fiber(coroutine, "in_slot_receiver"));

    for _ in 0..2_000 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&fiber_pid, |process| {
                matches!(process.fiber_park(), Some(FiberPark::RecvAny { .. }))
            })
            .unwrap_or(false)
        {
            break;
        }
    }
    let _ = sched.run_one();
    assert!(!sched.has_pollable_traps());

    // Unlike `ProcessTable::deliver_routed`, this real BEAM function sends
    // while its own interpreter slot is active. That routes the wake through
    // `ProcessBifCtx::wakeups` and the scheduler's in-slot drain.
    let send_msg = sched
        .atom_table()
        .intern("send_msg")
        .expect("intern send_msg");
    let target = fiber_pid.clone();
    let target = owned_input(
        &mut sched,
        TrapCompletion::Resume(dreamvm_error::resume::return_build(move |builder| {
            let target = builder.pid(target.clone())?;
            builder.select_result(target)
        })),
    );
    let sender_pid = sched.spawn_activated_module(
        sender_mod,
        EntryPoint {
            function: send_msg,
            args: vec![target, atom(b"first")],
        },
        SpawnOpts::default(),
    );

    let mut sender_exited = false;
    let mut fiber_exited = false;
    for _ in 0..20_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == sender_pid => sender_exited = true,
            RunResult::Exited(pid, _, _) if pid == fiber_pid => fiber_exited = true,
            RunResult::Drained => std::thread::sleep(Duration::from_micros(100)),
            _ => {}
        }
        if sender_exited {
            break;
        }
    }

    assert!(sender_exited, "the BEAM sender did not complete");

    let mut second_park = false;
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == fiber_pid => {
                fiber_exited = true;
                break;
            }
            RunResult::Drained => std::thread::sleep(Duration::from_micros(100)),
            _ => {}
        }
        if sched
            .test_with_resident(&fiber_pid, |process| {
                process.status == ProcessStatus::TrapWaiting
                    && matches!(process.fiber_park(), Some(FiberPark::RecvAny { .. }))
            })
            .unwrap_or(false)
        {
            second_park = true;
            break;
        }
    }
    assert!(
        !fiber_exited && sched.test_with_resident_ops(|residents| residents.is_alive(&fiber_pid)),
        "the first in-slot send ran the synthetic bytecode Return instead of resuming the fiber"
    );
    assert!(
        second_park,
        "the fiber must handle the first message and park on its second receive"
    );
}

#[test]
fn fiber_recv_any_timeout_is_woken_by_the_timer_wheel() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 4_000_000);

    let coroutine = TestCoroutine::new(|yielder, ()| -> TrapCompletion {
        assert!(matches!(channel::take_resume(), Resume::Start));
        channel::record_desire(Desire::MailboxAny {
            deadline_ms: Some(2),
        });
        yielder.suspend(());
        assert!(matches!(channel::take_resume(), Resume::TimedOut));
        TrapCompletion::Resume(dreamvm_error::resume::return_owned(atom(b"timed_out")))
    });
    let fiber_pid = spawn_fiber(&mut sched, test_fiber(coroutine, "timed_receiver"));

    let mut result = None;
    for _ in 0..20_000 {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == fiber_pid => {
                result = Some(project(value));
                break;
            }
            RunResult::Drained => std::thread::sleep(Duration::from_micros(200)),
            _ => {}
        }
    }

    assert!(
        result.is_some_and(|value| {
            matches!(&value, EtfTerm::Atom(atom) if atom.as_str() == "timed_out")
        }),
        "the timer wheel must republish and resume a finite receive-any park"
    );
}

#[test]
fn cleared_recv_any_timer_cannot_wake_a_later_park() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 4_000_000);

    let coroutine = TestCoroutine::new(|yielder, ()| -> TrapCompletion {
        assert!(matches!(channel::take_resume(), Resume::Start));
        channel::record_desire(Desire::MailboxAny {
            deadline_ms: Some(60_000),
        });
        yielder.suspend(());
        assert!(matches!(channel::take_resume(), Resume::Message(_)));

        channel::record_desire(Desire::MailboxAny { deadline_ms: None });
        yielder.suspend(());
        match channel::take_resume() {
            Resume::Message(message) => {
                TrapCompletion::Resume(dreamvm_error::resume::return_owned(message))
            }
            other => panic!("expected the second message, got {other:?}"),
        }
    });
    let fiber_pid = spawn_fiber(&mut sched, test_fiber(coroutine, "stale_timer_receiver"));

    for _ in 0..2_000 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&fiber_pid, |process| {
                matches!(
                    process.fiber_park(),
                    Some(FiberPark::RecvAny {
                        deadline_ms: Some(_)
                    })
                )
            })
            .unwrap_or(false)
        {
            break;
        }
    }
    let _ = sched.run_one();
    assert!(sched.test_deliver_owned_message(&fiber_pid, atom(b"first")));

    let mut second_park = false;
    for _ in 0..2_000 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&fiber_pid, |process| {
                matches!(
                    process.fiber_park(),
                    Some(FiberPark::RecvAny { deadline_ms: None })
                )
            })
            .unwrap_or(false)
        {
            second_park = true;
            break;
        }
    }
    assert!(second_park, "fiber never reached its second mailbox park");
    let _ = sched.run_one();
    assert!(!sched.has_pollable_traps());

    // Successful selected receive cancels the original timer, so forcing
    // its old deadline cannot deliver a wake into this later receive.
    assert_eq!(sched.test_expire_timers(u64::MAX), 0);
    assert!(
        !sched.has_pollable_traps(),
        "an expired stale timer must not wake the fiber's later mailbox park"
    );

    assert!(sched.test_deliver_owned_message(&fiber_pid, atom(b"second")));
    let mut result = None;
    for _ in 0..2_000 {
        if let RunResult::Exited(pid, SchedulerExitReason::Normal, value) = sched.run_one()
            && pid == fiber_pid
        {
            result = Some(project(value));
            break;
        }
    }
    assert!(result.is_some_and(|value| {
        matches!(&value, EtfTerm::Atom(atom) if atom.as_str() == "second")
    }));
}

// ===========================================================================
// (5) recv-refs: a MailboxRefs park resolved through the A5 machinery on a
//     watched reply, with the {ok, Msg} wrap unwrapped at the fiber boundary.
// ===========================================================================
#[test]
fn fiber_recv_refs_resolves_on_watched_reply() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 4_000_000);

    let watched = sched
        .vm_identity_domain()
        .mint_ref([7, 0, 0])
        .expect("active VM mints watched reference");
    let watched_for_body = watched.clone();
    let coroutine = TestCoroutine::new(move |yielder, ()| -> TrapCompletion {
        let _ = channel::take_resume();
        channel::record_desire(Desire::MailboxRefs {
            refs: vec![watched_for_body.clone()],
            deadline_ms: None,
        });
        yielder.suspend(());
        match channel::take_resume() {
            // The bare reply -- the {ok, _} A5 wrapper is stripped by the wrap.
            Resume::Message(reply) => {
                TrapCompletion::Resume(dreamvm_error::resume::return_owned(reply))
            }
            other => panic!("expected the watched reply, got {other:?}"),
        }
    });
    let fiber_pid = spawn_fiber(&mut sched, test_fiber(coroutine, "refs_receiver"));

    // RecvRefs is published only after the selected receive holder is installed.
    let mut parked = false;
    for _ in 0..2_000 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&fiber_pid, |p| {
                p.status == ProcessStatus::TrapWaiting
                    && matches!(p.fiber_park(), Some(FiberPark::RecvRefs))
            })
            .unwrap_or(false)
        {
            parked = true;
            break;
        }
    }
    assert!(parked, "fiber never parked on selected recv-refs");

    // Trace the fiber through a selective receive. OTP emits ordinary receive
    // tracing when a message becomes visible in the mailbox, even when the
    // current receive expression does not match it.
    let tracer_pid = sched.test_admit_resident(SpawnOpts::default());
    install_receive_trace(&mut sched, &fiber_pid, &tracer_pid);
    assert!(
        sched.test_deliver_owned_message(&fiber_pid, OwnedTerm::portable_small(99).unwrap()),
        "non-matching message delivery"
    );
    for _ in 0..10 {
        let _ = sched.run_one();
    }
    let mut events = take_events(&mut sched, &tracer_pid);
    assert_eq!(events.len(), 1, "the unmatched enqueue emits one event");
    assert!(
        matches!(&events[0], EtfTerm::Tuple(trace)
            if trace.len() == 4
                && matches!(&trace[2], EtfTerm::Atom(a)
                    if a.as_str() == "receive")
                && trace[3] == EtfTerm::SmallInteger(99)),
        "receive event must carry the unmatched message, got {events:?}"
    );

    // A reply carrying the watched ref at the fixed OTP reply position (element 0
    // of a 2-tuple): {Ref, payload}.
    let reply_ref = watched.clone();
    let reply = owned_input(
        &mut sched,
        TrapCompletion::Resume(dreamvm_error::resume::return_build(move |builder| {
            let reference = builder.reference(reply_ref.clone())?;
            let payload = builder.atom(erly_symbols::Atom::known("pong"))?;
            let reply = builder.tuple(&[reference, payload])?;
            builder.select_result(reply)
        })),
    );
    let expected_reply = EtfTerm::Tuple(vec![
        EtfTerm::Reference(watched.to_erly()),
        EtfTerm::Atom(erly_symbols::Atom::known("pong")),
    ]);
    assert!(
        sched.test_deliver_owned_message(&fiber_pid, reply),
        "the watched reply must be delivered"
    );

    let mut val: Option<EtfTerm> = None;
    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::Exited(p, reason, v) if p == fiber_pid => {
                assert!(
                    matches!(reason, SchedulerExitReason::Normal),
                    "got {reason:?}"
                );
                val = Some(project(v));
                break;
            }
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            _ => {}
        }
    }
    let val = val.expect("fiber never exited after the watched reply arrived");
    // The delivered BARE reply {Ref, pong} -- NOT the {ok, {Ref, pong}} A5 wrap.
    let EtfTerm::Tuple(e) = &val else {
        panic!("fiber reply must be the bare {{Ref, pong}} tuple; got {val:?}");
    };
    assert!(
        e.len() == 2 && matches!(&e[0], EtfTerm::Reference(r) if *r == watched.to_erly()),
        "fiber reply must carry the watched ref at element 0 (bare, unwrapped); got {val:?}"
    );
    events.extend(take_events(&mut sched, &tracer_pid));
    assert_eq!(
        events.len(),
        2,
        "the two enqueues emit once each; removal must not double-emit"
    );
    assert!(
        matches!(&events[1], EtfTerm::Tuple(trace)
            if trace.len() == 4
                && matches!(&trace[2], EtfTerm::Atom(a)
                    if a.as_str() == "receive")
                && trace[3] == expected_reply),
        "receive event must carry the matched reply, got {events:?}"
    );
}
