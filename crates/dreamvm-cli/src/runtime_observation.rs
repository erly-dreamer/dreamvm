//! Maintainer-only stopped runtime output for the non-distributed daemon.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_interp::code_service_observation::{
    CodeServiceFallback, CodeServiceObservationSnapshot, CodeServiceOperationKind,
    CodeServiceTerminal,
};
use dreamvm_interp::map_update_observation::{
    MapUpdateBackend, MapUpdateObservationSnapshot, MapUpdateOperation, MapUpdateOutcome,
    MapUpdateSizeBucket, MapUpdateSource, take_map_update_observation,
};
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
    map_updates: MapUpdateObservationSnapshot,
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
            map_updates: take_map_update_observation(),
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
    map_updates: MapUpdateReport,
    code_service: CodeServiceReport,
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
    map_updates: MapUpdateReport,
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

#[derive(Debug, Serialize)]
struct MapUpdateReport {
    sites: Vec<MapUpdateSiteReport>,
}

#[derive(Debug, Serialize)]
struct MapUpdateSiteReport {
    backend: &'static str,
    operation: &'static str,
    source: &'static str,
    attempts: u64,
    outcomes: BTreeMap<&'static str, u64>,
    source_entries: u64,
    max_source_entries: u64,
    update_pairs: u64,
    max_update_pairs: u64,
    source_size_buckets: BTreeMap<&'static str, u64>,
    scratch_allocations: u64,
    scratch_requested_payload_bytes: u64,
    output_builder_buffers: u64,
    output_builder_requested_payload_bytes: u64,
    logical_source_entry_clones: u64,
}

#[derive(Debug, Serialize)]
struct CodeServiceReport {
    saturated: bool,
    terminals_conserve: bool,
    synchronous_fallbacks: BTreeMap<&'static str, u64>,
    operations: Vec<CodeServiceOperationReport>,
}

#[derive(Debug, Serialize)]
struct CodeServiceOperationReport {
    operation: &'static str,
    submissions: u64,
    serialized_claims: u64,
    concurrent_query_claims: u64,
    terminals: BTreeMap<&'static str, u64>,
    requested_modules: u64,
    max_requested_module_batch: u64,
    prepared_modules: u64,
    max_prepared_module_batch: u64,
    preparation_failures: u64,
    worker_starts: u64,
    worker_completions: u64,
    worker_panics: u64,
    queue_wait_ns: u64,
    max_queue_wait_ns: u64,
    preparation_ns: u64,
    max_preparation_ns: u64,
    apply_ns: u64,
    max_apply_ns: u64,
    whole_operation_ns: u64,
    max_whole_operation_ns: u64,
    code_server_lock_acquisitions: u64,
    code_server_lock_wait_ns: u64,
    max_code_server_lock_wait_ns: u64,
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
        FastResumeDeclineReason::FileDeviceService => "file_device_service",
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

fn map_update_report(snapshot: MapUpdateObservationSnapshot) -> MapUpdateReport {
    let mut sites = Vec::with_capacity(
        MapUpdateBackend::ALL.len() * MapUpdateOperation::ALL.len() * MapUpdateSource::ALL.len(),
    );
    for backend in MapUpdateBackend::ALL {
        for operation in MapUpdateOperation::ALL {
            for source in MapUpdateSource::ALL {
                let site = *snapshot.site(backend, operation, source);
                let outcomes = MapUpdateOutcome::ALL
                    .into_iter()
                    .map(|outcome| (outcome.name(), site.outcomes(outcome)))
                    .collect::<BTreeMap<_, _>>();
                let classified = outcomes.values().copied().try_fold(0_u64, u64::checked_add);
                assert_eq!(
                    Some(site.attempts()),
                    classified,
                    "map-update attempts must have exactly one terminal outcome"
                );
                let source_size_buckets = MapUpdateSizeBucket::ALL
                    .into_iter()
                    .map(|bucket| (bucket.name(), site.size_bucket(bucket)))
                    .collect::<BTreeMap<_, _>>();
                let bucketed = source_size_buckets
                    .values()
                    .copied()
                    .try_fold(0_u64, u64::checked_add);
                assert_eq!(
                    Some(site.attempts()),
                    bucketed,
                    "map-update attempts must have exactly one source-size bucket"
                );
                if source == MapUpdateSource::NonMap {
                    assert_eq!(site.source_entries(), 0, "non-map rows have no entries");
                    assert_eq!(
                        site.max_source_entries(),
                        0,
                        "non-map rows have no maximum entry count"
                    );
                }
                assert!(
                    site.logical_source_entry_clones() <= site.source_entries(),
                    "logical source-entry clones cannot exceed presented entries"
                );
                sites.push(MapUpdateSiteReport {
                    backend: backend.name(),
                    operation: operation.name(),
                    source: source.name(),
                    attempts: site.attempts(),
                    outcomes,
                    source_entries: site.source_entries(),
                    max_source_entries: site.max_source_entries(),
                    update_pairs: site.update_pairs(),
                    max_update_pairs: site.max_update_pairs(),
                    source_size_buckets,
                    scratch_allocations: site.scratch_allocations(),
                    scratch_requested_payload_bytes: site.scratch_requested_payload_bytes(),
                    output_builder_buffers: site.output_builder_buffers(),
                    output_builder_requested_payload_bytes: site
                        .output_builder_requested_payload_bytes(),
                    logical_source_entry_clones: site.logical_source_entry_clones(),
                });
            }
        }
    }
    MapUpdateReport { sites }
}

fn code_service_report(snapshot: CodeServiceObservationSnapshot) -> CodeServiceReport {
    let synchronous_fallbacks = CodeServiceFallback::ALL
        .into_iter()
        .map(|fallback| (fallback.name(), snapshot.fallback(fallback)))
        .collect();
    let operations = CodeServiceOperationKind::ALL
        .into_iter()
        .map(|kind| {
            let row = snapshot.operation(kind);
            let terminals = CodeServiceTerminal::ALL
                .into_iter()
                .map(|terminal| (terminal.name(), row.terminal(terminal)))
                .collect();
            CodeServiceOperationReport {
                operation: kind.name(),
                submissions: row.submissions(),
                serialized_claims: row.serialized_claims(),
                concurrent_query_claims: row.concurrent_query_claims(),
                terminals,
                requested_modules: row.requested_modules(),
                max_requested_module_batch: row.max_requested_module_batch(),
                prepared_modules: row.prepared_modules(),
                max_prepared_module_batch: row.max_prepared_module_batch(),
                preparation_failures: row.preparation_failures(),
                worker_starts: row.worker_starts(),
                worker_completions: row.worker_completions(),
                worker_panics: row.worker_panics(),
                queue_wait_ns: row.queue_wait_ns(),
                max_queue_wait_ns: row.max_queue_wait_ns(),
                preparation_ns: row.preparation_ns(),
                max_preparation_ns: row.max_preparation_ns(),
                apply_ns: row.apply_ns(),
                max_apply_ns: row.max_apply_ns(),
                whole_operation_ns: row.whole_operation_ns(),
                max_whole_operation_ns: row.max_whole_operation_ns(),
                code_server_lock_acquisitions: row.code_server_lock_acquisitions(),
                code_server_lock_wait_ns: row.code_server_lock_wait_ns(),
                max_code_server_lock_wait_ns: row.max_code_server_lock_wait_ns(),
            }
        })
        .collect();
    CodeServiceReport {
        saturated: snapshot.saturated(),
        terminals_conserve: snapshot.terminals_conserve(),
        synchronous_fallbacks,
        operations,
    }
}

#[cfg(test)]
fn report_from_snapshots(
    scheduler_count: usize,
    snapshots: &[StoppedRuntimeObservation],
) -> RuntimeObservationReport {
    report_from_snapshots_and_code_service(
        scheduler_count,
        snapshots,
        CodeServiceObservationSnapshot::default(),
    )
}

fn report_from_snapshots_and_code_service(
    scheduler_count: usize,
    snapshots: &[StoppedRuntimeObservation],
    code_service: CodeServiceObservationSnapshot,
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
    let mut map_updates = MapUpdateObservationSnapshot::default();
    for snapshot in snapshots {
        fast_resume.merge_from(snapshot.fast_resume);
        scheduler_work.merge_from(snapshot.scheduler_work);
        message_path.merge_from(snapshot.message_path);
        garbage_collection.merge_from(snapshot.garbage_collection);
        socket_list_construction.merge_from(snapshot.socket_list_construction);
        trap_result_ownership.merge_from(snapshot.trap_result_ownership);
        running_process_gc_roots.merge_from(snapshot.running_process_gc_roots);
        map_updates.merge_from(snapshot.map_updates);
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
            map_updates: map_update_report(snapshot.map_updates),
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
        map_updates: map_update_report(map_updates),
        code_service: code_service_report(code_service),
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

/// Consume the one VM-global observer only after every scheduler stopped.
///
/// A missing stopped snapshot means a bounded scheduler join detached. In that
/// case a producer can still hold and mutate the observer, so the runtime must
/// neither take/reset it nor publish a partial report.
pub(crate) fn take_complete_stopped_code_service_observation(
    scheduler_count: usize,
    snapshots: &[StoppedRuntimeObservation],
    observation: Arc<dreamvm_interp::code_service_observation::CodeServiceObservation>,
) -> Option<CodeServiceObservationSnapshot> {
    if snapshots.len() != scheduler_count {
        tracing::warn!(
            expected = scheduler_count,
            stopped = snapshots.len(),
            "skipping runtime observation because a scheduler did not stop"
        );
        return None;
    }
    Some(observation.wait_for_workers_and_take())
}

/// Merge stopped scheduler snapshots and write the requested deterministic
/// report. An unset environment variable is a no-op.
pub(crate) fn write_if_requested(
    scheduler_count: usize,
    snapshots: &[StoppedRuntimeObservation],
    code_service: CodeServiceObservationSnapshot,
) {
    let Some(path) = std::env::var_os(OUTPUT_PATH_ENV).map(PathBuf::from) else {
        return;
    };
    assert!(
        path.is_absolute(),
        "{OUTPUT_PATH_ENV} must name an absolute output path"
    );

    let report = report_from_snapshots_and_code_service(scheduler_count, snapshots, code_service);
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
            map_updates: MapUpdateObservationSnapshot::default(),
        }
    }

    fn snapshot_with_hamt_assoc(source_entries: usize) -> StoppedRuntimeObservation {
        use dreamvm_interp::map_update_observation::{
            begin_map_update_observation, reset_map_update_observation,
        };

        reset_map_update_observation();
        let attempt = begin_map_update_observation(
            MapUpdateBackend::Interpreter,
            MapUpdateOperation::Assoc,
            MapUpdateSource::Hamt,
            source_entries,
            1,
        );
        attempt.record_scratch(1, 16);
        attempt.record_output_builder(1, 64);
        attempt.complete();
        let mut snapshot = empty_snapshot();
        snapshot.map_updates = take_map_update_observation();
        snapshot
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
        let map_sites = value["map_updates"]["sites"].as_array().unwrap();
        assert_eq!(map_sites.len(), 12);
        assert_eq!(map_sites[0]["backend"], "interpreter");
        assert_eq!(map_sites[0]["operation"], "assoc");
        assert_eq!(map_sites[0]["source"], "flat");
        assert_eq!(map_sites[0]["attempts"], 0);
        assert_eq!(map_sites[0]["outcomes"].as_object().unwrap().len(), 4);
        assert_eq!(
            map_sites[0]["source_size_buckets"]
                .as_object()
                .unwrap()
                .len(),
            MapUpdateSizeBucket::ALL.len()
        );
        let code_service = &value["code_service"];
        assert_eq!(code_service["saturated"], false);
        assert_eq!(code_service["terminals_conserve"], true);
        assert_eq!(
            code_service["synchronous_fallbacks"]
                .as_object()
                .unwrap()
                .len(),
            CodeServiceFallback::ALL.len()
        );
        let code_operations = code_service["operations"].as_array().unwrap();
        assert_eq!(code_operations.len(), CodeServiceOperationKind::ALL.len());
        assert_eq!(code_operations[0]["operation"], "ensure_loaded");
        assert_eq!(code_operations[0]["submissions"], 0);
        assert_eq!(
            code_operations[0]["terminals"].as_object().unwrap().len(),
            CodeServiceTerminal::ALL.len()
        );
        assert_eq!(code_operations[0]["whole_operation_ns"], 0);
        assert_eq!(code_operations[0]["code_server_lock_acquisitions"], 0);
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
            value["fast_resume"]["decline_reasons"]["file_device_service"],
            0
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
    fn merged_report_preserves_each_stopped_map_update_snapshot_once() {
        let snapshots = [snapshot_with_hamt_assoc(40), snapshot_with_hamt_assoc(80)];
        let value: serde_json::Value =
            serde_json::from_slice(&encode_report(&report_from_snapshots(2, &snapshots))).unwrap();

        let aggregate = value["map_updates"]["sites"]
            .as_array()
            .unwrap()
            .iter()
            .find(|site| {
                site["backend"] == "interpreter"
                    && site["operation"] == "assoc"
                    && site["source"] == "hamt"
            })
            .unwrap();
        assert_eq!(aggregate["attempts"], 2);
        assert_eq!(aggregate["outcomes"]["completed"], 2);
        assert_eq!(aggregate["source_entries"], 120);
        assert_eq!(aggregate["max_source_entries"], 80);
        assert_eq!(aggregate["scratch_allocations"], 2);
        assert_eq!(aggregate["scratch_requested_payload_bytes"], 32);
        assert_eq!(aggregate["output_builder_buffers"], 2);
        assert_eq!(aggregate["output_builder_requested_payload_bytes"], 128);

        for scheduler in value["schedulers"].as_array().unwrap() {
            let site = scheduler["map_updates"]["sites"]
                .as_array()
                .unwrap()
                .iter()
                .find(|site| {
                    site["backend"] == "interpreter"
                        && site["operation"] == "assoc"
                        && site["source"] == "hamt"
                })
                .unwrap();
            assert_eq!(site["attempts"], 1);
            assert_eq!(site["outcomes"]["completed"], 1);
        }
        assert_eq!(
            take_map_update_observation(),
            MapUpdateObservationSnapshot::default(),
            "taking each stopped snapshot resets caller-thread storage"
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

    #[test]
    fn incomplete_scheduler_set_does_not_consume_vm_observer() {
        let observation =
            Arc::new(dreamvm_interp::code_service_observation::CodeServiceObservation::default());
        observation.record_fallback(CodeServiceFallback::CallerUnavailable);
        let snapshots = [empty_snapshot()];

        assert!(
            take_complete_stopped_code_service_observation(2, &snapshots, Arc::clone(&observation))
                .is_none()
        );
        assert_eq!(
            observation
                .wait_for_workers_and_take()
                .fallback(CodeServiceFallback::CallerUnavailable),
            1,
            "the incomplete shutdown must leave the VM observer untouched"
        );
    }
}
