//! Maintainer-only stopped runtime output for the non-distributed daemon.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use dreamvm_process::message_observation::{MailboxTargetState, MessageSnapshot};
use dreamvm_sched::Scheduler;
use dreamvm_sched::fast_resume_observation::{FastResumeDeclineReason, FastResumeSnapshot};
use dreamvm_sched::runtime_observation::{
    GcObservationSnapshot, RunningProcessGcRootSnapshot, SocketListConstructionCounts,
    take_gc_observation, take_socket_list_construction_counts,
};
use dreamvm_sched::trap_result_observation::TrapResultOwnershipSnapshot;
use dreamvm_sched::work_observation::SchedulerWorkSnapshot;
use serde::Serialize;

/// Explicit output path understood by an observer-enabled daemon.
pub(crate) const OUTPUT_PATH_ENV: &str = "DREAMVM_PERF_RUNTIME_JSON";

/// One scheduler thread's snapshots, captured after its drive loop stops.
pub(crate) struct StoppedRuntimeObservation {
    fast_resume: FastResumeSnapshot,
    scheduler_work: SchedulerWorkSnapshot,
    message_path: MessageSnapshot,
    garbage_collection: GcObservationSnapshot,
    socket_list_construction: SocketListConstructionCounts,
    trap_result_ownership: TrapResultOwnershipSnapshot,
    running_process_gc_roots: RunningProcessGcRootSnapshot,
}

impl StoppedRuntimeObservation {
    /// Capture scheduler-owned and caller-thread observers after driving stops.
    ///
    /// The GC and socket-builder snapshots must be taken here, before this
    /// scheduler OS thread exits. The daemon owner cannot read another thread's
    /// storage after joining it.
    pub(crate) fn capture(scheduler: &Scheduler) -> Self {
        Self {
            fast_resume: scheduler.fast_resume_observation(),
            scheduler_work: scheduler.scheduler_work_observation(),
            message_path: scheduler.process_table().message_observation(),
            garbage_collection: take_gc_observation(),
            socket_list_construction: take_socket_list_construction_counts(),
            trap_result_ownership: scheduler.trap_result_ownership_observation(),
            running_process_gc_roots: scheduler.running_process_gc_root_observation(),
        }
    }
}

#[derive(Debug, Serialize)]
struct RuntimeObservationReport {
    schema: &'static str,
    scheduler_count: usize,
    fast_resume: FastResumeReport,
    scheduler_work: SchedulerWorkReport,
    message_path: MessagePathReport,
    garbage_collection: GarbageCollectionReport,
    socket_list_construction: SocketListConstructionReport,
    trap_result_ownership: TrapResultOwnershipReport,
    running_process_gc_roots: RunningProcessGcRootReport,
    schedulers: Vec<SchedulerObservationReport>,
}

#[derive(Debug, Serialize)]
struct SchedulerObservationReport {
    scheduler_index: usize,
    fast_resume: FastResumeReport,
    scheduler_work: SchedulerWorkReport,
    message_path: MessagePathReport,
    garbage_collection: GarbageCollectionReport,
    socket_list_construction: SocketListConstructionReport,
    trap_result_ownership: TrapResultOwnershipReport,
    running_process_gc_roots: RunningProcessGcRootReport,
}

#[derive(Debug, Serialize)]
struct FastResumeReport {
    attempts: u64,
    accepts: u64,
    declines: u64,
    decline_reasons: BTreeMap<&'static str, u64>,
}

#[derive(Debug, Serialize)]
struct SchedulerWorkReport {
    useful_process_slots: u64,
    normal_process_slots: u64,
    inline_process_slots: u64,
    run_queue_dequeues: u64,
    empty_run_queue_polls: u64,
    park_attempts: u64,
    cross_home_process_signals: u64,
    idle_steal_probes: u64,
    idle_steal_candidates: u64,
    push_rebalance_probes: u64,
    push_rebalance_candidates: u64,
    migration_requests: u64,
    migration_grants: u64,
    migration_declines: u64,
    pull_migrations_routed: u64,
    push_migrations_routed: u64,
    offline_migrations_routed: u64,
    spawn_placement_migrations_routed: u64,
    migrations_installed: u64,
    migration_token_restores: u64,
}

#[derive(Debug, Serialize)]
struct MessagePathReport {
    local_delivery_attempts: u64,
    resident_admissions: u64,
    transfer_handoffs: u64,
    dead_target_drops: u64,
    mailbox_enqueues: u64,
    io_reply_intercepts: u64,
    wake_eligible_mailbox_enqueues: u64,
    mailbox_target_states: BTreeMap<&'static str, u64>,
    payload_copy_operations: u64,
    token_label_copy_operations: u64,
    off_heap_detach_operations: u64,
    alias_stage_attempts: u64,
    alias_resident_stages: u64,
    alias_transfer_stages: u64,
    alias_dead_drops: u64,
    alias_signal_detach_operations: u64,
    alias_signal_detach_words: u64,
    alias_receiver_revalidations: u64,
    alias_conversions: u64,
    alias_conversion_drops: u64,
    alias_conversion_copy_operations: u64,
    alias_conversion_copy_words: u64,
    monitor_setups: u64,
    demonitor_operations: u64,
    alias_registrations: u64,
    alias_removals: u64,
    receive_timer_arms: u64,
    receive_timer_cancellations: u64,
    selective_receive_scans: u64,
    selective_receive_scan_hits: u64,
    selective_receive_removals: u64,
}

#[derive(Debug, Serialize)]
struct GarbageCollectionReport {
    minor_requests: u64,
    major_requests: u64,
    hibernate_requests: u64,
    minor_escalations: u64,
    minor_passes: u64,
    major_full_sweep_passes: u64,
    root_slots_presented: u64,
    young_kept_words: u64,
    young_dropped_words: u64,
    old_kept_words: u64,
    old_dropped_words: u64,
    minor_promoted_words: u64,
    major_evacuated_words: u64,
}

#[derive(Debug, Serialize)]
struct SocketListConstructionReport {
    bytes_to_charlist_invocations: u64,
    bytes_to_charlist_input_bytes: u64,
    list_cells_constructed: u64,
    binary_payload_list_prefix_branches: u64,
    binary_payload_proper_list_branches: u64,
}

#[derive(Debug, Serialize)]
struct TrapResultOwnershipReport {
    certified_local_adoptions: u64,
    home_copy_operations: u64,
    home_copy_words: u64,
}

#[derive(Debug, Serialize)]
struct RunningProcessGcRootReport {
    running_process_collections: u64,
    x_register_root_slots: u64,
    y_stack_root_slots: u64,
    other_root_slots: u64,
    running_process_root_slots: u64,
    max_x_register_extent: u64,
    max_y_stack_extent: u64,
}

fn decline_reason_name(reason: FastResumeDeclineReason) -> &'static str {
    match reason {
        FastResumeDeclineReason::RunnableProcess => "runnable_process",
        FastResumeDeclineReason::ContinuationBurstLimit => "continuation_burst_limit",
        FastResumeDeclineReason::HaltDrain => "halt_drain",
        FastResumeDeclineReason::PendingHalt => "pending_halt",
        FastResumeDeclineReason::VmHalt => "vm_halt",
        FastResumeDeclineReason::NativeFinalizer => "native_finalizer",
        FastResumeDeclineReason::DueTimer => "due_timer",
        FastResumeDeclineReason::StagedWakeup => "staged_wakeup",
        FastResumeDeclineReason::PendingTrap => "pending_trap",
        FastResumeDeclineReason::PendingSignalArm => "pending_signal_arm",
        FastResumeDeclineReason::RegisteredSocket => "registered_socket",
        FastResumeDeclineReason::NativeMessageDelivery => "native_message_delivery",
        FastResumeDeclineReason::PendingPortMessage => "pending_port_message",
        FastResumeDeclineReason::IpTracer => "ip_tracer",
        FastResumeDeclineReason::OpenPort => "open_port",
        FastResumeDeclineReason::RustHost => "rust_host",
        FastResumeDeclineReason::ApplyResultRoute => "apply_result_route",
        FastResumeDeclineReason::DistributionInbox => "distribution_inbox",
        FastResumeDeclineReason::SchedulerInbox => "scheduler_inbox",
        FastResumeDeclineReason::AutoloadCompletion => "autoload_completion",
        FastResumeDeclineReason::CodeOperationInbox => "code_operation_inbox",
        FastResumeDeclineReason::OsSignal => "os_signal",
        FastResumeDeclineReason::ModuleTrace => "module_trace",
        FastResumeDeclineReason::CodeOperation => "code_operation",
        FastResumeDeclineReason::MicrostateAccounting => "microstate_accounting",
        FastResumeDeclineReason::SchedulerWallTime => "scheduler_wall_time",
        FastResumeDeclineReason::SystemProfile => "system_profile",
        FastResumeDeclineReason::SystemMonitor => "system_monitor",
    }
}

fn mailbox_state_name(state: MailboxTargetState) -> &'static str {
    match state {
        MailboxTargetState::Created => "created",
        MailboxTargetState::Runnable => "runnable",
        MailboxTargetState::Running => "running",
        MailboxTargetState::Waiting => "waiting",
        MailboxTargetState::TrapWaitingMailbox => "trap_waiting_mailbox",
        MailboxTargetState::TrapWaitingOther => "trap_waiting_other",
        MailboxTargetState::Hibernated => "hibernated",
        MailboxTargetState::Suspended => "suspended",
        MailboxTargetState::Exiting => "exiting",
        MailboxTargetState::Exited => "exited",
    }
}

fn fast_resume_report(snapshot: FastResumeSnapshot) -> FastResumeReport {
    let declines = snapshot.declined();
    assert_eq!(
        snapshot.attempts(),
        snapshot
            .accepts()
            .checked_add(declines)
            .expect("fast-resume accounting overflow"),
        "fast-resume attempts must equal accepts plus declines"
    );
    FastResumeReport {
        attempts: snapshot.attempts(),
        accepts: snapshot.accepts(),
        declines,
        decline_reasons: FastResumeDeclineReason::ALL
            .into_iter()
            .map(|reason| (decline_reason_name(reason), snapshot.declines(reason)))
            .collect(),
    }
}

fn scheduler_work_report(snapshot: SchedulerWorkSnapshot) -> SchedulerWorkReport {
    assert_eq!(
        snapshot.migration_requests(),
        snapshot
            .migration_grants()
            .saturating_add(snapshot.migration_declines()),
        "migration requests must equal grants plus declines"
    );
    SchedulerWorkReport {
        useful_process_slots: snapshot.useful_process_slots(),
        normal_process_slots: snapshot.normal_process_slots(),
        inline_process_slots: snapshot.inline_process_slots(),
        run_queue_dequeues: snapshot.run_queue_dequeues(),
        empty_run_queue_polls: snapshot.empty_run_queue_polls(),
        park_attempts: snapshot.park_attempts(),
        cross_home_process_signals: snapshot.cross_home_process_signals(),
        idle_steal_probes: snapshot.idle_steal_probes(),
        idle_steal_candidates: snapshot.idle_steal_candidates(),
        push_rebalance_probes: snapshot.push_rebalance_probes(),
        push_rebalance_candidates: snapshot.push_rebalance_candidates(),
        migration_requests: snapshot.migration_requests(),
        migration_grants: snapshot.migration_grants(),
        migration_declines: snapshot.migration_declines(),
        pull_migrations_routed: snapshot.pull_migrations_routed(),
        push_migrations_routed: snapshot.push_migrations_routed(),
        offline_migrations_routed: snapshot.offline_migrations_routed(),
        spawn_placement_migrations_routed: snapshot.spawn_placement_migrations_routed(),
        migrations_installed: snapshot.migrations_installed(),
        migration_token_restores: snapshot.migration_token_restores(),
    }
}

fn message_path_report(snapshot: MessageSnapshot) -> MessagePathReport {
    assert_eq!(
        snapshot.local_delivery_attempts(),
        snapshot.classified_local_delivery_outcomes(),
        "local delivery attempts must have exactly one classified outcome"
    );
    let mailbox_target_states = MailboxTargetState::ALL
        .into_iter()
        .map(|state| {
            (
                mailbox_state_name(state),
                snapshot.mailbox_target_state(state),
            )
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        snapshot.mailbox_enqueues(),
        mailbox_target_states
            .values()
            .copied()
            .fold(0, u64::saturating_add),
        "mailbox enqueues must equal the target-state buckets"
    );
    assert_eq!(
        snapshot.alias_stage_attempts(),
        snapshot.classified_alias_stage_outcomes(),
        "alias stage attempts must have exactly one classified outcome"
    );
    assert_eq!(
        snapshot.alias_receiver_revalidations(),
        snapshot.classified_alias_revalidation_outcomes(),
        "alias revalidations must have exactly one classified outcome"
    );
    assert_eq!(
        snapshot.alias_conversions(),
        snapshot.alias_conversion_copy_operations(),
        "every converted alias signal must perform one receiver-home copy"
    );
    assert!(
        snapshot.selective_receive_scan_hits() <= snapshot.selective_receive_scans(),
        "selective-receive hits cannot exceed scans"
    );
    assert!(
        snapshot.selective_receive_removals() <= snapshot.selective_receive_scan_hits(),
        "selective-receive removals cannot exceed scan hits"
    );
    MessagePathReport {
        local_delivery_attempts: snapshot.local_delivery_attempts(),
        resident_admissions: snapshot.resident_admissions(),
        transfer_handoffs: snapshot.transfer_handoffs(),
        dead_target_drops: snapshot.dead_target_drops(),
        mailbox_enqueues: snapshot.mailbox_enqueues(),
        io_reply_intercepts: snapshot.io_reply_intercepts(),
        wake_eligible_mailbox_enqueues: snapshot.wake_eligible_mailbox_enqueues(),
        mailbox_target_states,
        payload_copy_operations: snapshot.payload_copy_operations(),
        token_label_copy_operations: snapshot.token_label_copy_operations(),
        off_heap_detach_operations: snapshot.off_heap_detach_operations(),
        alias_stage_attempts: snapshot.alias_stage_attempts(),
        alias_resident_stages: snapshot.alias_resident_stages(),
        alias_transfer_stages: snapshot.alias_transfer_stages(),
        alias_dead_drops: snapshot.alias_dead_drops(),
        alias_signal_detach_operations: snapshot.alias_signal_detach_operations(),
        alias_signal_detach_words: snapshot.alias_signal_detach_words(),
        alias_receiver_revalidations: snapshot.alias_receiver_revalidations(),
        alias_conversions: snapshot.alias_conversions(),
        alias_conversion_drops: snapshot.alias_conversion_drops(),
        alias_conversion_copy_operations: snapshot.alias_conversion_copy_operations(),
        alias_conversion_copy_words: snapshot.alias_conversion_copy_words(),
        monitor_setups: snapshot.monitor_setups(),
        demonitor_operations: snapshot.demonitor_operations(),
        alias_registrations: snapshot.alias_registrations(),
        alias_removals: snapshot.alias_removals(),
        receive_timer_arms: snapshot.receive_timer_arms(),
        receive_timer_cancellations: snapshot.receive_timer_cancellations(),
        selective_receive_scans: snapshot.selective_receive_scans(),
        selective_receive_scan_hits: snapshot.selective_receive_scan_hits(),
        selective_receive_removals: snapshot.selective_receive_removals(),
    }
}

fn garbage_collection_report(snapshot: GcObservationSnapshot) -> GarbageCollectionReport {
    assert_eq!(
        snapshot.minor_requests,
        snapshot
            .minor_passes
            .checked_add(snapshot.minor_escalations)
            .expect("minor collection accounting overflow"),
        "minor requests must equal minor passes plus escalations"
    );
    let requested_full_sweeps = snapshot
        .major_requests
        .checked_add(snapshot.hibernate_requests)
        .and_then(|requests| requests.checked_add(snapshot.minor_escalations))
        .expect("major collection accounting overflow");
    assert_eq!(
        snapshot.major_full_sweep_passes, requested_full_sweeps,
        "major passes must equal major, hibernate, and escalated minor requests"
    );
    let kept_words = snapshot
        .young_kept_words
        .checked_add(snapshot.old_kept_words)
        .expect("kept-word accounting overflow");
    let moved_words = snapshot
        .minor_promoted_words
        .checked_add(snapshot.major_evacuated_words)
        .expect("moved-word accounting overflow");
    assert_eq!(
        kept_words, moved_words,
        "kept words must equal promotion plus full-sweep evacuation"
    );
    GarbageCollectionReport {
        minor_requests: snapshot.minor_requests,
        major_requests: snapshot.major_requests,
        hibernate_requests: snapshot.hibernate_requests,
        minor_escalations: snapshot.minor_escalations,
        minor_passes: snapshot.minor_passes,
        major_full_sweep_passes: snapshot.major_full_sweep_passes,
        root_slots_presented: snapshot.root_slots_presented,
        young_kept_words: snapshot.young_kept_words,
        young_dropped_words: snapshot.young_dropped_words,
        old_kept_words: snapshot.old_kept_words,
        old_dropped_words: snapshot.old_dropped_words,
        minor_promoted_words: snapshot.minor_promoted_words,
        major_evacuated_words: snapshot.major_evacuated_words,
    }
}

fn socket_list_construction_report(
    snapshot: SocketListConstructionCounts,
) -> SocketListConstructionReport {
    assert!(
        snapshot.list_cells_constructed >= snapshot.bytes_to_charlist_input_bytes,
        "constructed list cells must cover every charlist input byte"
    );
    assert!(
        snapshot.binary_payload_proper_list_branches <= snapshot.bytes_to_charlist_invocations,
        "every binary proper-list branch must invoke the charlist builder"
    );
    SocketListConstructionReport {
        bytes_to_charlist_invocations: snapshot.bytes_to_charlist_invocations,
        bytes_to_charlist_input_bytes: snapshot.bytes_to_charlist_input_bytes,
        list_cells_constructed: snapshot.list_cells_constructed,
        binary_payload_list_prefix_branches: snapshot.binary_payload_list_prefix_branches,
        binary_payload_proper_list_branches: snapshot.binary_payload_proper_list_branches,
    }
}

fn trap_result_ownership_report(
    snapshot: TrapResultOwnershipSnapshot,
) -> TrapResultOwnershipReport {
    TrapResultOwnershipReport {
        certified_local_adoptions: snapshot.certified_local_adoptions(),
        home_copy_operations: snapshot.home_copy_operations(),
        home_copy_words: snapshot.home_copy_words(),
    }
}

fn running_process_gc_root_report(
    snapshot: RunningProcessGcRootSnapshot,
) -> RunningProcessGcRootReport {
    let report = RunningProcessGcRootReport {
        running_process_collections: snapshot.running_process_collections(),
        x_register_root_slots: snapshot.x_register_root_slots(),
        y_stack_root_slots: snapshot.y_stack_root_slots(),
        other_root_slots: snapshot.other_root_slots(),
        running_process_root_slots: snapshot.running_process_root_slots(),
        max_x_register_extent: snapshot.max_x_register_extent(),
        max_y_stack_extent: snapshot.max_y_stack_extent(),
    };
    assert_eq!(
        report.running_process_root_slots,
        report
            .x_register_root_slots
            .saturating_add(report.y_stack_root_slots)
            .saturating_add(report.other_root_slots),
        "running-process GC roots must reconcile with their composition"
    );
    report
}

fn report_from_snapshots(
    scheduler_count: usize,
    snapshots: &[StoppedRuntimeObservation],
) -> RuntimeObservationReport {
    assert_eq!(
        snapshots.len(),
        scheduler_count,
        "runtime output requires one stopped snapshot per scheduler"
    );

    let mut fast_resume = FastResumeSnapshot::default();
    let mut scheduler_work = SchedulerWorkSnapshot::default();
    let mut message_path = MessageSnapshot::default();
    let mut garbage_collection = GcObservationSnapshot::default();
    let mut socket_list_construction = SocketListConstructionCounts::default();
    let mut trap_result_ownership = TrapResultOwnershipSnapshot::default();
    let mut running_process_gc_roots = RunningProcessGcRootSnapshot::default();
    for snapshot in snapshots {
        fast_resume.merge_from(snapshot.fast_resume);
        scheduler_work.merge_from(snapshot.scheduler_work);
        message_path.merge_from(snapshot.message_path);
        garbage_collection.merge_from(snapshot.garbage_collection);
        socket_list_construction.merge_from(snapshot.socket_list_construction);
        trap_result_ownership.merge_from(snapshot.trap_result_ownership);
        running_process_gc_roots.merge_from(snapshot.running_process_gc_roots);
    }

    let schedulers = snapshots
        .iter()
        .enumerate()
        .map(|(scheduler_index, snapshot)| SchedulerObservationReport {
            scheduler_index,
            fast_resume: fast_resume_report(snapshot.fast_resume),
            scheduler_work: scheduler_work_report(snapshot.scheduler_work),
            message_path: message_path_report(snapshot.message_path),
            garbage_collection: garbage_collection_report(snapshot.garbage_collection),
            socket_list_construction: socket_list_construction_report(
                snapshot.socket_list_construction,
            ),
            trap_result_ownership: trap_result_ownership_report(snapshot.trap_result_ownership),
            running_process_gc_roots: running_process_gc_root_report(
                snapshot.running_process_gc_roots,
            ),
        })
        .collect();

    RuntimeObservationReport {
        schema: "dreamvm-runtime-observation-v1",
        scheduler_count,
        fast_resume: fast_resume_report(fast_resume),
        scheduler_work: scheduler_work_report(scheduler_work),
        message_path: message_path_report(message_path),
        garbage_collection: garbage_collection_report(garbage_collection),
        socket_list_construction: socket_list_construction_report(socket_list_construction),
        trap_result_ownership: trap_result_ownership_report(trap_result_ownership),
        running_process_gc_roots: running_process_gc_root_report(running_process_gc_roots),
        schedulers,
    }
}

fn encode_report(report: &RuntimeObservationReport) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(report)
        .expect("runtime report contains only serializable scalar values");
    bytes.push(b'\n');
    bytes
}

fn write_report(path: &Path, report: &RuntimeObservationReport) {
    std::fs::write(path, encode_report(report)).unwrap_or_else(|error| {
        panic!(
            "cannot write {OUTPUT_PATH_ENV} output {}: {error}",
            path.display()
        )
    });
}

/// Merge stopped scheduler snapshots and write the requested deterministic
/// report. An unset environment variable is a no-op.
pub(crate) fn write_if_requested(scheduler_count: usize, snapshots: &[StoppedRuntimeObservation]) {
    let Some(path) = std::env::var_os(OUTPUT_PATH_ENV).map(PathBuf::from) else {
        return;
    };
    assert!(
        path.is_absolute(),
        "{OUTPUT_PATH_ENV} must name an absolute output path"
    );

    let report = report_from_snapshots(scheduler_count, snapshots);
    write_report(&path, &report);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_snapshot() -> StoppedRuntimeObservation {
        StoppedRuntimeObservation {
            fast_resume: FastResumeSnapshot::default(),
            scheduler_work: SchedulerWorkSnapshot::default(),
            message_path: MessageSnapshot::default(),
            garbage_collection: GcObservationSnapshot::default(),
            socket_list_construction: SocketListConstructionCounts::default(),
            trap_result_ownership: TrapResultOwnershipSnapshot::default(),
            running_process_gc_roots: RunningProcessGcRootSnapshot::default(),
        }
    }

    #[test]
    fn merged_report_contains_every_bucket_in_a_deterministic_schema() {
        let snapshots = [empty_snapshot(), empty_snapshot()];
        let report = report_from_snapshots(2, &snapshots);
        let first = encode_report(&report);
        let second = encode_report(&report);
        assert_eq!(first, second);

        let value: serde_json::Value = serde_json::from_slice(&first).unwrap();
        assert_eq!(value["schema"], "dreamvm-runtime-observation-v1");
        assert_eq!(value["scheduler_count"], 2);
        let schedulers = value["schedulers"].as_array().unwrap();
        assert_eq!(schedulers.len(), 2);
        assert_eq!(schedulers[0]["scheduler_index"], 0);
        assert_eq!(schedulers[1]["scheduler_index"], 1);
        assert_eq!(value["fast_resume"]["attempts"], 0);
        assert_eq!(value["scheduler_work"]["useful_process_slots"], 0);
        assert_eq!(value["message_path"]["local_delivery_attempts"], 0);
        assert_eq!(value["message_path"]["alias_stage_attempts"], 0);
        assert_eq!(value["message_path"]["alias_conversion_copy_words"], 0);
        assert_eq!(value["message_path"]["selective_receive_scans"], 0);
        assert_eq!(value["garbage_collection"]["minor_requests"], 0);
        assert_eq!(
            value["socket_list_construction"]["list_cells_constructed"],
            0
        );
        assert_eq!(
            value["trap_result_ownership"]["certified_local_adoptions"],
            0
        );
        assert_eq!(
            value["running_process_gc_roots"]["running_process_root_slots"],
            0
        );
        assert_eq!(schedulers[0]["garbage_collection"]["minor_requests"], 0);
        assert_eq!(
            schedulers[1]["socket_list_construction"]["list_cells_constructed"],
            0
        );
        assert_eq!(
            value["fast_resume"]["decline_reasons"]
                .as_object()
                .unwrap()
                .len(),
            FastResumeDeclineReason::ALL.len()
        );
        assert_eq!(
            value["message_path"]["mailbox_target_states"]
                .as_object()
                .unwrap()
                .len(),
            MailboxTargetState::ALL.len()
        );
    }

    #[test]
    fn merged_report_preserves_gc_and_socket_thread_breakdowns() {
        let mut first = empty_snapshot();
        first.garbage_collection = GcObservationSnapshot {
            minor_requests: 1,
            minor_passes: 1,
            root_slots_presented: 3,
            young_kept_words: 2,
            minor_promoted_words: 2,
            ..GcObservationSnapshot::default()
        };
        first.socket_list_construction = SocketListConstructionCounts {
            bytes_to_charlist_invocations: 1,
            bytes_to_charlist_input_bytes: 4,
            list_cells_constructed: 4,
            ..SocketListConstructionCounts::default()
        };
        let mut second = empty_snapshot();
        second.garbage_collection = GcObservationSnapshot {
            major_requests: 1,
            major_full_sweep_passes: 1,
            root_slots_presented: 5,
            young_kept_words: 3,
            old_kept_words: 4,
            major_evacuated_words: 7,
            ..GcObservationSnapshot::default()
        };
        second.socket_list_construction = SocketListConstructionCounts {
            bytes_to_charlist_invocations: 2,
            bytes_to_charlist_input_bytes: 10,
            list_cells_constructed: 13,
            binary_payload_list_prefix_branches: 1,
            binary_payload_proper_list_branches: 1,
        };

        let value = serde_json::to_value(report_from_snapshots(2, &[first, second])).unwrap();
        assert_eq!(value["garbage_collection"]["minor_requests"], 1);
        assert_eq!(value["garbage_collection"]["major_requests"], 1);
        assert_eq!(value["garbage_collection"]["root_slots_presented"], 8);
        assert_eq!(
            value["socket_list_construction"]["bytes_to_charlist_invocations"],
            3
        );
        assert_eq!(
            value["socket_list_construction"]["list_cells_constructed"],
            17
        );
        assert_eq!(
            value["schedulers"][0]["garbage_collection"]["minor_passes"],
            1
        );
        assert_eq!(
            value["schedulers"][1]["socket_list_construction"]["binary_payload_list_prefix_branches"],
            1
        );
    }

    #[test]
    fn report_bytes_write_exactly_to_the_requested_path() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("runtime-observation.json");
        let report = report_from_snapshots(1, &[empty_snapshot()]);
        let expected = encode_report(&report);

        write_report(&path, &report);

        assert_eq!(std::fs::read(path).unwrap(), expected);
    }
}
