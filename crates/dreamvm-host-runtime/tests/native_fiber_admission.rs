//! Native-only production child admission keeps one exact fiber attachment.

#![cfg(not(feature = "beam"))]

use dreamvm_fiber::{Desire, FiberFuture, Resume, TestCoroutine, channel};
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::{
    ChildConfig, ChildPlan, Scheduler, SpawnChildRequest, TestStartupCompletionObservation,
};
use dreamvm_term::{OwnedTerm, Pid};

fn sleeping_fiber(label: &str) -> FiberFuture {
    let coroutine = TestCoroutine::new(|yielder, ()| -> dreamvm_error::TrapCompletion {
        assert!(matches!(channel::take_resume(), Resume::Start));
        channel::record_desire(Desire::SleepMs(60_000));
        yielder.suspend(());
        dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_owned(
            OwnedTerm::portable_atom(erly_symbols::Atom::known("ok")),
        ))
    });
    FiberFuture::new(coroutine, label.to_owned())
}

fn drive_blocking<T: Send + 'static>(
    scheduler: &mut Scheduler,
    operation: impl FnOnce() -> T + Send + 'static,
) -> T {
    let operation = std::thread::spawn(operation);
    for _ in 0..1_000 {
        let _ = scheduler.run_one();
        if operation.is_finished() {
            return operation
                .join()
                .expect("the child transaction thread does not panic");
        }
        std::thread::yield_now();
    }
    panic!("the blocking native child transaction did not complete");
}

fn admit_ready_fiber(
    scheduler: &mut Scheduler,
    label: &'static str,
) -> (Pid, u64, TestStartupCompletionObservation) {
    let (runtime_sender, runtime_receiver) = std::sync::mpsc::channel();
    let fiber = sleeping_fiber(label);
    let plan = ChildPlan::new(
        SpawnOpts::default(),
        Box::new(move |admission, receiver| {
            runtime_sender
                .send(receiver)
                .expect("the test retains its native runtime receiver");
            admission.seat_fiber(fiber, ChildConfig::new(label))
        }),
    );
    let (request, reply) = SpawnChildRequest::new_blocking(plan);
    scheduler
        .spawn_child_sender()
        .send(request)
        .expect("the native kernel retains child ingress");
    let _ = scheduler.run_one();
    let receipt = reply
        .recv()
        .expect("the owner reports native admission")
        .expect("the native fiber seats PendingSpawn");
    let pid = receipt.pid().clone();
    let completion = receipt.test_startup_completion_observation();
    assert!(!completion.is_completed());
    let generation = scheduler
        .test_native_fiber_attachment_generation(&pid)
        .expect("the pending resident and registry retain one exact fiber key");
    let mut runtime_receiver = runtime_receiver
        .recv()
        .expect("the builder delivered its sealed native runtime receiver");

    let active = drive_blocking(scheduler, move || receipt.activate_blocking())
        .expect("the exact native fiber activates");
    assert!(
        runtime_receiver.take_if_active().is_some(),
        "activation releases the exact native runtime"
    );
    let ready = drive_blocking(scheduler, move || active.finish_ready_blocking())
        .expect("the exact native fiber commits ready");
    assert_eq!(ready, pid);
    assert_eq!(
        scheduler.test_native_fiber_attachment_generation(&pid),
        Some(generation)
    );
    assert!(!completion.is_completed());
    (pid, generation, completion)
}

#[test]
fn successive_native_fiber_children_activate_and_close_with_exact_generations() {
    let mut scheduler = Scheduler::new().expect("qualified test VM clock");

    let root_pid =
        dreamvm_sched::fiber::spawn_fiber(&mut scheduler, sleeping_fiber("root-native-fiber"));
    let root_generation = scheduler
        .test_native_fiber_attachment_generation(&root_pid)
        .expect("root publication joins its Store execution and fiber registry key");
    assert_eq!(root_generation, 1);
    scheduler.terminate_process(&root_pid, ExitReason::Kill);
    assert_eq!(
        scheduler.test_native_fiber_attachment_generation(&root_pid),
        None
    );

    let (first_pid, first_generation, first_completion) =
        admit_ready_fiber(&mut scheduler, "first-native-child");
    assert_ne!(first_generation, root_generation);
    assert_ne!(first_generation, 1);
    scheduler.terminate_process(&first_pid, ExitReason::Kill);
    assert_eq!(
        scheduler.test_native_fiber_attachment_generation(&first_pid),
        None
    );
    assert!(first_completion.is_completed());

    let (second_pid, second_generation, second_completion) =
        admit_ready_fiber(&mut scheduler, "second-native-child");
    assert_ne!(second_generation, first_generation);
    assert_ne!(second_generation, 1);
    scheduler.terminate_process(&second_pid, ExitReason::Kill);
    assert_eq!(
        scheduler.test_native_fiber_attachment_generation(&second_pid),
        None
    );
    assert!(second_completion.is_completed());
}
