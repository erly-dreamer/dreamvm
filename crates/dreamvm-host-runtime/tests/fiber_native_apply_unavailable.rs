//! Native-only Fiber application refuses without adding a BEAM execution home.
#![cfg(not(feature = "beam"))]
#![recursion_limit = "256"]

use dreamvm_host_runtime::{ProcessApplyError, ProcessSpec, SchedulerRuntime};
use dreamvm_sched::Scheduler;
use dreamvm_term::OwnedTerm;
use erly_symbols::Atom;
use std::{sync::mpsc, time::Duration};

#[test]
fn native_only_fiber_application_is_unavailable_and_preserves_its_home() {
    let runtime = SchedulerRuntime::spawn(Scheduler::new()).unwrap();
    let (done, received) = mpsc::channel();
    runtime
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let original_thread = std::thread::current().id();
            let pid = fiber.self_pid();
            assert!(matches!(
                fiber.apply(Atom::known("application"), Atom::known("target"), vec![]),
                Err(ProcessApplyError::Unavailable)
            ));
            assert!(matches!(
                fiber.apply_fun_caught(OwnedTerm::portable_atom(Atom::known("not_a_fun")), vec![]),
                Err(ProcessApplyError::Unavailable)
            ));
            assert_eq!(fiber.self_pid(), pid);
            assert_eq!(std::thread::current().id(), original_thread);
            let _ = fiber.try_recv::<u64>();
            done.send(()).unwrap();
            Ok(())
        }))
        .unwrap();
    received.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        runtime.shutdown(),
        dreamvm_host_runtime::ShutdownOutcome::Drained
    );
}
