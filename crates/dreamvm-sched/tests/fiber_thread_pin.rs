//! v0.8: the fiber thread-pin invariant across a SCHEDULER RELOCATION
//! (ADR 0033 invariant 1).
//!
//! A [`dreamvm_fiber::FiberFuture`] pins to the OS thread of its FIRST poll and
//! hard-asserts every later poll lands there -- the machine-checkable invariant
//! that licenses the fiber crate's one `unsafe impl Send`. R5 pins a fiber to a
//! *`Scheduler`*, which is the same claim ONLY IF a `Scheduler` never changes OS
//! thread. The dist-less daemon breaks that: it drives boot slots inline on the
//! `block_on` thread and then moves the whole `Scheduler` BY VALUE onto the
//! `dreamvm-scheduler` thread (`daemon_cmd.rs`, `drive_scheduler_until_signal`).
//! A fiber spawned during boot therefore pinned to the boot thread and was
//! resumed from the run-loop thread for the rest of its life.
//!
//! These two tests are the relocation, reproduced against the REAL scheduler:
//!
//! - `a_deferred_boot_fiber_takes_its_first_poll_on_the_relocated_thread` is the
//!   fix. `set_defer_fiber_polls(true)` across the boot phase leaves the fiber's
//!   coroutine UN-STARTED (empty stack -- trivially movable); the relocated
//!   thread calls `claim_fiber_home_thread()` and takes the first poll there.
//!   Remove the deferral gate in `resume_completed_traps` and this test fails
//!   with the pin assert.
//! - `an_undeferred_boot_fiber_hard_asserts_when_the_scheduler_relocates` is the
//!   BUG, pinned down: without deferral the first poll lands on the boot thread
//!   and the relocated poll aborts loudly. It is the guard on the guard -- if
//!   `assert_pinned_thread` is ever weakened back to a `debug_assert`, this test
//!   goes quiet in release and someone will notice.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

use corosensei::Coroutine;
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_fiber::{Desire, FiberFuture, FiberOutcome, Resume, channel};
use dreamvm_process::ProcessStatus;
use dreamvm_sched::fiber::spawn_fiber;
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::Term;

/// Where a fiber body observed itself running. `Vec` (not `Option`) so a body
/// that is resumed more than once records EVERY thread it ran on -- the whole
/// point of the invariant is that this collapses to one distinct entry.
type ThreadLog = Arc<Mutex<Vec<ThreadId>>>;

fn ok_atom() -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(b"ok").expect("ascii atom"))
}

/// A bare scheduler. The fiber tier (bootstrap BIF + synthetic
/// `dreamvm_fiber:boot/1` module) is baked into every `Scheduler` at
/// construction, so nothing else needs wiring; this test has no BEAM co-runner
/// because the fiber's trap is polled every slot regardless of the run queue.
fn build_sched() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new())
}

/// Drive `sched` until `pid` exits, or the budget runs out. `true` on exit.
/// The run queue is empty (a fiber is permanently `TrapWaiting`), so `Drained`
/// is the STEADY state here, not the end: the fiber's trap is re-polled every
/// slot regardless. Back off briefly so the 1ms sleep-park can actually expire.
fn drive_until_exit(sched: &mut Scheduler, pid: &erly_symbols::Pid, budget: usize) -> bool {
    for _ in 0..budget {
        match sched.run_one() {
            RunResult::Exited(p, _, _) if &p == pid => return true,
            RunResult::Drained => std::thread::sleep(Duration::from_micros(200)),
            _ => {}
        }
    }
    false
}

// ===========================================================================
// (1) THE FIX: deferral across boot, first poll on the final thread.
// ===========================================================================
#[test]
fn a_deferred_boot_fiber_takes_its_first_poll_on_the_relocated_thread() {
    let mut sched = build_sched();
    // The daemon's opt-in: this scheduler is driven HERE (boot) but will be
    // moved onto another OS thread before it is driven for real.
    sched.set_defer_fiber_polls(true);

    let log: ThreadLog = Arc::new(Mutex::new(Vec::new()));
    let body_log = Arc::clone(&log);

    // Park once on a sleep, so the body is RESUMED as well as started -- a
    // single-poll body would not exercise the "every later poll" half of the
    // invariant.
    let coroutine = Coroutine::new(move |yielder, ()| -> FiberOutcome {
        body_log
            .lock()
            .expect("log")
            .push(std::thread::current().id());
        assert!(matches!(channel::take_resume(), Resume::Start));
        channel::record_desire(Desire::SleepMs(1));
        yielder.suspend(());
        body_log
            .lock()
            .expect("log")
            .push(std::thread::current().id());
        assert!(matches!(channel::take_resume(), Resume::TimerFired));
        Ok(ok_atom())
    });
    let fiber_pid = spawn_fiber(&mut sched, FiberFuture::new(coroutine, "boot_fiber".into()));

    // --- BOOT PHASE (this thread). The fiber process runs its synthetic entry
    // and parks TrapWaiting on its own body, exactly as it would under
    // `run_boot_script`. Its coroutine must NOT be started here.
    for _ in 0..64 {
        sched.run_one();
    }
    let booted = sched
        .process_table()
        .get(&fiber_pid)
        .expect("the fiber process must be alive after boot");
    assert_eq!(
        booted.status,
        ProcessStatus::TrapWaiting,
        "the fiber must have bootstrapped and parked on its own trap during boot"
    );
    assert!(
        booted.fiber_park().is_none(),
        "a deferred fiber records no park desire: its body has not run"
    );
    assert!(
        log.lock().expect("log").is_empty(),
        "the fiber body ran on the BOOT thread -- deferral did not hold, and the \
         coroutine is now pinned to a thread the scheduler is about to leave"
    );

    // --- RELOCATE. The by-value move the daemon performs.
    let boot_thread = std::thread::current().id();
    let drive_thread = std::thread::spawn(move || {
        let here = std::thread::current().id();
        assert_ne!(here, boot_thread, "the test must actually change threads");
        // The scheduler is now on the thread it will die on.
        sched.claim_fiber_home_thread();
        assert!(
            drive_until_exit(&mut sched, &fiber_pid, 20_000),
            "the deferred fiber was STRANDED: it never ran after the relocation"
        );
        here
    })
    .join()
    .expect("the drive thread must not panic: the fiber pins to it, and stays there");

    let ran_on = log.lock().expect("log").clone();
    assert_eq!(
        ran_on.len(),
        2,
        "expected the body to run twice (start + timer resume); got {ran_on:?}"
    );
    assert!(
        ran_on.iter().all(|t| *t == drive_thread),
        "every resume of the fiber must happen on its pinned (post-relocation) \
         thread {drive_thread:?}; got {ran_on:?}"
    );
}

// ===========================================================================
// (2) THE BUG: no deferral -> first poll on the boot thread -> the relocated
//     poll hits the hard assert. This is what the daemon did.
// ===========================================================================
#[test]
fn an_undeferred_boot_fiber_hard_asserts_when_the_scheduler_relocates() {
    let mut sched = build_sched();
    // NO `set_defer_fiber_polls` -- the pre-fix daemon.

    let log: ThreadLog = Arc::new(Mutex::new(Vec::new()));
    let body_log = Arc::clone(&log);
    let started = Arc::new(AtomicBool::new(false));
    let body_started = Arc::clone(&started);

    let coroutine = Coroutine::new(move |yielder, ()| -> FiberOutcome {
        body_log
            .lock()
            .expect("log")
            .push(std::thread::current().id());
        body_started.store(true, Ordering::SeqCst);
        assert!(matches!(channel::take_resume(), Resume::Start));
        // A SLEEP park (not a mailbox park): the wake resolves on its own, so the
        // relocated scheduler genuinely re-polls the coroutine. A mailbox park
        // with no sender would never be re-polled and the bug would hide.
        channel::record_desire(Desire::SleepMs(1));
        yielder.suspend(());
        body_log
            .lock()
            .expect("log")
            .push(std::thread::current().id());
        Ok(ok_atom())
    });
    let fiber_pid = spawn_fiber(&mut sched, FiberFuture::new(coroutine, "boot_fiber".into()));

    // --- BOOT PHASE: the body starts HERE and pins to this thread.
    for _ in 0..64 {
        sched.run_one();
        if started.load(Ordering::SeqCst) {
            break;
        }
    }
    assert!(
        started.load(Ordering::SeqCst),
        "the undeferred fiber must have been polled on the boot thread (that IS the bug)"
    );

    // --- RELOCATE and drive: the next poll is a wrong-thread resume of a
    // thread-affine coroutine stack, and `assert_pinned_thread` must catch it.
    let panic_msg = std::thread::spawn(move || {
        let mut sched = sched;
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drive_until_exit(&mut sched, &fiber_pid, 4_000);
        }));
        // The fiber is pinned to the BOOT thread, so dropping the `Scheduler`
        // here would fire the same assert inside `FiberFuture::drop`. Leaking it
        // is deliberate: a panic raised while unwinding another panic ABORTS the
        // process, which would take the whole test binary with it. The leak is a
        // few pages of coroutine stack in a test that is about to end.
        std::mem::forget(sched);
        caught.err().map(|payload| {
            payload
                .downcast_ref::<String>()
                .cloned()
                .unwrap_or_else(|| "non-string panic payload".to_owned())
        })
    })
    .join()
    .expect("the drive thread's own panic is caught inside it");

    let msg = panic_msg.expect(
        "an undeferred boot-pinned fiber MUST abort when the relocated scheduler polls it -- \
         a silent wrong-thread resume is exactly the UB ADR 0033's unsafe impl Send forbids",
    );
    assert!(
        msg.contains("is pinned to") && msg.contains("boot_fiber"),
        "expected the pin assert, got: {msg}"
    );
    assert_eq!(
        log.lock().expect("log").len(),
        1,
        "the body must have run ONLY on the boot thread: the relocated poll aborts before resume"
    );
}
