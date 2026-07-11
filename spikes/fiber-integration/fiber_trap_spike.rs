//! FIBER-IN-DREAM INTEGRATION SPIKE (throwaway; agent-slot-1 branch, do NOT merge).
//!
//! Proves the design's central runtime claim -- "a fiber is a corosensei
//! coroutine wrapped as a trap future living in `Process.pending_trap`" -- against
//! the REAL shipped scheduler machinery, with ZERO new VM seams. The standalone
//! corosensei facts (cancellation unwinds, panic crosses the switch,
//! fiber-as-future works) are already verified in ~/dream-fiber-spike-disk; what
//! this file verifies is the COMPOSITION with dreamvm's actual trap seam:
//!
//!   - `NativeOutcome::Trap(future)` install -> `Process.pending_trap`
//!     (the exact path `tests/pending_trap_resume.rs` exercises for a plain async
//!     block; here the future IS a stackful fiber).
//!   - per-slot `resume_completed_traps` poll (drain.rs) driving the coroutine.
//!   - the real kill path (`ProcessTable::exit_process`) dropping `pending_trap`.
//!   - the shipped `{rust_panic, Msg}` reason builder
//!     (`dreamvm_resources::rust_panic_reason`).
//!
//! It rides these seams; it does not modify them. Every friction point the
//! composition hit is called out in a `FRICTION:` comment for the work estimate.
//!
//! FRICTION #1 (the load-bearing one): `NativeOutcome::Trap` /
//! `Process::pending_trap` are typed `... + Send + 'static`
//! (dreamvm-error/src/lib.rs:554, dreamvm-process/src/process.rs:55). A corosensei
//! `Coroutine` is `!Send` BY CONSTRUCTION (the design leans on that -- it is what
//! makes thread-migration type-forbidden). So a fiber CANNOT be stored in the
//! shipped trap slot without an `unsafe impl Send` assertion. The real fiber tier
//! makes that assertion SOUND via R5 pinning (the fiber never changes threads), but
//! the shipped TYPE does not know about pinning. This spike wraps the fiber in a
//! `SendFiber` newtype with `unsafe impl Send` + `#[allow(unsafe_code)]` (the
//! dreamvm-sched crate is `unsafe_code = "deny"`). The real tier needs EITHER a
//! pinning-justified `unsafe impl Send` on a dedicated fiber-future type OR a
//! second, non-`Send` pinned-fiber slot on `Process`. This is a genuine substrate
//! decision, not a spike artifact.

// SPIKE: the fiber-as-trap-future composition requires asserting `Send` over a
// `!Send` coroutine (FRICTION #1). The production crate forbids unsafe; a spike may
// bend it with a loud comment. Do NOT merge.
#![allow(unsafe_code)]

use std::any::Any;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};

use corosensei::{Coroutine, CoroutineResult};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifFn, BifTable};
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_ir::{
    lower, AtomLowerer, DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets,
};
use dreamvm_process::{ExitReason, ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, InterpError, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, ReprView, Term};

// ---------------------------------------------------------------------------
// The fiber body: what a stackful coroutine does on the VM-owned stack.
// ---------------------------------------------------------------------------

/// What a fiber yields at each suspend -- its "reason for parking". The real
/// design carries the wake source here (mailbox ref / offload slot / timer). For
/// a sleep-shaped spike it carries how many scheduler slots to stay parked; the
/// driver (`FiberFuture::poll`) owns the countdown, exactly as the shipped trap
/// seam owns the store-and-wake that resolves a real timer/socket wait
/// independently of the poll's `noop` waker (drain.rs / bif-inet/src/trap.rs).
enum Suspend {
    SleepSlots(u32),
}

/// Global Drop counter: a `DropProbe` local lives on the fiber stack ACROSS a
/// suspend, so cancellation (coroutine drop -> force_unwind) must run its Drop.
static DROPS: AtomicUsize = AtomicUsize::new(0);
/// Set the instant the guard fiber's body first runs (so the test knows the
/// coroutine has been polled and the `DropProbe` is now live on its stack, before
/// it kills the process).
static GUARD_BODY_ENTERED: AtomicBool = AtomicBool::new(false);

struct DropProbe(&'static str);
impl Drop for DropProbe {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

/// Build `{fiber_ok, 99}` -- a HEAP term (tuple + atom + small int). Built INSIDE
/// the coroutine body at the final resume, i.e. DURING the `resume_completed_traps`
/// poll, on the scheduler thread. This is the #47 homing probe (claim e).
fn fiber_result_term() -> Term {
    Term::tuple(vec![
        Term::atom(erly_symbols::Atom::from_utf8(b"fiber_ok").expect("ascii atom")),
        Term::from(99i64),
    ])
}

// ---------------------------------------------------------------------------
// The fiber-as-future: a coroutine wrapped as the `pending_trap` future.
// ---------------------------------------------------------------------------

/// One `poll` == resume the fiber to its next suspend (or return). A suspend
/// request (`Suspend::SleepSlots`) maps to a countdown the poll drains one tick
/// per slot, returning `Pending` while it parks -- the sleep-shaped inner "future"
/// the design says the poll awaits.
struct FiberFuture {
    co: Coroutine<(), Suspend, Result<Term, Exception>>,
    sleep_remaining: u32,
    /// Whether to `catch_unwind` around the coroutine resume. The fiber tier MUST
    /// own this catch: `resume_completed_traps` (drain.rs:4040) polls the trap
    /// future with NO catch_unwind, and a fiber body runs IN that poll on the
    /// scheduler thread (unlike a shipped I/O trap, whose fallible work runs on a
    /// tokio worker where a panic is caught by the JoinHandle). See claim (d).
    catch_panics: bool,
}

impl FiberFuture {
    fn new(catch_panics: bool, body: fn(&corosensei::Yielder<(), Suspend>, ()) -> Result<Term, Exception>) -> Self {
        FiberFuture {
            co: Coroutine::new(body),
            sleep_remaining: 0,
            catch_panics,
        }
    }
}

impl Future for FiberFuture {
    type Output = Result<Term, Exception>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        // FiberFuture is Unpin (corosensei coroutines are movable while suspended),
        // exactly as ~/dream-fiber-spike-disk/src/bin/claim3_future.rs relies on.
        let this = self.get_mut();
        loop {
            if this.sleep_remaining > 0 {
                // The fiber is parked. Return control to the scheduler thread so
                // it can run OTHER processes this slot (claim a). The countdown
                // resolves independently of the `noop` waker -- the shipped
                // invariant "resolve off the store, decoupled from tokio's waker"
                // (bif-inet/src/trap.rs), modeled here as a per-slot tick.
                this.sleep_remaining -= 1;
                return Poll::Pending;
            }

            let co = &mut this.co;
            let step: Result<CoroutineResult<Suspend, Result<Term, Exception>>, Box<dyn Any + Send>> =
                if this.catch_panics {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| co.resume(())))
                } else {
                    // Naked: a panic here UNWINDS THROUGH `resume_completed_traps`
                    // into the scheduler run loop (claim d, negative case).
                    Ok(co.resume(()))
                };

            match step {
                Ok(CoroutineResult::Yield(Suspend::SleepSlots(n))) => {
                    this.sleep_remaining = n;
                    continue;
                }
                Ok(CoroutineResult::Return(result)) => return Poll::Ready(result),
                Err(payload) => {
                    // The fiber tier's own isolation: map the caught panic to the
                    // shipped `{rust_panic, Msg}` reason and resolve the trap as an
                    // exception. `resume_completed_traps`'s `Ready(Err)` arm
                    // (drain.rs:4091) then injects it -> BEAM-faithful abnormal exit.
                    let msg = panic_payload_str(&*payload);
                    let reason = dreamvm_resources::rust_panic_reason(msg);
                    return Poll::Ready(Err(Exception::exit(reason)));
                }
            }
        }
    }
}

fn panic_payload_str(payload: &(dyn Any + Send)) -> &str {
    if let Some(s) = payload.downcast_ref::<&str>() {
        s
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.as_str()
    } else {
        "<non-string panic payload>"
    }
}

/// FRICTION #1 workaround: assert `Send` over the `!Send` fiber so it fits the
/// shipped `NativeOutcome::Trap(... + Send)` slot. SOUND ONLY under R5 pinning
/// (the fiber never migrates threads); the type cannot express that, so the spike
/// asserts it by hand. See the module header.
struct SendFiber(FiberFuture);
// SAFETY (spike): unsound in general -- a corosensei stack holds thread-affine
// state. Made sound by the fiber tier's pinning invariant (R5): the process never
// leaves its home scheduler thread, so the coroutine is only ever polled on the
// thread that created it. The production tier must encode this, not assert it.
unsafe impl Send for SendFiber {}
impl Future for SendFiber {
    type Output = Result<Term, Exception>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx)
    }
}

fn trap_from_fiber(f: FiberFuture) -> NativeOutcome {
    NativeOutcome::Trap(Box::pin(SendFiber(f)))
}

// ---------------------------------------------------------------------------
// The trapping BIFs. `BifFn = fn(&[Term]) -> NativeOutcome` -- no captures, so
// each scenario is a distinct fn item that constructs its fiber variant.
// ---------------------------------------------------------------------------

/// compute -> sleep 3 slots -> resume -> BUILD a heap term -> return normally.
/// This is the headline fiber shape (claims a, b, e).
fn fiber_sleep_bif(_args: &[Term]) -> NativeOutcome {
    trap_from_fiber(FiberFuture::new(true, |y, ()| {
        let _local_scratch = 7u64; // !Send scratch on the fiber stack (a plain local)
        y.suspend(Suspend::SleepSlots(3)); // parks the FIBER, not the thread
        // Resumed here on a later slot, inside the resume_completed_traps poll.
        Ok(fiber_result_term())
    }))
}

/// A fiber that parks with a Drop-instrumented local live across the suspend, then
/// (if ever resumed) returns. Used to prove kill-mid-suspend unwinds (claim c).
fn fiber_parks_with_guard_bif(_args: &[Term]) -> NativeOutcome {
    trap_from_fiber(FiberFuture::new(true, |y, ()| {
        GUARD_BODY_ENTERED.store(true, Ordering::SeqCst);
        let _guard = DropProbe("fiber-stack-guard");
        y.suspend(Suspend::SleepSlots(100)); // long park; the test kills it here
        Ok(Term::from(0i64)) // unreachable in the kill test
    }))
}

/// compute -> sleep 1 slot -> resume -> PANIC. With `catch_panics = true` the
/// fiber tier isolates it to `{rust_panic, Msg}` (claim d, positive case).
fn fiber_panic_caught_bif(_args: &[Term]) -> NativeOutcome {
    trap_from_fiber(FiberFuture::new(true, |y, ()| {
        y.suspend(Suspend::SleepSlots(1));
        panic!("boom inside fiber body");
        #[allow(unreachable_code)]
        Ok(Term::from(0i64))
    }))
}

/// Same, but `catch_panics = false`: the panic unwinds through the scheduler poll
/// (claim d, negative case -- proves the isolation is the fiber tier's job, not
/// inherited from the shipped trap machinery).
fn fiber_panic_naked_bif(_args: &[Term]) -> NativeOutcome {
    trap_from_fiber(FiberFuture::new(false, |y, ()| {
        y.suspend(Suspend::SleepSlots(1));
        panic!("boom inside fiber body (naked)");
        #[allow(unreachable_code)]
        Ok(Term::from(0i64))
    }))
}

// ---------------------------------------------------------------------------
// Harness: a Scheduler with the fiber BIF registered AND the real
// `fairness_balanced:spin/1` .beam fixture loaded as the sibling process.
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Build a scheduler that (a) dispatches `fiber:<name>/0` to `bif`, and (b) has the
/// real `fairness_balanced` fixture (the CPU-bound `spin/1` sibling) loaded.
fn build_sched(bif_name: &'static str, bif: BifFn) -> (Scheduler, DreamModule) {
    let mut bif_table = BifTable::new();
    bif_table.extend(std::iter::once(("fiber", bif_name, 0u32, 0u32, bif)));

    let atom_table = AtomTable::default();
    let bytes = dreamvm_test_fixtures::fixture_bytes("fairness_balanced");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let sibling: DreamModule =
        lower(&repr, &TableLowerer(&atom_table), &bif_table).expect("lower fairness_balanced");

    let mut sched = Scheduler::new(atom_table, bif_table);
    sched.register_module(Arc::new(sibling.clone()));
    (sched, sibling)
}

/// Spawn the CPU-bound `fairness_balanced:spin/1` sibling. It keeps the run queue
/// non-empty so `run_one` keeps entering slots and `resume_completed_traps` keeps
/// polling the fiber's trap future. (In the synchronous single-thread `run_one`
/// harness, a LONE parked trap process would leave the run queue empty; a real
/// node always has slot activity or the io-park backstop re-polling. Harness
/// detail, not a substrate property.)
fn spawn_sibling(sched: &mut Scheduler, sibling_mod: &DreamModule, count: i64) -> erly_symbols::Pid {
    let spin = sched.atom_table().intern("spin").expect("intern spin");
    sched.spawn(
        sibling_mod.clone(),
        EntryPoint {
            function: spin,
            args: vec![Term::int(count)],
        },
        SpawnOpts::default(),
    )
}

/// A BEAM caller whose single function `CallExt`s `fiber:<name>/0` then `Return`s.
/// The `Return` is the resume point: after the trap resolves, `X[0]` holds the
/// fiber's result and the process exits with it (identical shape to
/// `pending_trap_resume.rs`). Atoms are interned against the SCHEDULER'S atom table
/// (via `sched.atom_table()`) so AtomIndex values match at dispatch time.
fn caller_module(sched: &Scheduler, bif_name: &str) -> (DreamModule, AtomIndex) {
    let atoms = sched.atom_table();
    let mod_idx = atoms.intern("fiber_caller").unwrap();
    let fun_idx = atoms.intern("run").unwrap();
    let fiber_mod = atoms.intern("fiber").unwrap();
    let fiber_fun = atoms.intern(bif_name).unwrap();

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallExt {
            arity: 0,
            dest: ExtFunc {
                module: fiber_mod,
                function: fiber_fun,
                arity: 0,
                bif_slot: None,
            },
        },
        Instruction::Return,
    ];
    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 0);

    let module = DreamModule::with_defaults(
        mod_idx,
        vec![FunctionIr {
            name: fun_idx.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, fun_idx)
}

// ===========================================================================
// CLAIM (a) + (b) + (e): suspend frees the scheduler thread, resume delivers
// through the normal trap path, and a heap term built at resume survives.
// ===========================================================================
#[test]
fn fiber_suspends_scheduler_moves_on_then_resumes_with_heap_term() {
    let (mut sched, sibling_mod) = build_sched("sleep", fiber_sleep_bif as BifFn);

    // The CPU-bound sibling: `fairness_balanced:spin/1` with a large count spans
    // many scheduler slots (real .beam bytecode -- fixture discipline honored).
    let spin = sched.atom_table().intern("spin").expect("intern spin");
    let sibling = sched.spawn(
        sibling_mod,
        EntryPoint {
            function: spin,
            args: vec![Term::int(20_000)],
        },
        SpawnOpts::default(),
    );

    let (caller_mod, entry) = caller_module(&sched, "sleep");
    let fiber_pid = sched.spawn(
        caller_mod,
        EntryPoint {
            function: entry,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Drive slot by slot. Record when the fiber parks (RunResult::Waiting) and
    // count sibling slots that run STRICTLY BETWEEN the park and the fiber's exit.
    let mut fiber_parked_at: Option<usize> = None;
    let mut sibling_slots_during_park = 0usize;
    let mut fiber_exit: Option<Term> = None;
    let mut saw_trapwaiting = false;

    for slot in 0..200 {
        // Before the slot runs, if the fiber is parked, confirm it is TrapWaiting
        // with a live pending_trap (the fiber-as-trap-future is installed).
        if fiber_parked_at.is_some() && fiber_exit.is_none() {
            if let Some(p) = sched.process_table().get(&fiber_pid) {
                if p.status == ProcessStatus::TrapWaiting && p.pending_trap.is_some() {
                    saw_trapwaiting = true;
                }
            }
        }

        match sched.run_one() {
            RunResult::Waiting(p) if p == fiber_pid => {
                fiber_parked_at = Some(slot);
            }
            RunResult::Yielded(p) | RunResult::Exited(p, _, _) if p == sibling => {
                if fiber_parked_at.is_some() && fiber_exit.is_none() {
                    sibling_slots_during_park += 1;
                }
            }
            RunResult::Exited(p, reason, val) if p == fiber_pid => {
                assert!(
                    matches!(reason, ExitReason::Normal),
                    "fiber process must exit normally; got {reason:?}"
                );
                fiber_exit = Some(val);
            }
            _ => {}
        }

        if fiber_exit.is_some() && fiber_parked_at.is_some() {
            break;
        }
    }

    // (a) the fiber parked as a trap future and the scheduler thread MOVED ON.
    assert!(fiber_parked_at.is_some(), "fiber never parked (no Waiting)");
    assert!(
        saw_trapwaiting,
        "fiber was never observed TrapWaiting with a live pending_trap"
    );
    assert!(
        sibling_slots_during_park >= 2,
        "scheduler did not move on: sibling ran {sibling_slots_during_park} slots while the \
         fiber was parked (expected >= 2)"
    );

    // (b) resume delivered through the normal trap-resume path (X[0] -> exit).
    // (e) the HEAP term built inside the coroutine body AT RESUME survived intact.
    let val = fiber_exit.expect("fiber process never exited");
    assert!(
        term_is_fiber_ok_99(&val),
        "fiber exit value must be the heap term {{fiber_ok, 99}} built at resume; got {val:?}"
    );
}

fn term_is_fiber_ok_99(t: &Term) -> bool {
    let ReprView::Tuple(e) = t.view() else {
        return false;
    };
    if e.len() != 2 {
        return false;
    }
    let head_ok = matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "fiber_ok");
    let tail_ok = matches!(e[1].view(), ReprView::Int(99));
    head_ok && tail_ok
}

// ===========================================================================
// CLAIM (c): killing the process mid-suspend drops pending_trap and the
// coroutine's destructors RUN (cancellation-unwind composed with the real
// `ProcessTable::exit_process` kill path).
// ===========================================================================
#[test]
fn killing_parked_fiber_runs_stack_destructors() {
    DROPS.store(0, Ordering::SeqCst);
    GUARD_BODY_ENTERED.store(false, Ordering::SeqCst);

    let (mut sched, sibling_mod) = build_sched("guard", fiber_parks_with_guard_bif as BifFn);
    // Sibling keeps the run queue non-empty so the fiber's trap keeps being polled.
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 1_000_000);
    let (caller_mod, entry) = caller_module(&sched, "guard");
    let fiber_pid = sched.spawn(
        caller_mod,
        EntryPoint {
            function: entry,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Drive until the fiber's coroutine BODY has actually run (its DropProbe is now
    // live on the parked stack). Merely installing the trap (RunResult::Waiting) is
    // not enough: the body first executes inside the first resume_completed_traps
    // poll, one or more slots LATER.
    let mut ready_to_kill = false;
    for _ in 0..200 {
        let _ = sched.run_one();
        let entered = GUARD_BODY_ENTERED.load(Ordering::SeqCst);
        let parked_now = sched
            .process_table()
            .get(&fiber_pid)
            .map(|p| p.status == ProcessStatus::TrapWaiting && p.pending_trap.is_some())
            .unwrap_or(false);
        if entered && parked_now {
            ready_to_kill = true;
            break;
        }
    }
    assert!(
        ready_to_kill,
        "fiber body never ran while parked (guard not yet on the stack)"
    );
    {
        let p = sched
            .process_table()
            .get(&fiber_pid)
            .expect("fiber alive while parked");
        assert_eq!(p.status, ProcessStatus::TrapWaiting);
        assert!(p.pending_trap.is_some(), "pending_trap must hold the fiber");
    }
    assert_eq!(
        DROPS.load(Ordering::SeqCst),
        0,
        "guard must still be alive on the parked fiber stack"
    );

    // THE REAL KILL PATH: exit_process removes the process from the table, which
    // drops its Process (and thus pending_trap -> the SendFiber -> the corosensei
    // Coroutine). Dropping a suspended coroutine force-unwinds its stack, running
    // the DropProbe destructor (claim1 composed with the shipped exit path).
    let reason = Term::atom(erly_symbols::Atom::from_utf8(b"killed").expect("ascii"));
    sched
        .process_table_mut()
        .exit_process(&fiber_pid, ExitReason::Abnormal(reason));

    assert!(
        sched.process_table().get(&fiber_pid).is_none(),
        "process must be gone after exit_process"
    );
    assert_eq!(
        DROPS.load(Ordering::SeqCst),
        1,
        "killing the parked fiber must force-unwind its stack and run the DropProbe"
    );
}

// ===========================================================================
// CLAIM (d): a panic inside the fiber body.
//   positive: the fiber tier's own catch_unwind isolates it to a
//             `{rust_panic, Msg}`-class exit and the SCHEDULER SURVIVES.
//   negative: WITHOUT that catch, the panic unwinds through the scheduler poll
//             (`resume_completed_traps` has no catch_unwind of its own).
// ===========================================================================
#[test]
fn fiber_panic_is_isolated_as_rust_panic_exit() {
    let (mut sched, sibling_mod) = build_sched("pcaught", fiber_panic_caught_bif as BifFn);
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 1_000_000);
    let (caller_mod, entry) = caller_module(&sched, "pcaught");
    let fiber_pid = sched.spawn(
        caller_mod,
        EntryPoint {
            function: entry,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut exit_reason_term: Option<Term> = None;
    for _ in 0..40 {
        match sched.run_one() {
            RunResult::Exception(p, InterpError::Exception(exc)) if p == fiber_pid => {
                // Reaching here at all proves the scheduler SURVIVED the fiber
                // panic (run_one did not itself unwind). The reason term is the
                // shipped `{rust_panic, Msg}` tuple.
                exit_reason_term = Some(exc.value.clone());
                break;
            }
            RunResult::Exited(p, _, _) if p == fiber_pid => {
                panic!("fiber panic must exit ABNORMALLY, not normally");
            }
            RunResult::Drained => break,
            _ => {}
        }
    }

    let reason = exit_reason_term.expect("fiber never exited with an exception");
    assert!(
        term_is_rust_panic(&reason),
        "panic must surface as `{{rust_panic, Msg}}`; got {reason:?}"
    );
    assert!(
        sched.process_table().get(&fiber_pid).is_none(),
        "panicked fiber process must be gone from the table"
    );
}

fn term_is_rust_panic(t: &Term) -> bool {
    let ReprView::Tuple(e) = t.view() else {
        return false;
    };
    if e.len() != 2 {
        return false;
    }
    matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "rust_panic")
}

/// NEGATIVE control for (d): with no fiber-tier catch, the panic unwinds THROUGH
/// `resume_completed_traps` into `run_one` -- proving the trap-poll site
/// (drain.rs:4040) has no catch_unwind of its own, so panic isolation is a NEW
/// responsibility the fiber tier must add at the poll boundary.
#[test]
#[should_panic(expected = "boom inside fiber body (naked)")]
fn naked_fiber_panic_unwinds_through_the_scheduler_poll() {
    let (mut sched, _sibling) = build_sched("pnaked", fiber_panic_naked_bif as BifFn);
    let (caller_mod, entry) = caller_module(&sched, "pnaked");
    let _fiber_pid = sched.spawn(
        caller_mod,
        EntryPoint {
            function: entry,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    for _ in 0..40 {
        // One of these slots polls the naked fiber's trap future; the coroutine's
        // panic crosses the stack switch (claim2) and unwinds out of run_one.
        let _ = sched.run_one();
    }
}
