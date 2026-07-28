//! Application-facing introspection through a running [`Node`].

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::SchedulerRuntime;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::Scheduler;

fn scheduler() -> Scheduler {
    #[cfg(feature = "beam")]
    let scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    #[cfg(not(feature = "beam"))]
    let scheduler = Scheduler::new();
    scheduler
}

#[test]
fn node_reads_process_and_memory_state_without_raw_terms() {
    let mut scheduler = scheduler();
    let pid = scheduler.process_table_mut().spawn(SpawnOpts::default());
    let vm = SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts");
    let process = vm
        .node()
        .try_assume_pid_scope(pid.to_erly())
        .expect("the test PID belongs to this VM");

    let summary = process
        .summary_blocking()
        .expect("scheduler answers")
        .expect("process is alive");
    assert_eq!(summary.pid, pid.to_erly());
    assert_eq!(summary.message_queue_len, 0);
    assert_eq!(summary.pending_message_count, 0);
    assert_eq!(summary.pending_signal_count, 0);

    let memory = vm
        .node()
        .memory_stats_blocking()
        .expect("scheduler answers");
    assert!(memory.process_count >= 1);
    assert_eq!(memory.total_message_queue_len, 0);
}

#[test]
fn process_handle_reads_from_its_originating_vm() {
    let mut first = scheduler();
    let first_pid = first.process_table_mut().spawn(SpawnOpts::default());
    let first = SchedulerRuntime::spawn(first).expect("scheduler runtime starts");

    let _second = SchedulerRuntime::spawn(scheduler()).expect("scheduler runtime starts");
    let process = first
        .node()
        .try_assume_pid_scope(first_pid.to_erly())
        .expect("the test PID belongs to the first VM");

    let summary = process
        .summary_blocking()
        .expect("the handle retains its originating VM")
        .expect("process is alive");
    assert_eq!(summary.pid, first_pid.to_erly());
}

#[test]
fn introspection_has_async_defaults_and_guarded_blocking_twins() {
    let mut scheduler = scheduler();
    let pid = scheduler.process_table_mut().spawn(SpawnOpts::default());
    let vm = SchedulerRuntime::spawn(scheduler).expect("scheduler runtime starts");
    let process = vm
        .node()
        .try_assume_pid_scope(pid.to_erly())
        .expect("the test PID belongs to this VM");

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
}
