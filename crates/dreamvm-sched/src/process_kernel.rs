//! Process ownership shared by native-only and BEAM-capable runtimes.

/// Side work present in the original idle send holder, not permission to run it.
#[cfg(feature = "beam")]
#[derive(Default)]
pub(crate) struct SelectedSendSideConsumers {
    pub(crate) channel_reply: bool,
    pub(crate) port_trace: bool,
    pub(crate) custom_trace: bool,
}

#[cfg(feature = "beam")]
#[derive(Debug)]
pub(crate) enum ProcessApplyAdmissionFailure {
    Closed,
    Unavailable,
    Arguments,
    Resources,
    Incident(Option<crate::host_attachment::HostPanic>),
}

#[cfg(feature = "beam")]
impl ProcessApplyAdmissionFailure {
    pub(crate) fn into_public_error(self) -> dreamvm_messaging::ProcessApplyError {
        use dreamvm_messaging::ProcessApplyError as Error;
        match self {
            Self::Closed => Error::Closed,
            Self::Unavailable => Error::Unavailable,
            Self::Arguments => Error::Arguments,
            Self::Resources => Error::Resources,
            Self::Incident(_) => {
                unreachable!("a framework incident terminates its original process")
            }
        }
    }
}

#[cfg(feature = "beam")]
use crate::selected_tracer_event::{SelectedTracerEventFailure, SelectedTracerEventProgress};

use std::cell::Cell;
use std::collections::HashMap;

#[cfg(feature = "beam")]
use std::collections::VecDeque;
#[cfg(not(feature = "beam"))]
use std::future::Future;
#[cfg(not(feature = "beam"))]
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(feature = "beam"))]
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

#[cfg(feature = "beam")]
mod active_scope;
mod callbacks;
#[cfg(feature = "beam")]
mod file_device;
#[cfg(feature = "beam")]
mod flight;
mod introspect;
mod kernel;
#[cfg(feature = "beam")]
pub(crate) use kernel::SelectedSignalDrainOutcome;
mod lease;
mod mailbox_await;
mod mailbox_publication;
mod native_fiber;
mod process_request;
pub(crate) use process_request::FiberRequestDrive;
pub(crate) use process_request::FiberRequestGroup;
pub(crate) use process_request::REQUEST_SERVICE_WORK;
#[cfg(feature = "beam")]
pub(crate) use process_request::ResidentRequest;
pub(crate) use process_request::ResidentRequestBox;
#[cfg(feature = "beam")]
mod nif_env;
mod off_vm;
mod owner_exit;
mod port_lifecycle;
#[cfg(feature = "beam")]
mod process_bif;
#[cfg(feature = "beam")]
mod resume_recipes;
mod root_authority;
#[cfg(feature = "beam")]
mod send;
mod settlement;
mod timers;
#[cfg(feature = "beam")]
mod trace;
#[cfg(feature = "beam")]
mod yielding;
pub(crate) use callbacks::{ResidentAccess, ResidentCallbackContext};
#[cfg(feature = "beam")]
pub(crate) use file_device::SelectedFileDeviceReceiveSettlementState;
#[cfg(feature = "beam")]
pub use file_device::{
    FileDeviceServiceContext, FileDeviceServiceDriver, SelectedFileDeviceMailboxTakeFailure,
    SelectedFileDeviceReceiveSettlement,
};
#[cfg(feature = "beam")]
pub(crate) use flight::{
    MaterializationContainmentForward, MaterializationContainmentInverse,
    PendingReservationProvenance, PendingSelectedRevokedSpawnFlight,
    PendingSelectedRootlessTraceFlight, PreparedRunningProcessBifContainmentFlight,
    PreparedSelectedSendAdmissionFlight, prepare_single_containment_restore,
    prepare_single_containment_transfer, restore_single_containment, transfer_single_containment,
    validate_single_containment_restore,
};
#[cfg(feature = "beam")]
pub(crate) use introspect::{
    build_selected_introspect_result, complete_selected_introspect_snapshot,
    parse_taskless_selected_introspect_request, prepare_selected_introspect_plan,
    prepare_selected_process_display_plan, selected_existing_build_root, selected_introspect_list,
    selected_local_spawn_arguments, selected_local_spawn_monitor_tag, selected_port_info_term_plan,
    selected_process_info_fields, selected_process_info_heap_observation, selected_static_charlist,
};
pub(crate) use lease::{CurrentLeaseDisposition, apply_status_disposed, membership_for_status};
#[cfg(feature = "beam")]
pub(crate) use lease::{
    ResidentDeliveryWake, finish_selected_lease_disposition, finish_selected_staged_action_lease,
};
#[cfg(feature = "beam")]
pub(crate) use mailbox_publication::commit_retired_system_task_request;
#[cfg(feature = "beam")]
pub(crate) use mailbox_publication::contain_unstaged_resident_failure;
#[cfg(not(feature = "beam"))]
pub(crate) use mailbox_publication::install_native_selected_resident_inbox_publication;
#[cfg(feature = "beam")]
pub(crate) use mailbox_publication::{
    ActiveSelectedStagingDrain, InstalledRunningResidentInboxPublication,
    PendingSelectedReceiveTraceBatch, PendingSelectedReceiveTraceRoute,
    ResidentMailboxPublicationFailure, ResidentMailboxPublicationOutcome,
    ResidentRootedStagedDrainStep, ResidentStagedDrainTransaction, RunningOwnedTermBuildFailure,
    SelectedDeviceApplyInstallFailure, SelectedDeviceApplyPublication,
    SelectedDistSpawnReplyPublication, SelectedInboundChannelAliasPublication,
    SelectedInboundExitRoleBuildFailure, SelectedInboundExitTargetKind,
    SelectedInboundRelationshipPublication, SelectedIntrospectCompletion,
    SelectedIntrospectTargetBuildFailure, SelectedMailboxPayload, SelectedReceiveTracePreparation,
    SelectedReceiveTraceService, SelectedSystemCodeCheckCompletion, SelectedSystemTaskService,
    SelectedTraceProbeStep, commit_retired_introspect_request,
    commit_selected_introspect_completion, install_running_resident_inbox_publication,
    install_selected_built_mailbox_message, install_selected_built_mailbox_pair,
    install_selected_device_apply_mailbox_message, install_selected_mailbox_payload,
    install_selected_owned_built_mailbox_message, install_selected_owned_mailbox_message,
    install_selected_owned_mailbox_pair, prepare_selected_receive_trace_batch,
    prepare_selected_receive_trace_routes, prepare_selected_receive_trace_routes_for_drain,
    publish_same_owner_message_front, selected_loader_file_display_fallback,
    selected_loader_file_error_plan, selected_loader_file_error_report,
    selected_prim_file_filename_warning_plan, selected_receive_trace_after_install,
};
pub(crate) use mailbox_publication::{
    ResidentRootlessStagedFatalContainment, ResidentStagedDrainIntent, ResidentStagedDrainOutcome,
    SelectedInboundExitPublication, SelectedInboundMonitorExitPublication,
    commit_contained_staged_failures, contain_failed_resident_staged_front,
    recover_running_resident_inbox_front, retire_obsolete_system_task_failure,
};
#[cfg(any(test, not(feature = "beam")))]
pub(crate) use native_fiber::NativeFiber;
#[cfg(not(feature = "beam"))]
pub(crate) use native_fiber::NativeFiberEntry;
#[cfg(any(test, not(feature = "beam")))]
pub(crate) use native_fiber::NativeFiberPark;
pub(crate) use native_fiber::{
    DetachedTerminalAttachment, NativeFiberRegistry, PreparedResidentAttachment,
    drop_native_fiber_result,
};
#[cfg(not(feature = "beam"))]
pub(crate) use native_fiber::{
    NativeFiberExitResumeDestination, build_native_selected_process_exit_reason,
};
#[cfg(test)]
pub(crate) use native_fiber::{
    NativeFiberTerminalDropObservation, force_pending_native_activation_mismatch,
    take_pending_native_activation_mismatch,
};
#[cfg(feature = "beam")]
pub(crate) use nif_env::{
    ResidentNifInitProcessEnv, ResidentNifInitTimeslice, RustlerNormalProcessEnv,
    RustlerNormalTimeslice, RustlerWorkerProcessEnv, RustlerWorkerResume, RustlerWorkerTimeslice,
};
pub(crate) use off_vm::{
    PendingSelectedHostPublicationPurpose, PendingSelectedNativeStartup, PendingSelectedOffVmCall,
    PendingSelectedOffVmSend, PendingSelectedOffVmSendState, SelectedNativeExitDisposition,
    SelectedOffVmCallDrive,
};
#[cfg(feature = "beam")]
pub(crate) use off_vm::{
    PendingSelectedOffVmEval, PreparedSelectedOffVmEval, prepare_clock_offset_notifications,
};
#[cfg(feature = "beam")]
pub(crate) use owner_exit::DeferredOwnerExitOverride;
#[cfg(feature = "beam")]
pub(crate) use owner_exit::PreparedResidentTerminal;
#[cfg(not(feature = "beam"))]
pub(crate) use owner_exit::SelectedOwnerExitPostClose;
#[cfg(not(feature = "beam"))]
pub(crate) use owner_exit::claim_due_pending_owner_exit_from_store;
#[cfg(test)]
pub(crate) use owner_exit::finish_prepared_resident_terminal_with_test_claim;
#[cfg(not(feature = "beam"))]
pub(crate) use owner_exit::park_deferred_selected_owner_exit_on_lease;
#[cfg(not(feature = "beam"))]
pub(crate) use owner_exit::pending_work_overflow_plan;
#[cfg(feature = "beam")]
pub(crate) use owner_exit::prepare_active_resident_terminal;
#[cfg(not(feature = "beam"))]
pub(crate) use owner_exit::prepare_selected_owner_exit_close_on_lease;
#[cfg(all(test, feature = "beam"))]
pub(crate) use owner_exit::reject_next_terminal_cleanup_allocation_for_test;
#[cfg(feature = "beam")]
pub(crate) use owner_exit::{
    ActiveSelectedExitReason, PreparedPortExitEndpoint, PreparedTerminalOwnerFlight,
    PreparedTerminalOwnerForward, PreparedTerminalOwnerInverse, ResidentBodyTerminalsFlight,
    ResidentBodyTerminalsForward, ResidentBodyTerminalsInverse, RestoredRustApplyTerminal,
    RustHostSendLease, SelectedScheduledExitTrace, TaskTerminalCleanupSpare,
    TerminalApplyAckRetirement, TerminalCleanupAdmissionCold, TerminalTransferRefusal,
    apply_body_terminal_pending_reservations, apply_terminal_owner_pending_reservations,
    build_pending_work_overflow_reason, claim_selected_pending_owner_exit_from_store,
    install_pending_birth_terminal_token, into_resident_body_terminal_transfer,
    prepare_active_resident_terminal_record, prepare_active_resident_terminal_with_cleanup,
    prepare_active_resident_terminal_with_spare, prepare_resident_body_terminal_transfer,
    release_selected_ets_fixations_for_teardown, retain_beam_terminal_detached_roots,
    snapshot_selected_exit_trace, wait_selected_cleanup_admission,
};
pub(crate) use owner_exit::{
    ClaimedSelectedOwnerExitAdvance, ClaimedSelectedOwnerExitWork,
    DeferredOwnerExitOverrideFailure, LivePanicOwnerExitPayload, PendingSelectedOwnerExitClaim,
    PendingSelectedOwnerExitDrive, PendingSelectedResidentTerminal, PendingWorkOverflowReason,
    PendingWorkOverflowReasonBuild, PreparedResidentTerminalCleanupOwner,
    PreparedSelectedResidentCloseState, PreparedSelectedResidentTerminal,
    PreparedTerminalAttachment, ResidentExitMode, ResidentHaltStart, ResidentTerminalPrepareError,
    ResidentTerminalSelection, ResidentTerminalStart, SelectedOwnerExitPrepareDisposition,
    SelectedResidentHalt, SelectedResidentTerminal, SelectedResidentTerminalPrepareFailure,
    SelectedSupervisedHostStop, TerminalCleanupAdmission, admit_pending_terminal_cleanup,
    advance_claimed_selected_owner_exit, advance_deferred_owner_exit_override,
    arm_claimed_owner_exit_containment_retry, build_live_panic_reason,
    claim_deferred_selected_owner_exit, due_pending_owner_exit_pid,
    finish_prepared_closing_resident_terminal, finish_prepared_resident_close,
    park_selected_owner_exit_on_lease, park_terminal_cleanup_admission_on_lease,
    prepare_resident_terminal, prepare_resident_terminal_record,
    prepare_resident_terminal_with_cleanup, selected_owner_exit_retry_delay_ms,
    take_reprojected_pending_terminal_for_halt,
};
pub(crate) use port_lifecycle::PendingSelectedHostRelationship;
#[cfg(not(feature = "beam"))]
pub(crate) use port_lifecycle::SelectedNativeHostLinkOutcome;
#[cfg(feature = "beam")]
pub(crate) use port_lifecycle::{
    PreparedSelectedPortBirthHead, PreparedSelectedPortCloseTrace,
    SelectedPortCloseTraceCompletion, SelectedPortCloseTraceState, SelectedPortControlSchedule,
    SelectedPortControlSchedulePhase, SelectedPortControlSend, SelectedPortControlSendPhase,
};
#[cfg(feature = "beam")]
pub(crate) use process_bif::{
    DispatcherEffectContainment, IndexedSelectedTraceEventLoan, PendingSelectedPortRequest,
    PreparedRunningProcessBifContainment, PreparedSelectedProcessBifEffect,
    PreparedSelectedProcessBifPublication, PreparedSelectedProcessBifRelationship,
    PreparedSelectedProcessFlag, PreparedSelectedProcessMonitor,
    PreparedSelectedProcessMonitorOptions, PreparedSelectedSendAdmission,
    RunningSelectedPortSettlement, RunningSelectedProcessBifEffectCommit,
    RunningSelectedProcessBifSettlement, SelectedCallTraceCallbackLoan,
    SelectedSeqTraceDestination, SelectedTraceEventLoan, finish_running_selected_port_atom,
};
#[cfg(feature = "beam")]
pub(crate) use resume_recipes::{
    SelectedAllocatedAreasResumeRecipe, SelectedAllocatorResumeRecipe,
    SelectedInetControlResumeRecipe, SelectedInetSubscriptionResumeRecipe,
    SelectedProcsResumeRecipe, SelectedSeqTraceResetResumeRecipe,
};
#[cfg(feature = "beam")]
pub(crate) use root_authority::{
    BeamResidentRootAuthorities, NativeOwnerAbsence, ParkedBeamGcOutcome, RustHostGcBlock,
    RustHostNativeOwnerAuthority, RustHostResidentRootAuthorities, TaskNativeOwnerAuthority,
    TasklessGcBlock, TasklessNativeOwnerAuthority, TasklessResidentRootAuthorities,
    admit_beam_owner_transfer_inventory,
};
#[cfg(not(feature = "beam"))]
pub(crate) use root_authority::{
    NativeSelectedHolderRootAuthority, NativeSelectedRootAdmissionFailure, NativeSelectedRootOrder,
    admit_native_selected_process_roots, native_selected_holder_root_authority,
};
#[cfg(feature = "beam")]
pub(crate) use send::{
    NativeSelectedPendingWork, PreparedSelectedSendDestination, SelectedFittingEffects,
    SelectedMailboxAwaitEnvelope, commit_owner_local_alias_copy, commit_owner_local_send_copy,
    prepare_selected_send_destination_in, prepare_send_postpublication_containment,
    retire_selected_device_apply_attempt, rust_host_selected_send_fatal_exit,
    selected_send_noconnect_short_circuit,
};
#[cfg(all(feature = "beam", feature = "test-observability"))]
pub(crate) use send::{
    panic_next_fitting_relationship_commit, refuse_next_fitting_relationship_commit,
};
#[cfg(not(feature = "beam"))]
pub(crate) use settlement::ResidentSignalFoldSliceOutcome;
#[cfg(feature = "beam")]
pub(crate) use settlement::{
    EitherRustHostSource, PreparedSelectedMailboxAwaitDemonitor, RunningGetMapElementsSettlement,
    RunningMapUpdateSettlement, RunningOrdinarySendTraceAdvance,
    RunningResidentExceptionFromSequenceSettlement, RunningResidentExceptionMaterialization,
    RunningResidentFiberEvalSettlement, RunningResidentFiberExitSettlement,
    RunningResidentFiberRelationshipSettlement, RunningResidentFiberResolverSettlement,
    RunningResidentFiberTimerSettlement, RunningResidentInetControlSettlement,
    RunningResidentMailboxAwaitStartSettlement, RunningResidentNifInitSettlement,
    RunningResidentOnceBuild, RunningResidentSendSettlement, RunningSelectedPortControlEffect,
    RunningWritableConstructionException, RunningWritableConstructionPhaseOne,
    RunningWritableConstructionPostAppend, RunningWritableConstructionSettlement,
    RunningWritableInitialization, RustHostExitSourceBuildPass,
    RustHostResidentSendPreflightOutcome, RustHostResidentSendSettlement,
    RustHostSelectedSendDrive, RustHostSendSourceSettlement, RustHostSourceBuildPass,
    SelectedFiberReceiveDrive, SelectedFiberReceiveStep,
    SelectedFiberRelationshipPreparationFailure, SelectedInetControlReply,
    SelectedMailboxAwaitDrive, SelectedMailboxAwaitReturnPreparation,
    SelectedNativeFiberPrepublication, SelectedPendingBeamActivation, SelectedPendingBeamBuild,
    SelectedPendingBeamExit, SelectedSocketDataAdmission,
};
pub(crate) use settlement::{
    PreparedSelectedReplyDemonitor, RunningNativeEncodeBuild, RustHostSelectedExitDrive,
    SelectedSignalFoldService,
};
#[cfg(feature = "beam")]
pub(crate) use timers::build_selected_timer_payload;
pub(crate) use timers::{
    PendingSelectedTimerDelivery, PreparedSelectedNativeTimer, SelectedNativeTimerOwner,
};
#[cfg(feature = "beam")]
pub(crate) use trace::{
    PendingSelectedGcTrace, PendingSelectedPortStart, PendingSelectedRevokedSpawn,
    PendingSelectedRootlessTrace, PendingSelectedScheduleCapture, PendingSelectedScheduleTrace,
    PreparedSelectedCallerLinkRoute, PreparedSelectedCallerRelationship,
    PreparedSelectedRelationshipTrace, PreparedSelectedRelationshipTraceEvent,
    SelectedCallerLinkPublication, SelectedInboundDistSpawnTraceRoles, SelectedPortBirthTracePhase,
    SelectedPortLifecycleTrace, build_selected_dist_spawn_trace_header,
    complete_unpublished_call_port_clock, encode_port_trace_clock,
    port_trace_clock_admission_length, prepare_selected_dist_spawn_send_trace,
    prepare_selected_inbound_dist_spawn_trace, prepare_selected_port_lifecycle_trace,
    prepare_selected_relationship_trace, prepare_selected_rootless_trace_with_modules,
    prepare_selected_spawn_seq_trace, publish_selected_relationship_trace,
};
#[cfg(feature = "beam")]
pub(crate) use yielding::{
    RunningMailboxResumeDestination, RunningYieldingResumeDestination, RunningYieldingSlice,
    TraceAdmissionReadyRecipe, prepare_routed_port_trace, prepare_single_selected_trace_port,
    selected_builtin_port_lifecycle_destination, selected_builtin_tracer_destination,
    selected_trace4_associations_match,
};

#[cfg(all(test, feature = "beam"))]
thread_local! {
    pub(crate) static TEST_LOCAL_SPAWN_PARENT_TAKEOVER: std::cell::RefCell<Option<Arc<crate::environment::Environment>>> = const { std::cell::RefCell::new(None) };
    pub(crate) static TEST_LOCAL_SPAWN_REVOKED_PROOFS: Cell<usize> = const { Cell::new(0) };
}

// One test-owned arrival enters the genuine channel after the original real
// command Admission exists. It adds no runtime field or alternative result.
#[cfg(all(test, feature = "beam"))]
thread_local! {
    pub(crate) static TEST_PORT_COMMAND_PRIOR_ARRIVAL: std::cell::RefCell<Option<(DreamPid, HostOp)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, feature = "beam"))]
std::thread_local! {
    static REJECT_NEXT_SPAWN_LIMIT_ARGUMENT_STORAGE: Cell<bool> = const { Cell::new(false) };
}

#[cfg(all(test, feature = "beam", feature = "fault-inject"))]
thread_local! {
    static TEST_SCHEDULE_TRACE_PREPUBLICATION_REFUSAL: Cell<bool> = const { Cell::new(false) };
}

#[cfg(all(feature = "beam", feature = "fault-inject"))]
thread_local! {
    static TEST_NIF_INIT_CURSOR_RESERVATION_REFUSAL: Cell<bool> = const { Cell::new(false) };
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
thread_local! {
    static TEST_SELECTED_RESIDENT_ACTION_INSTALL_RETRY: Cell<u8> = const { Cell::new(0) };
    static TEST_SELECTED_ONCE_TERMINAL_SETTLEMENT_RETRY: Cell<Option<u8>> = const { Cell::new(None) };
    static TEST_SELECTED_RESIDENT_BUILD_RETIREMENT_REPORTS: Cell<usize> = const { Cell::new(0) };
    static TEST_SELECTED_PRIM_FILE_LIST_DIR_PREPUBLICATION_REFUSAL: Cell<bool> = const { Cell::new(false) };
    static TEST_SELECTED_PRIM_FILE_LIST_DIR_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
    static TEST_SELECTED_PRIM_FILE_LIST_DIR_WARNING_COMMITS: Cell<usize> = const { Cell::new(0) };
    static TEST_SELECTED_MAILBOX_AWAIT_PREPUBLICATION_REFUSAL: Cell<bool> = const { Cell::new(false) };
    static TEST_SELECTED_MAILBOX_AWAIT_TERMINAL_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
    static TEST_SELECTED_MAILBOX_AWAIT_TERMINAL_COMMITS: Cell<usize> = const { Cell::new(0) };
    static TEST_SELECTED_RUST_HOST_MAILBOX_PREPUBLICATION_REFUSAL: Cell<bool> = const { Cell::new(false) };
    static TEST_SELECTED_CRYPTO_HASH_NIF_ERROR_REFUSALS: Cell<u8> = const { Cell::new(0) };
    static TEST_SELECTED_CRYPTO_HASH_NIF_ERROR_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
    static TEST_SELECTED_MAP_SIZE_BADMAP_PREPUBLICATION_REFUSAL: Cell<bool> = const { Cell::new(false) };
    static TEST_SELECTED_MAP_SIZE_BADMAP_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
fn take_test_selected_resident_action_install_retry() -> bool {
    TEST_SELECTED_RESIDENT_ACTION_INSTALL_RETRY.with(|remaining| {
        let attempts = remaining.get();
        if attempts == 0 {
            return false;
        }
        remaining.set(attempts - 1);
        true
    })
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
fn take_test_selected_once_terminal_settlement_retry() -> bool {
    TEST_SELECTED_ONCE_TERMINAL_SETTLEMENT_RETRY.with(|remaining| match remaining.get() {
        None => false,
        Some(0) => {
            remaining.set(None);
            true
        }
        Some(skips) => {
            remaining.set(Some(skips - 1));
            false
        }
    })
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
fn take_test_selected_map_size_badmap_prepublication_refusal() -> bool {
    TEST_SELECTED_MAP_SIZE_BADMAP_PREPUBLICATION_REFUSAL.replace(false)
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
fn take_test_selected_prim_file_list_dir_prepublication_refusal() -> bool {
    TEST_SELECTED_PRIM_FILE_LIST_DIR_PREPUBLICATION_REFUSAL.replace(false)
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
fn take_test_selected_mailbox_await_prepublication_refusal() -> bool {
    TEST_SELECTED_MAILBOX_AWAIT_PREPUBLICATION_REFUSAL.replace(false)
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
fn take_test_selected_rust_host_mailbox_prepublication_refusal() -> bool {
    TEST_SELECTED_RUST_HOST_MAILBOX_PREPUBLICATION_REFUSAL.replace(false)
}

#[cfg(all(feature = "beam", feature = "test-observability"))]
fn take_test_selected_crypto_hash_nif_error_refusal() -> bool {
    TEST_SELECTED_CRYPTO_HASH_NIF_ERROR_REFUSALS.with(|remaining| {
        let value = remaining.get();
        if value == 0 {
            return false;
        }
        remaining.set(value - 1);
        true
    })
}

use dreamvm_atom_table::AtomTable;

#[cfg(not(feature = "beam"))]
use dreamvm_fiber::{Desire, TimerDeadline};
use dreamvm_fiber::{FiberFuture, Resume};

#[cfg(not(feature = "beam"))]
use dreamvm_node_substrate::HostMonitorTarget;
#[cfg(feature = "beam")]
use dreamvm_node_substrate::{
    BreakInfoEntry, BreakInfoKind, BreakInfoQueryAggregation, MemoryQueryAggregation,
    ProcessListQueryAggregation, SystemInfoQueryAggregation, SystemInfoShared,
};
use dreamvm_node_substrate::{
    EvalHandle, EvalPending, HostOp, LiveNodeIdentity, ProcessEffectError, ProcessEffectOutcome,
    ReplyScope, SendDest, SubstrateQuery, SubstrateQuerySender, SupervisedHostTaskOutcome,
    SupervisedHostTaskRole,
};

use dreamvm_node_substrate::{OffVmCallSource, SelectedOffVmCallSealFailure};

use dreamvm_node_substrate::{
    ProcessEffectAck, SelectedHostSendSource, SelectedNativeExitSource,
    SelectedNativeTimerDestination,
};

use dreamvm_process::DirectoryGeneration;

use dreamvm_process::ProcessStateRootAuthorities;

#[cfg(any(feature = "beam", test))]
use dreamvm_process::ResidentOwner;
use dreamvm_process::StagedEntry;
use dreamvm_process::signal_queue::Signal;
#[cfg(feature = "beam")]
use dreamvm_process::signal_queue::SystemTaskKind;

use dreamvm_process::{
    CurrentResident, LocalPidKey, ResidentCallbacks, ResidentOps, ResidentSemanticCallbacks,
};
#[cfg(feature = "beam")]
use dreamvm_process::{
    DistSendTarget, OffVmRemoteAction, OffVmRemoteChannelTarget, PendingOffVmRemoteChannelMonitor,
    ResidentOwnedSendPayload, SelectedMonitoredChannelAliasAdmissionFailure,
};
use dreamvm_process::{
    ExitReason, ExitStatusReason, MonitorRef, NameRegError, PendingWorkDefaultsStore,
    PendingWorkLimits, ProcessLimit, ProcessServices, ProcessState, ProcessStatus, RegName,
    ResidentRetirement, SignalDispatch, SpawnDefaultsStore, SpawnOpts,
};

use dreamvm_process::{
    OutgoingMonitorTarget, PrevalidatedResidentStagedPublication,
    ResidentInboxPublicationInstallFailure, ResidentSignalFoldAdmission, ResidentSignalFoldReason,
    ResidentSignalFoldRequest, ResidentSignalFoldSnapshot,
    SchedulerResidentInboxPostcommitPublication,
};

use dreamvm_resources::RustPanicMessage;
#[cfg(all(test, feature = "beam"))]
use dreamvm_resources::cross_sched::CrossSchedSignal;
use dreamvm_resources::cross_sched::{MigrationOverride, MigrationOverrideReservationError};
#[cfg(feature = "beam")]
use dreamvm_resources::native_message_inbox::DrainDisposition;
use dreamvm_resources::{CrossSchedulerActivity, ResourceOwner, ResourceOwnerRegistry};
#[cfg(feature = "beam")]
use dreamvm_resources::{OwnedMessageEnvelope, OwnedMessagePayload, StagedToken};
#[cfg(feature = "beam")]
use dreamvm_term::ExecutionWord;

use dreamvm_term::OwnedTerm;

use dreamvm_term::PreparedTermBuildPlan;
use dreamvm_term::{AtomIndex, Pid as DreamPid, Ref as DreamRef};

#[cfg(feature = "beam")]
use dreamvm_term::RegionSetPinnedTerm;
use dreamvm_term::RegionSetTermBuildRejection;
use dreamvm_term::{OwnedBinaryBytes, SchedulerTermLease};
#[cfg(test)]
use erly_symbols::Pid as ErlPid;
#[cfg(not(feature = "beam"))]
use futures_util::task::noop_waker_ref;

use crate::SpawnChildRequest;

use crate::host_attachment::RustHostAttachmentRootAuthority;
use crate::host_attachment::{
    CommittedActiveHostAttachment, CommittedPendingHostAttachment, DetachedHostAttachment,
    HostAttachmentKey, HostAttachmentStore, HostTerminalSelection, PreparedActiveHostAttachment,
    PreparedHostAttachment, PreparedHostTerminalAttachment, RustHostEffectPurpose,
};
use crate::resident_store::ActiveBeamResidentScope;
#[cfg(not(feature = "beam"))]
use crate::resident_store::NativeSelectedResidentStoreRootAuthority;

use crate::resident_store::PendingResidentKind;
#[cfg(feature = "beam")]
use crate::resident_store::RustHostResidentStoreRootAuthority;
use crate::resident_store::{
    ActiveExecution, CurrentResidentProjection, FiberAttachmentGeneration, FiberAttachmentKey,
    InitialMembership, PeerDisposition, PreparedPendingResident, ResidentBody, ResidentExecution,
    ResidentExecutionKind, ResidentSeatError, ResidentStore, ResidentTerminalAttachment, RunLease,
};
#[cfg(feature = "beam")]
use crate::resident_store::{BeamResidentStoreRootAuthority, TasklessResidentStoreRootAuthority};

#[cfg(feature = "beam")]
use crate::Task;
#[cfg(feature = "beam")]
use crate::resident_store::PendingResidentServiceObservation;
use crate::resident_store::PreparedClosingResident;
#[cfg(feature = "beam")]
use crate::root_inventory::{
    DeferredMessageSliceOutcome, ResidentSignalFoldSliceOutcome, RustHostRootInventory,
};
#[cfg(feature = "beam")]
use crate::root_inventory::{
    HibernateRootInventory, RunningInboxRootInventory, RunningRootInventory,
};
#[cfg(feature = "beam")]
use crate::root_inventory::{RootCountPlan, RootInventory, RootScope};

/// Capacity and per-pass drain limit for untrusted host ingress.
///
/// Trusted runtime hosts use an unbounded channel because their operation rate
/// is controlled by the scheduler. Application-facing handles use this bounded
/// lane so a producer which outruns the VM waits instead of growing memory or
/// extending one scheduler pass without limit.
pub(crate) const EXTERNAL_INGRESS_BOUND: usize = 1024;

#[cfg(feature = "beam")]
fn selected_pg_notification_matches(
    message: &dreamvm_term::RegionSetTermRef<'_>,
    reference: &DreamRef,
) -> Result<bool, dreamvm_term::RegionSetTermProjectionRejection> {
    if message.tuple_arity()? != Some(4) {
        return Ok(false);
    }
    let Some(matches) = message.with_tuple_element(0, |candidate| {
        candidate.with_ordinary_ref(|queued| queued == reference)
    })?
    else {
        return Ok(false);
    };
    Ok(matches?.unwrap_or(false))
}

#[cfg(feature = "beam")]
fn selected_mailbox_tuple_arity_at(
    value: dreamvm_term::RegionSetTermRef<'_>,
    path: &[usize],
) -> Result<Option<usize>, dreamvm_term::RegionSetTermProjectionRejection> {
    let Some((&index, rest)) = path.split_first() else {
        return value.tuple_arity();
    };
    match value.with_tuple_element(index, |child| selected_mailbox_tuple_arity_at(child, rest))? {
        Some(result) => result,
        None => Ok(None),
    }
}

#[cfg(feature = "beam")]
fn selected_mailbox_atom_at(
    value: dreamvm_term::RegionSetTermRef<'_>,
    path: &[usize],
) -> Result<Option<erly_symbols::Atom>, dreamvm_term::RegionSetTermProjectionRejection> {
    let Some((&index, rest)) = path.split_first() else {
        return value.as_atom();
    };
    match value.with_tuple_element(index, |child| selected_mailbox_atom_at(child, rest))? {
        Some(result) => result,
        None => Ok(None),
    }
}

#[cfg(feature = "beam")]
fn selected_mailbox_pin_at(
    value: dreamvm_term::RegionSetTermRef<'_>,
    path: &[usize],
) -> Result<Option<RegionSetPinnedTerm>, dreamvm_term::RegionSetTermProjectionRejection> {
    let Some((&index, rest)) = path.split_first() else {
        return value.pin().map(Some);
    };
    match value.with_tuple_element(index, |child| selected_mailbox_pin_at(child, rest))? {
        Some(result) => result,
        None => Ok(None),
    }
}

/// Outcome of one selected prepublication materialization attempt.
#[cfg(feature = "beam")]
pub(crate) enum RunningResidentMaterialization<Request, Failure> {
    Installed,
    Retry(Request),
    Fatal(Failure),
}

#[cfg(feature = "beam")]
pub(crate) struct RunningResidentStatelessBuild {
    built: dreamvm_gc::ProcessBuiltTerm,
    retirement_incident: bool,
}

#[cfg(feature = "beam")]
struct RunningSelectedPortControlBuild<'table> {
    result: RunningResidentStatelessBuild,
    control_effect: RunningSelectedPortControlEffect<'table>,
}

#[cfg(feature = "beam")]
fn report_running_resident_stateless_build_retirement(
    retirement_incident: bool,
    consumer: &'static str,
) {
    if retirement_incident {
        #[cfg(feature = "test-observability")]
        TEST_SELECTED_RESIDENT_BUILD_RETIREMENT_REPORTS
            .with(|reports| reports.set(reports.get().saturating_add(1)));
        tracing::error!(
            target: "dreamvm_sched::resident_build",
            consumer = consumer,
            "selected resident build contained an owner retirement panic"
        );
    }
}

pub(crate) fn retire_selected_send_values<T>(
    value: T,
) -> Option<crate::host_attachment::HostPanic> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value))).err()
}

/// Result of settling one rootless selected `exception_from` event.
#[cfg(feature = "beam")]
// Retry retains the exact unpublished trace event; boxing can fail while
// returning that already admitted transaction to its owner.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningResidentExceptionFromSettlement {
    /// The event published or became inapplicable. A contained incident, when
    /// present, must remain attached to the later owner-exit terminal.
    Settled(Option<crate::host_attachment::HostPanic>),
    /// Route or destination capacity rejected before publication.
    Retry(crate::task::PendingResidentExceptionFromEvent),
}

fn prepare_save_calls_history(
    process: &mut dreamvm_process::Process,
    depth: usize,
) -> Result<std::collections::VecDeque<dreamvm_process::SavedCallEvent>, ()> {
    if depth != 0 {
        process.try_prepare_selected_save_calls()?;
    }
    let mut calls = std::collections::VecDeque::new();
    calls.try_reserve_exact(depth).map_err(|_| ())?;
    Ok(calls)
}

fn commit_save_calls_history(
    process: &mut dreamvm_process::Process,
    depth: usize,
    calls: std::collections::VecDeque<dreamvm_process::SavedCallEvent>,
) {
    process.flags.save_calls_depth = (depth != 0).then_some(depth);
    if depth == 0 {
        if let Some(rare) = process.rare_opt_mut() {
            rare.last_calls.clear();
        }
    } else {
        process.rare_mut().last_calls = calls;
    }
}

/// Recommended stack size for a thread which drives the process kernel.
pub const NATIVE_SCHEDULER_STACK_SIZE: usize = 2 * 1024 * 1024;

/// Work observed during one native process-kernel drive pass.
#[cfg(not(feature = "beam"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunResult {
    /// No immediately runnable work remained.
    Drained,
    /// At least one ingress operation, timer, host, or fiber made progress.
    Progress,
}

/// Complete private configuration for one scheduler-owned root Rust host.
///
/// The optional registration is an already-interned VM atom. Runtime adapters
/// which historically register asynchronously leave it absent; the root
/// gen-server path supplies it so collision selection precedes initialization.
#[doc(hidden)]
pub struct RootRustHostConfig {
    opts: SpawnOpts,
    trap_exit: bool,
    native_type: &'static str,
    registration: Option<AtomIndex>,
}

impl RootRustHostConfig {
    /// Configure an unnamed native host with the exact spawn options.
    #[must_use]
    pub const fn new(opts: SpawnOpts, native_type: &'static str) -> Self {
        Self {
            opts,
            trap_exit: false,
            native_type,
            registration: None,
        }
    }

    /// Set the private candidate's exit-signal policy before publication.
    #[must_use]
    pub const fn trap_exit(mut self, enabled: bool) -> Self {
        self.trap_exit = enabled;
        self
    }

    /// Register an already-interned name immediately after resident and host
    /// publication, with synchronous rollback on collision.
    #[must_use]
    pub fn registered(mut self, name: AtomIndex) -> Self {
        self.registration = Some(name);
        self
    }
}

/// A root Rust host could not complete private admission.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RootRustHostAdmissionError {
    /// VM-wide process admission or resident publication capacity was exhausted.
    #[error("process admission capacity was reached")]
    ProcessLimit,
    /// The scheduler-local active host drive set could not retain one seat.
    #[error("the root Rust host attachment capacity was reached")]
    AttachmentCapacity,
    /// The optional name could not be registered after host publication.
    #[error("the root Rust host name could not be registered: {reason:?}")]
    Name {
        /// Stable registry rejection class.
        reason: NameRegError,
        /// Exact conflicting process or port captured under the registry lock.
        existing: Option<RegName>,
    },
}

/// A static-home publication could not retain its final directory slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NativePlacementCapacity;

#[cfg(test)]
thread_local! {
    static NATIVE_FIBER_TERMINAL_DROP: std::cell::RefCell<
        Option<NativeFiberTerminalDropObservation>
    > = const { std::cell::RefCell::new(None) };
    static FORCE_PENDING_NATIVE_ACTIVATION_MISMATCH: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(all(test, feature = "beam"))]
std::thread_local! {
    static REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "beam")]
struct PendingSelectedReceiveTraceFilterResult {
    emit: bool,
    result: Option<dreamvm_term::OwnedTerm>,
}

#[cfg(feature = "beam")]
pub(crate) struct PendingSelectedReceiveTraceFilters {
    next_route: usize,
    timestamps: Vec<Option<dreamvm_trace::message::TraceTimestampSnapshot>>,
    results: Vec<PendingSelectedReceiveTraceFilterResult>,
    evaluation: Option<crate::selected_message_trace::PendingMessageTraceEvaluation>,
}

#[cfg(feature = "beam")]
// Keep the original resident scope and evaluator inputs explicit.
#[allow(clippy::too_many_arguments)]
fn service_selected_message_trace_evaluation(
    evaluation: &mut crate::selected_message_trace::PendingMessageTraceEvaluation,
    process: &mut dreamvm_process::Process,
    heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    lease: &SchedulerTermLease,
    atoms: &AtomTable,
    bifs: &dreamvm_bif_erlang::BifTable,
    kind: dreamvm_process::selected_message_trace_roots::SelectedMessageTraceKind,
    session: Option<(&dreamvm_bif_erlang::VmRegistries, u64, u64)>,
    retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    memory: impl FnOnce(
        &mut dreamvm_process::Process,
        &mut dreamvm_gc::ProcessTermScope<'_>,
        crate::selected_message_trace::MessageTraceHeapBuild,
    ) -> Result<
        (dreamvm_gc::ProcessBuiltTerm, bool),
        dreamvm_interp::ResidentStatelessBifFailure,
    >,
) -> Result<
    crate::selected_message_trace::MessageTraceServiceStep,
    (dreamvm_interp::selected_trace_expression::Failure, usize),
> {
    use crate::selected_message_trace::{MessageTraceHeapBuild, MessageTraceServiceStep as Step};
    use dreamvm_interp::selected_trace_expression::Failure;
    let dump = std::mem::take(&mut evaluation.process_dump);
    let outcome =
        (|| match evaluation.service(process, heap, lease, atoms, kind, &dump, retirement)? {
            Step::Pending {
                work,
                allocation_retry,
            } => Ok(Step::Pending {
                work,
                allocation_retry,
            }),
            Step::Import { index, source, .. } => {
                let built = match memory(process, heap, MessageTraceHeapBuild::Argument(source)) {
                    Ok((built, false)) => built,
                    Err(
                        dreamvm_interp::ResidentStatelessBifFailure::RootInventory
                        | dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation,
                    ) => {
                        return Ok(Step::Pending {
                            work: 1,
                            allocation_retry: true,
                        });
                    }
                    _ => return Err((Failure::Resource, 1)),
                };
                evaluation
                    .primitive
                    .as_mut()
                    .ok_or((Failure::Semantic, 1))?
                    .install_argument(process, index, built)
                    .map_err(|failure| (failure, 1))?;
                Ok(Step::Pending {
                    work: 1,
                    allocation_retry: false,
                })
            }
            Step::Invoke => {
                let primitive = evaluation
                    .primitive
                    .as_mut()
                    .ok_or((Failure::Semantic, 0))?;
                if primitive.opcode == dreamvm_ets::SelectedTraceCallOpcode::Silent {
                    use dreamvm_bif_erlang::trace::SelectedSilentTraceFailure as SilentFailure;
                    let (vm, session_id, generation) = session.ok_or((Failure::Semantic, 0))?;
                    if primitive.invoked {
                        return Err((Failure::Semantic, 0));
                    }
                    let bank = process
                        .selected_message_trace_roots_mut(&primitive.roots)
                        .map_err(|_| (Failure::Semantic, 0))?;
                    let word = *bank.arguments.first().ok_or((Failure::Semantic, 0))?;
                    let value = heap
                        .with_term_ref(word, |term| term.as_atom())
                        .map_err(|_| (Failure::Resource, 0))?
                        .map_err(|_| (Failure::Resource, 0))?
                        .and_then(|atom| match atom.as_str() {
                            "true" => Some(true),
                            "false" => Some(false),
                            _ => None,
                        });
                    let true_result =
                        dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("true"));
                    let Some(value) = value else {
                        primitive.invoked = true;
                        primitive.ready = Some(Ok(true_result));
                        return Ok(Step::Pending {
                            work: 0,
                            allocation_retry: false,
                        });
                    };
                    let pid = process.pid.clone();
                    let applied = dreamvm_bif_erlang::trace::apply_selected_silent(
                        vm,
                        session_id,
                        generation,
                        &pid,
                        value,
                        |aggregate| -> Result<(), Failure> {
                            let publish = || {
                                primitive.invoked = true;
                                primitive.ready = Some(Ok(true_result));
                            };
                            if let Some(aggregate) = aggregate {
                                process
                                    .with_selected_tracee_aggregate(aggregate, publish)
                                    .ok_or(Failure::Resource)?;
                            } else {
                                publish();
                            }
                            Ok(())
                        },
                    );
                    return match applied {
                        Ok(((), aggregate)) => Ok(Step::Pending {
                            work: usize::from(aggregate.is_some()),
                            allocation_retry: false,
                        }),
                        Err(SilentFailure::Storage) => Ok(Step::Pending {
                            work: 0,
                            allocation_retry: true,
                        }),
                        Err(SilentFailure::Generation | SilentFailure::Publication) => {
                            Err((Failure::Resource, 0))
                        }
                        Err(SilentFailure::Caller(failure)) => Err((failure, 0)),
                    };
                }
                use dreamvm_bif_erlang::trace::SelectedMatchTraceAction as Action;
                use dreamvm_ets::SelectedTraceCallOpcode as Opcode;
                let action = match primitive.opcode {
                    Opcode::EnableTrace => Some(Action::Enable),
                    Opcode::EnableTraceFor => Some(Action::EnableFor),
                    Opcode::DisableTrace => Some(Action::Disable),
                    Opcode::DisableTraceFor => Some(Action::DisableFor),
                    Opcode::Trace => Some(Action::Trace),
                    Opcode::TraceFor => Some(Action::TraceFor),
                    _ => None,
                };
                if let Some(action) = action {
                    if primitive.invoked {
                        return Err((Failure::Semantic, 0));
                    }
                    let (vm, session_id, generation) = session.ok_or((Failure::Semantic, 0))?;
                    let caller = process.pid.clone();
                    let bank = process
                        .selected_message_trace_roots_mut(&primitive.roots)
                        .map_err(|_| (Failure::Semantic, 0))?;
                    let start = dreamvm_interp::start_selected_trace_action(
                        &bank.arguments,
                        heap,
                        vm,
                        (session_id, generation),
                        &caller,
                        action,
                    );
                    match start {
                        Ok(start) => {
                            primitive.invoked = true;
                            primitive.start = Some(start.into_transfer());
                        }
                        Err(
                            dreamvm_bif_traits::ExceptionSpec::SystemLimit
                            | dreamvm_bif_traits::ExceptionSpec::RustPanic,
                        ) => return Err((Failure::Resource, 0)),
                        Err(_) => {
                            primitive.invoked = true;
                            primitive.ready = Some(Err(()));
                        }
                    }
                    return Ok(Step::Pending {
                        work: 0,
                        allocation_retry: false,
                    });
                }
                let mut calls = 0;
                let outcome = {
                    let _caught = dreamvm_resources::CaughtDispatch::new();
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        primitive.invoke_and_settle(
                            process,
                            heap,
                            bifs,
                            &mut calls,
                            |process, heap, plan, pins| {
                                memory(process, heap, MessageTraceHeapBuild::Result { plan, pins })
                            },
                        )
                    }))
                };
                let work = calls.unsigned_abs() as usize;
                match outcome {
                    Ok(Ok(())) => Ok(Step::Pending {
                        work,
                        allocation_retry: false,
                    }),
                    Ok(Err(_)) => Err((Failure::Resource, work)),
                    Err(payload) => {
                        crate::host_attachment::retire_panic_contained(payload);
                        Err((Failure::Resource, work))
                    }
                }
            }
            ready @ Step::Ready { .. } => Ok(ready),
        })();
    evaluation.process_dump = dump;
    if let Err((_, work)) = &outcome
        && let Err(failure) = evaluation.retire_primitive_roots(process)
    {
        return Err((failure, *work));
    }
    outcome
}

#[cfg(feature = "beam")]
// Keep the original resident scope and evaluator inputs explicit.
#[allow(clippy::too_many_arguments)]
fn advance_selected_send_trace_filter(
    trace: &mut crate::task::PendingResidentOrdinarySendTrace,
    process: &mut dreamvm_process::Process,
    heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    lease: &SchedulerTermLease,
    atoms: &AtomTable,
    bifs: &dreamvm_bif_erlang::BifTable,
    vm: &dreamvm_bif_erlang::VmRegistries,
    process_dump: Vec<u8>,
    retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    memory: impl FnOnce(
        &mut dreamvm_process::Process,
        &mut dreamvm_gc::ProcessTermScope<'_>,
        crate::selected_message_trace::MessageTraceHeapBuild,
    ) -> Result<
        (dreamvm_gc::ProcessBuiltTerm, bool),
        dreamvm_interp::ResidentStatelessBifFailure,
    >,
) -> Result<(bool, usize, bool), (dreamvm_interp::selected_trace_expression::Failure, usize)> {
    use crate::selected_message_trace::{
        MessageTraceServiceStep as Step, PendingMessageTraceEvaluation,
    };
    use crate::task::PendingResidentOrdinarySendTrace as Trace;
    use dreamvm_interp::selected_trace_expression::Failure;
    let Trace::Filter {
        route,
        recipe,
        evaluation,
    } = trace
    else {
        return Ok((true, 0, false));
    };
    if evaluation.is_none() {
        let program = route
            .program
            .as_ref()
            .and_then(|program| program.downcast_arc::<dreamvm_ets::SelectedTraceMatchProgram>())
            .ok_or((Failure::Semantic, 0))?;
        let (sources, plan) = match recipe.match_spec_arguments() {
            Ok(prepared) => prepared,
            Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                return Ok((false, 1, true));
            }
            Err(_) => return Err((Failure::Semantic, 1)),
        };
        let arguments = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
            lease,
            sources,
            plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
        ) {
            Ok((result, false)) => result,
            Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { .. }) => {
                return Ok((false, 1, true));
            }
            _ => return Err((Failure::Resource, 1)),
        };
        let mut admitted = PendingMessageTraceEvaluation::new(program, arguments);
        admitted.process_dump = process_dump;
        *evaluation = Some(admitted);
        return Ok((false, 1, false));
    }
    let evaluation = evaluation
        .as_mut()
        .expect("the original send event retains evaluation");
    match service_selected_message_trace_evaluation(
        evaluation,
        process,
        heap,
        lease,
        atoms,
        bifs,
        dreamvm_process::selected_message_trace_roots::SelectedMessageTraceKind::Send,
        Some((vm, route.session_id, route.generation)),
        retirement,
        memory,
    )? {
        Step::Pending {
            work,
            allocation_retry,
        } => Ok((false, work, allocation_retry)),
        Step::Import { .. } | Step::Invoke => {
            unreachable!("the shared service settles its primitive stage")
        }
        Step::Ready {
            outcome,
            result,
            work,
        } => {
            if outcome.return_trace
                || outcome.exception_trace
                || outcome.silent.is_some()
                || !outcome.flag_actions.is_empty()
                || outcome.result_slot.is_some_and(|slot| slot != 0)
                || outcome.result_slot.is_some() != result.is_some()
            {
                return Err((Failure::Semantic, work));
            }
            // OTP's trace_send_session uses the same session reference after
            // running the program, including its changed tracer and flags.
            // When match-spec actions disable the last trace flag, the association
            // was removed from selected_tracees; drop emission cleanly rather than
            // failing with Failure::Semantic (Row 105/109).
            let association = if outcome.emit {
                vm.trace
                    .read()
                    .unwrap()
                    .get(route.session_id)
                    .and_then(|session| session.selected_tracees.get(&process.pid))
                    .and_then(|(flags, association, _)| {
                        association
                            .destination()
                            .map(|destination| (*flags, destination))
                    })
            } else {
                None
            };
            let Trace::Filter {
                route: _,
                mut recipe,
                evaluation,
            } = std::mem::replace(trace, Trace::Dropped)
            else {
                unreachable!("same event")
            };
            let retired = evaluation
                .expect("completed evaluation retains original owner")
                .retire();
            if let Err(payload) = retired {
                crate::host_attachment::retire_panic_contained(payload);
                return Err((Failure::Resource, work));
            }
            if let Some((flags, destination)) = association
                && flags & dreamvm_trace::flags::TRACE_SILENT == 0
            {
                recipe.set_timestamp(dreamvm_trace::message::snapshot_timestamp(
                    dreamvm_trace::flags::ts_type(flags),
                ));
                *trace = Trace::Recipe {
                    tracer: destination,
                    recipe: recipe.with_match_spec_result(result),
                    flags,
                };
            }
            Ok((true, work, false))
        }
    }
}

#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "the required retirement sink keeps detach owners with the caller across its active heap loan"
)]
fn advance_selected_receive_trace_filters(
    process: &mut dreamvm_process::Process,
    heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    lease: &SchedulerTermLease,
    atoms: &AtomTable,
    context: &crate::selected_tracer_event::SelectedTracerEventContext,
    filters: &mut PendingSelectedReceiveTraceFilters,
    retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    memory: impl FnOnce(
        &mut dreamvm_process::Process,
        &mut dreamvm_gc::ProcessTermScope<'_>,
        crate::selected_message_trace::MessageTraceHeapBuild,
    ) -> Result<
        (dreamvm_gc::ProcessBuiltTerm, bool),
        dreamvm_interp::ResidentStatelessBifFailure,
    >,
) -> Result<(usize, bool), (dreamvm_interp::selected_trace_expression::Failure, usize)> {
    use crate::selected_message_trace::{
        MessageTraceServiceStep as Step, PendingMessageTraceEvaluation,
    };
    use dreamvm_interp::selected_trace_expression::Failure;

    let holder = process
        .selected_receive_trace_holder()
        .ok_or((Failure::Semantic, 0))?;
    let Some(route) = holder.routes.get(filters.next_route) else {
        return Ok((0, false));
    };
    let route = route.clone();
    let Some(program) = route.program.as_ref() else {
        filters.timestamps[filters.next_route] = Some(dreamvm_trace::message::snapshot_timestamp(
            dreamvm_trace::flags::ts_type(route.flags),
        ));
        filters
            .results
            .push(PendingSelectedReceiveTraceFilterResult {
                emit: true,
                result: None,
            });
        filters.next_route += 1;
        return Ok((0, false));
    };
    if filters.evaluation.is_none() {
        let program = program
            .downcast_arc::<dreamvm_ets::SelectedTraceMatchProgram>()
            .ok_or((Failure::Semantic, 0))?;
        let message = holder
            .message_source
            .as_ref()
            .ok_or((Failure::Semantic, 0))?
            .clone();
        let arguments = match crate::selected_message_trace::receive_arguments(
            message,
            holder.from.clone(),
            lease,
            atoms,
        ) {
            Ok(arguments) => arguments,
            Err(Failure::Storage) => return Ok((1, true)),
            Err(failure) => return Err((failure, 1)),
        };
        filters.evaluation = Some(PendingMessageTraceEvaluation::new(program, arguments));
        return Ok((1, false));
    }
    let evaluation = filters
        .evaluation
        .as_mut()
        .expect("one captured program retains progress");
    match service_selected_message_trace_evaluation(
        evaluation,
        process,
        heap,
        lease,
        atoms,
        context.bifs(),
        dreamvm_process::selected_message_trace_roots::SelectedMessageTraceKind::Receive,
        None,
        retirement,
        memory,
    )? {
        Step::Pending {
            work,
            allocation_retry,
        } => Ok((work, allocation_retry)),
        Step::Import { .. } | Step::Invoke => {
            unreachable!("the shared service settles its admitted primitive stage")
        }
        Step::Ready {
            outcome,
            result,
            work,
        } => {
            if outcome.return_trace
                || outcome.exception_trace
                || outcome.silent.is_some()
                || !outcome.flag_actions.is_empty()
                || outcome.result_slot.is_some_and(|slot| slot != 0)
                || outcome.result_slot.is_some() != result.is_some()
            {
                return Err((Failure::Semantic, work));
            }
            // OTP checks this same session after its program, rather than
            // suppressing the program from the earlier route snapshot.
            // If the association was removed, drop emission cleanly.
            let association = if outcome.emit {
                context
                    .registries()
                    .trace
                    .read()
                    .unwrap()
                    .get(route.session_id)
                    .and_then(|session| session.selected_tracees.get(&process.pid))
                    .and_then(|(flags, association, _)| {
                        association
                            .destination()
                            .map(|destination| (*flags, destination))
                    })
            } else {
                None
            };
            let emit = if let Some((flags, _destination)) = association {
                flags & dreamvm_trace::flags::TRACE_SILENT == 0
            } else {
                false
            };
            if emit {
                filters.timestamps[filters.next_route] =
                    Some(dreamvm_trace::message::snapshot_timestamp(
                        dreamvm_trace::flags::ts_type(route.flags),
                    ));
            }
            filters
                .results
                .push(PendingSelectedReceiveTraceFilterResult { emit, result });
            filters.next_route += 1;
            if let Some(evaluation) = filters.evaluation.take()
                && let Err(payload) = evaluation.retire()
            {
                crate::host_attachment::retire_panic_contained(payload);
                return Err((Failure::Resource, work));
            }
            Ok((work, false))
        }
    }
}

#[cfg(feature = "beam")]
// Keep the original resident scope and evaluator inputs explicit.
#[allow(clippy::too_many_arguments)]
fn service_selected_receive_filters_in_scope(
    state: &ProcessState,
    process: &mut dreamvm_process::Process,
    heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    lease: &SchedulerTermLease,
    context: &crate::selected_tracer_event::SelectedTracerEventContext,
    filters: &mut PendingSelectedReceiveTraceFilters,
    port_table: Option<&dreamvm_port::PortTable>,
    scheduler_id: Option<u32>,
    retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    memory: impl FnOnce(
        &mut dreamvm_process::Process,
        &mut dreamvm_gc::ProcessTermScope<'_>,
        crate::selected_message_trace::MessageTraceHeapBuild,
    ) -> Result<
        (dreamvm_gc::ProcessBuiltTerm, bool),
        dreamvm_interp::ResidentStatelessBifFailure,
    >,
) -> (SelectedReceiveTracePreparation, usize, bool) {
    if process
        .selected_receive_trace_holder()
        .is_some_and(|holder| filters.next_route == holder.routes.len())
    {
        return (
            prepare_selected_receive_trace_batch(
                state,
                process,
                heap,
                lease,
                port_table,
                scheduler_id,
                Some(filters),
                retirement,
            ),
            0,
            false,
        );
    }
    let outcome = advance_selected_receive_trace_filters(
        process,
        heap,
        lease,
        state.atom_table(),
        context,
        filters,
        retirement,
        memory,
    );
    let work = match &outcome {
        Ok((work, _)) | Err((_, work)) => *work,
    };
    let spent = u64::try_from(work).unwrap_or(u64::MAX);
    process.reductions = process.reductions.saturating_add(spent);
    context.registries().runtime_metrics.add_reductions(spent);
    match outcome {
        Ok((_, allocation_retry)) => (
            SelectedReceiveTracePreparation::Pending,
            work,
            allocation_retry,
        ),
        Err(_) => (SelectedReceiveTracePreparation::Fatal, work, false),
    }
}

#[cfg(feature = "beam")]
pub use dreamvm_node_substrate::SelectedDistSpawnConnectionBinding;

#[cfg(all(test, feature = "beam"))]
thread_local! {
    static FAIL_NEXT_PENDING_WORK_OVERFLOW_INVENTORY: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn retain_first_panic(
    result: std::thread::Result<()>,
    first: &mut Option<Box<dyn std::any::Any + Send>>,
) {
    if let Err(payload) = result {
        if first.is_none() {
            *first = Some(payload);
        } else {
            crate::host_attachment::retire_panic_contained(payload);
        }
    }
}

type RoutedHostOpSender = dreamvm_node_substrate::HostOpSender;

pub(crate) struct HostOpRouter {
    home: usize,
    senders: Vec<RoutedHostOpSender>,
    notifies: Vec<Arc<tokio::sync::Notify>>,
    home_of: Arc<dyn Fn(&DreamPid) -> usize + Send + Sync>,
    activity: Arc<CrossSchedulerActivity>,
    quiescence_wakes: Vec<Arc<AtomicBool>>,
}

#[cfg(not(feature = "beam"))]
impl<F> NativeFiberExitResumeDestination<F>
where
    F: FnOnce(
        Option<dreamvm_error::Class>,
        Vec<OwnedTerm>,
        PreparedTermBuildPlan,
    ) -> Result<
        (
            ExitReason,
            dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
            bool,
        ),
        dreamvm_error::ResumeFailure,
    >,
{
    fn install(
        &mut self,
        class: Option<dreamvm_error::Class>,
        values: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        let Some(install) = self.install.take() else {
            let incident = retire_selected_send_values((values, plan)).is_some();
            return Err(dreamvm_error::ResumeFailure::new(
                dreamvm_error::ResumeFailureKind::Install,
                incident,
            ));
        };
        let (reason, literal_area_admissions, retirement_incident) = install(class, values, plan)?;
        self.reason = Some(reason);
        self.literal_area_admissions = literal_area_admissions;
        self.retirement_incident = retirement_incident;
        Ok(())
    }
}

#[cfg(not(feature = "beam"))]
impl<F> dreamvm_error::ResumeDestination for NativeFiberExitResumeDestination<F>
where
    F: FnOnce(
        Option<dreamvm_error::Class>,
        Vec<OwnedTerm>,
        PreparedTermBuildPlan,
    ) -> Result<
        (
            ExitReason,
            dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
            bool,
        ),
        dreamvm_error::ResumeFailure,
    >,
{
    fn install_return_term(
        &mut self,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        self.install(None, Vec::new(), plan)
    }

    fn install_return_owned_terms_build(
        &mut self,
        values: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        self.install(None, values, plan)
    }

    fn install_raise_term(
        &mut self,
        class: dreamvm_error::Class,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        self.install(Some(class), Vec::new(), plan)
    }

    fn install_raise_owned_terms_build(
        &mut self,
        class: dreamvm_error::Class,
        values: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        self.install(Some(class), values, plan)
    }

    fn install_raise_owned_exception(
        &mut self,
        _exception: dreamvm_error::OwnedException,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        Err(dreamvm_error::ResumeFailure::new(
            dreamvm_error::ResumeFailureKind::Install,
            false,
        ))
    }
}

/// Task and resident authority for one exact Store-dequeued BEAM slot.
///
/// Consuming the scope keeps the task loan disjoint from the callback-backed
/// resident half while neither can escape the fresh production lease scope.
#[cfg(feature = "beam")]
pub(crate) struct ActiveBeamKernelScope<'scope> {
    task: &'scope mut crate::Task,

    heap_scope: dreamvm_gc::ProcessTermScope<'scope>,
    resident: ActiveBeamKernelResidentScope<'scope>,
    gc_scratch: &'scope mut dreamvm_gc::ProcessGcScratch,
}

#[cfg(feature = "beam")]
struct BusyPortSendResume(dreamvm_error::BusyPortSendResumeRequest);

#[cfg(feature = "beam")]
impl dreamvm_error::ResumeRecipe for BusyPortSendResume {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        context.resume_busy_port_send(self.0)
    }
}

#[cfg(feature = "beam")]
struct BusyPortCommandResume(dreamvm_error::BusyPortCommandResumeRequest);

#[cfg(feature = "beam")]
impl dreamvm_error::ResumeRecipe for BusyPortCommandResume {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        context.resume_busy_port_command(self.0)
    }
}

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelScope<'scope> {
    pub(crate) fn into_parts(
        self,
    ) -> (
        &'scope mut crate::Task,
        dreamvm_gc::ProcessTermScope<'scope>,
        ActiveBeamKernelResidentScope<'scope>,
        &'scope mut dreamvm_gc::ProcessGcScratch,
    ) {
        let Self {
            task,
            heap_scope,
            resident,
            gc_scratch,
        } = self;
        (task, heap_scope, resident, gc_scratch)
    }
}

/// Borrow the original wiring while retaining its exact directory snapshot.
#[derive(Clone)]
struct HostOpSenderCapture<'scope> {
    tx: &'scope std::sync::mpsc::Sender<HostOp>,
    notify: &'scope Arc<tokio::sync::Notify>,
    doorbell: Option<&'scope Arc<dreamvm_resources::scheduler_doorbell::SchedulerDoorbell>>,
    reply_scope: &'scope ReplyScope,
    live_node: &'scope LiveNodeIdentity,
    directory: Arc<dreamvm_process::PidDirectory>,
    ingress_gate: &'scope dreamvm_node_substrate::SelectedIngressGate,
    #[cfg(feature = "beam")]
    vm_registries: Option<&'scope dreamvm_bif_erlang::VmRegistries>,
}

impl HostOpSenderCapture<'_> {
    fn into_sender(self) -> dreamvm_node_substrate::HostOpSender {
        let sender = dreamvm_node_substrate::HostOpSender::new(
            self.tx.clone(),
            Arc::clone(self.notify),
            self.reply_scope.clone(),
            self.live_node.clone(),
        )
        .with_pid_directory(self.directory);
        let sender = match self.doorbell {
            Some(doorbell) => sender.with_scheduler_doorbell(Arc::clone(doorbell)),
            None => sender,
        };

        #[cfg(feature = "beam")]
        let sender = match self.vm_registries {
            Some(vm) => sender.with_accounting_context(
                vm.memory_accounting
                    .context(dreamvm_alloc::AllocationCategory::Other),
            ),
            None => sender,
        };

        sender.with_selected_ingress_gate(self.ingress_gate.clone())
    }
}

#[cfg(feature = "beam")]
struct LazyHostOpSender<'scope> {
    capture: HostOpSenderCapture<'scope>,
    sender: std::cell::OnceCell<dreamvm_node_substrate::HostOpSender>,
}

#[cfg(feature = "beam")]
impl LazyHostOpSender<'_> {
    fn get(&self) -> &dreamvm_node_substrate::HostOpSender {
        self.sender
            .get_or_init(|| self.capture.clone().into_sender())
    }
}

/// Callback-backed resident half of one exact BEAM production lease.
#[cfg(feature = "beam")]
pub(crate) struct ActiveBeamKernelResidentScope<'scope> {
    native_executor: Option<&'scope dyn crate::SelectedNativeExecutor>,
    tracer_scheduler_id: Option<u32>,
    tracer_runtime: Option<&'scope crate::selected_tracer_event::SelectedTracerEventContext>,
    dist_buf_busy_limit: Option<&'scope std::sync::atomic::AtomicU64>,
    query_router: Option<&'scope SubstrateQueryRouter>,
    beam_birth_routes: Option<&'scope Arc<[crate::spawn_child::SelectedBeamBirthRoute]>>,
    beam_birth_cursor: &'scope Cell<usize>,
    online_transitions: Option<&'scope Arc<crate::offline_evacuation::SchedulerOnlineTransitions>>,
    migration_home: Option<&'scope mut crate::offline_evacuation::MigrationHome>,

    classic_datagram_home: Option<LazyHostOpSender<'scope>>,
    monitor_ingress_active: Option<&'scope AtomicBool>,
    host_op_router: Option<&'scope HostOpRouter>,
    query_sender: &'scope SubstrateQuerySender,

    query_wake: &'scope Arc<tokio::sync::Notify>,
    context: ResidentCallbackContext<'scope, 'scope>,
    slot_requests: &'scope dreamvm_process::ResidentSlotRequests,
    store_roots: BeamResidentStoreRootAuthority<'scope>,
    services: &'scope ProcessServices,
    hosts: &'scope mut HostAttachmentStore,
    fibers: &'scope mut NativeFiberRegistry,
    native_quiet_pending: Option<NativeSelectedPendingWork<'scope>>,

    vm_registries: Option<&'scope dreamvm_bif_erlang::VmRegistries>,

    persistent_term_table: Option<&'scope dreamvm_persistent_term::PersistentTermTable>,
    code_server: Option<&'scope std::sync::Mutex<dreamvm_code_server::CodeServer>>,
    terminal: &'scope mut Option<PreparedBeamTerminal>,
    port_birth_trace_head: Option<&'scope mut Option<PendingSelectedHostRelationship>>,
    arrival_retirement: Option<&'scope mut Option<StagedEntry>>,
}

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    pub(crate) fn schedule_resident_address(&self) -> crate::resident_store::ResidentAddress {
        match &self.context.residents {
            ResidentAccess::Current(resident) => resident.address(),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a split callback cannot escape its binding")
            }
            ResidentAccess::Unleased(_) => unreachable!("a slot continuation owns its exact lease"),
        }
    }

    pub(crate) fn schedule_directory_generation(&self) -> dreamvm_process::DirectoryGeneration {
        match &self.context.residents {
            ResidentAccess::Current(resident) => resident.directory_generation(),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a split callback cannot escape its binding")
            }
            ResidentAccess::Unleased(_) => unreachable!("a schedule edge owns its running lease"),
        }
    }

    /// Whether this exact active slot has committed its resident terminal.
    ///
    /// The task remains borrowed until the outer lease finishes the prepared
    /// close. Scheduler-private terminal effects may therefore be detached
    /// from that task after selection, but before the lease consumes it.
    pub(crate) fn has_selected_terminal(&self) -> bool {
        self.terminal.is_some()
    }

    pub(crate) fn identity_domain(&self) -> &dreamvm_term::VmIdentityDomain {
        self.context.state.identity_domain()
    }

    pub(crate) fn native_term_lease(&self) -> &SchedulerTermLease {
        self.context.state.term_domain_lease()
    }

    pub(crate) fn gc_seat(&self) -> &Option<crate::run_loop::GcRetrySeat> {
        match &self.context.residents {
            ResidentAccess::Current(resident) => &*resident.pending_gc,
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a split callback cannot escape its binding")
            }
            ResidentAccess::Unleased(_) => unreachable!("an active slot owns its resident"),
        }
    }

    pub(crate) fn gc_seat_mut(&mut self) -> &mut Option<crate::run_loop::GcRetrySeat> {
        match &mut self.context.residents {
            ResidentAccess::Current(resident) => &mut *resident.pending_gc,
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a split callback cannot escape its binding")
            }
            ResidentAccess::Unleased(_) => unreachable!("an active slot owns its resident"),
        }
    }

    pub(crate) fn process(&self) -> &dreamvm_process::Process {
        self.context
            .residents
            .current_process()
            .expect("an active BEAM scope owns its current process")
    }

    pub(crate) fn process_mut(&mut self) -> &mut dreamvm_process::Process {
        match &mut self.context.residents {
            ResidentAccess::Current(resident) => resident.process_mut(),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a split callback cannot escape its binding")
            }
            ResidentAccess::Unleased(_) => {
                unreachable!("an active BEAM scope cannot be unleased")
            }
        }
    }

    /// Observe the current resident's accepted FIFO prefix even before its
    /// posted notice transfers the arrival owner claim to this scheduler.
    pub(crate) fn has_current_staged_arrival(&self) -> bool {
        if self.process().has_staged_arrival() {
            return true;
        }
        match &self.context.residents {
            ResidentAccess::Current(resident) => resident.generation_has_staged_arrival(),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a split callback cannot escape its binding")
            }
            ResidentAccess::Unleased(_) => false,
        }
    }

    fn has_current_resident_action(&self) -> bool {
        match &self.context.residents {
            ResidentAccess::Current(resident) => resident.has_current_pending_action(),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a split callback cannot escape its binding")
            }
            ResidentAccess::Unleased(_) => false,
        }
    }

    /// Whether this active resident is retained by the Service retry lane.
    pub(crate) fn has_pending_resident_service(&self) -> bool {
        match &self.context.residents {
            ResidentAccess::Current(resident) => resident.has_pending_service(),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a split callback cannot escape its binding")
            }
            ResidentAccess::Unleased(_) => {
                unreachable!("an active BEAM scope cannot be unleased")
            }
        }
    }

    /// Current allocation retry attempt for this Task's semantic Service.
    pub(crate) fn lexical_semantic_service_attempt(&self) -> Option<u8> {
        match &self.context.residents {
            ResidentAccess::Current(resident) => resident.lexical_semantic_service_attempt(),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a split callback cannot escape its binding")
            }
            ResidentAccess::Unleased(_) => {
                unreachable!("an active BEAM scope cannot be unleased")
            }
        }
    }

    /// Retire the semantic Service cutoff after the instruction settles.
    pub(crate) fn complete_lexical_semantic_service(&mut self) -> bool {
        match &mut self.context.residents {
            ResidentAccess::Current(resident) => resident.complete_lexical_semantic_service(),
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a split callback cannot escape its binding")
            }
            ResidentAccess::Unleased(_) => {
                unreachable!("an active BEAM scope cannot be unleased")
            }
        }
    }

    pub(crate) fn services(&self) -> &'scope ProcessServices {
        self.services
    }

    pub(crate) fn effective_pending_work_limit(
        &self,
        kind: dreamvm_process::PendingWorkKind,
    ) -> Option<dreamvm_process::PendingWorkLimit> {
        // Each enforcement boundary reads one coherent VM policy snapshot.
        // Entry and exit read independently so live changes remain visible.
        let defaults = self.context.state.cached_pending_work_defaults();
        let limits = defaults.tightened_with(self.process().pending_work_limits());
        match kind {
            dreamvm_process::PendingWorkKind::PendingMessages => limits.pending_messages(),
            dreamvm_process::PendingWorkKind::PendingSignals => limits.pending_signals(),
        }
    }

    pub(crate) fn with_process<R>(
        &self,
        pid: &DreamPid,
        read: impl FnOnce(&dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.context.read_process(pid, |process| process.map(read))
    }

    pub(crate) fn with_process_mut<R>(
        &mut self,
        pid: &DreamPid,
        write: impl FnOnce(&mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.context
            .write_process(pid, |process| process.map(write))
    }

    pub(crate) fn with_rescheduled_process_mut<R>(
        &mut self,
        pid: &DreamPid,
        write: impl FnOnce(&mut dreamvm_process::Process) -> R,
    ) -> Option<R> {
        self.context.write_process_by_status(pid, write)
    }

    pub(crate) fn arm_receive_timer(&mut self, pid: &DreamPid, deadline: u64, resume_ip: usize) {
        ResidentOwner::arm_receive_timer(&mut self.context, pid, deadline, resume_ip);
    }

    pub(crate) fn install_pending_trap(
        &mut self,
        pid: &DreamPid,
        future: dreamvm_process::TrapFuture,
    ) -> bool {
        ResidentOwner::install_pending_trap(&mut self.context, pid, future)
    }

    /// Publish the future paired with one armed direct process-BIF continuation.
    ///
    /// Refusal returns the future intact so the caller can retire the
    /// continuation first. Generic native and fiber traps keep using the
    /// ordinary consuming trap seat.
    pub(crate) fn install_pending_direct_process_bif_trap(
        &mut self,
        pid: &DreamPid,
        future: dreamvm_process::TrapFuture,
    ) -> Result<(), dreamvm_process::TrapFuture> {
        self.context
            .install_pending_direct_process_bif_trap(pid, future)
    }

    /// Bind current-resident semantics beside this lease's exact heap scope.
    pub(crate) fn with_resident_ops<'term_scope, R>(
        &mut self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'term_scope>,
        run: impl for<'call, 'owner> FnOnce(&mut ResidentOps<'call, 'owner>) -> R,
    ) -> R {
        let pid = self.process().pid.clone();
        let key = LocalPidKey::validated(self.context.state.identity_domain(), &pid)
            .expect("an active BEAM resident retains exact local identity");
        let (state, process, metadata, current_disposition, pending_selected_timer_delivery) =
            self.context.split_current();
        let current = CurrentResident::new(&pid, &key, state.identity_domain(), process);
        let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
        let mut context = ResidentCallbackContext {
            state,
            residents: ResidentAccess::CurrentMetadata { metadata },
            current_disposition,
            pending_selected_timer_delivery,
        };
        ResidentOps::with_callbacks_with_current_heap(
            &mut context,
            &ResidentCallbackContext::CALLBACKS,
            current,
            &term_context,
            run,
        )
    }

    /// Fill the exact lexical holder tail through the same nonmoving projection.
    pub(crate) fn fulfill_running_lexical_semantic_root(
        &self,
        task: &mut crate::Task,
        heap_scope: &dreamvm_gc::ProcessTermScope<'_>,
        admission: &mut dreamvm_interp::LexicalSemanticRootAdmission,
    ) -> Result<
        Result<
            (),
            dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure<core::convert::Infallible>,
        >,
        dreamvm_term::PreparedLexicalSemanticWorkspaceRejection,
    > {
        let lease = self.context.state.term_domain_lease();
        task.interp.with_resident_lexical_semantic_root_slots(
            admission,
            |generation, source_role, need, source, target| {
                heap_scope.fulfill_nonmoving_map_update_resident_semantic_root(
                    lease,
                    source,
                    generation,
                    source_role,
                    need,
                    target,
                )
            },
        )
    }

    /// Lend one complete selected running holder scope to a heap transaction.
    ///
    /// The callback receives only the scheduler lease and an unadmitted scope.
    /// A transaction that may relocate existing roots must consume the scope through
    /// [`RunningRootInventory::admit`], which couples every category placement
    /// to the heap's narrow owner-bound validator. A qualified nonmoving
    /// operation may retain the unadmitted scope through its callback instead.
    pub(crate) fn with_running_root_inventory<R>(
        &mut self,
        task: &mut crate::Task,
        x_extent: usize,
        y_extent: usize,
        plan: RootCountPlan,
        run: impl for<'roots> FnOnce(
            &dreamvm_term::SchedulerTermLease,
            RunningRootInventory<'roots>,
        ) -> R,
    ) -> Result<R, TasklessGcBlock> {
        self.with_running_root_scope(task, x_extent, y_extent, |lease, scope| {
            run(lease, RunningRootInventory::new(scope, plan))
        })
    }

    /// Lend the original running Task and owner guard without counting roots.
    ///
    /// Noncollecting publication may use the lease while this lexical scope
    /// remains live. Heap operations that can relocate existing roots must use
    /// the complete inventory wrapper and its ordinary admission protocol.
    fn with_running_root_scope<R>(
        &mut self,
        task: &mut crate::Task,
        x_extent: usize,
        y_extent: usize,
        run: impl for<'roots> FnOnce(&dreamvm_term::SchedulerTermLease, RootScope<'roots>) -> R,
    ) -> Result<R, TasklessGcBlock> {
        let Self {
            context,
            store_roots,
            services: _,
            hosts,
            fibers,
            native_executor: _,
            vm_registries: _,
            persistent_term_table: _,
            code_server: _,
            terminal: _,
            query_router: _,
            query_sender: _,
            query_wake: _,
            tracer_scheduler_id: _,
            tracer_runtime: _,
            beam_birth_routes: _,
            beam_birth_cursor: _,
            #[cfg(feature = "beam")]
                online_transitions: _,
            dist_buf_busy_limit: _,
            classic_datagram_home: _,
            monitor_ingress_active: _,
            host_op_router: _,
            arrival_retirement: _,
            port_birth_trace_head: _,
            native_quiet_pending: _,
            migration_home: _,
            slot_requests: _,
        } = self;
        let ResidentAccess::Current(resident) = &mut context.residents else {
            unreachable!("an active BEAM root inventory owns its current resident")
        };
        let pid = &resident.process().pid;
        if fibers.contains(pid) {
            return Err(TasklessGcBlock::NativeFiber);
        }
        if hosts.contains(pid) {
            return Err(TasklessGcBlock::RustHost);
        }
        let native_owner = TaskNativeOwnerAuthority {
            absence: NativeOwnerAbsence {
                host_attachments: hosts,
                fibers,
            },
        };
        let lease = context.state.term_domain_lease();
        let authorities = BeamResidentRootAuthorities {
            state: context.state.gc_root_authorities(),
            store: store_roots.reborrow(),
        };
        let mut task = task.split_gc_roots();
        let scope = RootScope::split_running(
            resident.process_mut(),
            &mut task,
            native_owner,
            x_extent,
            y_extent,
            authorities,
        );
        Ok(run(lease, scope))
    }

    pub(crate) fn has_required_inbox_prefix(&self) -> bool {
        self.context.residents.has_required_inbox_prefix()
    }

    pub(crate) fn required_inbox_prefix_ready(&self) -> bool {
        self.context.residents.required_inbox_prefix_ready()
    }

    pub(crate) fn fetch_running_inbox_for_vm_operation(&mut self) -> bool {
        use dreamvm_process::{ResidentInboxFetchKind, ResidentInboxFetchStep};
        if self
            .context
            .residents
            .acknowledge_current_inbox_fetch(ResidentInboxFetchKind::Free)
        {
            return true;
        }
        match self
            .context
            .residents
            .begin_inbox_fetch(ResidentInboxFetchKind::Free)
        {
            ResidentInboxFetchStep::Complete { charge: false } => true,
            ResidentInboxFetchStep::Service { charge: false } => false,
            _ => unreachable!("a VM-operation fetch has no receive-helper debit"),
        }
    }

    fn drain_current_selected_staging(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> ActiveSelectedStagingDrain {
        if self.context.residents.has_required_inbox_prefix() {
            return ActiveSelectedStagingDrain::Parked {
                preclose_panic: None,
            };
        }
        match self.service_current_selected_receive_trace(task, heap_scope) {
            Ok(true) => {}
            Ok(false) => {
                return ActiveSelectedStagingDrain::Parked {
                    preclose_panic: None,
                };
            }
            Err(incident) => {
                crate::host_attachment::retire_panic_contained(incident);
                return ActiveSelectedStagingDrain::Fatal(contain_unstaged_resident_failure());
            }
        }
        let Self {
            context,
            store_roots,
            services: _,
            hosts,
            fibers,
            vm_registries,
            native_executor: _,
            persistent_term_table: _,
            code_server: _,
            terminal: _,
            query_router: _,
            query_sender: _,
            query_wake: _,
            tracer_scheduler_id: _,
            tracer_runtime: _,
            beam_birth_routes: _,
            beam_birth_cursor: _,
            #[cfg(feature = "beam")]
                online_transitions: _,
            dist_buf_busy_limit: _,
            classic_datagram_home: _,
            monitor_ingress_active: _,
            host_op_router: _,
            arrival_retirement,
            port_birth_trace_head: _,
            native_quiet_pending: _,
            migration_home: _,
            slot_requests: _,
        } = self;
        let ResidentAccess::Current(resident) = &mut context.residents else {
            unreachable!("an active BEAM prefix fold owns its current resident")
        };
        let pid = &resident.process().pid;
        assert!(!hosts.contains(pid));
        assert!(!fibers.contains(pid));
        let Some(owner) = resident.process_mut().take_arrival_owner_claim() else {
            if resident.has_current_pending_action() {
                resident.complete_current_pending_action();
            }
            return ActiveSelectedStagingDrain::Drained {
                preclose_panic: None,
            };
        };
        let mut drain = dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
        let mut preclose_panic = None;
        loop {
            let Some(front) = drain.claim_front() else {
                if resident.has_current_pending_action() {
                    resident.complete_current_pending_action();
                }
                return ActiveSelectedStagingDrain::Drained { preclose_panic };
            };
            let routes =
                match prepare_selected_receive_trace_routes(*vm_registries, resident.process_mut())
                {
                    Ok(routes) => routes,
                    Err(()) => {
                        let owner = front.restore_and_take_owner_claim();
                        resident.process_mut().restore_arrival_owner_claim(owner);
                        return ActiveSelectedStagingDrain::Parked { preclose_panic };
                    }
                };
            let preparation = resident
                .process_mut()
                .prepare_running_resident_inbox(heap_scope.nil(), front);
            let mut transaction = match preparation {
                dreamvm_process::ResidentStagedFrontPreparation::Prepared(transaction) => {
                    transaction
                }
                dreamvm_process::ResidentStagedFrontPreparation::Discard(front) => {
                    let (source, owner) = front.discard_and_take_owner_claim();
                    resident.process_mut().restore_arrival_owner_claim(owner);
                    let retirement = arrival_retirement
                        .as_deref_mut()
                        .expect("active arrival retains its original slot retirement seat");
                    assert!(retirement.is_none(), "one slot discards one original front");
                    *retirement = Some(source);
                    return ActiveSelectedStagingDrain::Parked { preclose_panic };
                }
                dreamvm_process::ResidentStagedFrontPreparation::MessageQueueDataConversionRequired(front)
                | dreamvm_process::ResidentStagedFrontPreparation::Retry(front) => {
                    let owner = front.restore_and_take_owner_claim();
                    resident.process_mut().restore_arrival_owner_claim(owner);
                    return ActiveSelectedStagingDrain::Parked { preclose_panic };
                }
                dreamvm_process::ResidentStagedFrontPreparation::Fatal(front) => {
                    let retired = front.seal_admission_and_retire();
                    let mut containment = contain_failed_resident_staged_front(
                        &resident.process().pid,
                        retired,
                        None,
                    );
                    containment.preclose_panic = preclose_panic;
                    if resident.has_current_pending_action() {
                        resident.complete_current_pending_action();
                    }
                    return ActiveSelectedStagingDrain::Fatal(containment);
                }
            };
            if transaction.requires_priority_marker_count_storage()
                && resident
                    .process_mut()
                    .try_prepare_signal_count_units()
                    .is_err()
            {
                let owner = transaction.restore_and_take_owner_claim();
                resident.process_mut().restore_arrival_owner_claim(owner);
                return ActiveSelectedStagingDrain::Parked { preclose_panic };
            }
            let publication = transaction.take_publication();
            let incoming_message_allocation = matches!(
                &publication,
                PrevalidatedResidentStagedPublication::Message(_)
            )
            .then(|| {
                heap_scope.incoming_message_allocation(
                    !resident.process().message_queue_data_off_heap(),
                    task.interp.stack_words,
                )
            })
            .flatten();
            let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
            let plan = RootCountPlan::running(
                resident.process(),
                &task.interp,
                x_extent,
                y_extent,
                task.parked_apply_task(),
            );
            let authorities = BeamResidentRootAuthorities {
                state: context.state.gc_root_authorities(),
                store: store_roots.reborrow(),
            };
            let mut task_roots = task.split_gc_roots();
            let scope = RootScope::split_running(
                resident.process_mut(),
                &mut task_roots,
                TaskNativeOwnerAuthority {
                    absence: NativeOwnerAbsence {
                        host_attachments: hosts,
                        fibers,
                    },
                },
                x_extent,
                y_extent,
                authorities,
            );
            let inventory = RunningRootInventory::new(scope, plan);
            match install_running_resident_inbox_publication(
                publication,
                heap_scope,
                context.state.term_domain_lease(),
                incoming_message_allocation,
                context.state.atom_table(),
                inventory,
            ) {
                Ok(installed) => {
                    let (postcommit, obsolete_failure) = installed.into_postcommit_parts();
                    let receive_trace = selected_receive_trace_after_install(&postcommit, routes);
                    let (incident, marker_units) = resident
                        .process_mut()
                        .prepare_scheduler_resident_inbox_postcommit(postcommit)
                        .publish();
                    resident.process_mut().add_signal_count_units(marker_units);
                    if incident {
                        tracing::error!(
                            target: "dreamvm_sched::owner_exit",
                            "active owner-exit prefix committed after contained retirement panic"
                        );
                    }
                    retain_first_panic(
                        retire_obsolete_system_task_failure(obsolete_failure),
                        &mut preclose_panic,
                    );
                    if let Some(receive_trace) = receive_trace {
                        resident
                            .process_mut()
                            .install_selected_receive_trace_holder(receive_trace);
                        let owner = transaction.commit_and_take_owner_claim();
                        resident.process_mut().restore_arrival_owner_claim(owner);
                        return ActiveSelectedStagingDrain::Parked { preclose_panic };
                    }
                    transaction.commit();
                }
                Err((failure, system_task_failure)) => {
                    match recover_running_resident_inbox_front(failure) {
                        Ok(mut entry) => {
                            if let Some(failure) = system_task_failure {
                                entry = StagedEntry::restore_selected_system_task_request(
                                    entry, failure,
                                );
                            }
                            transaction.restore_retry(entry);
                            let owner = transaction.restore_and_take_owner_claim();
                            resident.process_mut().restore_arrival_owner_claim(owner);
                            return ActiveSelectedStagingDrain::Parked { preclose_panic };
                        }
                        Err(()) => {
                            let retired = transaction.seal_admission_after_source_transit();
                            let mut containment = contain_failed_resident_staged_front(
                                &resident.process().pid,
                                retired,
                                system_task_failure,
                            );
                            containment.preclose_panic = preclose_panic;
                            if resident.has_current_pending_action() {
                                resident.complete_current_pending_action();
                            }
                            return ActiveSelectedStagingDrain::Fatal(containment);
                        }
                    }
                }
            }
        }
    }

    fn retain_failed_native_build(
        task: &mut crate::Task,
        source: Option<crate::task::PendingNativeResidentSendSource>,
        purpose: crate::task::PendingNativeBuildPurpose,
    ) {
        assert!(task.pending_resident_materialization.is_none());
        task.pending_resident_materialization.set(Some(
            crate::task::PendingResidentMaterialization::FailedNativeBuild(
                crate::task::PendingNativeBuildRetirement { source, purpose },
            ),
        ));
    }

    /// Copy a fitting alias payload while retaining receiver-side signal order.
    #[allow(clippy::result_large_err)]
    #[allow(
        clippy::too_many_arguments,
        reason = "the exact route, copy source and lexical receipt commit under one receiver loan "
    )]
    fn try_running_same_owner_alias_copy(
        &mut self,
        containment: &mut PreparedRunningProcessBifContainment,
        source: &mut dreamvm_gc::ProcessTermScope<'_>,
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        alias: &DreamRef,
        priority: bool,
        message: dreamvm_term::ExecutionWord,
        stack_words: usize,
        work_budget: usize,
        work_performed: &mut usize,
        copy_debit: &mut Option<u32>,
    ) -> Result<dreamvm_process::PreparedResidentDeliveryRoute, ()> {
        let sender = self.process().pid.clone();
        let mut published = false;
        let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            route.with_quiet_owner_local_message_copy(
                &mut self.context,
                |context, target, _action| {
                    if target != sender || context.pending_local_monitor_for(&target).is_some() {
                        return;
                    }
                    let lease = context.state.term_domain_lease();
                    let ResidentAccess::Current(resident) = &mut context.residents else {
                        return;
                    };
                    let process = resident.process_mut();
                    let off_heap = process.effective_message_queue_data_off_heap();
                    let incoming =
                        crate::process_kernel::send::reserve_selected_signal_copy_envelope(
                            source.incoming_message_allocation(!off_heap, stack_words),
                            Some(alias),
                            priority,
                        );
                    let _ = process.with_empty_owner_local_arrival_frontier(|process| {
                        let spans = process.pending_signal_fold_fragment_span_count();
                        let mut prepared = process
                            .inbox
                            .prepare_owner_local_alias_signal(
                                alias.clone(),
                                dreamvm_resources::SelectedMessageFrom::Process(sender.clone()),
                                priority,
                                dreamvm_process::InboxMessageDataMode::from_off_heap(off_heap),
                                spans,
                            )
                            .ok()?;
                        source
                            .with_prepared_same_owner_message_copy(
                                lease,
                                message,
                                incoming,
                                work_budget,
                                work_performed,
                                |copy| {
                                    let copy = copy?;
                                    let words = copy.message_copy_words(0)?;
                                    let debit =
                                        crate::process_kernel::send::selected_message_copy_debit(
                                            words,
                                            Some(alias),
                                            priority,
                                            off_heap,
                                            copy.requires_fragment_slot(),
                                        );
                                    let fragment_words = copy.fragment_words();
                                    let built = copy
                                        .commit_with_fragment_slot(|| {
                                            prepared.try_reserve_fragment_slot(fragment_words)
                                .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)
                                        })
                                        .ok()?;
                                    *copy_debit = Some(debit);
                                    published = true;
                                    if prepared.publish(built).is_err() {
                                        unreachable!("a qualified self alias copy has one output");
                                    }
                                    Some(())
                                },
                            )
                            .ok()
                            .flatten()
                    });
                },
            );
        }));
        if let Err(incident) = attempt {
            containment.terminal.holder_drop_panic = Some(incident);
            return Err(());
        }
        if published {
            return Err(());
        }
        commit_owner_local_alias_copy(
            &mut self.context,
            containment,
            source,
            route,
            alias,
            priority,
            message,
            &sender,
            copy_debit,
            self.vm_registries,
        )
    }

    fn advance_running_send_filter(
        &mut self,
        task: &mut crate::Task,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
        trace: &mut crate::task::PendingResidentOrdinarySendTrace,
    ) -> Result<(bool, usize, bool), (dreamvm_interp::selected_trace_expression::Failure, usize)>
    {
        use dreamvm_interp::selected_trace_expression::Failure;
        let bifs = task
            .interp
            .bif_table
            .clone()
            .ok_or((Failure::Resource, 0))?;
        let vm = self.vm_registries.ok_or((Failure::Resource, 0))?;
        let process_dump = if matches!(
            trace,
            crate::task::PendingResidentOrdinarySendTrace::Filter {
                evaluation: None,
                ..
            }
        ) {
            task.materialize_native_frames(heap);
            match task.interp.selected_message_trace_dump() {
                Ok(dump) => dump,
                Err(dreamvm_interp::InterpError::SelectedTraceSemanticService {
                    allocation_retry: true,
                    ..
                }) => return Ok((false, 0, true)),
                Err(_) => return Err((Failure::Resource, 0)),
            }
        } else {
            Vec::new()
        };
        let ResidentAccess::Current(resident) = &mut self.context.residents else {
            unreachable!("the original running send owns its resident");
        };
        if self.hosts.contains(&resident.process().pid)
            || self.fibers.contains(&resident.process().pid)
        {
            return Err((Failure::Resource, 0));
        }
        let state = &*self.context.state;
        let lease = state.term_domain_lease();
        let absence = NativeOwnerAbsence {
            host_attachments: self.hosts,
            fibers: self.fibers,
        };
        let mut detach_retirement = None;
        let outcome = advance_selected_send_trace_filter(
            trace,
            resident.process_mut(),
            heap,
            lease,
            state.atom_table(),
            &bifs,
            vm,
            process_dump,
            &mut detach_retirement,
            |process, heap, operation| {
                let (x, y) = task.interp.suspended_execution_root_extents();
                let plan =
                    RootCountPlan::running(process, &task.interp, x, y, task.parked_apply_task());
                let mut roots = task.split_gc_roots();
                let scope = RootScope::split_running(
                    process,
                    &mut roots,
                    TaskNativeOwnerAuthority { absence },
                    x,
                    y,
                    BeamResidentRootAuthorities {
                        state: state.gc_root_authorities(),
                        store: self.store_roots.reborrow(),
                    },
                );
                operation.install(
                    heap,
                    lease,
                    state.atom_table(),
                    RunningRootInventory::new(scope, plan),
                )
            },
        );
        if let Some(cancellation) = detach_retirement {
            task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::DetachCancellation(cancellation),
            );
        }
        let work = match &outcome {
            Ok((_, work, _)) | Err((_, work)) => *work,
        };
        let spent = u64::try_from(work).unwrap_or(u64::MAX);
        resident.process_mut().reductions = resident.process().reductions.saturating_add(spent);
        vm.runtime_metrics.add_reductions(spent);
        task.charge_published_reductions(u32::try_from(work).unwrap_or(u32::MAX));
        if outcome.is_ok()
            && let crate::task::PendingResidentOrdinarySendTrace::Filter {
                evaluation: Some(evaluation),
                ..
            } = trace
            && evaluation.trace_action.has_custody()
        {
            let runtime = self.tracer_runtime.ok_or((Failure::Resource, work))?;
            evaluation
                .trace_action
                .prepare(runtime, self.services(), self.context.state.atom_table())
                .map_err(|failure| (failure, work))?;
            if let Some(crate::selected_message_trace::MessageTraceChange::Waiting {
                continuation,
                ..
            }) = &mut evaluation.trace_action.change
            {
                let answer = self.with_resident_ops(heap, |ops| continuation.step(ops));
                evaluation
                    .trace_action
                    .finish(answer)
                    .map_err(|failure| (failure, work))?;
            }
            if evaluation.primitive.as_ref().is_some_and(|primitive| {
                primitive.ready.is_some() && primitive.continuation.is_none()
            }) {
                evaluation
                    .trace_action
                    .retire_admission()
                    .map_err(|failure| (failure, work))?;
            }
        }
        task.interp
            .refresh_selected_current_trace_flags(self.process().flags.trace_flags);
        outcome
    }

    /// Lend one complete selected hibernate holder to its exact collection.
    pub(crate) fn with_hibernate_root_inventory<R>(
        &mut self,
        task: &mut crate::Task,
        continuation: dreamvm_interp::HibernateContinuation,
        plan: RootCountPlan,
        run: impl for<'roots> FnOnce(
            &dreamvm_term::SchedulerTermLease,
            HibernateRootInventory<'roots>,
        ) -> R,
    ) -> Result<R, TasklessGcBlock> {
        let Self {
            context,
            store_roots,
            services: _,
            hosts,
            fibers,
            native_executor: _,
            vm_registries: _,
            persistent_term_table: _,
            code_server: _,
            terminal: _,
            query_router: _,
            query_sender: _,
            query_wake: _,
            tracer_scheduler_id: _,
            tracer_runtime: _,
            beam_birth_routes: _,
            beam_birth_cursor: _,
            #[cfg(feature = "beam")]
                online_transitions: _,
            dist_buf_busy_limit: _,
            classic_datagram_home: _,
            monitor_ingress_active: _,
            host_op_router: _,
            arrival_retirement: _,
            port_birth_trace_head: _,
            native_quiet_pending: _,
            migration_home: _,
            slot_requests: _,
        } = self;
        let ResidentAccess::Current(resident) = &mut context.residents else {
            unreachable!("an active BEAM hibernate inventory owns its current resident")
        };
        let pid = &resident.process().pid;
        if fibers.contains(pid) {
            return Err(TasklessGcBlock::NativeFiber);
        }
        if hosts.contains(pid) {
            return Err(TasklessGcBlock::RustHost);
        }
        let native_owner = TaskNativeOwnerAuthority {
            absence: NativeOwnerAbsence {
                host_attachments: hosts,
                fibers,
            },
        };
        let lease = context.state.term_domain_lease();
        let authorities = BeamResidentRootAuthorities {
            state: context.state.gc_root_authorities(),
            store: store_roots.reborrow(),
        };
        let mut task = task.split_gc_roots();
        let scope = RootScope::split_hibernate(
            resident.process_mut(),
            &mut task,
            native_owner,
            continuation,
            authorities,
        );
        Ok(run(lease, HibernateRootInventory::new(scope, plan)))
    }

    /// Attach a post-publication incident to the active selected terminal.
    ///
    /// The terminal has already selected fail-closed owner exit. Retaining the
    /// incident here makes it the chronological first containment payload and
    /// keeps it alive through every close retry.
    pub(crate) fn retain_active_terminal_contained_incident(
        &mut self,
        task: &mut crate::Task,
        incident: crate::host_attachment::HostPanic,
    ) {
        if let Some(crate::task::ProcessApplySettlement::Terminal {
            incident: first, ..
        }) = task
            .process_apply_parent
            .as_mut()
            .and_then(|parent| parent[0].result.as_mut())
        {
            retain_first_panic(Err(incident), first);
            return;
        }
        match self.terminal.as_mut() {
            Some(PreparedBeamTerminal::Selected(selected)) => {
                selected.retain_contained_publication_incident(incident)
            }
            Some(PreparedBeamTerminal::Halt(halt)) => {
                retain_first_panic(Err(incident), &mut halt.record.holder_drop_panic);
                halt.record.absorb_holder_drop_panic = true;
            }
            None => panic!("a selected publication incident requires an active terminal purpose"),
        }
    }

    /// Select one active BEAM owner exit while the exact task and heap remain
    /// withdrawn, then retain the move-only terminal for the outer lease.
    pub(crate) fn exit(
        &mut self,
        task: &mut crate::Task,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        reason: ActiveSelectedExitReason,
        completion: crate::run_loop::PendingActiveBeamCompletion,
    ) -> Result<ResidentTerminalSelection, ResidentTerminalPrepareError> {
        assert!(
            self.terminal.is_none(),
            "one BEAM slot selects terminal once"
        );
        let original_rust = task.original_rust_apply_parent().is_some();
        if let Some(parent) = task
            .process_apply_parent
            .as_mut()
            .map(|parent| &mut parent[0])
            .filter(|_| original_rust)
        {
            let (reason, force_immediate) = match reason {
                ActiveSelectedExitReason::Normal => (
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
                    false,
                ),
                ActiveSelectedExitReason::Abnormal(reason) => (reason, false),
                ActiveSelectedExitReason::Kill(reason) => (reason, true),
            };
            assert!(
                parent.result.is_none(),
                "one applied child selects one terminal"
            );
            parent.result = Some(crate::task::ProcessApplySettlement::Terminal {
                reason,
                force_immediate,
                containment_retirement: None,
                completion,
                incident: None,
            });
            self.process_mut().status = ProcessStatus::Waiting;
            return Ok(ResidentTerminalSelection::Continue);
        }
        // Resident seating reserves OwnerExit index capacity for every live
        // owner. This exact current insertion performs no later allocation.
        let retry = match &mut self.context.residents {
            ResidentAccess::Current(resident) => resident
                .prepare_pending_pid(&task.pid, PendingResidentKind::OwnerExit)
                .map_err(ResidentTerminalPrepareError::Resident)?,
            ResidentAccess::CurrentMetadata { .. } => {
                unreachable!("a split callback cannot escape its binding")
            }
            ResidentAccess::Unleased(_) => {
                unreachable!("an active BEAM terminal owns its current resident")
            }
        };
        let mut prepared = {
            let ResidentAccess::Current(resident) = &mut self.context.residents else {
                unreachable!("an active BEAM terminal owns its current resident")
            };
            let cleanup = task.take_terminal_cleanup();
            prepare_active_resident_terminal_with_cleanup(
                resident,
                self.hosts,
                self.fibers,
                cleanup,
            )?
        };
        match snapshot_selected_exit_trace(self.vm_registries, self.process()) {
            Ok((exit_traces, trace_incident)) => {
                prepared.cleanup.exit_traces = exit_traces;
                prepared.holder_drop_panic = trace_incident;
            }
            Err(()) => prepared.exit_trace_snapshot_pending = true,
        }
        let (reason, replacement, status_replacement) = match reason {
            ActiveSelectedExitReason::Normal => (ExitReason::Normal, None, None),
            ActiveSelectedExitReason::Abnormal(reason) | ActiveSelectedExitReason::Kill(reason) => {
                (
                    ExitReason::Normal,
                    Some(reason),
                    Some(ExitStatusReason { is_normal: false }),
                )
            }
        };
        let status = status_replacement
            .clone()
            .unwrap_or(ExitStatusReason { is_normal: true });
        let reason = {
            let ResidentAccess::Current(resident) = &mut self.context.residents else {
                unreachable!("an active BEAM terminal owns its current resident")
            };
            prepared.select_active_exit_selected(resident, reason, status)?
        };
        prepared.cleanup.set_active_completion(completion);
        prepared.cleanup.active_reason_replacement = replacement;
        prepared.cleanup.active_status_replacement = status_replacement;
        prepared.selected_prefix_drained = false;
        *self.terminal = Some(PreparedBeamTerminal::Selected(SelectedResidentTerminal {
            prepared,
            reason,
            halted: false,
            retry: Some(retry),
        }));
        self.process_mut().seal_running_resident_inbox_admission();
        let mut drain = self.drain_current_selected_staging(task, heap_scope);
        let failure = match &mut drain {
            ActiveSelectedStagingDrain::Fatal(containment) => Some(
                commit_contained_staged_failures(&mut self.context, containment),
            ),
            ActiveSelectedStagingDrain::Drained { .. }
            | ActiveSelectedStagingDrain::Parked { .. } => None,
        };
        let Some(PreparedBeamTerminal::Selected(selected)) = self.terminal.as_mut() else {
            unreachable!("the active selected terminal remains installed")
        };
        match drain {
            ActiveSelectedStagingDrain::Drained { preclose_panic } => {
                if let Some(preclose_panic) = preclose_panic {
                    retain_first_panic(
                        Err(preclose_panic),
                        &mut selected.prepared.holder_drop_panic,
                    );
                }
                selected.prepared.selected_prefix_drained = true;
            }
            ActiveSelectedStagingDrain::Parked { preclose_panic } => {
                if let Some(preclose_panic) = preclose_panic {
                    retain_first_panic(
                        Err(preclose_panic),
                        &mut selected.prepared.holder_drop_panic,
                    );
                }
            }
            ActiveSelectedStagingDrain::Fatal(containment) => {
                retain_first_panic(
                    failure.expect("fatal prefix settlement produces one result"),
                    &mut selected.prepared.holder_drop_panic,
                );
                selected.prepared.selected_prefix_drained = true;
                selected.replace_reason(containment.reason);
            }
        }
        Ok(ResidentTerminalSelection::Continue)
    }

    pub(crate) fn remove_halted(&mut self) -> Result<(), ResidentTerminalPrepareError> {
        assert!(
            self.terminal.is_none(),
            "one BEAM slot selects terminal once"
        );
        let mut prepared = {
            let ResidentAccess::Current(resident) = &mut self.context.residents else {
                unreachable!("an active BEAM terminal owns its current resident")
            };
            prepare_active_resident_terminal_record(resident, self.hosts, self.fibers)?
        };
        {
            let ResidentAccess::Current(resident) = &mut self.context.residents else {
                unreachable!("an active BEAM terminal owns its current resident")
            };

            {
                resident.select_halted_startup_terminal();
                prepared.startup_selected = true;
            }
        }

        {
            *self.terminal = Some(PreparedBeamTerminal::Halt(SelectedResidentHalt {
                record: prepared,
                cleanup: None,
            }));
        }
        Ok(())
    }
}

#[cfg(feature = "beam")]
enum PreparedBeamTerminal {
    Selected(SelectedResidentTerminal),
    Halt(SelectedResidentHalt),
}

/// One completed BEAM slot plus any selected terminal retained by its outer
/// withdrawn lease.
#[cfg(feature = "beam")]
pub(crate) struct DrivenBeam<R> {
    pub(crate) value: R,

    pub(crate) prepared_terminal: Option<PreparedSelectedResidentTerminal>,

    pub(crate) owner_exit_retry_delay_ms: Option<u64>,
}

#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "forward original move-only pending requests without post-effect allocation"
)]
pub(crate) enum NativeStepOutcome {
    ContinueBytecode,
    Pending(dreamvm_interp::InterpError),
    #[cfg(feature = "scoped-transaction-jit")]
    TransactionFinished,
    FrameworkPanic {
        payload: Box<dyn core::any::Any + Send>,
        displaced: Option<dreamvm_interp::NativeTermControlResult>,
    },
    Yield,
    ProtocolFailure {
        displaced: Option<dreamvm_interp::NativeTermControlResult>,
    },
}

/// Ownership point for DREAM process identity and lifecycle semantics.
///
/// A native-only build drives it directly and therefore does not link the
/// interpreter, loader, code server, ETS, ports, distribution, or BIF
/// implementation crates.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum KernelShutdownAuthority {
    Standalone,
    #[cfg(feature = "beam")]
    EmbeddedActive,
    #[cfg(feature = "beam")]
    EmbeddedConsumed,
}

#[cfg(feature = "beam")]
fn prepare_emulator_report_message(
    state: &ProcessState,
    recipe: dreamvm_nif::EncodeRecipe,
) -> Result<dreamvm_process::ResidentStagedMessage, ()> {
    let (owned, plan) = recipe.into_parts();
    let (payload, incident) = match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
        state.term_domain_lease(),
        owned,
        plan,
        |atom: erly_symbols::Atom| state.atom_table().intern(atom.as_str()),
    ) {
        Ok(built) => built,
        Err(source) => {
            if let Some(incident) = retire_selected_send_values(source) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Err(());
        }
    };
    if incident {
        tracing::error!(target: "dreamvm_sched::emulator_report", "report build contained an owner-retirement panic");
    }
    dreamvm_process::ResidentStagedMessage::try_from_selected_system_payload(
        payload,
        dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
    )
    .map_err(|payload| {
        if let Some(incident) = retire_selected_send_values(payload) {
            crate::host_attachment::retire_panic_contained(incident);
        }
    })
}

/// Own resident lifecycle, scheduler-local services, and ordered host ingress.
///
/// Scheduler adapters drive this kernel on its owning thread and retain exact
/// resident capabilities across parked work and asynchronous completions.
pub struct ProcessKernel {
    pub(crate) state: ProcessState,
    pub(crate) residents: ResidentStore,
    scratch_build_heap: Option<dreamvm_gc::ProcessHeap>,
    gc_scratch: dreamvm_gc::ProcessGcScratch,
    shutdown_authority: KernelShutdownAuthority,
    /// Narrow VM identity and registered-name authority borrowed by each slot.
    pub(crate) services: ProcessServices,
    atom_table: Arc<AtomTable>,
    host_op_tx: std::sync::mpsc::Sender<HostOp>,
    host_op_rx: std::sync::mpsc::Receiver<HostOp>,
    peeked_trusted_host_op: Option<HostOp>,
    host_op_router: Option<HostOpRouter>,
    bounded_tx: tokio::sync::mpsc::Sender<HostOp>,
    bounded_rx: tokio::sync::mpsc::Receiver<HostOp>,
    external_ingress_active: AtomicBool,

    selected_ingress_gate: dreamvm_node_substrate::SelectedIngressGate,
    #[cfg(feature = "beam")]
    quiescence_wake: Arc<AtomicBool>,
    pending_quiescence_acks: Vec<dreamvm_node_substrate::QuiescenceAck>,

    pending_selected_timer_delivery: Option<PendingSelectedTimerDelivery>,

    pending_selected_off_vm_call: Option<PendingSelectedOffVmCall>,

    pending_selected_off_vm_send: Option<PendingSelectedOffVmSend>,
    pending_selected_host_relationship: Option<PendingSelectedHostRelationship>,

    prepared_selected_native_timers: Vec<PreparedSelectedNativeTimer>,

    selected_native_timer_owners: Vec<SelectedNativeTimerOwner>,
    #[cfg(feature = "beam")]
    pending_selected_off_vm_eval: Option<PendingSelectedOffVmEval>,
    #[cfg(feature = "beam")]
    pending_selected_receive_traces: HashMap<DreamPid, PendingSelectedReceiveTraceBatch>,
    query_tx: SubstrateQuerySender,
    query_rx: std::sync::mpsc::Receiver<SubstrateQuery>,
    #[cfg(feature = "beam")]
    query_router: Option<SubstrateQueryRouter>,
    #[cfg(feature = "beam")]
    beam_birth_routes: Option<Arc<[crate::spawn_child::SelectedBeamBirthRoute]>>,
    #[cfg(feature = "beam")]
    beam_birth_cursor: Cell<usize>,
    #[cfg(feature = "beam")]
    online_transitions: Option<Arc<crate::offline_evacuation::SchedulerOnlineTransitions>>,
    #[cfg(feature = "beam")]
    migration_home: Option<Box<crate::offline_evacuation::MigrationHome>>,
    #[cfg(feature = "beam")]
    pub(crate) dist_outbox_publisher: Option<Box<dyn crate::dist_outbox::DistOutboxPublisher>>,
    spawn_child_tx: std::sync::mpsc::Sender<SpawnChildRequest>,
    #[cfg_attr(feature = "beam", allow(dead_code))]
    spawn_child_rx: std::sync::mpsc::Receiver<SpawnChildRequest>,
    #[cfg(feature = "beam")]
    retained_spawn_child_request: Option<SpawnChildRequest>,
    host_attachments: HostAttachmentStore,
    /// The one scheduler-owned file-device bridge, never a resident owner.
    #[cfg(feature = "beam")]
    file_device_service: Option<Box<dyn FileDeviceServiceDriver>>,
    fibers: NativeFiberRegistry,
    /// Test-only proof that a non-collecting arena slot does not inspect opaque
    /// native-owner registries before the physical collection gate.
    #[cfg(all(test, feature = "beam"))]
    native_gc_owner_proof_checks: u64,
    eval_pending: EvalPending,
    live_node: LiveNodeIdentity,
    external_ingress_notify: Arc<tokio::sync::Notify>,
    scheduler_doorbell: Option<Arc<dreamvm_resources::scheduler_doorbell::SchedulerDoorbell>>,
    reply_scope: ReplyScope,
    resource_owner_registry: Arc<ResourceOwnerRegistry>,
    /// Collection totals shared with the VM's BEAM scheduler when present.
    #[cfg(feature = "native-processes")]
    gc_accounting: Arc<dreamvm_gc::GcAccounting>,
    /// Exact VM trace registries used by selected terminal route snapshots.
    #[cfg(feature = "beam")]
    vm_registries: Option<Arc<dreamvm_bif_erlang::VmRegistries>>,
    #[cfg(feature = "beam")]
    exclusive_trace_probe: Option<ExclusiveTraceProcessProbe>,
    /// Existing callback services and actual scheduler identity for post-lease
    /// event delivery, including owner-exit retries without an outer slot.
    #[cfg(feature = "beam")]
    selected_tracer_runtime: Option<(
        Arc<crate::selected_tracer_event::SelectedTracerEventContext>,
        u32,
    )>,
    /// VM-wide selected persistent-term owner used by stopped settlements.
    #[cfg(feature = "beam")]
    persistent_term_table: Option<Arc<dreamvm_persistent_term::PersistentTermTable>>,
    #[cfg(feature = "beam")]
    literal_release_queue: Option<Arc<dreamvm_process::RuntimeLiteralReleaseQueue>>,
    /// VM-wide code server.
    #[cfg(feature = "beam")]
    code_server: Option<Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>>,
}

#[cfg(feature = "beam")]
struct ExclusiveTraceProcessProbe {
    request: dreamvm_resources::trace_lifecycle::TraceLifecycleRequest,
    seat: usize,
    pid: DreamPid,
    probe: Box<dreamvm_process::SelectedTraceChangeProbe>,
}

#[cfg(feature = "beam")]
struct SubstrateQueryRouter {
    home: usize,
    senders: Vec<SubstrateQuerySender>,
    notifies: Vec<Arc<tokio::sync::Notify>>,
}

// SAFETY: `ProcessKernel` is the native runtime's exclusive ownership
// boundary. `ResidentStore` owns every Process heap, every boxed BEAM Task and
// its interpreter Term roots, and the exact attachment keys which join parked
// Rust-host and fiber payloads in the sibling registries. Moving any owner
// independently would therefore be unsound. The runtime moves the complete
// kernel once, before `ResidentStore` claims its final home thread, then gives
// that thread the only mutable reference. It destroys the graph there or can
// recover the complete kernel only after joining the thread.
//
// The private scratch heap is created on that final thread and retains no
// roots or cold payloads between source builds. The GC workspace likewise
// retains only cleared inert-word buffers, never borrowed slots or payload
// owners. Both caches move only with this complete owner.
//
// This deliberately does not certify `Sync`. Shared ingress and query handles
// are independently synchronized and carry detached terms; raw terms remain
// under the kernel's single mutable owner. New fields must preserve that rule.
#[allow(unsafe_code)]
unsafe impl Send for ProcessKernel {}

#[allow(dead_code)]
fn assert_process_kernel_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<ProcessKernel>();
}

/// Consuming authority for one embedded kernel's final resident drain.
///
/// Acquisition marks the kernel consumed before any resident cleanup can
/// unwind. The lower destructor therefore cannot repeat shutdown or substitute
/// the standalone fallback after the scheduler has begun its journaled close.
#[cfg(feature = "beam")]
pub(crate) struct EmbeddedKernelShutdown<'kernel> {
    kernel: &'kernel mut ProcessKernel,
}

#[cfg(feature = "beam")]
impl EmbeddedKernelShutdown<'_> {
    pub(crate) fn retire_selected_ingress(&mut self) {
        self.kernel.retire_selected_shutdown_ingress();
    }

    pub(crate) fn settle_resident_recovery(&mut self) -> Result<(), ResidentSeatError> {
        self.kernel.settle_resident_recovery()
    }

    pub(crate) fn resident_pids(&self) -> Vec<DreamPid> {
        self.kernel.resident_pids()
    }

    pub(crate) fn take_on_load_terminal_effect(
        &mut self,
        pid: &DreamPid,
    ) -> Option<crate::task::OnLoadCoordinatorTerminalEffect> {
        self.kernel
            .residents
            .take_shutdown_on_load_terminal_effect(pid)
            .expect("shutdown on-load extraction retains exact live or closing authority")
    }

    pub(crate) fn halt_resident(&mut self, pid: &DreamPid) {
        match self
            .kernel
            .select_resident_halt(pid)
            .expect("an embedded shutdown resident retains terminal authority")
        {
            ResidentHaltStart::Ready(selected) => {
                self.kernel.finish_selected_halt_terminal(selected);
            }

            ResidentHaltStart::Missing => {}
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.kernel.residents.is_empty()
            && self.kernel.host_attachments.is_vacant()
            && self.kernel.fibers.is_empty()
    }
}

impl Drop for ProcessKernel {
    fn drop(&mut self) {
        self.retire_selected_shutdown_ingress();
        // Scratch retains no values and retires before its original term lease.
        drop(self.scratch_build_heap.take());
        self.gc_scratch.clear();
        match self.shutdown_authority {
            #[cfg(feature = "beam")]
            KernelShutdownAuthority::EmbeddedConsumed => {
                assert!(
                    self.residents.is_empty()
                        && self.host_attachments.is_vacant()
                        && self.fibers.is_empty(),
                    "a consumed embedded kernel reaches Drop with an empty resident graph"
                );
                return;
            }
            #[cfg(feature = "beam")]
            KernelShutdownAuthority::EmbeddedActive => {
                panic!("an embedded ProcessKernel reached Drop without scheduler shutdown")
            }
            KernelShutdownAuthority::Standalone => {}
        }
        let already_panicking = std::thread::panicking();
        // A scheduler runtime destroys the complete kernel on its final owner
        // thread. Close every remaining resident there so host and fiber
        // payloads retain their home-thread destruction contract, every
        // directory generation reaches Dead, and every +P seat is released.
        // Each close contains its own attachment and body destructors; this
        // outer boundary retains the first resumed panic while allowing the
        // sweep to settle later residents as well.
        let closed = self.shutdown_residents_contained();
        if !already_panicking && let Err(payload) = closed {
            std::panic::resume_unwind(payload);
        }
    }
}

impl ProcessKernel {
    /// Bind off-thread host effects to this physical home's slot-head notice.
    #[cfg(feature = "beam")]
    pub(crate) fn install_scheduler_doorbell(
        &mut self,
        doorbell: Arc<dreamvm_resources::scheduler_doorbell::SchedulerDoorbell>,
    ) {
        self.query_tx = self.query_tx.clone().with_doorbell(Arc::clone(&doorbell));
        assert!(
            self.scheduler_doorbell.replace(doorbell).is_none(),
            "one physical scheduler installs one doorbell"
        );
    }

    /// Install an outbox publisher that flushes pending distribution signals
    /// before owner transfer or scheduler-offline acknowledgement.
    #[cfg(feature = "beam")]
    pub fn install_dist_outbox_publisher(
        &mut self,
        publisher: Box<dyn crate::dist_outbox::DistOutboxPublisher>,
    ) {
        self.dist_outbox_publisher = Some(publisher);
    }

    #[cfg(feature = "beam")]
    pub(crate) fn publish_dist_outbox_before_owner_transfer(&mut self) -> bool {
        if !self.state.has_pending_dist_outbox() {
            return true;
        }
        let Some(publisher) = self.dist_outbox_publisher.as_mut() else {
            return false;
        };
        publisher.publish_dist_outbox(&mut self.state) && !self.state.has_pending_dist_outbox()
    }

    /// Reoffer only the exact original unsent send after its busy wait.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_busy_port_send_retry(
        &mut self,
        pid: &DreamPid,
        request: dreamvm_error::BusyPortSendResumeRequest,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        use dreamvm_error::{ResumeFailure, ResumeFailureKind};
        let mut lease = self
            .residents
            .lease_pid(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
            .ok_or_else(|| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let result = lease.with_active_beam(|scope| {
            let (task, _, _, resident) = scope.into_parts();
            if resident.process().status != ProcessStatus::TrapWaiting
                || resident.process().pending_trap.is_some()
                || resident.process().busy_port_wait
                    != Some(dreamvm_error::BusyPortWait::Send(request))
                || task.interp.has_resident_exception()
            {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            task.interp
                .validate_busy_port_send_resume(request)
                .map_err(|_| ResumeFailure::new(ResumeFailureKind::Install, false))?;
            Ok(())
        });
        lease
            .restore_origin()
            .expect("busy retry restores its exact parked origin");
        result.map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
    }

    /// Validate the original retained unsent direct command at native resume.
    #[cfg(feature = "beam")]
    pub(crate) fn install_parked_busy_port_command_retry(
        &mut self,
        pid: &DreamPid,
        request: dreamvm_error::BusyPortCommandResumeRequest,
    ) -> Result<(), dreamvm_error::ResumeFailure> {
        use dreamvm_error::{BusyPortWait, ResumeFailure, ResumeFailureKind};
        let mut lease = self
            .residents
            .lease_pid(pid)
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
            .ok_or_else(|| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?;
        let result = lease.with_active_beam(|scope| {
            let (task, _, _, resident) = scope.into_parts();
            if resident.process().status != ProcessStatus::TrapWaiting
                || resident.process().pending_trap.is_some()
                || resident.process().busy_port_wait != Some(BusyPortWait::Command(request))
                || task.interp.has_resident_exception()
            {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            let Some(crate::task::PendingResidentMaterialization::PortHome(pending)) =
                task.pending_resident_materialization.as_ref()
            else {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            };
            if !pending.validates(&task.interp)
                || pending
                    .request
                    .as_ref()
                    .is_none_or(|original| original.resume_ip() != request.resume_ip())
                || !matches!(
                    pending.phase,
                    crate::port_home_operation::PortHomePhase::BusyCommand(_)
                )
            {
                return Err(ResumeFailure::new(ResumeFailureKind::Install, false));
            }
            Ok(())
        });
        lease
            .restore_origin()
            .expect("busy command resume restores original caller");
        result.map_err(|_| ResumeFailure::new(ResumeFailureKind::DestinationUnavailable, false))?
    }

    /// Construct a native process kernel on the non-distributed local node.
    #[must_use]
    pub fn new() -> Self {
        Self::with_atom_table(AtomTable::default())
    }

    /// Construct a process kernel around an explicit atom table.
    #[must_use]
    pub fn with_atom_table(atom_table: AtomTable) -> Self {
        Self::with_atom_table_and_runtime_limits(
            atom_table,
            ProcessLimit::default(),
            PendingWorkLimits::new(),
        )
    }

    /// Construct a process kernel with exact initial VM-wide runtime limits.
    #[must_use]
    #[doc(hidden)]
    pub fn with_atom_table_and_runtime_limits(
        atom_table: AtomTable,
        process_limit: ProcessLimit,
        pending_work_limits: PendingWorkLimits,
    ) -> Self {
        let atom_table = Arc::new(atom_table);
        let state = ProcessState::new_with_runtime_limits(
            Arc::clone(&atom_table),
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::with_limits(pending_work_limits)),
            process_limit,
        );
        Self::from_state(atom_table, state, 0)
    }

    pub(crate) fn from_state(atom_table: Arc<AtomTable>, state: ProcessState, home: usize) -> Self {
        debug_assert!(
            std::ptr::eq(atom_table.as_ref(), state.atom_table()),
            "kernel and ProcessState retain the same VM atom table"
        );
        let services = state.process_services();
        let identity_domain = state.identity_domain().clone();
        let residents =
            ResidentStore::new(identity_domain.clone(), state.pid_directory_handle(), home);
        let live_node = LiveNodeIdentity::from_domain(identity_domain.clone());
        let reply_scope = ReplyScope::from_domain(identity_domain.clone());
        let (host_op_tx, host_op_rx) = std::sync::mpsc::channel();
        let (bounded_tx, bounded_rx) = tokio::sync::mpsc::channel(EXTERNAL_INGRESS_BOUND);
        let (raw_query_tx, query_rx) = std::sync::mpsc::channel();
        let query_tx = SubstrateQuerySender::new(raw_query_tx);
        let (spawn_child_tx, spawn_child_rx) = std::sync::mpsc::channel();

        let selected_ingress_gate = dreamvm_node_substrate::SelectedIngressGate::new();
        Self {
            state,
            residents,
            scratch_build_heap: None,
            gc_scratch: dreamvm_gc::ProcessGcScratch::default(),
            shutdown_authority: KernelShutdownAuthority::Standalone,
            services,
            atom_table,
            host_op_tx,
            host_op_rx,
            peeked_trusted_host_op: None,
            host_op_router: None,
            bounded_tx,
            bounded_rx,
            external_ingress_active: AtomicBool::new(false),

            selected_ingress_gate,
            #[cfg(feature = "beam")]
            quiescence_wake: Arc::new(AtomicBool::new(false)),
            pending_quiescence_acks: Vec::new(),

            pending_selected_timer_delivery: None,

            pending_selected_off_vm_call: None,

            pending_selected_off_vm_send: None,
            pending_selected_host_relationship: None,

            prepared_selected_native_timers: Vec::new(),

            selected_native_timer_owners: Vec::new(),
            #[cfg(feature = "beam")]
            pending_selected_off_vm_eval: None,
            #[cfg(feature = "beam")]
            pending_selected_receive_traces: HashMap::new(),
            query_tx,
            query_rx,
            #[cfg(feature = "beam")]
            query_router: None,
            #[cfg(feature = "beam")]
            beam_birth_routes: None,
            #[cfg(feature = "beam")]
            beam_birth_cursor: Cell::new(home),
            #[cfg(feature = "beam")]
            online_transitions: None,
            #[cfg(feature = "beam")]
            migration_home: None,
            #[cfg(feature = "beam")]
            dist_outbox_publisher: None,
            spawn_child_tx,
            spawn_child_rx,
            #[cfg(feature = "beam")]
            retained_spawn_child_request: None,
            host_attachments: HostAttachmentStore::new(identity_domain.clone()),
            #[cfg(feature = "beam")]
            file_device_service: None,
            fibers: NativeFiberRegistry::new(identity_domain.clone()),
            #[cfg(all(test, feature = "beam"))]
            native_gc_owner_proof_checks: 0,
            eval_pending: Arc::new(std::sync::Mutex::new(HashMap::new())),
            live_node,
            external_ingress_notify: Arc::new(tokio::sync::Notify::new()),
            scheduler_doorbell: None,
            reply_scope,
            resource_owner_registry: Arc::new(ResourceOwnerRegistry::new(identity_domain)),
            #[cfg(feature = "native-processes")]
            gc_accounting: Arc::new(dreamvm_gc::GcAccounting::new()),
            #[cfg(feature = "beam")]
            vm_registries: None,
            #[cfg(feature = "beam")]
            selected_tracer_runtime: None,
            #[cfg(feature = "beam")]
            exclusive_trace_probe: None,
            #[cfg(feature = "beam")]
            persistent_term_table: None,
            #[cfg(feature = "beam")]
            literal_release_queue: None,
            #[cfg(feature = "beam")]
            code_server: None,
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn admit_runtime_helper(&mut self) -> DreamPid {
        let reserved = self
            .reserve_direct_process(SpawnOpts::default())
            .expect("runtime helper process admission");
        let (candidate, mut publication) = reserved
            .into_runtime_admission()
            .expect("a state reservation has no table seat");
        let pid = candidate.pid().clone();
        let seat = self
            .residents
            .prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::Active(ActiveExecution::Taskless),
                InitialMembership::Parked,
            )
            .expect("runtime helper resident capacity");
        assert!(
            seat.install().try_publish(&mut publication),
            "runtime helper PID publication"
        );
        pid
    }

    /// Install the collection accounting shared by every scheduler in this VM.
    #[cfg(feature = "beam")]
    pub(crate) fn set_gc_accounting(&mut self, accounting: Arc<dreamvm_gc::GcAccounting>) {
        self.gc_accounting = accounting;
    }

    /// Install the VM registries used by selected exit-trace classification.
    #[cfg(feature = "beam")]
    pub(crate) fn set_selected_tracer_runtime(
        &mut self,
        context: crate::selected_tracer_event::SelectedTracerEventContext,
        scheduler_id: u32,
    ) {
        self.selected_tracer_runtime = Some((Arc::new(context), scheduler_id));
    }

    #[cfg(feature = "beam")]
    pub(crate) fn selected_tracer_runtime(
        &self,
    ) -> Option<(
        Arc<crate::selected_tracer_event::SelectedTracerEventContext>,
        u32,
    )> {
        self.selected_tracer_runtime
            .as_ref()
            .map(|(context, id)| (Arc::clone(context), *id))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn process_accounting_context(&self) -> Option<dreamvm_alloc::AccountingContext> {
        self.vm_registries.as_ref().map(|vm| {
            vm.memory_accounting
                .context(dreamvm_alloc::AllocationCategory::Processes)
        })
    }

    #[cfg(feature = "beam")]
    pub(crate) fn set_vm_registries(&mut self, registries: Arc<dreamvm_bif_erlang::VmRegistries>) {
        assert!(
            registries.belongs_to_vm(self.state.identity_domain()),
            "registry attachment belongs to the resident VM"
        );
        if let Some(current) = &self.vm_registries {
            assert!(
                Arc::ptr_eq(current, &registries),
                "registry attachment keeps the original VM owner"
            );
            return;
        }
        self.residents
            .set_accounting(registries.memory_accounting.clone());
        self.vm_registries = Some(registries);
    }

    #[cfg(feature = "beam")]
    pub(crate) fn arc_vm_registries(&self) -> Option<Arc<dreamvm_bif_erlang::VmRegistries>> {
        self.vm_registries.clone()
    }

    #[cfg(all(feature = "beam", feature = "fault-inject"))]
    pub(crate) fn clear_vm_registries_for_nif_init_send_fault(&mut self) {
        self.vm_registries = None;
    }

    #[cfg(all(feature = "beam", feature = "fault-inject"))]
    pub(crate) fn nif_init_cursor_reservation_fault_pending(&self) -> bool {
        TEST_NIF_INIT_CURSOR_RESERVATION_REFUSAL.with(Cell::get)
    }

    /// Install the VM-wide selected persistent-term table.
    #[cfg(feature = "beam")]
    pub(crate) fn set_persistent_term_table(
        &mut self,
        table: Arc<dreamvm_persistent_term::PersistentTermTable>,
    ) {
        self.persistent_term_table = Some(table);
    }

    #[cfg(feature = "beam")]
    pub(crate) fn set_literal_release_queue(
        &mut self,
        queue: Arc<dreamvm_process::RuntimeLiteralReleaseQueue>,
    ) {
        self.literal_release_queue = Some(queue);
    }

    /// Install the VM-wide code server.
    #[cfg(feature = "beam")]
    pub(crate) fn set_code_server(
        &mut self,
        code_server: Arc<std::sync::Mutex<dreamvm_code_server::CodeServer>>,
    ) {
        self.code_server = Some(code_server);
    }

    /// Use the owner registry shared by every scheduler in this VM.
    #[cfg(feature = "beam")]
    pub(crate) fn set_resource_owner_registry(&mut self, registry: Arc<ResourceOwnerRegistry>) {
        self.resource_owner_registry = registry;
    }

    /// Capture a VM-scoped resource owner for a process this kernel currently
    /// owns.
    ///
    /// The liveness check and mint run on the scheduler's sole owner thread,
    /// so an exit sweep cannot interleave between them. Higher runtime layers
    /// call this while constructing a native process context and retain the
    /// result for that context's lifetime.
    #[doc(hidden)]
    pub fn capture_resource_owner(&self, pid: &DreamPid) -> Option<ResourceOwner> {
        pid.local_parts(self.state().identity_domain())?;
        let owner = self
            .resident_is_alive(pid)
            .then(|| self.resident_pid(pid))??;
        self.resource_owner_registry
            .capture_live_process(owner)
            .ok()
    }

    /// Coalesce one same-IP lexical semantic Service nomination.
    #[cfg(feature = "beam")]
    pub(crate) fn nominate_pending_lexical_semantic_service(
        &mut self,
        pid: &DreamPid,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> Result<(), ResidentSeatError> {
        self.residents
            .nominate_pending_lexical_semantic_service(pid, attempt, retry_not_before_ms)
    }

    /// Coalesce one same-IP selected receive-removal Service nomination.
    pub(crate) fn nominate_pending_receive_removal_service(
        &mut self,
        pid: &DreamPid,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> Result<(), ResidentSeatError> {
        self.residents
            .nominate_pending_receive_removal_service(pid, attempt, retry_not_before_ms)
    }

    /// Borrow the VM atom table.
    #[must_use]
    pub fn atom_table(&self) -> &AtomTable {
        &self.atom_table
    }

    /// Clone the VM atom table handle.
    #[must_use]
    pub fn arc_atom_table(&self) -> Arc<AtomTable> {
        Arc::clone(&self.atom_table)
    }

    /// Clone the VM pid generator.
    #[must_use]
    pub fn arc_pid_gen(&self) -> Arc<dreamvm_process::PidGenerator> {
        self.state().arc_pid_gen()
    }

    /// Native process homes do not consume Tokio's blocking pool directly.
    pub fn configure_blocking_pool_size(&self, _pool_size: Option<usize>) {}

    /// Advance only the exact runtime-released attachment before its first effect.
    fn release_runtime_host_gate_for_effect(
        &mut self,
        pid: &DreamPid,
        generation: DirectoryGeneration,
    ) {
        if self
            .state()
            .pid_directory_handle()
            .directory_generation(pid)
            != Some(generation)
        {
            return;
        }
        let Some((key, gate)) = self
            .host_attachments
            .released_gated_identity(pid, generation)
        else {
            return;
        };
        let Ok(Some(lease)) = self.residents.lease_pid(pid) else {
            return;
        };
        let matches = lease.pending_child_gate_matches(
            pid,
            generation,
            crate::spawn_child::ChildExecutionKind::RustHost(key),
            &gate,
        );
        if lease.restore_origin().is_err() {
            return;
        }
        if matches {
            self.release_rust_host_gate(pid, generation, key, &gate);
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn native_drivers_are_empty(&self) -> bool {
        // A Closing attachment can still own the terminal callback's FIFO
        // send. Drive that retained operation even after its host is dropped.
        self.host_attachments.is_empty()
            && !self.host_attachments.selected_send_pending()
            && self.file_device_service.is_none()
    }

    /// Retain the original driver failure at the existing HostOp FIFO head.
    #[cfg(feature = "beam")]
    pub(crate) fn retain_pending_classic_driver_failure(
        &mut self,
        port: dreamvm_term::Port,
        reason: Option<erly_symbols::Atom>,
        emit_closed: bool,
        closed_receipt: Option<dreamvm_resources::socket_delivery::ClosedSocketNoticeReceipt>,
        closed_notice: Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    ) {
        assert!(self.pending_selected_host_relationship.is_none());
        self.pending_selected_host_relationship = Some(
            PendingSelectedHostRelationship::from_operation(Some(HostOp::ClassicDriverFailed(
                Box::new(dreamvm_node_substrate::ClassicDriverFailedOp {
                    port,
                    reason,
                    emit_closed,
                    closed_receipt,
                    closed_notice,
                }),
            ))),
        );
    }

    #[cfg(feature = "beam")]
    fn advance_rust_host_send_filters(
        &mut self,
        pid: &DreamPid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
        purpose: crate::host_attachment::RustHostEffectPurpose,
        pending: &mut crate::task::PendingResidentSend,
    ) -> Result<bool, dreamvm_interp::SelectedSendFailure> {
        use crate::task::{PendingResidentOrdinarySendTrace as Trace, PendingResidentSend};
        use dreamvm_interp::SelectedSendFailure as Failure;
        let PendingResidentSend::Prepared { ordinary, .. } = pending else {
            return Err(Failure::StaleRequest);
        };
        let Some(index) = ordinary
            .iter()
            .position(|trace| matches!(trace, Trace::Filter { .. }))
        else {
            return Ok(true);
        };
        let Some((runtime, _)) = self.selected_tracer_runtime() else {
            return Err(Failure::ProgramGeneration);
        };
        let (state, residents, native_owner) = self
            .split_rust_host_gc_owner_for_source(pid, directory, purpose, Some(key), None)
            .map_err(|_| Failure::StaleRequest)?;
        if native_owner.attachment_key() != key {
            return Err(Failure::StaleRequest);
        }
        if native_owner.receive_trace_pending() {
            return Ok(false);
        }
        let mut lease = match purpose {
            crate::host_attachment::RustHostEffectPurpose::Live => residents
                .lease_pid(pid)
                .map_err(|_| Failure::StaleRequest)?
                .map(RustHostSendLease::Live),
            crate::host_attachment::RustHostEffectPurpose::TerminalCallback => {
                claim_deferred_selected_owner_exit(residents, pid)
                    .ok()
                    .flatten()
                    .map(RustHostSendLease::Callback)
            }
        }
        .ok_or(Failure::StaleRequest)?;
        let term_lease = state.term_domain_lease();
        let mut detach_retirement = None;
        let outcome = lease.with_gc_scope(key, |process, mut heap, store| {
            let outcome = advance_selected_send_trace_filter(
                &mut ordinary[index],
                process,
                &mut heap,
                term_lease,
                state.atom_table(),
                runtime.bifs(),
                runtime.registries(),
                Vec::new(),
                &mut detach_retirement,
                |process, heap, operation| {
                    let plan = RootCountPlan::rust_host(process);
                    let scope = RootScope::split_rust_host(
                        process,
                        RustHostResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store,
                        },
                        native_owner,
                    );
                    operation.install(
                        heap,
                        term_lease,
                        state.atom_table(),
                        RunningRootInventory::new(scope, plan),
                    )
                },
            );
            let work = match &outcome {
                Ok((_, work, _)) | Err((_, work)) => *work,
            };
            let spent = u64::try_from(work).unwrap_or(u64::MAX);
            process.reductions = process.reductions.saturating_add(spent);
            runtime.registries().runtime_metrics.add_reductions(spent);
            outcome
        });
        lease.finish();
        if let Some(cancellation) = detach_retirement
            && let Err(payload) = cancellation.retire()
        {
            crate::host_attachment::retire_panic_contained(payload);
            return Err(Failure::Publication);
        }
        if matches!(outcome, Ok(Ok(_)))
            && let Trace::Filter {
                evaluation: Some(evaluation),
                ..
            } = &mut ordinary[index]
            && evaluation.trace_action.has_custody()
        {
            evaluation
                .trace_action
                .prepare(&runtime, &self.services, self.state.atom_table())
                .map_err(|_| Failure::Publication)?;
            if let Some(crate::selected_message_trace::MessageTraceChange::Waiting {
                continuation,
                ..
            }) = &mut evaluation.trace_action.change
            {
                let answer = self.with_resident_ops(|ops| continuation.step(ops));
                evaluation
                    .trace_action
                    .finish(answer)
                    .map_err(|_| Failure::Publication)?;
            }
            if evaluation.primitive.as_ref().is_some_and(|primitive| {
                primitive.ready.is_some() && primitive.continuation.is_none()
            }) {
                evaluation
                    .trace_action
                    .retire_admission()
                    .map_err(|_| Failure::Publication)?;
            }
        }
        match outcome {
            Ok(Ok((complete, _, _))) => Ok(complete
                && !ordinary
                    .iter()
                    .any(|trace| matches!(trace, Trace::Filter { .. }))),
            Ok(Err(_)) => Err(Failure::Publication),
            Err(_) => Ok(false),
        }
    }

    /// Borrow the resident-independent scheduler state.
    ///
    /// This is the half of the kernel that owns no resident: PID directory,
    /// identity, registries, timers, distribution queues. It is separated so
    /// that a consumer which needs none of the resident authority does not
    /// reach through the resident owner to get at it.
    pub(crate) fn state(&self) -> &ProcessState {
        &self.state
    }

    /// Mutably borrow the resident-independent scheduler state.
    pub(crate) fn state_mut(&mut self) -> &mut ProcessState {
        &mut self.state
    }

    #[cfg(feature = "beam")]
    pub(crate) fn ensure_beam_queued(&mut self, pid: &DreamPid, front: bool) -> bool {
        self.residents
            .ensure_beam_queued(pid, front)
            .unwrap_or(false)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn settle_selected_scheduler_online_completion(
        &mut self,
        target: &DreamPid,
        operation: &dreamvm_resources::cross_sched::SchedulerOnlineOperationIdentity,
    ) -> bool {
        let present = self.contains_resident(target);
        let ready = self.with_beam_task_mut(target, |task| {
            let Some(crate::task::PendingResidentMaterialization::SchedulerOnline(pending)) =
                task.pending_resident_materialization.as_mut()
            else {
                return None;
            };
            if !pending.matches_completion(operation) {
                return None;
            }
            Some(!matches!(pending.previous(), Ok(None)))
        });
        match ready {
            Some(None) => true,
            Some(Some(false)) => false,
            Some(Some(true)) => self
                .with_rescheduled_resident_mut(target, |process| {
                    if process.wake_eligible() {
                        process.status = ProcessStatus::Runnable;
                    }
                })
                .is_some(),
            None => !present,
        }
    }

    #[cfg(all(test, not(feature = "beam")))]
    pub(crate) fn vm_identity_domain(&self) -> &dreamvm_term::VmIdentityDomain {
        self.services.identity_domain()
    }

    /// This VM's local node name.
    #[cfg(any(test, feature = "beam"))]
    pub(crate) fn local_node(&self) -> erly_symbols::Atom {
        self.state().local_node()
    }
}

impl Default for ProcessKernel {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "beam")]
fn selected_local_spawn_request_view(
    source: &dreamvm_process::SelectedLocalSpawnRequest,
) -> dreamvm_process::SelectedLocalSpawnRequest {
    dreamvm_process::SelectedLocalSpawnRequest {
        module: source.module.clone(),
        function: source.function.clone(),
        args_argument: source.args_argument,
        options_argument: source.options_argument,
        arity: source.arity,
        system_process: source.system_process,
        opts: source.opts.clone(),
        scheduler: source.scheduler,
        link: source.link,
        monitor: source.monitor,
        asynchronous: source.asynchronous,
    }
}

#[cfg(feature = "beam")]
pub(crate) fn prepare_selected_port_link_cohort(
    state: &ProcessState,
    prepared: &dreamvm_port::PreparedOwnedPortExit<'_>,
    caller: &dreamvm_term::Pid,
) -> Result<Vec<dreamvm_process::PreparedResidentPortExitDelivery>, ()> {
    let links = prepared.link_exits();
    let mut deliveries = Vec::new();
    deliveries.try_reserve_exact(links.len()).map_err(|_| ())?;
    for link in links {
        let (owner, from, reason) = match link {
            dreamvm_port::PreparedPortLinkExit::Normal { owner, from } => (
                owner,
                from,
                dreamvm_process::PreparedResidentPortExitReason::Normal,
            ),
            dreamvm_port::PreparedPortLinkExit::Abnormal {
                owner,
                from,
                reason,
            } => (
                owner,
                from,
                dreamvm_process::PreparedResidentPortExitReason::Abnormal(reason),
            ),
        };
        match state.prepare_resident_port_exit(owner, caller, from, reason) {
            dreamvm_process::PreparedResidentPortExit::Ready(delivery) => deliveries.push(delivery),
            dreamvm_process::PreparedResidentPortExit::Missing => {}
            dreamvm_process::PreparedResidentPortExit::Retry => {
                for delivery in deliveries {
                    if let Err(payload) =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(delivery)))
                    {
                        crate::host_attachment::retire_panic_contained(payload);
                    }
                }
                return Err(());
            }
        }
    }
    Ok(deliveries)
}

#[cfg(test)]
#[allow(
    clippy::items_after_test_module,
    reason = "exhaustive owner custody adapters follow the owning behavioral tests"
)]
mod tests;

#[cfg(all(test, not(feature = "beam")))]
#[path = "process_kernel/selected_native_host_tests.rs"]
mod selected_native_host_tests;

#[cfg(not(feature = "beam"))]
/// The native-only scheduler is the process kernel itself.
pub type Scheduler = ProcessKernel;

#[cfg(not(feature = "beam"))]
/// Fiber integration for the native process kernel.
pub mod fiber {
    use dreamvm_fiber::FiberFuture;
    use dreamvm_process::SpawnOpts;
    use dreamvm_term::Pid;

    use super::ProcessKernel;

    /// Spawn a fiber directly into the shared process kernel.
    pub fn spawn_fiber(kernel: &mut ProcessKernel, fiber: FiberFuture) -> Pid {
        kernel.spawn_fiber(fiber, SpawnOpts::default())
    }

    /// Spawn a fiber with process-local spawn policy.
    pub fn spawn_fiber_with_opts(
        kernel: &mut ProcessKernel,
        fiber: FiberFuture,
        opts: SpawnOpts,
    ) -> Pid {
        kernel.spawn_fiber(fiber, opts)
    }
}

#[cfg(all(
    feature = "alias-lookup-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_alias_perf.rs"]
pub(crate) mod alias_lookup_perf;

#[cfg(all(
    feature = "host-op-capture-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_host_op_capture_perf.rs"]
pub(crate) mod host_op_capture_perf;

#[cfg(all(
    feature = "mailbox-await-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_mailbox_await_perf.rs"]
pub(crate) mod mailbox_await_perf;

#[cfg(all(
    feature = "process-info-snapshot-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_process_info_snapshot_perf.rs"]
pub(crate) mod process_info_snapshot_perf;

#[cfg(all(test, feature = "beam"))]
#[path = "process_kernel_ets_binding_tests.rs"]
mod ets_binding_scope_tests;

#[cfg(all(test, feature = "beam"))]
#[path = "process_kernel/getopts_snapshot_tests.rs"]
mod getopts_snapshot_tests;

#[cfg(all(test, feature = "beam"))]
#[path = "process_kernel/prim_buffer_write_tests.rs"]
mod prim_buffer_write_tests;

#[cfg(all(test, feature = "beam", feature = "test-observability"))]
#[path = "process_kernel/bitstring_window_tests.rs"]
mod bitstring_window_tests;

#[cfg(all(test, feature = "beam", feature = "test-observability"))]
#[path = "process_kernel/fenced_encode_tests.rs"]
mod fenced_encode_tests;

// Component tests share the same existing destination refusal point.
#[cfg(all(test, feature = "beam"))]
mod yielding_plan_refusal {
    std::thread_local! {
        static STATE: std::cell::Cell<(bool, usize)> = const {
            std::cell::Cell::new((false, 0))
        };
    }

    pub(super) fn reset() {
        STATE.with(|state| state.set((false, 0)));
    }

    pub(super) fn arm() {
        STATE.with(|state| {
            let (armed, count) = state.get();
            assert!(!armed, "only one destination refusal is pending");
            state.set((true, count));
        });
    }

    pub(super) fn snapshot() -> (bool, usize) {
        STATE.with(std::cell::Cell::get)
    }

    pub(super) fn refuse_one_plan() -> bool {
        STATE.with(|state| {
            let (armed, count) = state.get();
            if armed {
                state.set((false, count + 1));
            }
            armed
        })
    }
}

#[cfg(all(
    feature = "socket-exit-consumer-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_socket_exit_perf.rs"]
pub(crate) mod socket_exit_perf;

#[cfg(all(
    feature = "classic-accept-poll-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_classic_accept_poll_perf.rs"]
pub(crate) mod classic_accept_poll_perf;

#[cfg(all(
    feature = "selected-owner-exit-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_inbound_name_perf.rs"]
pub(crate) mod inbound_name_perf;

#[cfg(all(
    feature = "ets-fixation-exit-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_ets_fixation_exit_perf.rs"]
pub(crate) mod ets_fixation_exit_perf;

#[cfg(all(test, feature = "beam"))]
#[path = "process_kernel/port_exit_progress_tests.rs"]
mod port_exit_progress_tests;

#[cfg(all(test, feature = "beam"))]
#[path = "process_kernel/map_snapshot_source_tests.rs"]
mod map_snapshot_source_tests;

#[cfg(all(
    feature = "ets-slot-rank-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_ets_slot_rank_perf.rs"]
pub(crate) mod ets_slot_rank_perf;

#[cfg(all(test, feature = "beam"))]
#[path = "process_kernel/ets_slot_rank_tests.rs"]
mod ets_slot_rank_tests;

#[cfg(all(test, feature = "beam"))]
#[path = "process_kernel/subtract_root_tests.rs"]
mod subtract_root_tests;

#[cfg(all(test, feature = "beam"))]
#[path = "process_kernel/yielding_slice_tests.rs"]
mod yielding_slice_tests;

#[cfg(all(
    feature = "lists-seq-admission-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_lists_seq_admission_perf.rs"]
pub(crate) mod lists_seq_admission_perf;

#[cfg(all(
    feature = "lists-subtract-roots-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_lists_subtract_roots_perf.rs"]
pub(crate) mod lists_subtract_roots_perf;

#[cfg(all(
    feature = "bif0-dispatch-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_bif0_dispatch_perf.rs"]
pub(crate) mod bif0_dispatch_perf;

#[cfg(all(
    feature = "crypto-aead-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_crypto_aead_perf.rs"]
pub(crate) mod crypto_aead_perf;

#[cfg(all(
    feature = "signal-readiness-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_signal_readiness_perf.rs"]
pub(crate) mod signal_readiness_perf;

#[cfg(all(
    feature = "snapshot-association-consumer",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
#[path = "process_kernel_snapshot_association_perf.rs"]
pub(crate) mod snapshot_association_perf;

#[cfg(all(test, feature = "beam"))]
mod self_timer_tests;

#[cfg(all(test, feature = "beam"))]
mod startup_halt_tests {
    use super::*;

    #[test]
    fn startup_halt_completes_unfinished_and_ready_residents() {
        std::thread::Builder::new()
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                for unfinished in [true, false] {
                    for entry in ["halt_default", "halt_zero"] {
                        let mut bifs = dreamvm_bif_erlang::BifTable::new();
                        bifs.extend_process_bif_resolver();
                        let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs)
                            .expect("qualified test VM clock");
                        let environment = scheduler.arc_environment();
                        let mut fixture = None;
                        for bytes in [
                            dreamvm_test_fixtures::otp_fixture_bytes("erlang").unwrap(),
                            dreamvm_test_fixtures::fixture_bytes("standalone_entry_status"),
                        ] {
                            let beam = dreamvm_loader::parse_beam(bytes).unwrap();
                            let module =
                                dreamvm_ir::lower(&beam, environment.bifs.bif_table.as_ref())
                                    .unwrap();
                            fixture = Some(
                                scheduler
                                    .activate_portable_module(Arc::new(module))
                                    .unwrap(),
                            );
                        }
                        let function = scheduler.atom_table().intern(entry).unwrap();
                        let selected_entry = scheduler
                            .prepare_selected_direct_entry(function, &[])
                            .unwrap();
                        let pid = scheduler.spawn_activated_module(
                            fixture.unwrap(),
                            selected_entry,
                            SpawnOpts::default(),
                        );
                        let directory = scheduler.kernel.state.pid_directory_handle();
                        let generation = directory.directory_generation(&pid).unwrap();
                        let cleanup = crate::spawn_child::ExactChildCleanup::new(
                            pid.clone(),
                            generation,
                            crate::spawn_child::ChildExecutionKind::BeamIntent,
                        );
                        let ticket = cleanup.completion_ticket();
                        scheduler.kernel.residents.claim_current_thread().unwrap();
                        let mut lease =
                            scheduler.kernel.residents.lease_pid(&pid).unwrap().unwrap();
                        if unfinished {
                            lease.body_mut().startup_cleanup = Some(cleanup);
                        } else {
                            // Ready startup has already relinquished this baton.
                            cleanup.complete();
                        }
                        lease.restore_origin().unwrap();
                        let mut halted = false;
                        for _ in 0..32 {
                            match scheduler.run_one() {
                                crate::RunResult::HaltRequested(code) => {
                                    assert_eq!(code, 0);
                                    halted = true;
                                    break;
                                }
                                crate::RunResult::Yielded(_) | crate::RunResult::Drained => {}
                                other => panic!("unexpected startup halt result: {other:?}"),
                            }
                        }
                        assert!(halted, "the real halt BIF selects its terminal");
                        assert!(
                            ticket.is_completed(),
                            "physical close completes the original startup baton"
                        );
                        assert!(directory.directory_generation(&pid).is_none());
                        assert!(!scheduler.kernel.contains_resident(&pid));
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
