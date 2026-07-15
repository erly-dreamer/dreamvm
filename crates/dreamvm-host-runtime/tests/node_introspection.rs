//! Application-facing introspection through a running [`Node`].

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{IntrospectionError, SchedulerRuntime};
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
    let vm = SchedulerRuntime::spawn(scheduler);
    let process = vm.node().assume_pid_scope(pid.clone());

    let summary = process
        .summary()
        .expect("scheduler answers")
        .expect("process is alive");
    assert_eq!(summary.pid, pid);
    assert_eq!(summary.message_queue_len, 0);

    let memory = vm.node().memory_stats().expect("scheduler answers");
    assert!(memory.process_count >= 1);
    assert_eq!(memory.total_message_queue_len, 0);
}

#[test]
fn process_reads_reject_a_handle_from_another_vm() {
    let mut first = scheduler();
    let first_pid = first.process_table_mut().spawn(SpawnOpts::default());
    let first = SchedulerRuntime::spawn(first);

    let second = SchedulerRuntime::spawn(scheduler());
    let foreign = first.node().assume_pid_scope(first_pid);

    assert!(matches!(
        second.node().process_summary(&foreign),
        Err(IntrospectionError::ForeignProcessHandle)
    ));
}
