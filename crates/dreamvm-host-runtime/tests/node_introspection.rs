// Caller-created async bodies prove Send through the canonical Fragment and
// resident effect graph, matching the owning host-runtime compiler budget.
#![recursion_limit = "256"]

//! Application-facing introspection through a running [`Node`].

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{ProcessHandle, ProcessSpec, SchedulerRuntime};
use dreamvm_sched::Scheduler;

fn spawn_waiting_process(
    vm: &SchedulerRuntime,
) -> (ProcessHandle, tokio::sync::oneshot::Sender<()>) {
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let process = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut context| async move {
            context.ready();
            let _ = release_rx.await;
            Ok(())
        }))
        .expect("test process starts");
    (process, release_tx)
}

fn scheduler() -> Scheduler {
    #[cfg(feature = "beam")]
    let scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    #[cfg(not(feature = "beam"))]
    let scheduler = Scheduler::new().expect("qualified test VM clock");
    scheduler
}

#[test]
fn node_reads_process_and_memory_state_without_raw_terms() {
    let vm = SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts");
    let (process, release) = spawn_waiting_process(&vm);

    let summary = process
        .summary_blocking()
        .expect("scheduler answers")
        .expect("process is alive");
    assert_eq!(summary.pid, process.erly_pid());
    assert_eq!(summary.message_queue_len, 0);
    assert_eq!(summary.pending_message_count, 0);
    assert_eq!(summary.pending_signal_count, 0);

    let memory = vm
        .node()
        .memory_stats_blocking()
        .expect("scheduler answers");
    assert!(memory.process_count >= 1);
    assert_eq!(memory.total_message_queue_len, 0);
    release.send(()).expect("release test process");
}

#[test]
fn process_handle_reads_from_its_originating_vm() {
    let first = SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts");
    let (process, release) = spawn_waiting_process(&first);

    let _second = SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts");

    let summary = process
        .summary_blocking()
        .expect("the handle retains its originating VM")
        .expect("process is alive");
    assert_eq!(summary.pid, process.erly_pid());
    release.send(()).expect("release test process");
}

#[test]
fn introspection_has_async_defaults_and_guarded_blocking_twins() {
    let vm = SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts");
    let (process, release) = spawn_waiting_process(&vm);

    let current_thread = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime");
    let summary = current_thread
        .block_on(process.summary())
        .expect("async query reaches the scheduler")
        .expect("process is alive");
    assert_eq!(summary.pid, process.erly_pid());
    current_thread
        .block_on(vm.node().memory_stats())
        .expect("async memory query reaches the scheduler");

    let direct = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        current_thread.block_on(async { process.summary_blocking() })
    }));
    assert!(
        direct.is_err(),
        "a current-thread runtime cannot drive a blocking query directly"
    );

    let multi_thread = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("multi-thread runtime");
    let summary = multi_thread
        .block_on(async { process.summary_blocking() })
        .expect("blocking query hands off the worker");
    assert!(summary.is_some());
    release.send(()).expect("release test process");
}
