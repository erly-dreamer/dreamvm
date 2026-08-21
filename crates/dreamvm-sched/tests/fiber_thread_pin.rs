//! Fiber thread affinity when a scheduler moves before its first drive.
//!
//! A [`dreamvm_fiber::FiberFuture`] pins to the OS thread of its first poll and
//! hard-asserts that every later poll lands there. A scheduler may move as one
//! complete, unclaimed ownership graph before its first run entry. Once its
//! resident Store claims a home thread, the scheduler and every installed
//! attachment stay on that thread through destruction.

use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_fiber::{Desire, FiberFuture, FiberOutcome, Resume, TestCoroutine, channel};
use dreamvm_sched::fiber::spawn_fiber;
use dreamvm_sched::{RunResult, Scheduler};
use dreamvm_term::Term;

type ThreadLog = Arc<Mutex<Vec<ThreadId>>>;

fn ok_atom() -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(b"ok").expect("ascii atom"))
}

fn test_fiber(coroutine: TestCoroutine, label: &str) -> FiberFuture {
    FiberFuture::new(coroutine, label.to_owned())
}

fn drive_until_exit(sched: &mut Scheduler, pid: &dreamvm_term::Pid, budget: usize) -> bool {
    for _ in 0..budget {
        match sched.run_one() {
            RunResult::Exited(exited, _, _) if &exited == pid => return true,
            RunResult::Drained => std::thread::sleep(Duration::from_micros(200)),
            _ => {}
        }
    }
    false
}

#[test]
fn unclaimed_scheduler_move_pins_every_fiber_poll_to_the_owner_thread() {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let log: ThreadLog = Arc::new(Mutex::new(Vec::new()));
    let owner_log = Arc::clone(&log);
    let construction_thread = std::thread::current().id();

    let owner_thread = std::thread::spawn(move || {
        let owner = std::thread::current().id();
        assert_ne!(owner, construction_thread, "the fixture must move threads");
        let body_log = Arc::clone(&owner_log);
        let coroutine = TestCoroutine::new(move |yielder, ()| -> FiberOutcome {
            body_log
                .lock()
                .expect("thread log remains available")
                .push(std::thread::current().id());
            assert!(matches!(channel::take_resume(), Resume::Start));
            channel::record_desire(Desire::SleepMs(1));
            yielder.suspend(());
            body_log
                .lock()
                .expect("thread log remains available")
                .push(std::thread::current().id());
            assert!(matches!(channel::take_resume(), Resume::TimerFired));
            Ok(ok_atom())
        });
        // The fiber registry is thread-local, so the final owner deposits and
        // admits the body after the complete unclaimed Scheduler has moved.
        let fiber_pid = spawn_fiber(&mut sched, test_fiber(coroutine, "moved-before-drive"));
        assert!(
            drive_until_exit(&mut sched, &fiber_pid, 20_000),
            "the moved-before-drive fiber must run to completion"
        );
        owner
    })
    .join()
    .expect("the owner thread drives and destroys the scheduler");

    let observed = log.lock().expect("thread log remains available").clone();
    assert_eq!(observed.len(), 2, "the body starts and resumes once");
    assert!(
        observed.iter().all(|thread| *thread == owner_thread),
        "every fiber poll must run on the Store owner thread: {observed:?}"
    );
}
