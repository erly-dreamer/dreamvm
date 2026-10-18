//! Process ownership shared by native-only and BEAM-capable runtimes.

/// Side work present in the original idle send holder, not permission to run it.
#[cfg(feature = "beam")]
#[derive(Default)]
pub(crate) struct SelectedSendSideConsumers {
    pub(crate) retirement: bool,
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
mod lease;
mod mailbox_await;
mod mailbox_publication;
mod native_fiber;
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
mod settlement;
mod timers;
#[cfg(feature = "beam")]
mod trace;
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
#[cfg(feature = "process-info-selected-fields")]
pub(crate) use introspect::selected_process_info_fields;
#[cfg(feature = "beam")]
pub(crate) use introspect::{
    complete_selected_introspect_snapshot, parse_taskless_selected_introspect_request,
    prepare_selected_introspect_plan, prepare_selected_process_display_plan,
    selected_existing_build_root, selected_introspect_list, selected_local_spawn_arguments,
    selected_local_spawn_monitor_tag, selected_port_info_term_plan, selected_static_charlist,
};
pub(crate) use lease::{CurrentLeaseDisposition, apply_status_disposed, membership_for_status};
#[cfg(feature = "beam")]
pub(crate) use lease::{
    ResidentDeliveryWake, finish_selected_lease_disposition, finish_selected_staged_action_lease,
};
#[cfg(feature = "beam")]
pub(crate) use mailbox_publication::ResidentStagedProducerClosed;
#[cfg(feature = "beam")]
pub(crate) use mailbox_publication::ResidentStagedSourceRetired;
#[cfg(feature = "beam")]
pub(crate) use mailbox_publication::commit_retired_system_task_request;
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
#[cfg(test)]
pub(crate) use native_fiber::NativeFiber;
#[cfg(not(feature = "beam"))]
pub(crate) use native_fiber::NativeFiberEntry;
#[cfg(test)]
pub(crate) use native_fiber::NativeFiberPark;
#[cfg(not(feature = "beam"))]
pub(crate) use native_fiber::NativeFiberPark;
pub(crate) use native_fiber::{
    DetachedTerminalAttachment, NativeFiberRegistry, PreparedResidentAttachment,
    drop_native_fiber_result,
};
#[cfg(not(feature = "beam"))]
pub(crate) use native_fiber::{
    NativeCallAdmissionContinuation, NativeFiberExitResumeDestination,
    build_native_selected_process_exit_reason,
};
#[cfg(test)]
pub(crate) use native_fiber::{
    NativeFiberTerminalDropObservation, force_pending_native_activation_mismatch,
    take_pending_native_activation_mismatch,
};
#[cfg(feature = "beam")]
pub(crate) use native_fiber::{
    finish_selected_native_fiber_no_process, finish_selected_native_fiber_send,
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
    prepare_active_resident_terminal, prepare_active_resident_terminal_record,
    prepare_active_resident_terminal_with_cleanup, prepare_resident_body_terminal_transfer,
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
    build_live_panic_reason, claim_deferred_selected_owner_exit, due_pending_owner_exit_pid,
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
    IndexedSelectedTraceEventLoan, PendingSelectedPortRequest,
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
    SelectedSeqTraceResetResumeRecipe,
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
    NativeSelectedHolderRootAuthority, NativeSelectedRootAdmissionFailure,
    admit_native_selected_process_roots, native_selected_holder_root_authority,
};
#[cfg(not(feature = "beam"))]
pub(crate) use settlement::ResidentSignalFoldSliceOutcome;
#[cfg(feature = "beam")]
pub(crate) use settlement::{
    EitherRustHostSource, PreparedSelectedMailboxAwaitDemonitor, RunningGetMapElementsSettlement,
    RunningMapUpdateSettlement, RunningOrdinarySendTraceAdvance,
    RunningResidentExceptionFromSequenceSettlement, RunningResidentExceptionMaterialization,
    RunningResidentFiberEvalSettlement, RunningResidentFiberExitSettlement,
    RunningResidentFiberGenCallSettlement, RunningResidentFiberMultiCallSettlement,
    RunningResidentFiberRelationshipSettlement, RunningResidentFiberResolverSettlement,
    RunningResidentFiberTimerSettlement, RunningResidentInetControlSettlement,
    RunningResidentMailboxAwaitStartSettlement, RunningResidentNifInitSettlement,
    RunningResidentOnceBuild, RunningResidentSendSettlement, RunningSelectedPortControlEffect,
    RunningWritableConstructionException, RunningWritableConstructionPhaseOne,
    RunningWritableConstructionPostAppend, RunningWritableConstructionSettlement,
    RunningWritableInitialization, RustHostExitSourceBuildPass,
    RustHostResidentSendPreflightOutcome, RustHostResidentSendSettlement,
    RustHostSelectedSendDrive, RustHostSendSourceSettlement, RustHostSourceBuildPass,
    SelectedFiberReceiveDrive, SelectedFiberRelationshipPreparationFailure,
    SelectedInetControlReply, SelectedMailboxAwaitDrive, SelectedMailboxAwaitReturnPreparation,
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
    ReplyScope, SendDest, SubstrateQuery, SupervisedHostTaskOutcome, SupervisedHostTaskRole,
};

use dreamvm_node_substrate::{OffVmCallSource, SelectedOffVmCallSealFailure};

use dreamvm_node_substrate::{
    ProcessEffectAck, SelectedHostSendSource, SelectedNativeExitSource,
    SelectedNativeTimerDestination,
};

use dreamvm_process::DirectoryGeneration;

use dreamvm_process::ProcessStateRootAuthorities;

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
    ResidentOwner, ResidentRetirement, SignalDispatch, SpawnDefaultsStore, SpawnOpts,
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

#[cfg(any(feature = "beam", test))]
use crate::resident_store::PendingResidentServiceObservation;
use crate::resident_store::PreparedClosingResident;
#[cfg(feature = "beam")]
use crate::root_inventory::{
    DeferredMessageSliceOutcome, ResidentSignalFoldSliceOutcome, RustHostRootInventory,
};
#[cfg(feature = "beam")]
use crate::root_inventory::{HibernateRootInventory, RunningRootInventory};
#[cfg(feature = "beam")]
use crate::root_inventory::{RootCountPlan, RootInventory, RootScope};
#[cfg(feature = "beam")]
use crate::{LatencyPolicy, Task};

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

#[cfg(feature = "beam")]
fn retire_selected_device_apply_attempt(
    owned: &mut Option<Vec<OwnedTerm>>,
    plan: &mut Option<PreparedTermBuildPlan>,
) -> bool {
    let mut first = owned.take().and_then(retire_selected_send_values);
    if let Some(later) = plan.take().and_then(retire_selected_send_values) {
        if first.is_none() {
            first = Some(later);
        } else {
            crate::host_attachment::retire_panic_contained(later);
        }
    }
    if let Some(incident) = first {
        crate::host_attachment::retire_panic_contained(incident);
        true
    } else {
        false
    }
}

/// Convert one already-retired Rust-host send failure into its owner exit.
///
/// A caught destructor or encoder panic is chronologically earlier than the
/// scheduler's typed send failure, so its bounded diagnostic wins. Destroying
/// that panic payload remains contained before the host terminal is selected.
#[cfg(feature = "beam")]
fn rust_host_selected_send_fatal_exit(
    failure: dreamvm_interp::SelectedSendFailure,
    retirement_incident: bool,
    incident: Option<crate::host_attachment::HostPanic>,
) -> dreamvm_rust_process::RustHostFatalExit {
    let diagnostic = incident
        .as_deref()
        .and_then(|payload| {
            payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        })
        .unwrap_or({
            if retirement_incident {
                "selected Rust-host send source retirement failed"
            } else {
                match failure {
                    dreamvm_interp::SelectedSendFailure::StaleRequest => {
                        "stale selected Rust-host send request"
                    }
                    dreamvm_interp::SelectedSendFailure::ProgramGeneration => {
                        "selected Rust-host send provider generation changed"
                    }
                    dreamvm_interp::SelectedSendFailure::UnsupportedPattern => {
                        "selected Rust-host send trace pattern is unsupported"
                    }
                    dreamvm_interp::SelectedSendFailure::Detach => {
                        "selected Rust-host send source detach failed"
                    }
                    dreamvm_interp::SelectedSendFailure::Publication => {
                        "selected Rust-host send publication failed"
                    }
                }
            }
        });
    let message = RustPanicMessage::new(diagnostic);
    if let Some(incident) = incident {
        crate::host_attachment::retire_panic_contained(incident);
    }
    dreamvm_rust_process::RustHostFatalExit::RustPanic(message)
}

#[cfg(feature = "beam")]
struct PreparedSelectedSendDestination {
    destination: crate::task::PendingResidentSendDestination,
    trace_target: dreamvm_process::ResidentSendTraceTarget,
    additional_trace_target: Option<dreamvm_process::ResidentSendTraceTarget>,
    seq_trace_receiver: Option<dreamvm_process::ResidentSeqTraceSendReceiver>,
    operation: dreamvm_process::ResidentSendTraceOperation,
}

#[cfg(feature = "beam")]
struct SelectedMailboxAwaitEnvelope {
    caller: DreamPid,
    reply_alias: DreamRef,
}

#[cfg(feature = "beam")]
fn selected_send_noconnect_short_circuit(
    state: &ProcessState,
    vm: &dreamvm_bif_erlang::VmRegistries,
    target: &dreamvm_interp::SelectedSendTarget,
    policy: dreamvm_interp::SelectedSendPolicy,
) -> bool {
    if !policy.noconnect {
        return false;
    }
    let remote_node = match target {
        dreamvm_interp::SelectedSendTarget::Pid(pid)
            if pid.local_parts(state.identity_domain()).is_none() =>
        {
            Some(pid.node_atom())
        }
        dreamvm_interp::SelectedSendTarget::Alias(alias)
            if alias.local_parts(state.identity_domain()).is_none() =>
        {
            Some(alias.node_atom())
        }
        dreamvm_interp::SelectedSendTarget::RemoteRegistered { node, .. } => Some(node.clone()),
        _ => None,
    };
    let Some(remote_node) = remote_node else {
        return false;
    };
    let connected = vm.connected_node_entry(&remote_node).is_some();
    let pending = erly_symbols::NodeName::from_atom(remote_node)
        .is_ok_and(|name| vm.connect_state.is_pending(&name));
    !connected && !pending
}

#[cfg(feature = "beam")]
impl dreamvm_nif::Encode for SelectedMailboxAwaitEnvelope {
    fn encode_selected<'build>(
        &self,
        context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let alias = context.atom(erly_symbols::Atom::known("alias"))?;
        let reference = context.reference(self.reply_alias.clone())?;
        let tag = context.cons(alias, reference)?;
        let caller = context.pid(self.caller.clone())?;
        let from = context.tuple(&[caller, tag])?;
        let system = context.atom(erly_symbols::Atom::known("system"))?;
        let get_state = context.atom(erly_symbols::Atom::known("get_state"))?;
        context.tuple(&[system, from, get_state])
    }
}

#[cfg(feature = "beam")]
fn prepare_selected_send_destination_in(
    state: &mut ProcessState,
    sender: &DreamPid,
    target: crate::task::PendingResidentSendTarget,
    policy: dreamvm_interp::SelectedSendPolicy,
) -> Result<PreparedSelectedSendDestination, crate::task::PendingResidentSendTarget> {
    use crate::task::{PendingResidentSendDestination as Destination, PendingResidentSendTarget};
    use dreamvm_process::{DistSendTarget, ResidentSendTraceOperation as Operation};

    if matches!(target, PendingResidentSendTarget::InvalidTraceable { .. }) {
        return Err(target);
    }
    let trace_target = target.ordinary_trace_target();
    let additional_trace_target = match &target {
        PendingResidentSendTarget::Port {
            port,
            authored: dreamvm_process::ResidentSendTraceTarget::RegisteredAtNode { .. },
            ..
        } => Some(dreamvm_process::ResidentSendTraceTarget::Port(port.clone())),
        _ => None,
    };
    let seq_trace_receiver = target.seq_trace_receiver();
    let dead_direct_pid = matches!(&target, PendingResidentSendTarget::Pid(_));
    let alias_target = matches!(&target, PendingResidentSendTarget::Alias(_));
    let destination = match &target {
        PendingResidentSendTarget::Pid(pid) => match state.prepare_direct_pid_delivery_route(pid) {
            Ok(dreamvm_process::PreparedDirectPidDeliveryRoute::Local(Some(route))) => {
                let mut roots = Vec::new();
                if roots.try_reserve_exact(2).is_err() {
                    return Err(target);
                }
                Destination::LocalPid {
                    route,
                    priority: policy.priority,
                    roots,
                }
            }
            Ok(dreamvm_process::PreparedDirectPidDeliveryRoute::Local(None)) => Destination::Dead,
            Err(()) => return Err(target),
            Ok(dreamvm_process::PreparedDirectPidDeliveryRoute::Foreign) => {
                let admission = match state.prepare_owned_dist_send(
                    DistSendTarget::Pid {
                        pid: pid.clone(),
                        priority: policy.priority,
                    },
                    sender.clone(),
                ) {
                    Ok(admission) => admission,
                    Err(()) => return Err(target),
                };
                Destination::Remote { admission }
            }
        },
        PendingResidentSendTarget::RemotePidGenCall {
            target: pid,
            reply_ref,
        } => {
            let admission = match state.prepare_owned_dist_gen_call_send(
                DistSendTarget::Pid {
                    pid: pid.clone(),
                    priority: false,
                },
                sender.clone(),
                reply_ref.clone(),
            ) {
                Ok(admission) => admission,
                Err(()) => return Err(target),
            };
            Destination::Remote { admission }
        }
        PendingResidentSendTarget::DisconnectedRemotePidGenCall { .. } => Destination::Dead,
        PendingResidentSendTarget::Alias(alias) => {
            if alias.local_parts(state.identity_domain()).is_none() {
                let admission = match state.prepare_owned_dist_send(
                    DistSendTarget::AliasRef {
                        alias: alias.clone(),
                        priority: policy.priority,
                    },
                    sender.clone(),
                ) {
                    Ok(admission) => admission,
                    Err(()) => return Err(target),
                };
                Destination::Remote { admission }
            } else if let Some(owner) = state.resolve_alias(alias) {
                match state.prepare_resident_delivery_route(&owner) {
                    Ok(Some(route)) => {
                        let mut roots = Vec::new();
                        if roots.try_reserve_exact(2).is_err() {
                            return Err(target);
                        }
                        Destination::LocalAlias {
                            alias: alias.clone(),
                            route,
                            priority: policy.priority && state.is_priority_alias(alias),
                            roots,
                        }
                    }
                    Ok(None) => Destination::Dead,
                    Err(()) => return Err(target),
                }
            } else {
                match state.prepare_selected_channel_reply(alias) {
                    Ok(Some(reservation)) => Destination::ChannelAlias { reservation },
                    Ok(None) => Destination::Dead,
                    Err(()) => return Err(target),
                }
            }
        }
        PendingResidentSendTarget::Registered {
            name: _,
            target: pid,
        } => match state.prepare_resident_delivery_route(pid) {
            Ok(Some(route)) => {
                let mut roots = Vec::new();
                if roots.try_reserve_exact(2).is_err() {
                    return Err(target);
                }
                Destination::LocalPid {
                    route,
                    priority: policy.priority,
                    roots,
                }
            }
            Ok(None) => Destination::Dead,
            Err(()) => return Err(target),
        },
        PendingResidentSendTarget::LocalRegistered {
            name: _,
            node: _,
            target: Some(pid),
        } => match state.prepare_resident_delivery_route(pid) {
            Ok(Some(route)) => {
                let mut roots = Vec::new();
                if roots.try_reserve_exact(2).is_err() {
                    return Err(target);
                }
                Destination::LocalPid {
                    route,
                    priority: policy.priority,
                    roots,
                }
            }
            Ok(None) => Destination::Dead,
            Err(()) => return Err(target),
        },
        PendingResidentSendTarget::LocalRegistered { target: None, .. }
        | PendingResidentSendTarget::MissingRegistered { .. } => Destination::Dead,
        PendingResidentSendTarget::RemoteRegistered {
            name,
            node,
            reply_ref,
        } => {
            let wire_target = DistSendTarget::RegName {
                name: name.clone(),
                node: node.clone(),
                priority: policy.priority,
            };
            let admission = match reply_ref {
                Some(reply_ref) => state.prepare_owned_dist_gen_call_send(
                    wire_target,
                    sender.clone(),
                    reply_ref.clone(),
                ),
                None => state.prepare_owned_dist_send(wire_target, sender.clone()),
            };
            match admission {
                Ok(admission) => Destination::Remote { admission },
                Err(()) => return Err(target),
            }
        }
        PendingResidentSendTarget::InvalidTraceable { .. } => {
            unreachable!("an invalid authored target has no rootless destination")
        }
        PendingResidentSendTarget::Port {
            port, operation, ..
        } => Destination::Port {
            port: port.clone(),
            home: None,
            operation: operation.clone(),
            policy,
        },
    };
    let seq_trace_effect = if matches!(destination, Destination::Dead) && !alias_target {
        dreamvm_process::ResidentSendSeqTraceEffect::SuppressBeforeDelivery
    } else {
        dreamvm_process::ResidentSendSeqTraceEffect::AdvanceAndEmit
    };
    let seq_trace_receiver = if matches!(
        seq_trace_effect,
        dreamvm_process::ResidentSendSeqTraceEffect::SuppressBeforeDelivery
    ) {
        None
    } else {
        seq_trace_receiver
    };
    let operation = if matches!(destination, Destination::Dead) && dead_direct_pid {
        Operation::SendToNonExistingProcess
    } else {
        Operation::Send
    };
    Ok(PreparedSelectedSendDestination {
        destination,
        trace_target,
        additional_trace_target,
        seq_trace_receiver,
        operation,
    })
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

#[cfg(feature = "beam")]
fn prepare_send_postpublication_containment(
    context: &mut ResidentCallbackContext<'_, '_>,
    sender: &DreamPid,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
) -> Result<PreparedRunningProcessBifContainment, dreamvm_interp::ResidentStatelessBifFailure> {
    fn seat_failure(rejection: ResidentSeatError) -> dreamvm_interp::ResidentStatelessBifFailure {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        match rejection {
            ResidentSeatError::Allocation
            | ResidentSeatError::SlotCoordinateExhausted
            | ResidentSeatError::SlotGenerationExhausted
            | ResidentSeatError::ResidentGenerationExhausted
            | ResidentSeatError::LeaseGenerationExhausted
            | ResidentSeatError::AttachmentGenerationExhausted => Failure::HolderAllocation,
            _ => Failure::TerminalInstall,
        }
    }
    let retry = context
        .residents
        .prepare_pending_pid(sender, PendingResidentKind::OwnerExit)
        .map_err(seat_failure)?;
    let terminal = {
        let ResidentAccess::Current(resident) = &mut context.residents else {
            return Err(dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall);
        };
        prepare_active_resident_terminal(resident, hosts, fibers).map_err(|rejection| {
            match rejection {
                ResidentTerminalPrepareError::CleanupAllocation => {
                    dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation
                }
                ResidentTerminalPrepareError::Resident(rejection) => seat_failure(rejection),
                _ => dreamvm_interp::ResidentStatelessBifFailure::TerminalInstall,
            }
        })?
    };
    Ok(PreparedRunningProcessBifContainment { retry, terminal })
}

#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "Lend disjoint original scheduler owners without constructing another custody carrier"
)]
pub(crate) fn try_dispatcher_owner_local_send(
    context: &mut ResidentCallbackContext<'_, '_>,
    source: &mut dreamvm_gc::ProcessTermScope<'_>,
    sender: &DreamPid,
    target: &DreamPid,
    message: dreamvm_term::ExecutionWord,
    priority: bool,
    hosts: &mut HostAttachmentStore,
    fibers: &mut NativeFiberRegistry,
    vm: Option<&dreamvm_bif_erlang::VmRegistries>,
    retained: &mut Option<PreparedRunningProcessBifContainment>,
) -> dreamvm_process::FittingOwnerLocalSend {
    use dreamvm_process::FittingOwnerLocalSend as Outcome;
    if sender == target || retained.is_some() {
        return Outcome::Miss;
    }
    let ResidentAccess::Current(resident) = &context.residents else {
        return Outcome::Miss;
    };
    // The original Store and sender body remain exclusively borrowed. This
    // distinct-peer, tokenless transaction commits only the receiver Action;
    // its receive trace retains a receiver holder without emitting sender
    // effects. Shared arrivals cannot install a sender Action or self-signal
    // flag inside this loan. Those queues retain ordinary bounded-slot service.
    if resident.process().has_selected_seq_trace_token() || resident.has_current_pending_action() {
        return Outcome::Miss;
    }
    if context.residents.take_self_signal_drain() {
        context.residents.request_self_signal_drain();
        return Outcome::Miss;
    }
    let Ok(Some(route)) = context.state.prepare_resident_delivery_route(target) else {
        return Outcome::Miss;
    };
    let Some((target, action)) = route.prepare_owner_local_message_copy(context) else {
        return Outcome::Miss;
    };
    let Ok(mut containment) =
        prepare_send_postpublication_containment(context, sender, hosts, fibers)
    else {
        return Outcome::Miss;
    };
    match commit_owner_local_send_copy(
        context,
        &mut containment,
        source,
        route,
        priority,
        message,
        sender,
        vm,
        target,
        action,
    ) {
        Ok(_) => Outcome::Miss,
        Err(()) if containment.terminal.holder_drop_panic.is_none() => Outcome::Published,
        Err(()) => {
            *retained = Some(containment);
            Outcome::PublishedStop
        }
    }
}

// Commit one original OwnerLocal send through disjoint borrowed owners.
#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "lend the original disjoint owners of one send transaction"
)]
fn commit_owner_local_send_copy(
    context: &mut ResidentCallbackContext<'_, '_>,
    containment: &mut PreparedRunningProcessBifContainment,
    source: &mut dreamvm_gc::ProcessTermScope<'_>,
    route: dreamvm_process::PreparedResidentDeliveryRoute,
    priority: bool,
    message: dreamvm_term::ExecutionWord,
    sender: &DreamPid,
    vm_registries: Option<&dreamvm_bif_erlang::VmRegistries>,
    target_pid: DreamPid,
    action: PreparedPendingResident,
) -> Result<dreamvm_process::PreparedResidentDeliveryRoute, ()> {
    let atoms = context.state.atom_table();
    let receive_vm = vm_registries;
    let lease = context.state.term_domain_lease();
    let mut published = false;
    let mut storage: Option<dreamvm_process::PreparedOwnerLocalArrivalStorage> = None;
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let result = context.residents.with_stopped_send_peer_terms(
            &target_pid,
            action,
            |peer, mut target, front_publication_ready| {
                let placeholder = target.nil();
                let direct = peer.with_empty_owner_local_arrival_frontier(|peer| {
                    match try_commit_owner_local_direct_message(
                        peer,
                        &mut target,
                        source,
                        lease,
                        message,
                        priority,
                        placeholder,
                        front_publication_ready,
                        sender,
                        receive_vm,
                        &mut published,
                    ) {
                        OwnerLocalDirectMessageAttempt::Ineligible => None,
                        OwnerLocalDirectMessageAttempt::CopyDeclined => Some(false),
                        OwnerLocalDirectMessageAttempt::Published(completed) => Some(completed),
                    }
                });
                if let Some(completed) = direct {
                    return (true, completed);
                }
                if storage.is_none() {
                    storage = dreamvm_process::PreparedOwnerLocalArrivalStorage::try_new().ok();
                }
                if storage.is_none() {
                    return (false, false);
                }
                let Some((locator, batch)) = peer.inbox.prepare_owner_local_same_owner_arrival(
                    target.nil(),
                    priority,
                    dreamvm_resources::SelectedMessageFrom::Process(sender.clone()),
                ) else {
                    return (false, false);
                };
                let accepted = target
                    .with_prepared_resident_graph_copy(source, lease, &[message], |copy| {
                        let Some(copy) = copy else {
                            return false;
                        };
                        peer.commit_owner_local_arrival_prepared_with_inbox(
                            batch,
                            &mut storage,
                            |inbox| {
                                let Some(slot) = inbox.prepare_same_owner_arrival_install(&locator)
                                else {
                                    return false;
                                };
                                let Ok(built) = copy.commit() else {
                                    return false;
                                };
                                if slot.install(built).is_err() {
                                    unreachable!(
                                        "one prequalified copy fills its original receiver row"
                                    );
                                }
                                true
                            },
                        )
                        .is_ok()
                    })
                    .unwrap_or(false);
                if !accepted {
                    peer.inbox.cancel_same_owner_arrival(&locator);
                }
                published = accepted;
                let completed = if accepted && front_publication_ready {
                    publish_same_owner_message_front(
                        peer,
                        &mut target,
                        lease,
                        atoms,
                        receive_vm,
                        &locator,
                    )
                } else {
                    false
                };
                (accepted, completed)
            },
        );
        if published {
            // The original receiver owns the arrival before restoration.
            // Never replay a send after that irreversible publication.
            if !matches!(&result, Ok(Some((true, true)))) {
                context.residents.commit_pending(action);
            }
            // As in the routed lane, a reported post-publication seat
            // refusal does not withdraw the accepted original arrival.
            drop(result);
        }
        published
    }));
    match outcome {
        Ok(true) => Err(()),
        Ok(false) => Ok(route),
        Err(incident) => {
            if published {
                context.residents.commit_pending(action);
            }
            containment.terminal.holder_drop_panic = Some(incident);
            Err(())
        }
    }
}

#[cfg(feature = "beam")]
enum OwnerLocalDirectMessageAttempt {
    /// A readiness, Inbox admission, or trace admission gate declined before
    /// graph-copy work, so the existing staged owner-local path may try.
    Ineligible,
    /// Graph-copy preflight or commit declined without changing either owner.
    /// Let the ordinary selected-send fallback handle this source once.
    CopyDeclined,
    /// The direct Inbox publication accepted the message.
    Published(bool),
}

/// Preadmit the final Inbox operation, then publish one copied root directly
/// while the exact routes-disabled owner remains exclusively stopped.
#[cfg(feature = "beam")]
#[allow(
    clippy::too_many_arguments,
    reason = "the direct send lends the original disjoint owner and route inputs"
)]
fn try_commit_owner_local_direct_message(
    process: &mut dreamvm_process::Process,
    target: &mut dreamvm_gc::ProcessTermScope<'_>,
    source: &dreamvm_gc::ProcessTermScope<'_>,
    lease: &dreamvm_term::SchedulerTermLease,
    message: dreamvm_term::ExecutionWord,
    priority: bool,
    placeholder: dreamvm_term::ExecutionWord,
    front_publication_ready: bool,
    sender: &DreamPid,
    vm: Option<&dreamvm_bif_erlang::VmRegistries>,
    published: &mut bool,
) -> OwnerLocalDirectMessageAttempt {
    if !front_publication_ready
        || process.has_selected_receive_trace_holder()
        || process.has_pending_signals()
        || process.flags.is_fiber
        || process.trap_wants_mailbox
        || !matches!(
            process.status,
            ProcessStatus::Waiting | ProcessStatus::Runnable
        )
    {
        return OwnerLocalDirectMessageAttempt::Ineligible;
    }
    let mut prepared = match process
        .inbox
        .prepare_owner_local_direct_message(placeholder, priority)
    {
        Ok(prepared) => prepared,
        Err(_) => return OwnerLocalDirectMessageAttempt::Ineligible,
    };
    let bookmark = prepared.selected_message_bookmark();
    let routes = match prepare_selected_receive_trace_routes(vm, process) {
        Ok(routes) => routes,
        Err(()) => return OwnerLocalDirectMessageAttempt::Ineligible,
    };
    let receive_trace = if routes.is_empty() {
        None
    } else {
        Some(dreamvm_process::SelectedPendingReceiveTrace {
            bookmark,
            from: dreamvm_resources::SelectedMessageFrom::Process(sender.clone()),
            routes,
            message_source: None,
            batch_prepared: false,
        })
    };
    let completes_without_trace = receive_trace.is_none();
    match target.with_prepared_resident_graph_copy(source, lease, &[message], |copy| {
        let copy = copy?;
        let Ok(built) = copy.commit() else {
            return None;
        };
        // The copied root is committed and the send is now accepted. If
        // an invariant fails in the sealed publication tail, contain it
        // without retrying the sender's accepted effect.
        *published = true;
        if prepared.install(built).is_err() {
            unreachable!("one prequalified graph copy fills its direct Inbox root");
        }
        // All fallible reservation, trace, and copy work has completed.
        // The following publication tail allocates no new storage.
        process.inbox.publish_owner_local_direct_message(prepared);
        if let Some(receive_trace) = receive_trace {
            process.install_selected_receive_trace_holder(receive_trace);
        }
        process.status = ProcessStatus::Runnable;
        Some(completes_without_trace)
    }) {
        Ok(Some(completed)) => OwnerLocalDirectMessageAttempt::Published(completed),
        Ok(None) | Err(_) => OwnerLocalDirectMessageAttempt::CopyDeclined,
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
    let outcome = (|| match evaluation.service(process, heap, lease, atoms, kind, &dump)? {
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
            let association = if outcome.emit {
                Some(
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
                        .ok_or((Failure::Semantic, work))?,
                )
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
fn advance_selected_receive_trace_filters(
    process: &mut dreamvm_process::Process,
    heap: &mut dreamvm_gc::ProcessTermScope<'_>,
    lease: &SchedulerTermLease,
    atoms: &AtomTable,
    context: &crate::selected_tracer_event::SelectedTracerEventContext,
    filters: &mut PendingSelectedReceiveTraceFilters,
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
            let silent = context
                .registries()
                .trace
                .read()
                .unwrap()
                .get(route.session_id)
                .and_then(|session| session.selected_tracees.get(&process.pid))
                .map_or(route.flags, |(flags, _, _)| *flags)
                & dreamvm_trace::flags::TRACE_SILENT
                != 0;
            if outcome.emit && !silent {
                filters.timestamps[filters.next_route] =
                    Some(dreamvm_trace::message::snapshot_timestamp(
                        dreamvm_trace::flags::ts_type(route.flags),
                    ));
            }
            filters
                .results
                .push(PendingSelectedReceiveTraceFilterResult {
                    emit: outcome.emit && !silent,
                    result,
                });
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

struct HostOpRouter {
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
    ) -> Result<(ExitReason, bool), dreamvm_error::ResumeFailure>,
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
        let (reason, retirement_incident) = install(class, values, plan)?;
        self.reason = Some(reason);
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
    ) -> Result<(ExitReason, bool), dreamvm_error::ResumeFailure>,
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
    task: &'scope mut crate::Task<crate::LatencyPolicy>,

    heap_scope: dreamvm_gc::ProcessTermScope<'scope>,
    resident: ActiveBeamKernelResidentScope<'scope>,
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
impl<'scope> ActiveBeamKernelScope<'scope> {
    pub(crate) fn into_parts(
        self,
    ) -> (
        &'scope mut crate::Task<crate::LatencyPolicy>,
        dreamvm_gc::ProcessTermScope<'scope>,
        ActiveBeamKernelResidentScope<'scope>,
    ) {
        let Self {
            task,
            heap_scope,
            resident,
        } = self;
        (task, heap_scope, resident)
    }
}

/// Borrow the original wiring while retaining its exact directory snapshot.
#[derive(Clone)]
struct HostOpSenderCapture<'scope> {
    tx: &'scope std::sync::mpsc::Sender<HostOp>,
    notify: &'scope Arc<tokio::sync::Notify>,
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
    query_sender: &'scope std::sync::mpsc::Sender<SubstrateQuery>,

    query_wake: &'scope Arc<tokio::sync::Notify>,
    context: ResidentCallbackContext<'scope, 'scope>,
    store_roots: BeamResidentStoreRootAuthority<'scope>,
    services: &'scope ProcessServices,
    hosts: &'scope mut HostAttachmentStore,
    fibers: &'scope mut NativeFiberRegistry,

    vm_registries: Option<&'scope dreamvm_bif_erlang::VmRegistries>,

    persistent_term_table: Option<&'scope dreamvm_persistent_term::PersistentTermTable>,
    terminal: &'scope mut Option<PreparedBeamTerminal>,
    port_birth_trace_head: Option<&'scope mut Option<PendingSelectedHostRelationship>>,
    arrival_retirement: Option<&'scope mut Option<StagedEntry>>,
}

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamKernelResidentScope<'scope> {
    pub(crate) fn schedule_resident_address(&self) -> crate::resident_store::ResidentAddress {
        match &self.context.residents {
            ResidentAccess::Current(resident) => resident.address(),
            ResidentAccess::Unleased(_) => unreachable!("a slot continuation owns its exact lease"),
        }
    }

    pub(crate) fn schedule_directory_generation(&self) -> dreamvm_process::DirectoryGeneration {
        match &self.context.residents {
            ResidentAccess::Current(resident) => resident.directory_generation(),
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

    pub(crate) fn process(&self) -> &dreamvm_process::Process {
        self.context
            .residents
            .current_process()
            .expect("an active BEAM scope owns its current process")
    }

    pub(crate) fn process_mut(&mut self) -> &mut dreamvm_process::Process {
        match &mut self.context.residents {
            ResidentAccess::Current(resident) => resident.process_mut(),
            ResidentAccess::Unleased(_) => {
                unreachable!("an active BEAM scope cannot be unleased")
            }
        }
    }

    /// Observe the current resident's accepted FIFO prefix even before its
    /// posted notice transfers the arrival owner claim to this scheduler.
    pub(crate) fn has_current_staged_arrival(&self) -> bool {
        self.process().has_staged_arrival()
            || self
                .context
                .state
                .pid_directory_handle()
                .resolve_route(&self.process().pid)
                .ok()
                .and_then(|route| route.has_staged_arrival().ok())
                .unwrap_or(false)
    }

    fn has_current_resident_action(&self) -> bool {
        match &self.context.residents {
            ResidentAccess::Current(resident) => resident.has_current_pending_action(),
            ResidentAccess::Unleased(_) => false,
        }
    }

    /// Whether this active resident is retained by the Service retry lane.
    pub(crate) fn has_pending_resident_service(&self) -> bool {
        match &self.context.residents {
            ResidentAccess::Current(resident) => resident.has_pending_service(),
            ResidentAccess::Unleased(_) => {
                unreachable!("an active BEAM scope cannot be unleased")
            }
        }
    }

    /// Current allocation retry attempt for this Task's semantic Service.
    pub(crate) fn lexical_semantic_service_attempt(&self) -> Option<u8> {
        match &self.context.residents {
            ResidentAccess::Current(resident) => resident.lexical_semantic_service_attempt(),
            ResidentAccess::Unleased(_) => {
                unreachable!("an active BEAM scope cannot be unleased")
            }
        }
    }

    /// Retire the semantic Service cutoff after the instruction settles.
    pub(crate) fn complete_lexical_semantic_service(&mut self) -> bool {
        match &mut self.context.residents {
            ResidentAccess::Current(resident) => resident.complete_lexical_semantic_service(),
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
        let defaults = self.context.state.pending_work_defaults().get();
        let default = match kind {
            dreamvm_process::PendingWorkKind::PendingMessages => defaults.pending_messages(),
            dreamvm_process::PendingWorkKind::PendingSignals => defaults.pending_signals(),
        };
        let limits = self
            .context
            .state
            .pending_work_defaults()
            .effective(self.process().pending_work_limits());
        match kind {
            dreamvm_process::PendingWorkKind::PendingMessages => limits.pending_messages(),
            dreamvm_process::PendingWorkKind::PendingSignals => limits.pending_signals(),
        }
        .or(default)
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
    pub(crate) fn with_resident_ops<R>(
        &mut self,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        run: impl for<'call> FnOnce(&mut ResidentOps<'call>) -> R,
    ) -> R {
        let pid = self.process().pid.clone();
        let key = LocalPidKey::validated(self.context.state.identity_domain(), &pid)
            .expect("an active BEAM resident retains exact local identity");
        let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
        ResidentOps::with_callbacks_with_current_heap(
            &mut self.context,
            &ResidentCallbackContext::CALLBACKS,
            CurrentResident::new(&pid, &key),
            &term_context,
            run,
        )
    }

    /// Fill the exact lexical holder tail through the same nonmoving projection.
    pub(crate) fn fulfill_running_lexical_semantic_root(
        &self,
        task: &mut crate::Task<crate::LatencyPolicy>,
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
        task: &mut crate::Task<crate::LatencyPolicy>,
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
        task: &mut crate::Task<crate::LatencyPolicy>,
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
            migration_home: _,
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

    fn drain_current_selected_staging(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> ActiveSelectedStagingDrain {
        match self.service_current_selected_receive_trace(heap_scope) {
            Ok(true) => {}
            Ok(false) => {
                return ActiveSelectedStagingDrain::Parked {
                    preclose_panic: None,
                };
            }
            Err(incident) => {
                crate::host_attachment::retire_panic_contained(incident);
                return ActiveSelectedStagingDrain::Fatal(contain_failed_resident_staged_front(
                    Vec::new(),
                    None,
                ));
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
            migration_home: _,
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
                dreamvm_process::ResidentStagedFrontPreparation::Retry(front) => {
                    let owner = front.restore_and_take_owner_claim();
                    resident.process_mut().restore_arrival_owner_claim(owner);
                    return ActiveSelectedStagingDrain::Parked { preclose_panic };
                }
                dreamvm_process::ResidentStagedFrontPreparation::Fatal(front) => {
                    let retired = front.seal_admission_and_retire();
                    let mut containment = contain_failed_resident_staged_front(retired, None);
                    containment.preclose_panic = preclose_panic;
                    if resident.has_current_pending_action() {
                        resident.complete_current_pending_action();
                    }
                    return ActiveSelectedStagingDrain::Fatal(containment);
                }
            };
            let publication = transaction.take_publication();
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
                context.state.atom_table(),
                inventory,
            ) {
                Ok(installed) => {
                    let (postcommit, obsolete_failure) = installed.into_postcommit_parts();
                    let receive_trace = selected_receive_trace_after_install(&postcommit, routes);
                    let incident = resident
                        .process_mut()
                        .prepare_scheduler_resident_inbox_postcommit(postcommit)
                        .publish();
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
                            let mut containment =
                                contain_failed_resident_staged_front(retired, system_task_failure);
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
        task: &mut crate::Task<crate::LatencyPolicy>,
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
    fn try_running_same_owner_alias_copy(
        &mut self,
        containment: &mut PreparedRunningProcessBifContainment,
        source: &mut dreamvm_gc::ProcessTermScope<'_>,
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        alias: &DreamRef,
        priority: bool,
        message: dreamvm_term::ExecutionWord,
    ) -> Result<dreamvm_process::PreparedResidentDeliveryRoute, ()> {
        let Some((target_pid, action)) = route.prepare_owner_local_message_copy(&mut self.context)
        else {
            return Ok(route);
        };
        if target_pid == self.process().pid {
            return Ok(route);
        }
        let lease = self.context.state.term_domain_lease();
        let sender = self.process().pid.clone();
        let mut published = false;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let result = self.context.residents.with_stopped_send_peer_terms(
                &target_pid,
                action,
                |peer, mut target, ready| {
                    if !ready {
                        return (false, false);
                    }
                    let accepted = peer
                        .with_empty_owner_local_arrival_frontier(|peer| {
                            let prepared = peer
                                .inbox
                                .prepare_owner_local_alias_signal(
                                    alias.clone(),
                                    dreamvm_resources::SelectedMessageFrom::Process(sender.clone()),
                                    priority,
                                )
                                .ok()?;
                            target
                                .with_prepared_resident_graph_copy(
                                    source,
                                    lease,
                                    &[message],
                                    |copy| {
                                        let copy = copy?;
                                        let built = copy.commit().ok()?;
                                        published = true;
                                        if prepared.publish(built).is_err() {
                                            unreachable!(
                                                "one qualified alias copy fills its original signal"
                                            );
                                        }
                                        Some(true)
                                    },
                                )
                                .ok()
                                .flatten()
                        })
                        .unwrap_or(false);
                    // The same Action still owns alias conversion and its wake.
                    (accepted, false)
                },
            );
            if published {
                self.context.residents.commit_pending(action);
            }
            drop(result);
        }));
        match outcome {
            Ok(()) if published => Err(()),
            Ok(()) => Ok(route),
            Err(incident) => {
                if published {
                    self.context.residents.commit_pending(action);
                }
                containment.terminal.holder_drop_panic = Some(incident);
                Err(())
            }
        }
    }

    fn advance_running_send_filter(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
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
        let outcome = advance_selected_send_trace_filter(
            trace,
            resident.process_mut(),
            heap,
            lease,
            state.atom_table(),
            &bifs,
            vm,
            process_dump,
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
        let work = match &outcome {
            Ok((_, work, _)) | Err((_, work)) => *work,
        };
        let spent = u64::try_from(work).unwrap_or(u64::MAX);
        resident.process_mut().reductions = resident.process().reductions.saturating_add(spent);
        vm.runtime_metrics.add_reductions(spent);
        task.interp
            .charge_reductions(u32::try_from(work).unwrap_or(u32::MAX));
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
        task: &mut crate::Task<crate::LatencyPolicy>,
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
            migration_home: _,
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
        task: &mut crate::Task<crate::LatencyPolicy>,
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
        task: &mut crate::Task<crate::LatencyPolicy>,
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
        prepared.cleanup.active_completion = Some(completion);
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
                if !resident.select_ready_startup_terminal() {
                    return Err(ResidentTerminalPrepareError::StartupOwnedReasonRequired);
                }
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

/// Scheduler disposition of one completed selected yielding slice.
#[cfg(feature = "beam")]
// Preserve the completed or refused move-only terminal inline without
// allocating after effects or during exact-owner restoration.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningYieldingSlice {
    Yielded,
    TrapInstalled,
    Complete {
        dist_spawn: Option<dreamvm_process::SelectedDistSpawnTicketOutcome>,
    },
}

#[cfg(feature = "beam")]
struct RunningMailboxResumeDestination<'resume, 'scope> {
    resident: &'resume mut ActiveBeamKernelResidentScope<'scope>,
    task: &'resume mut crate::Task<crate::LatencyPolicy>,
    heap_scope: &'resume mut dreamvm_gc::ProcessTermScope<'scope>,
    generation: core::num::NonZeroU64,
}

#[cfg(feature = "beam")]
impl dreamvm_error::MailboxResumeDestination for RunningMailboxResumeDestination<'_, '_> {
    fn tuple_arity(
        &mut self,
        path: dreamvm_error::MailboxMessagePath,
    ) -> Result<Option<usize>, dreamvm_error::ResumeFailure> {
        let terms = dreamvm_process::ProcessTermContext::new(self.heap_scope);
        match terms.with_selected_mailbox_await_message(
            self.resident.process(),
            self.generation,
            |message| selected_mailbox_tuple_arity_at(message, path.as_slice()),
        ) {
            Ok(Ok(arity)) => Ok(arity),
            Ok(Err(_)) => Err(dreamvm_error::ResumeFailure::new(
                dreamvm_error::ResumeFailureKind::Build,
                false,
            )),
            Err(_) => Err(dreamvm_error::ResumeFailure::new(
                dreamvm_error::ResumeFailureKind::DestinationUnavailable,
                false,
            )),
        }
    }

    fn atom_identity(
        &mut self,
        path: dreamvm_error::MailboxMessagePath,
    ) -> Result<Option<erly_symbols::Atom>, dreamvm_error::ResumeFailure> {
        let terms = dreamvm_process::ProcessTermContext::new(self.heap_scope);
        match terms.with_selected_mailbox_await_message(
            self.resident.process(),
            self.generation,
            |message| selected_mailbox_atom_at(message, path.as_slice()),
        ) {
            Ok(Ok(atom)) => Ok(atom),
            Ok(Err(_)) => Err(dreamvm_error::ResumeFailure::new(
                dreamvm_error::ResumeFailureKind::Build,
                false,
            )),
            Err(_) => Err(dreamvm_error::ResumeFailure::new(
                dreamvm_error::ResumeFailureKind::DestinationUnavailable,
                false,
            )),
        }
    }

    fn install_mailbox_return(
        &mut self,
        request: dreamvm_error::MailboxResumeRequest,
    ) -> Result<(), dreamvm_error::MailboxResumeRejection> {
        self.resident.install_selected_mailbox_await_return(
            self.task,
            self.heap_scope,
            self.generation,
            request,
        )
    }
}

#[cfg(feature = "beam")]
struct TraceAdmissionReadyRecipe;
#[cfg(feature = "beam")]
impl dreamvm_error::ResumeRecipe for TraceAdmissionReadyRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        context.resume_trace_admission()
    }
}

#[cfg(feature = "beam")]
struct RunningYieldingResumeDestination<'resume, 'scope> {
    resident: &'resume mut ActiveBeamKernelResidentScope<'scope>,
    task: &'resume mut crate::Task<crate::LatencyPolicy>,
    heap_scope: &'resume mut dreamvm_gc::ProcessTermScope<'scope>,
    environment: &'resume crate::Environment,
}

#[cfg(feature = "beam")]
enum RunningYieldingSemanticPairAccess<'loan, 'owner, 'scope> {
    ExactHash(&'loan mut dreamvm_gc::ProcessTermScope<'scope>),
    Comparison(&'loan mut dreamvm_term::RegionSetSemanticPairLoan<'owner>),
}

#[cfg(feature = "beam")]
enum RunningYieldingSemanticPairRootFailure {
    Allocation,
    Other,
}

#[cfg(feature = "beam")]
impl RunningYieldingSemanticPairAccess<'_, '_, '_> {
    fn advance(
        &mut self,
        task: &mut crate::Task<crate::LatencyPolicy>,
        resident: &mut ActiveBeamKernelResidentScope<'_>,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        purpose: dreamvm_error::YieldingSemanticPurpose,
        work_budget: usize,
    ) -> Result<
        (
            dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
            Option<usize>,
        ),
        dreamvm_error::YieldingResumeFailure,
    > {
        match self {
            Self::ExactHash(scope) => {
                let terms = dreamvm_process::ProcessTermContext::new(scope);
                let lease = resident.context.state.term_domain_lease();
                task.interp
                    .start_or_resume_resident_yielding_semantic_pair(
                        &terms,
                        lease,
                        left,
                        right,
                        purpose,
                        work_budget,
                    )
                    .map(|progress| (progress, None))
            }
            Self::Comparison(loan) => {
                let lease = resident.context.state.term_domain_lease();
                task.interp
                    .start_or_resume_resident_yielding_semantic_pair_with_root_bank_loan(
                        loan,
                        lease,
                        left,
                        right,
                        purpose,
                        work_budget,
                        |_| true,
                    )
                    .map(|step| (step.progress, Some(step.reductions)))
            }
        }
    }

    fn fulfill(
        &mut self,
        lease: &dreamvm_term::SchedulerTermLease,
        source: dreamvm_interp::ProcessWord,
        generation: u64,
        source_role: usize,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
        target: &mut dreamvm_interp::ProcessWord,
    ) -> Result<(), RunningYieldingSemanticPairRootFailure> {
        match self {
            Self::ExactHash(scope) => match (**scope)
                .fulfill_nonmoving_map_update_resident_semantic_root(
                    lease,
                    source,
                    generation,
                    source_role,
                    need,
                    target,
                ) {
                Ok(()) => Ok(()),
                Err(dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Resolve(
                    dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation,
                )) => Err(RunningYieldingSemanticPairRootFailure::Allocation),
                Err(_) => Err(RunningYieldingSemanticPairRootFailure::Other),
            },
            Self::Comparison(loan) => {
                match loan.fulfill(lease, source, generation, source_role, need, target) {
                    Ok(()) => Ok(()),
                    Err(dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Err(RunningYieldingSemanticPairRootFailure::Allocation)
                    }
                    Err(_) => Err(RunningYieldingSemanticPairRootFailure::Other),
                }
            }
        }
    }
}

#[cfg(feature = "beam")]
#[allow(
    clippy::type_complexity,
    reason = "an optional exact tracer endpoint distinguishes process and port absence without a new carrier"
)]
fn selected_trace4_endpoint(
    destination: dreamvm_trace::registry::SelectedTraceDestination,
) -> Result<Option<(Option<DreamPid>, Option<dreamvm_term::Port>)>, ()> {
    use dreamvm_trace::registry::SelectedTraceDestination;
    match destination {
        SelectedTraceDestination::Process(pid) => Ok(Some((Some(pid), None))),
        SelectedTraceDestination::Port(port) => Ok(Some((None, Some(port)))),
        SelectedTraceDestination::Module { module, state } => {
            if module.as_str() != "erl_tracer" {
                return Err(());
            }
            let endpoint = state.trace_state_endpoint().map_err(|_| ())?;
            Ok((endpoint.0.is_some() || endpoint.1.is_some()).then_some(endpoint))
        }
    }
}

/// Resolve only OTP's built-in `erl_tracer` callback. Its enabled/3 discards
/// a dead, foreign, non-endpoint, or self tracer before trace/5 constructs an
/// event. PID liveness is checked by the existing destination route admission;
/// Port liveness is checked here against the exact local table.
#[cfg(feature = "beam")]
fn selected_builtin_port_lifecycle_destination(
    destination: &dreamvm_trace::registry::SelectedTraceDestination,
    tracee: Option<&DreamPid>,
    table: Option<&dreamvm_port::PortTable>,
) -> Result<Option<dreamvm_trace::registry::SelectedTraceDestination>, ()> {
    use dreamvm_trace::registry::SelectedTraceDestination as Destination;
    let resolved = match destination {
        Destination::Process(pid) => Some(Destination::Process(pid.clone())),
        Destination::Port(port) => Some(Destination::Port(port.clone())),
        Destination::Module { module, state } if module.as_str() == "erl_tracer" => {
            let (pid, port) = state.trace_state_endpoint().map_err(|_| ())?;
            match (pid, port) {
                (Some(pid), None) if tracee.is_none_or(|tracee| pid != *tracee) => {
                    Some(Destination::Process(pid))
                }
                (None, Some(port)) => Some(Destination::Port(port)),
                (Some(_), None) | (None, None) => None,
                (Some(_), Some(_)) => return Err(()),
            }
        }
        Destination::Module { .. } => return Err(()),
    };
    if let Some(Destination::Port(port)) = &resolved
        && table
            .ok_or(())?
            .selected_port_home(port)
            .map_err(|_| ())?
            .is_none()
    {
        return Ok(None);
    }
    Ok(resolved)
}

#[cfg(feature = "beam")]
fn selected_builtin_tracer_destination(
    destination: &dreamvm_trace::registry::SelectedTraceDestination,
    tracee: Option<&DreamPid>,
    port_table: Option<&dreamvm_port::PortTable>,
) -> Result<Option<dreamvm_trace::registry::SelectedTraceDestination>, ()> {
    use dreamvm_trace::registry::SelectedTraceDestination as Destination;

    match destination {
        Destination::Process(pid) => Ok(Some(Destination::Process(pid.clone()))),
        Destination::Port(port) => match port_table {
            Some(table) => Ok(table
                .selected_port_home(port)
                .ok()
                .flatten()
                .map(|_| Destination::Port(port.clone()))),
            None => Err(()),
        },
        Destination::Module { module, state } => {
            if module.as_str() != "erl_tracer" {
                return Err(());
            }
            let (pid, port) = state.trace_state_endpoint().map_err(|_| ())?;
            match (pid, port) {
                (Some(pid), None) if tracee.is_none_or(|tracee| pid != *tracee) => {
                    Ok(Some(Destination::Process(pid)))
                }
                (Some(_), None) | (None, None) => Ok(None),
                (None, Some(port)) => match port_table {
                    Some(table) => Ok(table
                        .selected_port_home(&port)
                        .ok()
                        .flatten()
                        .map(|_| Destination::Port(port))),
                    None => Err(()),
                },
                (Some(_), Some(_)) => Err(()),
            }
        }
    }
}

#[cfg(feature = "beam")]
#[allow(
    clippy::result_large_err,
    reason = "route refusal preserves the original encoded trace event for source retry"
)]
fn prepare_routed_port_trace(
    table: &dreamvm_port::PortTable,
    router: Option<&HostOpRouter>,
    event: crate::task::PendingSelectedPortTrace,
) -> Result<crate::task::PendingRoutedPortTrace, crate::task::PendingSelectedPortTrace> {
    let Some(home) = table.selected_port_home(&event.port).ok().flatten() else {
        return Err(event);
    };
    let Some(sender) = router.and_then(|router| router.senders.get(home)).cloned() else {
        return Err(event);
    };
    let (completion, receiver) = std::sync::mpsc::channel();
    let crate::task::PendingSelectedPortTrace {
        port,
        parts,
        first,
        second,
        third,
        encoding,
        flatten,
        ready,
    } = event;
    assert!(
        encoding.is_none() && flatten.is_none(),
        "one complete original encoded trace"
    );
    Ok(crate::task::PendingRoutedPortTrace {
        sender,
        frame: Some(
            dreamvm_node_substrate::selected_port_trace::SelectedPortTraceFrame {
                port,
                domain: table.identity_domain().clone(),
                payload: ready,
                encoded: [first, second, third],
                parts: Some(parts),
                completion: Some(completion),
            },
        ),
        completion: receiver,
        disposition: None,
    })
}

#[cfg(feature = "beam")]
fn prepare_single_selected_trace_port(
    table: &mut dreamvm_port::PortTable,
    port: &dreamvm_term::Port,
    bytes: Vec<u8>,
) -> Result<
    dreamvm_port::PreparedSelectedTracePortBatch,
    (dreamvm_port::SelectedTracePortBatchError, Vec<u8>),
> {
    let mut payloads = Vec::new();
    if payloads.try_reserve_exact(1).is_err() {
        return Err((dreamvm_port::SelectedTracePortBatchError::Storage, bytes));
    }
    payloads.push((port.clone(), bytes));
    table
        .prepare_selected_trace_port_batch(payloads)
        .map_err(|(error, mut payloads)| {
            let (_, bytes) = payloads
                .pop()
                .expect("one refused trace port retains its ETF source");
            (error, bytes)
        })
}

#[cfg(feature = "beam")]
fn selected_trace4_associations_match(
    left: &dreamvm_trace::registry::SelectedTraceeAssociation,
    right: &dreamvm_trace::registry::SelectedTraceeAssociation,
) -> Result<bool, ()> {
    use dreamvm_trace::registry::SelectedTraceeAssociation;

    if let (SelectedTraceeAssociation::Session(a), SelectedTraceeAssociation::Session(b)) =
        (left, right)
        && std::sync::Weak::ptr_eq(a, b)
    {
        return Ok(true);
    }
    match (left.destination(), right.destination()) {
        // Direct PID/Port tracers and explicit {erl_tracer, State} endpoints
        // are the same OTP tracer identity. A non-endpoint old State is
        // disabled by erl_tracer:enabled(trace_status, ...) regardless of its
        // structural equality with the new State, so it cannot cause an
        // already_traced rejection.
        (Some(left), Some(right)) => {
            let old = selected_trace4_endpoint(left)?;
            let new = selected_trace4_endpoint(right)?;
            Ok(old.is_some() && old == new)
        }
        (None, None) => Ok(true),
        _ => Ok(false),
    }
}

#[cfg(feature = "beam")]
impl RunningYieldingResumeDestination<'_, '_> {
    fn build_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
    ) -> Result<dreamvm_gc::ProcessBuiltTerm, dreamvm_error::YieldingResumeFailure> {
        if plan.is_bounded_cons_build() {
            use dreamvm_gc::{
                ProcessRegionConsBuildAttempt as Attempt, ProcessRegionConsGrowthFailure as Failure,
            };
            let pins = self
                .task
                .interp
                .pin_resident_yielding_roots(self.heap_scope, local_roots)?;
            let atom_table = self.resident.context.state.atom_table();
            let lease = self.resident.context.state.term_domain_lease();
            let pending = match self
                .heap_scope
                .try_bounded_cons_build(lease, plan, pins, |atom: erly_symbols::Atom| {
                    atom_table.intern(atom.as_str())
                })
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?
            {
                Attempt::Appended(built) => return Ok(built),
                Attempt::NeedsGrowth(pending) => pending,
            };
            let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
            let slab_extent = self.task.interp.resident_yielding_root_storage_extent()?;
            let root_plan = RootCountPlan::running(
                self.resident.process(),
                &self.task.interp,
                x_extent,
                y_extent,
                self.task.parked_apply_task(),
            );
            // Some signal and deferred-build entries retain no roots. Their
            // physical extents still participate in immutable and mutable walks.
            let process = self.resident.process();
            let process_walk_extent = process
                .inbox
                .entry_count()
                .saturating_add(process.inbox.pending_signal_len())
                .saturating_add(
                    process
                        .rare_opt()
                        .map_or(0, |rare| rare.deferred_message_builders.len()),
                );
            // Charge the entire completed count pass before growth preparation
            // can refuse, including holders and physical holes outside X/Y.
            let count_work = x_extent
                .saturating_add(y_extent)
                .saturating_add(root_plan.capacity())
                .saturating_add(slab_extent)
                .saturating_add(process_walk_extent.saturating_mul(2));
            let count_reductions = u32::try_from(count_work.div_ceil(32)).unwrap_or(u32::MAX);
            self.task
                .interp
                .charge_resident_yielding_reductions(count_reductions);
            self.heap_scope
                .charge_bounded_cons_growth_attempt(lease, &pending, root_plan.capacity(), |work| {
                    let reductions = u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX);
                    self.task
                        .interp
                        .charge_resident_yielding_reductions(reductions);
                })
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
            // Inventory refusal can follow a partial slot enumeration. Charge
            // the entire exact traversal bound before lending mutable roots.
            let inventory_work = root_plan
                .capacity()
                .saturating_mul(2)
                .saturating_add(slab_extent)
                .saturating_add(process_walk_extent.saturating_mul(2));
            let inventory_reductions =
                u32::try_from(inventory_work.div_ceil(32)).unwrap_or(u32::MAX);
            self.task
                .interp
                .charge_resident_yielding_reductions(inventory_reductions);
            let authority = self
                .task
                .interp
                .current_dispatch_literal_semantic_authority();
            let outcome = match authority {
                Some(authority) => authority.consume(|capability| {
                    let capability = Some(capability);
                    self.resident.with_running_root_inventory(
                        self.task,
                        x_extent,
                        y_extent,
                        root_plan,
                        |term_lease, inventory| {
                            let mut zero_roots = None;
                            let outcome = self.heap_scope.grow_bounded_cons_build(
                                term_lease,
                                pending,
                                capability.as_ref(),
                                |admission| {
                                    let inventory = inventory.admit(admission)?;
                                    let (roots, zero, refresh) =
                                        inventory.into_process_region_collection_parts();
                                    zero_roots = Some(zero);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                        roots, refresh,
                                    ))
                                },
                            );
                            drop(zero_roots);
                            outcome
                        },
                    )
                }),
                None => {
                    let capability: Option<
                        dreamvm_term::ActivatedModuleLiteralSemanticCapability<'_>,
                    > = None;
                    self.resident.with_running_root_inventory(
                        self.task,
                        x_extent,
                        y_extent,
                        root_plan,
                        |term_lease, inventory| {
                            let mut zero_roots = None;
                            let outcome = self.heap_scope.grow_bounded_cons_build(
                                term_lease,
                                pending,
                                capability.as_ref(),
                                |admission| {
                                    let inventory = inventory.admit(admission)?;
                                    let (roots, zero, refresh) =
                                        inventory.into_process_region_collection_parts();
                                    zero_roots = Some(zero);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                        roots, refresh,
                                    ))
                                },
                            );
                            drop(zero_roots);
                            outcome
                        },
                    )
                }
            };
            return outcome
                .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?
                .map(|(built, _, retirement_incident)| {
                    report_running_resident_stateless_build_retirement(
                        retirement_incident,
                        "yielding-cons",
                    );
                    built
                })
                .map_err(|failure| match failure {
                    Failure::Inventory(_) => dreamvm_error::YieldingResumeFailure::RootInventory,
                    Failure::Allocation => dreamvm_error::YieldingResumeFailure::Allocation,
                    Failure::Build(_) => dreamvm_error::YieldingResumeFailure::Build,
                });
        }
        // Charge the selected holder walk before qualifying its local pins.
        // The same cohort may fit without admitting unrelated owner roots.
        self.task.interp.charge_resident_yielding_reductions(
            u32::try_from(local_roots.len().saturating_mul(2).div_ceil(32)).unwrap_or(u32::MAX),
        );
        let pins = match self
            .task
            .interp
            .pin_resident_yielding_roots(self.heap_scope, local_roots)
        {
            Ok(pins) => pins,
            Err(failure) => {
                if let Some(incident) = retire_selected_send_values(plan) {
                    crate::host_attachment::retire_panic_contained(incident);
                    report_running_resident_stateless_build_retirement(
                        true,
                        "yielding tail pin refusal",
                    );
                }
                return Err(failure);
            }
        };
        let lease = self.resident.context.state.term_domain_lease();
        let precharge = self
            .heap_scope
            .charge_bounded_term_tail_attempt(lease, pins.len(), &plan, |work| {
                self.task.interp.charge_resident_yielding_reductions(
                    u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX),
                );
            })
            .and_then(|bounded| {
                if bounded {
                    Ok(true)
                } else {
                    self.heap_scope
                        .charge_term_build_attempt(lease, pins.len(), &plan, |work| {
                            self.task.interp.charge_resident_yielding_reductions(
                                u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX),
                            );
                        })
                        .map(|()| false)
                }
            });
        let bounded_precharge = match precharge {
            Ok(bounded) => bounded,
            Err(_) => {
                if let Some(incident) = retire_selected_send_values(plan) {
                    crate::host_attachment::retire_panic_contained(incident);
                    report_running_resident_stateless_build_retirement(
                        true,
                        "yielding tail precharge refusal",
                    );
                }
                return Err(dreamvm_error::YieldingResumeFailure::Build);
            }
        };
        let atom_table = self.resident.context.state.atom_table();
        let pending = match self
            .heap_scope
            .try_term_tail_build(lease, plan, pins, |atom: erly_symbols::Atom| {
                atom_table.intern(atom.as_str())
            })
            .map_err(|failure| {
                if let Some(incident) = retire_selected_send_values(failure) {
                    crate::host_attachment::retire_panic_contained(incident);
                    report_running_resident_stateless_build_retirement(
                        true,
                        "yielding tail refusal",
                    );
                }
                dreamvm_error::YieldingResumeFailure::Build
            })? {
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(built) => return Ok(built),
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::NeedsInventory(pending) => pending,
        };
        self.build_pending_yielding_tail(pending, bounded_precharge)
    }

    fn build_pending_yielding_tail(
        &mut self,
        pending: dreamvm_gc::PreparedProcessRegionTermTailBuild,
        bounded_precharge: bool,
    ) -> Result<dreamvm_gc::ProcessBuiltTerm, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
        let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.resident.process(),
            &self.task.interp,
            x_extent,
            y_extent,
            self.task.parked_apply_task(),
        );
        if bounded_precharge
            && self
                .heap_scope
                .charge_pending_term_tail_build_attempt(
                    self.resident.context.state.term_domain_lease(),
                    root_plan.capacity(),
                    &pending,
                    |work| {
                        self.task.interp.charge_resident_yielding_reductions(
                            u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX),
                        );
                    },
                )
                .is_err()
        {
            if let Some(incident) = retire_selected_send_values(pending) {
                crate::host_attachment::retire_panic_contained(incident);
                report_running_resident_stateless_build_retirement(
                    true,
                    "yielding tail moving precharge refusal",
                );
            }
            return Err(dreamvm_error::YieldingResumeFailure::Build);
        }
        let slab_extent = match self.task.interp.resident_yielding_root_storage_extent() {
            Ok(extent) => extent,
            Err(failure) => {
                if let Some(incident) = retire_selected_send_values(pending) {
                    crate::host_attachment::retire_panic_contained(incident);
                    report_running_resident_stateless_build_retirement(
                        true,
                        "yielding tail holder refusal",
                    );
                }
                return Err(failure);
            }
        };
        let process = self.resident.process();
        let process_walk_extent = process
            .inbox
            .entry_count()
            .saturating_add(process.inbox.pending_signal_len())
            .saturating_add(
                process
                    .rare_opt()
                    .map_or(0, |rare| rare.deferred_message_builders.len()),
            );
        let inventory_work = x_extent
            .saturating_add(y_extent)
            .saturating_add(root_plan.capacity())
            .saturating_add(slab_extent)
            .saturating_add(process_walk_extent.saturating_mul(2));
        self.task.interp.charge_resident_yielding_reductions(
            u32::try_from(inventory_work.saturating_mul(2).div_ceil(32)).unwrap_or(u32::MAX),
        );
        let mut pending = Some(pending);
        let outcome = self.resident.with_running_root_inventory(
            self.task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, inventory| {
                let mut retained_zero_roots = None;
                let prepared = self.heap_scope.prepare_term_tail_build_with_inventory(
                    term_lease,
                    pending
                        .take()
                        .expect("one yielding tail miss retains its receipt"),
                    |admission| {
                        let inventory = inventory.admit(admission)?;
                        let (roots, zero_roots) = inventory.into_process_region_install_parts();
                        retained_zero_roots = Some(zero_roots);
                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                    },
                );
                let prepared = match prepared {
                    Ok(prepared) => prepared,
                    Err(failure) => {
                        let inventory_refused = matches!(
                            &failure.1,
                            dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(
                                PreparationFailure::Inventory(_)
                            )
                        );
                        if let Some(incident) = retire_selected_send_values(failure) {
                            crate::host_attachment::retire_panic_contained(incident);
                            report_running_resident_stateless_build_retirement(
                                true,
                                "yielding tail inventory refusal",
                            );
                        }
                        return Err(if inventory_refused {
                            dreamvm_error::YieldingResumeFailure::RootInventory
                        } else {
                            dreamvm_error::YieldingResumeFailure::Build
                        });
                    }
                };
                let commit = prepared
                    .build()
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
                let (built, _objects, _words, retirement_incident) = commit.into_parts();
                drop(retained_zero_roots);
                report_running_resident_stateless_build_retirement(
                    retirement_incident,
                    "yielding tail inventory",
                );
                Ok(built)
            },
        );
        if let Some(pending) = pending
            && let Some(incident) = retire_selected_send_values(pending)
        {
            crate::host_attachment::retire_panic_contained(incident);
            report_running_resident_stateless_build_retirement(true, "yielding tail outer refusal");
        }
        outcome.map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?
    }

    fn build_plan_with_lexical_yielding_map_refresh(
        &mut self,
        plan: PreparedTermBuildPlan,
        snapshot: &dreamvm_interp::PreparedYieldingMapSnapshotStep,
    ) -> Result<dreamvm_gc::ProcessBuiltTerm, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;

        let lexical_authority = self
            .task
            .interp
            .current_dispatch_literal_semantic_authority()
            .ok_or(dreamvm_error::YieldingResumeFailure::Projection)?;
        let pins = match self
            .task
            .interp
            .pin_resident_yielding_map_snapshot_inputs(self.heap_scope, snapshot)
        {
            Ok(pins) => pins,
            Err(failure) => {
                if let Some(incident) = retire_selected_send_values(plan) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(failure);
            }
        };
        let lease = self.resident.context.state.term_domain_lease();
        let precharge = self
            .heap_scope
            .charge_bounded_term_tail_attempt(lease, pins.len(), &plan, |work| {
                self.task.interp.charge_resident_yielding_reductions(
                    u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX),
                );
            })
            .and_then(|bounded| {
                if bounded {
                    Ok(true)
                } else {
                    self.heap_scope
                        .charge_term_build_attempt(lease, pins.len(), &plan, |work| {
                            self.task.interp.charge_resident_yielding_reductions(
                                u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX),
                            );
                        })
                        .map(|()| false)
                }
            });
        let bounded_precharge = match precharge {
            Ok(bounded) => bounded,
            Err(_) => {
                if let Some(incident) = retire_selected_send_values(plan) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(dreamvm_error::YieldingResumeFailure::Build);
            }
        };
        let atom_table = self.resident.context.state.atom_table();
        let pending = match self
            .heap_scope
            .try_term_tail_build(lease, plan, pins, |atom: erly_symbols::Atom| {
                atom_table.intern(atom.as_str())
            })
            .map_err(|failure| {
                if let Some(incident) = retire_selected_send_values(failure) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                dreamvm_error::YieldingResumeFailure::Build
            })? {
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(built) => return Ok(built),
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::NeedsInventory(pending) => pending,
        };
        let mut pending = Some(pending);
        let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.resident.process(),
            &self.task.interp,
            x_extent,
            y_extent,
            self.task.parked_apply_task(),
        );
        if bounded_precharge
            && self
                .heap_scope
                .charge_pending_term_tail_build_attempt(
                    lease,
                    root_plan.capacity(),
                    pending.as_ref().expect("one tail miss retains its receipt"),
                    |work| {
                        self.task.interp.charge_resident_yielding_reductions(
                            u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX),
                        );
                    },
                )
                .is_err()
        {
            if let Some(incident) = retire_selected_send_values(
                pending
                    .take()
                    .expect("one refused tail charge retains its receipt"),
            ) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Err(dreamvm_error::YieldingResumeFailure::Build);
        }
        let process = self.resident.process();
        let process_walk_extent = process
            .inbox
            .entry_count()
            .saturating_add(process.inbox.pending_signal_len())
            .saturating_add(
                process
                    .rare_opt()
                    .map_or(0, |rare| rare.deferred_message_builders.len()),
            );
        let inventory_work = x_extent
            .saturating_add(y_extent)
            .saturating_add(root_plan.capacity())
            .saturating_add(
                self.task
                    .interp
                    .optional_resident_yielding_root_storage_extent(),
            )
            .saturating_add(process_walk_extent.saturating_mul(2));
        self.task.interp.charge_resident_yielding_reductions(
            u32::try_from(inventory_work.saturating_mul(2).div_ceil(32)).unwrap_or(u32::MAX),
        );
        let outcome = lexical_authority
            .consume(|capability| {
                self.resident.with_running_root_inventory(
                    self.task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let mut retained_zero_roots = None;
                        let mut post_rewrite = None;
                        let prepared = self.heap_scope.prepare_term_tail_build_with_inventory(
                            term_lease,
                            pending
                                .take()
                                .expect("one snapshot tail miss retains its receipt"),
                            |admission| {
                                let inventory = inventory.admit(admission)?;
                                let (roots, zero_roots, refresh) =
                                    inventory.into_process_region_collection_parts();
                                retained_zero_roots = Some(zero_roots);
                                post_rewrite = Some(refresh);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                            },
                        );
                        let prepared = match prepared {
                            Ok(prepared) => prepared,
                            Err(failure) => {
                                let inventory_refused =
                                    matches!(&failure.1,
                                    dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(
                                        PreparationFailure::Inventory(_)));
                                if let Some(incident) = retire_selected_send_values(failure) {
                                    crate::host_attachment::retire_panic_contained(incident);
                                }
                                return Err(if inventory_refused {
                                    dreamvm_error::YieldingResumeFailure::RootInventory
                                } else {
                                    dreamvm_error::YieldingResumeFailure::Build
                                });
                            }
                        };
                        let retained_zero_roots = retained_zero_roots
                            .ok_or(dreamvm_error::YieldingResumeFailure::RootInventory)?;
                        let post_rewrite = post_rewrite
                            .ok_or(dreamvm_error::YieldingResumeFailure::RootInventory)?;
                        let commit = prepared
                            .build_with_lexical_yielding_map_refresh(post_rewrite, &capability)
                            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
                        let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        Ok(built)
                    },
                )
            })
            .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory);
        if let Some(pending) = pending
            && let Some(incident) = retire_selected_send_values(pending)
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
        outcome?
    }

    fn install_exception_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
        metadata: dreamvm_error::ResidentExceptionInstallMetadata,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let built = self.build_plan(plan, local_roots)?;
        let owner_nil = self.heap_scope.nil();
        let mut installed = [owner_nil; dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY];
        let term_count = metadata.term_count();
        self.heap_scope
            .unpack_built_tuple_into_slice(built, &mut installed[..term_count])
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        let exception = metadata.finish_installed(installed, owner_nil);
        self.task.interp.install_resident_exception(exception);
        Ok(())
    }

    fn install_bif_exception(
        &mut self,
        reason: &'static str,
        reason_code: u8,
        cause: Option<&'static str>,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        let Some((bif, argument_roots)) = self.task.interp.resident_yielding_bif_origin() else {
            return Ok(false);
        };
        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(argument_roots.len())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        arguments.extend_from_slice(argument_roots);
        let entry = self
            .task
            .interp
            .bif_table
            .as_deref()
            .and_then(|table| table.entry_view(bif))
            .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        if usize::try_from(entry.arity).ok() != Some(arguments.len()) {
            return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
        }
        let error_info_module =
            dreamvm_interp::bif_format_module(entry.module).unwrap_or("erl_erts_errors");
        let module = erly_symbols::Atom::from_utf8(entry.module.as_bytes())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        let function = erly_symbols::Atom::from_utf8(entry.function.as_bytes())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        let arity = arguments.len();
        let plan = PreparedTermBuildPlan::build(arity, move |builder, roots| {
            let mut args = builder.nil()?;
            for ordinal in (0..arity).rev() {
                let argument = selected_existing_build_root(builder, roots, ordinal)?;
                args = builder.cons(argument, args)?;
            }
            let reason = builder.atom(erly_symbols::Atom::known(reason))?;
            let module = builder.atom(module)?;
            let function = builder.atom(function)?;
            let error_module = builder.atom(erly_symbols::Atom::known(error_info_module))?;
            let error_info = if let Some(cause) = cause {
                let cause = builder.atom(erly_symbols::Atom::known(cause))?;
                builder.ordered_atom_map(&[
                    (erly_symbols::Atom::known("cause"), cause),
                    (erly_symbols::Atom::known("module"), error_module),
                ])?
            } else {
                let key = builder.atom(erly_symbols::Atom::known("module"))?;
                builder.singleton_map(key, error_module)?
            };
            let roles = builder.tuple(&[reason, module, function, args, error_info])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_exception_plan(
            plan,
            &arguments,
            dreamvm_error::ResidentExceptionInstallMetadata::bif_error_with_synthetic_frame(
                reason_code,
            ),
        )?;
        Ok(true)
    }

    fn install_trace_session_badarg(&mut self) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.task.interp.publish_resident_yielding_guard_failure()? {
            return Ok(());
        }
        if self.install_bif_exception("badarg", 3, Some("session"))? {
            return Ok(());
        }
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
            let cause = builder.atom(erly_symbols::Atom::known("session"))?;
            let module = builder.atom(erly_symbols::Atom::known("erl_erts_errors"))?;
            let error_info = builder.ordered_atom_map(&[
                (erly_symbols::Atom::known("cause"), cause),
                (erly_symbols::Atom::known("module"), module),
            ])?;
            let roles = builder.tuple(&[reason, error_info])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_exception_plan(
            plan,
            &[],
            dreamvm_error::ResidentExceptionInstallMetadata::yielding_badopt(),
        )
    }
}

#[cfg(feature = "beam")]
fn drive_running_yielding_semantic_pair(
    task: &mut crate::Task<crate::LatencyPolicy>,
    resident: &mut ActiveBeamKernelResidentScope<'_>,
    access: &mut RunningYieldingSemanticPairAccess<'_, '_, '_>,
    left: dreamvm_error::YieldingRootId,
    right: dreamvm_error::YieldingRootId,
    purpose: dreamvm_error::YieldingSemanticPurpose,
    work_budget: u32,
) -> Result<dreamvm_error::YieldingSemanticStep, dreamvm_error::YieldingResumeFailure> {
    use dreamvm_term::PreparedMapUpdateCandidateSemanticProgress as Progress;

    let slice_limit = usize::try_from(work_budget.max(1)).unwrap_or(1).min(64);
    let mut cumulative_reductions = 0usize;
    let pending = |reductions: usize| {
        Ok(dreamvm_error::YieldingSemanticStep::Pending {
            reductions: u32::try_from(reductions).unwrap_or(u32::MAX).max(1),
        })
    };
    loop {
        let remaining = slice_limit.saturating_sub(cumulative_reductions);
        if remaining == 0 {
            return pending(cumulative_reductions);
        }
        let (progress, root_bank_reductions) =
            access.advance(task, resident, left, right, purpose, remaining)?;
        let work_receipt = |work_charged: usize| root_bank_reductions.unwrap_or(work_charged);
        let step_receipt = |work_charged: usize| work_receipt(work_charged).max(1);
        match progress {
            Progress::Pending { work_charged } => {
                return pending(cumulative_reductions.saturating_add(step_receipt(work_charged)));
            }
            Progress::NeedHashCapacity { work_charged, .. } => {
                if purpose != dreamvm_error::YieldingSemanticPurpose::ExactHash {
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                match task.interp.reserve_resident_yielding_semantic_pair(
                    dreamvm_interp::YieldingSemanticPairReservation::Hash,
                ) {
                    Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                        return pending(
                            cumulative_reductions.saturating_add(step_receipt(work_charged)),
                        );
                    }
                    Err(failure) => return Err(failure),
                }
            }
            Progress::ReadyHash { work_charged, hash } => {
                if purpose != dreamvm_error::YieldingSemanticPurpose::ExactHash {
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                task.interp.finish_resident_yielding_semantic_pair()?;
                return Ok(dreamvm_error::YieldingSemanticStep::Ready {
                    result: dreamvm_error::YieldingSemanticResult::Hash(hash),
                    reductions: u32::try_from(
                        cumulative_reductions.saturating_add(work_receipt(work_charged)),
                    )
                    .unwrap_or(u32::MAX),
                });
            }
            Progress::NeedPairCapacity { work_charged, .. } => {
                match task.interp.reserve_resident_yielding_semantic_pair(
                    dreamvm_interp::YieldingSemanticPairReservation::Pair,
                ) {
                    Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                        return pending(
                            cumulative_reductions.saturating_add(step_receipt(work_charged)),
                        );
                    }
                    Err(failure) => return Err(failure),
                }
            }
            Progress::NeedBindingCapacity { work_charged, .. } => {
                match task.interp.reserve_resident_yielding_semantic_pair(
                    dreamvm_interp::YieldingSemanticPairReservation::Binding,
                ) {
                    Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                        return pending(
                            cumulative_reductions.saturating_add(step_receipt(work_charged)),
                        );
                    }
                    Err(failure) => return Err(failure),
                }
            }
            Progress::NeedResidentIdentityCapacity { work_charged } => {
                match task.interp.reserve_resident_yielding_semantic_pair(
                    dreamvm_interp::YieldingSemanticPairReservation::ResidentIdentity,
                ) {
                    Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                        return pending(
                            cumulative_reductions.saturating_add(step_receipt(work_charged)),
                        );
                    }
                    Err(failure) => return Err(failure),
                }
            }
            Progress::NeedHybridScheduleCapacity { work_charged } => {
                match task.interp.reserve_resident_yielding_semantic_pair(
                    dreamvm_interp::YieldingSemanticPairReservation::Schedule,
                ) {
                    Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                        return pending(
                            cumulative_reductions.saturating_add(step_receipt(work_charged)),
                        );
                    }
                    Err(failure) => return Err(failure),
                }
            }
            Progress::NeedResidentSemanticRoot { work_charged, need } => {
                if root_bank_reductions.is_some() {
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                let mut admission = task
                    .interp
                    .prepare_resident_yielding_semantic_pair_root(need)?;
                let term_lease = resident.context.state.term_domain_lease();
                let fulfilled = task.interp.with_resident_yielding_semantic_pair_root_slots(
                    &mut admission,
                    |generation, source_role, need, source, target| {
                        access.fulfill(term_lease, source, generation, source_role, need, target)
                    },
                );
                match fulfilled {
                    Ok(Ok(())) => task
                        .interp
                        .finish_resident_yielding_semantic_pair_root(admission)?,
                    Ok(Err(RunningYieldingSemanticPairRootFailure::Allocation)) => {
                        task.interp
                            .cancel_resident_yielding_semantic_pair_root(admission)?;
                        return pending(
                            cumulative_reductions.saturating_add(step_receipt(work_charged)),
                        );
                    }
                    Ok(Err(_)) | Err(_) => {
                        task.interp
                            .cancel_resident_yielding_semantic_pair_root(admission)?;
                        return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                    }
                }
                cumulative_reductions =
                    cumulative_reductions.saturating_add(step_receipt(work_charged));
                if cumulative_reductions >= slice_limit {
                    return pending(cumulative_reductions);
                }
                continue;
            }
            Progress::NeedResidentSemanticRootPair {
                work_charged,
                needs,
            } => {
                if root_bank_reductions.is_some() {
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                let admission = task
                    .interp
                    .prepare_resident_yielding_semantic_pair_roots(needs)?;
                match admission {
                    dreamvm_interp::YieldingSemanticPairRootAdmissionOutcome::Single(
                        mut admission,
                    ) => {
                        let term_lease = resident.context.state.term_domain_lease();
                        let fulfilled =
                            task.interp.with_resident_yielding_semantic_pair_root_slots(
                                &mut admission,
                                |generation, source_role, need, source, target| {
                                    access.fulfill(
                                        term_lease,
                                        source,
                                        generation,
                                        source_role,
                                        need,
                                        target,
                                    )
                                },
                            );
                        match fulfilled {
                            Ok(Ok(())) => task
                                .interp
                                .finish_resident_yielding_semantic_pair_root(admission)?,
                            Ok(Err(RunningYieldingSemanticPairRootFailure::Allocation)) => {
                                task.interp
                                    .cancel_resident_yielding_semantic_pair_root(admission)?;
                                return pending(
                                    cumulative_reductions
                                        .saturating_add(step_receipt(work_charged)),
                                );
                            }
                            Ok(Err(_)) | Err(_) => {
                                task.interp
                                    .cancel_resident_yielding_semantic_pair_root(admission)?;
                                return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                            }
                        }
                        cumulative_reductions =
                            cumulative_reductions.saturating_add(step_receipt(work_charged));
                    }
                    dreamvm_interp::YieldingSemanticPairRootAdmissionOutcome::Pair(
                        mut admission,
                    ) => {
                        let term_lease = resident.context.state.term_domain_lease();
                        let mut attempted_resolutions = 0usize;
                        let fulfilled = task
                            .interp
                            .with_resident_yielding_semantic_pair_root_pair_slots(
                                &mut admission,
                                |generation, source_role, need, source, target| {
                                    attempted_resolutions = attempted_resolutions.saturating_add(1);
                                    access.fulfill(
                                        term_lease,
                                        source,
                                        generation,
                                        source_role,
                                        need,
                                        target,
                                    )
                                },
                            );
                        match fulfilled {
                            Ok(Ok(())) if attempted_resolutions == 2 => task
                                .interp
                                .finish_resident_yielding_semantic_pair_roots(admission)?,
                            Ok(Ok(())) => {
                                task.interp
                                    .cancel_resident_yielding_semantic_pair_roots(admission)?;
                                return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                            }
                            Ok(Err(RunningYieldingSemanticPairRootFailure::Allocation)) => {
                                task.interp
                                    .cancel_resident_yielding_semantic_pair_roots(admission)?;
                                let receipts = step_receipt(work_charged)
                                    .saturating_add(attempted_resolutions.saturating_sub(1));
                                return pending(cumulative_reductions.saturating_add(receipts));
                            }
                            Ok(Err(_)) | Err(_) => {
                                task.interp
                                    .cancel_resident_yielding_semantic_pair_roots(admission)?;
                                return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                            }
                        }
                        cumulative_reductions = cumulative_reductions
                            .saturating_add(step_receipt(work_charged))
                            .saturating_add(1);
                    }
                }
                if cumulative_reductions >= slice_limit {
                    return pending(cumulative_reductions);
                }
                continue;
            }
            Progress::RetireDuplicateResidentRoot {
                work_charged,
                duplicate_role,
                canonical_role,
            } => {
                task.interp
                    .retire_resident_yielding_semantic_pair_duplicate_root(
                        duplicate_role,
                        canonical_role,
                    )?;
                cumulative_reductions =
                    cumulative_reductions.saturating_add(step_receipt(work_charged));
                if cumulative_reductions >= slice_limit {
                    return pending(cumulative_reductions);
                }
                continue;
            }
            Progress::Ready {
                work_charged,
                equal,
            } => {
                if !matches!(
                    purpose,
                    dreamvm_error::YieldingSemanticPurpose::ExactEquality
                        | dreamvm_error::YieldingSemanticPurpose::EquivalentEquality
                ) {
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                task.interp.finish_resident_yielding_semantic_pair()?;
                return Ok(dreamvm_error::YieldingSemanticStep::Ready {
                    result: dreamvm_error::YieldingSemanticResult::Equality(equal),
                    reductions: u32::try_from(
                        cumulative_reductions.saturating_add(work_receipt(work_charged)),
                    )
                    .unwrap_or(u32::MAX),
                });
            }
            Progress::ReadyOrder {
                work_charged,
                order,
            } => {
                if !matches!(
                    purpose,
                    dreamvm_error::YieldingSemanticPurpose::ArithmeticOrder
                        | dreamvm_error::YieldingSemanticPurpose::TotalOrder
                ) {
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                task.interp.finish_resident_yielding_semantic_pair()?;
                return Ok(dreamvm_error::YieldingSemanticStep::Ready {
                    result: dreamvm_error::YieldingSemanticResult::Ordering(order),
                    reductions: u32::try_from(
                        cumulative_reductions.saturating_add(work_receipt(work_charged)),
                    )
                    .unwrap_or(u32::MAX),
                });
            }
            Progress::ReadyMembership { .. } | Progress::ReadyRoutedMembership { .. } => {
                return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
            }
        }
    }
}

#[cfg(feature = "beam")]
impl dreamvm_error::YieldingResumeDestination for RunningYieldingResumeDestination<'_, '_> {
    fn admit_trace_transaction(
        &mut self,
    ) -> Result<
        dreamvm_error::YieldingTracerModuleQualification,
        dreamvm_error::YieldingResumeFailure,
    > {
        use crate::selected_tracer_callback::SelectedTracerAdmissionProgress as Progress;
        use dreamvm_error::{
            YieldingResumeFailure as Failure, YieldingTracerModuleQualification as Answer,
        };
        if self
            .task
            .interp
            .resident_yielding_trace_admission()
            .is_some()
        {
            return Ok(Answer::Qualified);
        }
        let progress = crate::selected_tracer_callback::admit_selected_trace_transaction(
            &self.environment.code_server,
            &self.environment.bifs.bif_table,
            &self.environment.bifs.process_bif_table,
            self.resident.services.identity_domain(),
        )
        .map_err(|incident| {
            self.task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::Incident(incident),
            );
            Failure::BackendInvariant
        })?;
        match progress {
            Progress::Busy(retry) => {
                self.task
                    .interp
                    .retain_resident_yielding_trace_admission_retry(retry);
                Ok(Answer::Pending)
            }
            Progress::Rejected => Ok(Answer::Rejected),
            Progress::Admitted(admission) => {
                assert!(
                    self.task
                        .interp
                        .replace_resident_yielding_trace_admission(admission)
                        .is_none(),
                    "fresh trace transaction installs once"
                );
                Ok(Answer::Qualified)
            }
        }
    }

    fn qualify_tracer_module(
        &mut self,
        module: &erly_symbols::Atom,
    ) -> Result<
        dreamvm_error::YieldingTracerModuleQualification,
        dreamvm_error::YieldingResumeFailure,
    > {
        use dreamvm_error::{
            YieldingResumeFailure as Failure, YieldingTracerModuleQualification as Answer,
        };
        let admission = self
            .task
            .interp
            .resident_yielding_trace_admission()
            .ok_or(Failure::BackendInvariant)?;
        let builtin = module.as_str() == "erl_tracer";
        if (builtin && admission.module().is_none()) || admission.module() == Some(module) {
            return Ok(Answer::Qualified);
        }
        let qualified = match admission.qualify_old_module(module) {
            Ok(Some(qualified)) => qualified,
            Ok(None) => return Ok(Answer::Rejected),
            Err(_) => return Err(Failure::BackendInvariant),
        };
        if let Some(displaced) = self
            .task
            .interp
            .replace_resident_yielding_trace_admission(qualified)
        {
            self.task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::TraceAdmission(displaced),
            );
        }
        // Resume the same parser head after retiring this displaced cohort.
        // A slice cannot accumulate another displacement under its guards.
        Ok(Answer::Pending)
    }

    #[allow(
        clippy::type_complexity,
        reason = "the registry commit borrows only its once-only prepared return action"
    )]
    fn settle_trace_session_create(
        &mut self,
        plan: PreparedTermBuildPlan,
        publication: &mut dyn FnMut(
            &mut dyn FnMut() -> Result<(), dreamvm_error::YieldingResumeFailure>,
        ) -> Result<(), dreamvm_error::YieldingResumeFailure>,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::{YieldingBuildTarget, YieldingResumeFailure as Failure};
        let admission = self
            .task
            .interp
            .resident_yielding_trace_admission()
            .ok_or(Failure::BackendInvariant)?;
        let target = self
            .task
            .interp
            .prepare_resident_yielding_build_target(YieldingBuildTarget::Return)?;
        let built = self.build_plan(plan, &[])?;
        let mut built = Some(built);
        let mut target = Some(target);
        let mut called = false;
        let mut result = None;
        let domain = self.resident.services.identity_domain().clone();
        let qualified = admission.with_publication_permission(&domain, &mut || {
            let mut publish_return = || {
                assert!(
                    !called,
                    "session creation publishes its prepared return once"
                );
                called = true;
                self.task
                    .interp
                    .resident_yielding_build_result_partition(
                        target.take().expect("one prepared session target"),
                    )
                    .publish(built.take().expect("one prepared session return"));
                Ok(())
            };
            result = Some(publication(&mut publish_return));
        });
        match qualified {
            Err(incident) => {
                self.task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::Incident(incident),
                );
                Err(Failure::BackendInvariant)
            }
            Ok(Err(_)) => Err(Failure::TraceProgramGeneration),
            Ok(Ok(())) => {
                let result = result.expect("qualified session publication runs once");
                assert!(
                    result.is_ok() == called,
                    "session publication commits the registry exactly after its prepared return"
                );
                result
            }
        }
    }

    fn settle_trace4(
        &mut self,
        request: &dreamvm_error::YieldingTrace4Request,
    ) -> Result<dreamvm_error::YieldingTrace4Settlement, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::{
            SelectedTraceChangeOutcome as Outcome, YieldingBuildTarget, YieldingResumeFailure,
            YieldingTrace4Purpose, YieldingTrace4Settlement,
        };
        if matches!(
            request.target,
            dreamvm_error::YieldingTraceTarget::NewProcesses { .. }
                | dreamvm_error::YieldingTraceTarget::NewPorts
        ) {
            use dreamvm_trace::registry::{
                SelectedTraceDestination as Destination, SelectedTraceeAssociation as Association,
                SelectedTraceePublication as Publication,
                SelectedTraceePublicationRejection as Rejection,
            };
            if !matches!(request.purpose, YieldingTrace4Purpose::Ordinary) {
                return Err(YieldingResumeFailure::BackendInvariant);
            }
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let zero = builder.small(0)?;
                builder.select_result(zero)
            })
            .map_err(|_| YieldingResumeFailure::Build)?;
            let vm = self
                .resident
                .vm_registries
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            let admission = self
                .task
                .interp
                .resident_yielding_trace_admission()
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            let target = self
                .task
                .interp
                .prepare_resident_yielding_build_target(YieldingBuildTarget::Return)?;
            let built = self.build_plan(plan, &[])?;
            let mut target = Some(target);
            let mut built = Some(built);
            let mut displaced = None;
            let mut sessions = vm
                .trace
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let reservation = match sessions.reserve_selected_tracee(request.session_id, 0) {
                Ok(reservation) => reservation,
                Err(Rejection::Allocation) => return Err(YieldingResumeFailure::Allocation),
                Err(Rejection::MissingSession) => {
                    drop(sessions);
                    self.install_trace_session_badarg()?;
                    return Ok(YieldingTrace4Settlement::Raised);
                }
                Err(Rejection::IdentityExhausted) => {
                    return Err(YieldingResumeFailure::BackendInvariant);
                }
            };
            let port_only =
                dreamvm_trace::flags::TRACE_PORTS | dreamvm_trace::flags::TRACE_SCHED_PORTS;
            let ports = matches!(request.target, dreamvm_error::YieldingTraceTarget::NewPorts);
            let mask = if ports {
                request.flags
                    & (dreamvm_trace::flags::TRACE_PORTS
                        | dreamvm_trace::flags::TRACE_SILENT
                        | dreamvm_trace::flags::TRACE_TS_TYPE_MASK
                        | dreamvm_trace::flags::TRACE_SCHED_NO)
            } else {
                request.flags & !port_only
            };
            let old = if ports {
                sessions.selected_new_port_trace(request.session_id)
            } else {
                sessions.selected_new_process_trace(request.session_id)
            };
            let flags = if request.enable {
                old.map_or(0, |(flags, _)| *flags) | mask
            } else {
                old.map_or(0, |(flags, _)| *flags) & !mask
            };
            // erl_trace.c::erts_change_new_p_tracing always replaces the
            // default tracer, including on disable. A nil tracer clears all
            // remaining tracee flags in get_new_p_tracing.
            let association = match &request.destination {
                Some(dreamvm_error::YieldingTraceDestination::Process(pid)) => {
                    Some(Association::Direct(Destination::Process(pid.clone())))
                }
                Some(dreamvm_error::YieldingTraceDestination::Port(port)) => {
                    Some(Association::Direct(Destination::Port(port.clone())))
                }
                Some(dreamvm_error::YieldingTraceDestination::Module { module, state }) => {
                    Some(Association::Direct(Destination::Module {
                        module: module.clone(),
                        state: state.clone(),
                    }))
                }
                None if request.enable => sessions
                    .selected_session_handle(request.session_id)
                    .map(|handle| Association::Session(Arc::downgrade(&handle))),
                None => None,
            };
            let flags = if association.is_some() { flags } else { 0 };
            let mut publication = Some(if flags == 0 {
                Publication::Remove
            } else {
                Publication::Set {
                    flags,
                    association: association.ok_or(YieldingResumeFailure::BackendInvariant)?,
                }
            });
            let domain = self.resident.services.identity_domain().clone();
            let result = admission.with_publication_permission(&domain, &mut || {
                self.task
                    .interp
                    .resident_yielding_build_result_partition(
                        target.take().expect("one future-process target"),
                    )
                    .publish(built.take().expect("one future-process scalar return"));
                if mask != 0 {
                    let source = publication
                        .take()
                        .expect("one original future-default publication");
                    displaced = Some(
                        (if ports {
                            sessions.publish_selected_new_port_trace(&reservation, source)
                        } else {
                            sessions.publish_selected_new_process_trace(&reservation, source)
                        })
                        .unwrap_or_else(|_| {
                            panic!("reserved session remains locked through publication")
                        }),
                    );
                }
            });
            drop(sessions);
            let mut first = None;
            let result = match result {
                Err(incident) => {
                    first = Some(incident);
                    Err(YieldingResumeFailure::BackendInvariant)
                }
                Ok(Err(_)) => Err(YieldingResumeFailure::TraceProgramGeneration),
                Ok(Ok(())) => Ok(()),
            };
            // Original request state remains rooted through refusal. Each
            // detached source retires independently after the registry loan;
            // arbitrary module-state destructors cannot skip the suffix.
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reservation))),
                &mut first,
            );
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(publication))),
                &mut first,
            );
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(displaced))),
                &mut first,
            );
            if let Some(incident) = first {
                self.task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::Incident(incident),
                );
            }
            result?;
            return Ok(YieldingTrace4Settlement::Returned);
        }
        if matches!(
            request.target,
            dreamvm_error::YieldingTraceTarget::Processes { .. }
                | dreamvm_error::YieldingTraceTarget::DisableAllProcesses
                | dreamvm_error::YieldingTraceTarget::DisableAll
        ) {
            if (!matches!(
                request.target,
                dreamvm_error::YieldingTraceTarget::Processes { .. }
            ) && request.enable)
                || !matches!(request.purpose, YieldingTrace4Purpose::Ordinary)
            {
                self.install_badarg()?;
                return Ok(YieldingTrace4Settlement::Raised);
            }
            if !self.task.interp.has_resident_yielding_trace_change() {
                let target = self
                    .task
                    .interp
                    .prepare_resident_yielding_build_target(YieldingBuildTarget::Return)?;
                let returned = self.task.interp.retain_resident_yielding_nil_root()?;
                let reservation = match self.environment.trace_lifecycle.try_reserve() {
                    Ok(reservation) => reservation,
                    Err(dreamvm_resources::trace_lifecycle::TraceLifecycleRefusal::Busy) => {
                        self.task.interp.release_resident_yielding_root(returned)?;
                        return Ok(YieldingTrace4Settlement::Pending);
                    }
                    Err(_) => {
                        self.task.interp.release_resident_yielding_root(returned)?;
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                };
                let operation = if matches!(
                    request.target,
                    dreamvm_error::YieldingTraceTarget::Processes { .. }
                ) {
                    let session = self.resident.vm_registries.and_then(|vm| {
                        vm.trace
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .selected_session_handle(request.session_id)
                    });
                    if session.is_none() {
                        self.task.interp.release_resident_yielding_root(returned)?;
                        drop(reservation);
                        self.install_trace_session_badarg()?;
                        return Ok(YieldingTrace4Settlement::Raised);
                    }
                    Some(Arc::new(
                        dreamvm_resources::trace_lifecycle::TraceLifecycleProcessOperation {
                            request: request.clone(),
                            session,
                            admission: self
                                .task
                                .interp
                                .resident_yielding_trace_admission()
                                .ok_or(YieldingResumeFailure::BackendInvariant)?,
                        },
                    ))
                } else {
                    None
                };
                let configured = match operation.as_ref() {
                    Some(operation) => reservation.prepare_process_domain(operation),
                    None => reservation.prepare_disable_all(request.session_id, request.flags),
                };
                if !configured {
                    self.task.interp.release_resident_yielding_root(returned)?;
                    return Err(YieldingResumeFailure::BackendInvariant);
                }
                self.task
                    .interp
                    .prepare_resident_yielding_trace_process_domain(
                        reservation,
                        target,
                        returned,
                        matches!(
                            request.target,
                            dreamvm_error::YieldingTraceTarget::DisableAll
                        ),
                        operation,
                    )?;
                return Ok(YieldingTrace4Settlement::Pending);
            }
            let Some(count) = self
                .task
                .interp
                .step_resident_yielding_trace_process_domain()?
            else {
                return Ok(YieldingTrace4Settlement::Pending);
            };
            let count =
                i64::try_from(count).map_err(|_| YieldingResumeFailure::BackendInvariant)?;
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let count = builder.small(count)?;
                builder.select_result(count)
            })
            .map_err(|_| YieldingResumeFailure::Build)?;
            let built = self.build_plan(plan, &[])?;
            self.task
                .interp
                .finish_resident_trace_process_domain(built)?;
            return Ok(YieldingTrace4Settlement::Returned);
        }
        if !self.task.interp.has_resident_yielding_trace_change() {
            let tracee = match &request.target {
                dreamvm_error::YieldingTraceTarget::Processes { .. }
                | dreamvm_error::YieldingTraceTarget::NewProcesses { .. }
                | dreamvm_error::YieldingTraceTarget::NewPorts
                | dreamvm_error::YieldingTraceTarget::DisableAllProcesses
                | dreamvm_error::YieldingTraceTarget::DisableAll => {
                    unreachable!("process-domain branch precedes target resolution")
                }
                dreamvm_error::YieldingTraceTarget::Process(pid) => pid.clone(),
                dreamvm_error::YieldingTraceTarget::Port(port) => {
                    if port
                        .local_parts(self.resident.services.identity_domain())
                        .is_none()
                    {
                        self.install_badarg()?;
                        return Ok(YieldingTrace4Settlement::Raised);
                    }
                    self.resident.process().pid.clone()
                }
                dreamvm_error::YieldingTraceTarget::Registered(name) => {
                    let name = self
                        .resident
                        .context
                        .state
                        .atom_table()
                        .existing(name.as_str());
                    let resolved = name.as_ref().and_then(|name| {
                        match self.resident.services().whereis_name(name) {
                            Some(dreamvm_process::RegName::Pid(pid)) => {
                                self.resident.services().canonical_local_pid(&pid)
                            }
                            Some(dreamvm_process::RegName::Port(_)) | None => None,
                        }
                    });
                    let Some(pid) = resolved else {
                        self.install_badarg()?;
                        return Ok(YieldingTrace4Settlement::Raised);
                    };
                    pid
                }
            };
            // Build and admit the scalar terminal before taking either the trace
            // registry or target-process lock. The final publication below only
            // writes a previously built word into an admitted destination.
            let target = self
                .task
                .interp
                .prepare_resident_yielding_build_target(YieldingBuildTarget::Return)?;
            let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
                debug_assert!(roots.is_empty());
                let value = match request.purpose {
                    YieldingTrace4Purpose::Ordinary => builder.small(1)?,
                    YieldingTrace4Purpose::MatchAction { .. } => {
                        builder.atom(erly_symbols::Atom::known("true"))?
                    }
                };
                builder.select_result(value)
            })
            .map_err(|_| YieldingResumeFailure::Build)?;
            let built = self.build_plan(plan, &[])?;
            // Both boolean alternatives are immediate atoms and carry no movable
            // result root. Prepare them before the registry lock; selection and
            // terminal publication below cannot allocate or retire resources.
            let built_false = if matches!(
                request.purpose,
                YieldingTrace4Purpose::MatchAction {
                    return_changed: true,
                    ..
                }
            ) {
                let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                    let value = builder.atom(erly_symbols::Atom::known("false"))?;
                    builder.select_result(value)
                })
                .map_err(|_| YieldingResumeFailure::Build)?;
                Some(self.build_plan(plan, &[])?)
            } else {
                None
            };
            let vm = self
                .resident
                .vm_registries
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            let session = {
                let sessions = vm
                    .trace
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                sessions.selected_session_handle(request.session_id)
            };
            if session.is_none() && request.session_id != dreamvm_trace::registry::SESSION_DEFAULT {
                self.install_trace_session_badarg()?;
                return Ok(YieldingTrace4Settlement::Raised);
            }

            self.task.interp.prepare_resident_yielding_trace_change(
                tracee,
                request.clone(),
                session,
                target,
                (built, built_false),
            )?;
        }
        let outcome = self
            .resident
            .with_resident_ops(self.heap_scope, |residents| {
                self.task
                    .interp
                    .step_resident_yielding_trace_change(residents)
            });
        let outcome = match outcome {
            Ok(Some(outcome)) => outcome,
            Ok(None) => return Ok(YieldingTrace4Settlement::Pending),
            Err(incident) => {
                crate::host_attachment::retire_panic_contained(incident);
                return Err(YieldingResumeFailure::BackendInvariant);
            }
        };
        match outcome {
            Outcome::Applied { changed } => {
                self.task
                    .interp
                    .finish_resident_yielding_trace_change(changed);
                let flags = self.resident.process().flags.effective_trace_flags();
                self.task.interp.refresh_selected_current_trace_flags(flags);
                Ok(YieldingTrace4Settlement::Returned)
            }
            Outcome::TargetGone | Outcome::Badarg => {
                self.install_badarg()?;
                Ok(YieldingTrace4Settlement::Raised)
            }
            Outcome::MissingSession => {
                self.install_trace_session_badarg()?;
                Ok(YieldingTrace4Settlement::Raised)
            }
            Outcome::StaleGeneration => Err(YieldingResumeFailure::TraceProgramGeneration),
            Outcome::Allocation => Err(YieldingResumeFailure::Allocation),
            Outcome::Retired => Err(YieldingResumeFailure::BackendInvariant),
        }
    }

    fn pop_list_root(
        &mut self,
        source: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_error::YieldingListCell, dreamvm_error::YieldingResumeFailure> {
        let result = self
            .task
            .interp
            .pop_resident_yielding_list_root(self.heap_scope, source);
        #[cfg(all(test, feature = "beam"))]
        subtract_root_tests::observe_pop(self, source, &result);
        result
    }

    fn tuple_arity(
        &mut self,
        tuple: dreamvm_error::YieldingRootId,
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_tuple_arity(self.heap_scope, tuple)
    }

    fn retain_tuple_element(
        &mut self,
        tuple: dreamvm_error::YieldingRootId,
        index: usize,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .retain_resident_yielding_tuple_element(self.heap_scope, tuple, index)
    }

    fn retain_root(
        &mut self,
        source: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.retain_resident_yielding_root(source)
    }

    fn release_root(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        #[cfg(all(test, feature = "beam"))]
        let before = subtract_root_tests::before_release(self, root);
        let result = self.task.interp.release_resident_yielding_root(root);
        #[cfg(all(test, feature = "beam"))]
        subtract_root_tests::observe_release(self, root, before, &result);
        result
    }

    fn roots_equal(
        &mut self,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        relation: dreamvm_error::YieldingEquality,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_roots_equal(self.heap_scope, left, right, relation)
    }

    fn advance_semantic_pair(
        &mut self,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        purpose: dreamvm_error::YieldingSemanticPurpose,
        work_budget: u32,
    ) -> Result<dreamvm_error::YieldingSemanticStep, dreamvm_error::YieldingResumeFailure> {
        let task = &mut *self.task;
        let resident = &mut *self.resident;
        let heap_scope = &mut *self.heap_scope;
        if purpose == dreamvm_error::YieldingSemanticPurpose::ExactHash {
            let mut access = RunningYieldingSemanticPairAccess::ExactHash(heap_scope);
            drive_running_yielding_semantic_pair(
                task,
                resident,
                &mut access,
                left,
                right,
                purpose,
                work_budget,
            )
        } else {
            let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
            term_context.with_yielding_semantic_pair_loan(|loan| {
                let mut access = RunningYieldingSemanticPairAccess::Comparison(loan);
                drive_running_yielding_semantic_pair(
                    task,
                    resident,
                    &mut access,
                    left,
                    right,
                    purpose,
                    work_budget,
                )
            })
        }
    }

    fn portable_hash_range(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<u64>, dreamvm_error::YieldingResumeFailure> {
        let terms = dreamvm_process::ProcessTermContext::new(self.heap_scope);
        self.task
            .interp
            .resident_yielding_portable_hash_range(&terms, root)
    }

    fn advance_portable_hash(
        &mut self,
        source: dreamvm_error::YieldingRootId,
        algorithm: dreamvm_error::YieldingPortableHashAlgorithm,
        work_budget: u32,
    ) -> Result<dreamvm_error::YieldingPortableHashStep, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_interp::ResidentYieldingPortableHashAdvance as Advance;
        use dreamvm_term::RegionSetPortableHashProgress as Progress;

        let reductions =
            |work_charged: usize| u32::try_from(work_charged.div_ceil(32)).unwrap_or(u32::MAX);
        let pending = |work_charged: usize| {
            Ok(dreamvm_error::YieldingPortableHashStep::Pending {
                reductions: reductions(work_charged).max(1),
            })
        };
        let progress = {
            let terms = dreamvm_process::ProcessTermContext::new(self.heap_scope);
            let lease = self.resident.context.state.term_domain_lease();
            self.task
                .interp
                .start_or_resume_resident_yielding_portable_hash(
                    &terms,
                    lease,
                    source,
                    algorithm,
                    usize::try_from(work_budget.max(1)).unwrap_or(1),
                )?
        };
        match progress {
            Advance::Badarg => {
                self.task.interp.finish_resident_yielding_portable_hash()?;
                Ok(dreamvm_error::YieldingPortableHashStep::Badarg { reductions: 1 })
            }
            Advance::Progress(Progress::Pending { work_charged }) => pending(work_charged),
            Advance::Progress(Progress::NeedCapacity { work_charged, need }) => {
                match self
                    .task
                    .interp
                    .reserve_resident_yielding_portable_hash(need)
                {
                    Ok(()) if work_charged == 0 => {
                        // Successful capacity preparation has not hashed an
                        // event. Retain the ordinary yielded continuation,
                        // without inventing a visible hash-work reduction.
                        Ok(dreamvm_error::YieldingPortableHashStep::Pending { reductions: 0 })
                    }
                    Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                        pending(work_charged)
                    }
                    Err(failure) => Err(failure),
                }
            }
            Advance::Progress(Progress::NeedResidentSemanticRoot {
                work_charged,
                frame: _,
                need: _,
                placeholder_prepared: false,
            }) => pending(work_charged),
            Advance::Progress(Progress::NeedResidentSemanticRoot {
                work_charged,
                frame,
                need,
                placeholder_prepared: true,
            }) => {
                let lease = self.resident.context.state.term_domain_lease();
                let fulfilled = self
                    .task
                    .interp
                    .with_resident_yielding_portable_hash_session(source, algorithm, |session| {
                        self.heap_scope
                            .fulfill_portable_hash_resident_semantic_root(
                                lease, session, frame, &need,
                            )
                    });
                match fulfilled {
                    Ok(Ok(()))
                    | Ok(Err(dreamvm_term::RegionSetPortableHashRejection::Capacity)) => {}
                    Ok(Err(_)) | Err(_) => {
                        return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                    }
                }
                pending(work_charged)
            }
            Advance::Progress(Progress::Ready { work_charged, hash }) => {
                // OTP erl_term_hashing.c completes one Small hash below its
                // 64-iteration reduction quantum; bif.c publishes make_small
                // directly. Qualify only this constant completed Hash2 case.
                // Pending, refused and compound work keep their original receipt.
                let mut completed_small = false;
                if work_charged == 1
                    && matches!(
                        algorithm,
                        dreamvm_error::YieldingPortableHashAlgorithm::Hash2
                    )
                {
                    self.task
                        .interp
                        .with_resident_yielding_portable_hash_session(
                            source,
                            algorithm,
                            |session| {
                                if session.root_count() == 1 {
                                    session.visit_roots_mut(|word| {
                                        completed_small = self
                                            .heap_scope
                                            .with_term_ref(*word, |term| term.as_small())
                                            .is_ok_and(|value| value.is_some());
                                    });
                                }
                                Ok::<(), core::convert::Infallible>(())
                            },
                        )?
                        .unwrap_or_else(|never| match never {});
                }
                self.task.interp.finish_resident_yielding_portable_hash()?;
                Ok(dreamvm_error::YieldingPortableHashStep::Ready {
                    hash,
                    reductions: if completed_small {
                        0
                    } else {
                        reductions(work_charged)
                    },
                })
            }
        }
    }

    fn etf_term_class(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_term::LexicalTermClass, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_etf_term_class(self.heap_scope, root)
    }

    fn socket_message_address(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketAddress>,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.task
            .interp
            .resident_yielding_socket_message_address(self.heap_scope, root)
    }

    fn socket_message_iov_prefix(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        max_cells: usize,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketIovPrefix>,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.task
            .interp
            .resident_yielding_socket_message_iov_prefix(self.heap_scope, root, max_cells)
    }

    fn socket_message_controls(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<
        dreamvm_term::LexicalSocketField<Vec<dreamvm_term::LexicalSocketControlMessage>>,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.task
            .interp
            .resident_yielding_socket_message_controls(self.heap_scope, root)
    }

    fn etf_identity(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<dreamvm_error::YieldingEtfIdentity>, dreamvm_error::YieldingResumeFailure>
    {
        self.task
            .interp
            .resident_yielding_etf_identity(self.heap_scope, root)
    }

    fn etf_fun_header(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<dreamvm_term::OwnedTermFunHeader>, dreamvm_error::YieldingResumeFailure>
    {
        self.task
            .interp
            .resident_yielding_etf_fun_header(self.heap_scope, root)
    }

    fn retain_etf_fun_environment(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        index: usize,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .retain_resident_yielding_etf_fun_environment(self.heap_scope, root, index)
    }

    fn etf_native_record_header(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<
        Option<dreamvm_term::OwnedTermNativeRecordHeader>,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.task
            .interp
            .resident_yielding_etf_native_record_header(self.heap_scope, root)
    }

    fn retain_etf_native_record_value_at(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        index: usize,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .retain_resident_yielding_etf_native_record_value_at(self.heap_scope, root, index)
    }

    fn etf_bitstring_len(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<u64>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_etf_bitstring_len(self.heap_scope, root)
    }

    fn etf_iovec_scattered_payload(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<bool>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_etf_iovec_scattered_payload(self.heap_scope, root)
    }

    fn etf_iovec_binary_source(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<
        Option<dreamvm_term::PreparedResidentBinaryMatchSource>,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.task
            .interp
            .resident_yielding_etf_iovec_binary_source(self.heap_scope, root)
    }

    fn etf_bitstring_chunk(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        bit_offset: u64,
        width: u8,
    ) -> Result<Option<u64>, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.resident_yielding_etf_bitstring_chunk(
            self.heap_scope,
            root,
            bit_offset,
            width,
        )
    }

    fn retain_etf_nil_root(
        &mut self,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.retain_resident_yielding_nil_root()
    }

    fn etf_identity_domain(
        &mut self,
    ) -> Result<dreamvm_term::VmIdentityDomain, dreamvm_error::YieldingResumeFailure> {
        Ok(self.resident.context.state.identity_domain().clone())
    }

    fn resolve_etf_atom(
        &mut self,
        atom: &erly_symbols::Atom,
        admission: dreamvm_error::YieldingEtfAdmission,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        let table = self.resident.context.state.atom_table();
        Ok(match admission {
            dreamvm_error::YieldingEtfAdmission::ExistingOnly
            | dreamvm_error::YieldingEtfAdmission::ActiveOnly => {
                table.contains_existing(atom.as_str())
            }
            dreamvm_error::YieldingEtfAdmission::Admit => table.intern(atom.as_str()).is_ok(),
        })
    }

    fn resolve_etf_export(
        &mut self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
        admission: dreamvm_error::YieldingEtfAdmission,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        let lookup = self.resident.context.state.export_lookup();
        match admission {
            dreamvm_error::YieldingEtfAdmission::ExistingOnly
            | dreamvm_error::YieldingEtfAdmission::ActiveOnly => Ok(lookup
                .is_some_and(|lookup| lookup.is_etf_export_entry_active(module, function, arity))),
            dreamvm_error::YieldingEtfAdmission::Admit => {
                if let Some(lookup) = lookup {
                    lookup.stage_etf_export_entries(&[(module.clone(), function.clone(), arity)]);
                }
                Ok(true)
            }
        }
    }

    fn recover_etf_magic(
        &mut self,
        reference: &dreamvm_term::Ref,
    ) -> Result<Option<dreamvm_term::MagicPayload>, dreamvm_error::YieldingResumeFailure> {
        Ok(self
            .resident
            .context
            .state
            .identity_domain()
            .recover_magic_reference(reference))
    }

    fn save_etf_magic_reference(
        &mut self,
        reference: &dreamvm_term::Ref,
        payload: &dreamvm_term::MagicPayload,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        Ok(payload.save_reference(reference).is_ok())
    }

    fn root_hash(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<u64, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_root_hash(self.heap_scope, root)
    }

    fn binary_len(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_binary_len(self.heap_scope, root)
    }

    fn prepend_binary_part(
        &mut self,
        subject: dreamvm_error::YieldingRootId,
        parts: dreamvm_error::YieldingRootId,
        byte_start: u64,
        byte_len: u64,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let Some((source, part)) = self.task.interp.resident_yielding_binary_part_source(
            self.heap_scope,
            subject,
            byte_start,
            byte_len,
        )?
        else {
            return Err(dreamvm_error::YieldingResumeFailure::Projection);
        };
        let plan = PreparedTermBuildPlan::build(2, move |builder, roots| {
            let tail = builder.existing(
                roots
                    .last()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let source_root = roots
                .first()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let head = builder.binary_match_value_from_root(source_root, &source, &part)?;
            let result = builder.cons(head, tail)?;
            builder.select_result(result)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_term_plan(
            plan,
            &[subject, parts],
            dreamvm_error::YieldingBuildTarget::Retained(parts),
        )
    }

    fn copy_binary_window(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        start: usize,
        destination: &mut [u8],
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.copy_resident_yielding_binary_window(
            self.heap_scope,
            root,
            start,
            destination,
        )
    }

    fn visit_binary_window(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        start: usize,
        len: usize,
        visitor: &mut dyn dreamvm_error::YieldingBinaryWindowVisitor,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        #[cfg(all(test, feature = "beam", feature = "test-observability"))]
        bitstring_window_tests::observe_window(self, root, start, len);
        self.task.interp.visit_resident_yielding_binary_window(
            self.heap_scope,
            root,
            start,
            len,
            visitor,
        )
    }

    fn visit_binary_window_pair(
        &mut self,
        left: dreamvm_error::YieldingRootId,
        left_start: usize,
        right: dreamvm_error::YieldingRootId,
        right_start: usize,
        len: usize,
        visitor: &mut dyn dreamvm_error::YieldingBinaryWindowPairVisitor,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.visit_resident_yielding_binary_window_pair(
            self.heap_scope,
            left,
            left_start,
            right,
            right_start,
            len,
            visitor,
        )
    }

    fn small_integer(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<i64>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_small_integer(self.heap_scope, root)
    }

    fn number(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<dreamvm_term::RegionSetNumber>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_number(self.heap_scope, root)
    }

    fn integer_sign_magnitude(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_term::RegionSetIntegerSignMagnitude, dreamvm_error::YieldingResumeFailure>
    {
        self.task
            .interp
            .resident_yielding_integer_sign_magnitude(self.heap_scope, root)
    }

    fn copy_integer_limb_window(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        start: usize,
        destination: &mut [u64],
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.resident_yielding_integer_limb_window(
            self.heap_scope,
            root,
            start,
            destination,
        )
    }

    fn atom_identity(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<erly_symbols::Atom>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_atom_identity(self.heap_scope, root)
    }

    fn owner_resource_map_fields(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        caller: &dreamvm_term::Pid,
        read_number: bool,
    ) -> Result<
        Option<dreamvm_term::RegionSetOwnerResourceMapFields>,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.task
            .interp
            .resident_yielding_owner_resource_map_fields(self.heap_scope, root, caller, read_number)
    }

    fn resource_ref(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<dreamvm_term::ResourceRef>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_resource_ref(self.heap_scope, root)
    }

    fn take_owned_roots(
        &mut self,
        roots: &[dreamvm_error::YieldingRootId],
    ) -> Result<Vec<dreamvm_term::OwnedTerm>, dreamvm_error::YieldingResumeFailure> {
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        self.task.interp.validate_resident_yielding_roots(roots)?;
        let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.resident.process(),
            &self.task.interp,
            x_extent,
            y_extent,
            self.task.parked_apply_task(),
        );
        self.resident
            .with_running_root_inventory(
                self.task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    inventory.take_owned_yielding_roots(self.heap_scope, term_lease, roots)
                },
            )
            .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?
    }

    fn install_map_snapshot_batch(
        &mut self,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
        accumulator: dreamvm_error::YieldingRootId,
        limit: usize,
    ) -> Result<dreamvm_error::YieldingMapSnapshotBatchStep, dreamvm_error::YieldingResumeFailure>
    {
        if limit == 0 || limit > 64 {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        if let Some(mut prepared) = self
            .task
            .interp
            .prepare_resident_yielding_map_snapshot_batch(snapshot, accumulator, limit)?
        {
            let local = self
                .task
                .interp
                .resident_yielding_root_category_ordinals(&[
                    prepared.map_root(),
                    prepared.accumulator_root(),
                ])?;
            let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.resident.process(),
                &self.task.interp,
                x_extent,
                y_extent,
                self.task.parked_apply_task(),
            );
            let map_ordinal = root_plan
                .yielding_bif_complete_ordinal(local[0])
                .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?;
            let accumulator_ordinal = root_plan
                .yielding_bif_complete_ordinal(local[1])
                .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?;
            let authority = self
                .task
                .interp
                .current_dispatch_literal_semantic_authority()
                .ok_or(dreamvm_error::YieldingResumeFailure::Projection)?;
            let owner_batch = prepared.take_owner_batch();
            let committed = authority
                .consume(|capability| {
                    self.resident.with_running_root_inventory(
                        self.task,
                        x_extent,
                        y_extent,
                        root_plan,
                        |term_lease, inventory| {
                            let mut retained_zero_roots = None;
                            let built = self.heap_scope.install_scalar_overlay_snapshot_batch(
                                term_lease,
                                map_ordinal,
                                accumulator_ordinal,
                                owner_batch,
                                &capability,
                                |admission| {
                                    let inventory = inventory.admit(admission)?;
                                    let (roots, zero_roots, refresh) =
                                        inventory.into_process_region_collection_parts();
                                    retained_zero_roots = Some(zero_roots);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                        roots, refresh,
                                    ))
                                },
                            );
                            drop(retained_zero_roots);
                            built
                        },
                    )
                })
                .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
            if let Some((built, associations, has_more)) = committed {
                self.task
                    .interp
                    .resident_yielding_map_snapshot_batch_result_partition(prepared, associations)
                    .publish(built);
                if !has_more {
                    self.task
                        .interp
                        .retire_resident_yielding_map_snapshot(snapshot);
                }
                return Ok(dreamvm_error::YieldingMapSnapshotBatchStep::Advanced {
                    associations,
                    has_more,
                });
            }
        }
        Ok(
            match self.install_map_snapshot_step(snapshot, accumulator)? {
                dreamvm_error::YieldingMapSnapshotStep::Pending { reductions } => {
                    dreamvm_error::YieldingMapSnapshotBatchStep::Pending { reductions }
                }
                dreamvm_error::YieldingMapSnapshotStep::End => {
                    dreamvm_error::YieldingMapSnapshotBatchStep::End
                }
                dreamvm_error::YieldingMapSnapshotStep::Advanced { has_more } => {
                    dreamvm_error::YieldingMapSnapshotBatchStep::Advanced {
                        associations: 1,
                        has_more,
                    }
                }
            },
        )
    }

    fn install_map_snapshot_step(
        &mut self,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
        accumulator: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_error::YieldingMapSnapshotStep, dreamvm_error::YieldingResumeFailure> {
        let mut renewed_zero_work_admissions = 0_usize;
        while !self
            .task
            .interp
            .resident_yielding_map_snapshot_is_ready(snapshot)?
        {
            let progress = {
                let term_context = dreamvm_process::ProcessTermContext::new(self.heap_scope);
                let lease = self.resident.context.state.term_domain_lease();
                self.task
                    .interp
                    .start_or_resume_resident_yielding_map_snapshot(
                        &term_context,
                        lease,
                        snapshot,
                        64,
                    )?
            };
            use dreamvm_term::PreparedResidentMapSnapshotProgress as Progress;
            let pending = |reductions: usize| {
                Ok(dreamvm_error::YieldingMapSnapshotStep::Pending {
                    reductions: reductions.max(1),
                })
            };
            match progress {
                Progress::Pending { work_charged } => return pending(work_charged),
                Progress::NeedPairCapacity { work_charged, .. } => {
                    match self.task.interp.reserve_resident_yielding_map_snapshot(
                        snapshot,
                        dreamvm_interp::YieldingMapSnapshotReservation::Pair,
                    ) {
                        Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                            return pending(work_charged);
                        }
                        Err(failure) => return Err(failure),
                    }
                }
                Progress::NeedBindingCapacity { work_charged, .. } => {
                    match self.task.interp.reserve_resident_yielding_map_snapshot(
                        snapshot,
                        dreamvm_interp::YieldingMapSnapshotReservation::Binding,
                    ) {
                        Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                            return pending(work_charged);
                        }
                        Err(failure) => return Err(failure),
                    }
                }
                Progress::NeedResidentIdentityCapacity { work_charged } => {
                    match self.task.interp.reserve_resident_yielding_map_snapshot(
                        snapshot,
                        dreamvm_interp::YieldingMapSnapshotReservation::ResidentIdentity,
                    ) {
                        Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                            return pending(work_charged);
                        }
                        Err(failure) => return Err(failure),
                    }
                }
                Progress::NeedScheduleCapacity { work_charged } => {
                    match self.task.interp.reserve_resident_yielding_map_snapshot(
                        snapshot,
                        dreamvm_interp::YieldingMapSnapshotReservation::Schedule,
                    ) {
                        Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                            return pending(work_charged);
                        }
                        Err(failure) => return Err(failure),
                    }
                }
                Progress::NeedResidentSemanticRoot { work_charged, need } => {
                    let mut admission = self
                        .task
                        .interp
                        .prepare_resident_yielding_map_snapshot_semantic_root(snapshot, need)?;
                    let lexical_authority = self
                        .task
                        .interp
                        .current_dispatch_literal_semantic_authority()
                        .ok_or(dreamvm_error::YieldingResumeFailure::Projection)?;
                    let term_lease = self.resident.context.state.term_domain_lease();
                    let fulfilled = lexical_authority.consume(|capability| {
                        self.task
                            .interp
                            .with_resident_yielding_map_snapshot_semantic_root_slots(
                                &mut admission,
                                |generation, source_role, need, source, target| {
                                    self.heap_scope
                                        .fulfill_nonmoving_lexical_map_update_resident_semantic_root(
                                            term_lease,
                                            &capability,
                                            source,
                                            generation,
                                            source_role,
                                            need,
                                            target,
                                        )
                                },
                            )
                    });
                    match fulfilled {
                        Ok(Ok(())) => {
                            self.task
                                .interp
                                .finish_resident_yielding_map_snapshot_semantic_root(admission)?;
                            // The scoped read has ended and its exact root role
                            // has committed. Preserve the original minimum debit
                            // before renewing, including a later build refusal.
                            if work_charged == 0
                                && renewed_zero_work_admissions < 128
                                && self.task.interp.fcalls > 1
                            {
                                renewed_zero_work_admissions += 1;
                                self.task.interp.charge_resident_yielding_reductions(1);
                                continue;
                            }
                        }
                        Ok(Err(
                            dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Resolve(
                                dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation,
                            ),
                        )) => {
                            self.task
                                .interp
                                .cancel_resident_yielding_map_snapshot_semantic_root(admission)?;
                        }
                        Ok(Err(_)) | Err(_) => {
                            self.task
                                .interp
                                .cancel_resident_yielding_map_snapshot_semantic_root(admission)?;
                            return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                        }
                    }
                    return pending(work_charged);
                }
                Progress::RetireDuplicateResidentRoot {
                    work_charged,
                    duplicate_role,
                    canonical_role,
                } => {
                    self.task
                        .interp
                        .retire_resident_yielding_map_snapshot_duplicate_root(
                            snapshot,
                            duplicate_role,
                            canonical_role,
                        )?;
                    return pending(work_charged);
                }
                Progress::Ready { work_charged, .. } => {
                    // The semantic loan has ended and the exact ready entry is
                    // retained. Charge destination-owned work before a build
                    // can refuse, then publish through the same inventory path.
                    self.task.interp.charge_resident_yielding_reductions(
                        u32::try_from(work_charged.max(1)).unwrap_or(u32::MAX),
                    );
                    break;
                }
                Progress::End { work_charged: _ } => {
                    self.task
                        .interp
                        .retire_resident_yielding_map_snapshot(snapshot);
                    return Ok(dreamvm_error::YieldingMapSnapshotStep::End);
                }
            }
        }
        let prepared = self
            .task
            .interp
            .prepare_resident_yielding_map_snapshot_step(snapshot, accumulator)?;
        if prepared.entry().base_checkpoint().is_none() {
            if matches!(
                prepared.role(),
                dreamvm_error::YieldingMapSnapshotRole::Key
                    | dreamvm_error::YieldingMapSnapshotRole::Value
            ) {
                let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
                    let item = builder.existing(
                        roots
                            .get(0)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let accumulator = builder.existing(
                        roots
                            .get(1)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    let output = builder.cons(item, accumulator)?;
                    builder.select_result(output)
                })
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
                let built = self.build_plan_with_lexical_yielding_map_refresh(plan, &prepared)?;
                let has_more = prepared.has_more();
                let snapshot = prepared.snapshot();
                let checkpoint = prepared.checkpoint();
                self.task
                    .interp
                    .resident_yielding_map_snapshot_result_partition(prepared, checkpoint)
                    .publish(built);
                if !has_more {
                    self.task
                        .interp
                        .retire_resident_yielding_map_snapshot(snapshot);
                }
                return Ok(dreamvm_error::YieldingMapSnapshotStep::Advanced { has_more });
            }
            let plan = PreparedTermBuildPlan::build(3, move |builder, roots| {
                let accumulator = builder.existing(
                    roots
                        .last()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let key = builder.existing(
                    roots
                        .first()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let value = builder.existing(
                    roots
                        .get(1)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let item = builder.tuple(&[key, value])?;
                let output = builder.cons(item, accumulator)?;
                builder.select_result(output)
            })
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
            let built = self.build_plan_with_lexical_yielding_map_refresh(plan, &prepared)?;
            let has_more = prepared.has_more();
            let snapshot = prepared.snapshot();
            let checkpoint = prepared.checkpoint();
            self.task
                .interp
                .resident_yielding_map_snapshot_result_partition(prepared, checkpoint)
                .publish(built);
            if !has_more {
                self.task
                    .interp
                    .retire_resident_yielding_map_snapshot(snapshot);
            }
            return Ok(dreamvm_error::YieldingMapSnapshotStep::Advanced { has_more });
        }
        if let Some((plan, next_checkpoint)) = self
            .task
            .interp
            .prepare_resident_yielding_map_snapshot_inline_plan(self.heap_scope, &prepared)?
        {
            // The same prepared plan survives a tail-capacity miss through
            // the canonical complete-inventory refresh. Do not select again.
            let built = self.build_plan_with_lexical_yielding_map_refresh(plan, &prepared)?;
            let snapshot = prepared.snapshot();
            let has_more = prepared.has_more();
            self.task
                .interp
                .resident_yielding_map_snapshot_result_partition(prepared, next_checkpoint)
                .publish(built);
            if !has_more {
                self.task
                    .interp
                    .retire_resident_yielding_map_snapshot(snapshot);
            }
            return Ok(dreamvm_error::YieldingMapSnapshotStep::Advanced { has_more });
        }
        let local = self
            .task
            .interp
            .resident_yielding_root_category_ordinals(&[
                prepared.map_root(),
                prepared.accumulator_root(),
            ])?;
        let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.resident.process(),
            &self.task.interp,
            x_extent,
            y_extent,
            self.task.parked_apply_task(),
        );
        let map = root_plan
            .yielding_bif_complete_ordinal(local[0])
            .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?;
        let accumulator = root_plan
            .yielding_bif_complete_ordinal(local[1])
            .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?;
        let direction = dreamvm_term::RegionSetPersistentMapSnapshotDirection::Forward;
        let role = match prepared.role() {
            dreamvm_error::YieldingMapSnapshotRole::Association => {
                dreamvm_term::RegionSetPersistentMapSnapshotRole::Association
            }
            dreamvm_error::YieldingMapSnapshotRole::Key => {
                dreamvm_term::RegionSetPersistentMapSnapshotRole::Key
            }
            dreamvm_error::YieldingMapSnapshotRole::Value => {
                dreamvm_term::RegionSetPersistentMapSnapshotRole::Value
            }
        };
        let atom_table = self.resident.context.state.arc_atom_table();
        let step = self
            .resident
            .with_running_root_inventory(
                self.task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let step = self.heap_scope.install_persistent_map_snapshot_step(
                        term_lease,
                        map,
                        accumulator,
                        prepared
                            .entry()
                            .base_checkpoint()
                            .expect("the Store output arm owns one base checkpoint"),
                        direction,
                        role,
                        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                        },
                    );
                    drop(retained_zero_roots);
                    step
                },
            )
            .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        match step {
            dreamvm_gc::ProcessRegionPersistentMapSnapshotStep::End => {
                self.task
                    .interp
                    .retire_resident_yielding_map_snapshot(prepared.snapshot());
                Ok(dreamvm_error::YieldingMapSnapshotStep::End)
            }
            dreamvm_gc::ProcessRegionPersistentMapSnapshotStep::Advanced {
                next_checkpoint,
                has_more: _,
                retirement_incident: _,
            } => {
                let snapshot = prepared.snapshot();
                let has_more = prepared.has_more();
                self.task
                    .interp
                    .resident_yielding_map_snapshot_result_partition(prepared, next_checkpoint)
                    .publish_committed();
                if !has_more {
                    self.task
                        .interp
                        .retire_resident_yielding_map_snapshot(snapshot);
                }
                Ok(dreamvm_error::YieldingMapSnapshotStep::Advanced { has_more })
            }
        }
    }

    fn open_map_snapshot(
        &mut self,
        map: dreamvm_error::YieldingRootId,
        direction: dreamvm_error::YieldingMapSnapshotDirection,
        role: dreamvm_error::YieldingMapSnapshotRole,
        order: dreamvm_error::YieldingMapSnapshotOrder,
    ) -> Result<Option<dreamvm_error::YieldingMapSnapshotId>, dreamvm_error::YieldingResumeFailure>
    {
        self.task.interp.open_resident_yielding_map_snapshot(
            self.heap_scope,
            map,
            direction,
            role,
            order,
        )
    }

    fn install_canonical_map(
        &mut self,
        target: dreamvm_error::YieldingRootId,
        pairs: &[(dreamvm_error::YieldingRootId, dreamvm_error::YieldingRootId)],
        order: dreamvm_error::YieldingCanonicalMapOrder,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let target_partition = self.task.interp.prepare_resident_yielding_build_target(
            dreamvm_error::YieldingBuildTarget::Retained(target),
        )?;
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(pairs.len().saturating_mul(2))
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        let mut seen = std::collections::HashSet::new();
        seen.try_reserve(pairs.len().saturating_mul(2))
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        for (key, value) in pairs.iter().copied() {
            if key == target || value == target || !seen.insert(key) || !seen.insert(value) {
                return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
            }
            roots.push(key);
            roots.push(value);
        }
        self.task.interp.validate_resident_yielding_roots(&roots)?;

        let mut indices = Vec::new();
        indices
            .try_reserve_exact(pairs.len())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        if order == dreamvm_error::YieldingCanonicalMapOrder::SourceOrder {
            let mut scratch = Vec::new();
            scratch
                .try_reserve_exact(pairs.len())
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
            indices.extend(0..pairs.len());
            scratch.resize(pairs.len(), 0);
            let mut width = 1usize;
            while width < indices.len() {
                let stride = width
                    .checked_mul(2)
                    .ok_or(dreamvm_error::YieldingResumeFailure::Allocation)?;
                let mut start = 0usize;
                while start < indices.len() {
                    let middle = start.saturating_add(width).min(indices.len());
                    let end = start.saturating_add(stride).min(indices.len());
                    let (mut left, mut right, mut output) = (start, middle, start);
                    while left < middle && right < end {
                        let order = self.task.interp.resident_yielding_roots_total_cmp(
                            self.heap_scope,
                            pairs[indices[left]].0,
                            pairs[indices[right]].0,
                        )?;
                        scratch[output] = if order != core::cmp::Ordering::Greater {
                            let selected = indices[left];
                            left += 1;
                            selected
                        } else {
                            let selected = indices[right];
                            right += 1;
                            selected
                        };
                        output += 1;
                    }
                    while left < middle {
                        scratch[output] = indices[left];
                        left += 1;
                        output += 1;
                    }
                    while right < end {
                        scratch[output] = indices[right];
                        right += 1;
                        output += 1;
                    }
                    start = end;
                }
                std::mem::swap(&mut indices, &mut scratch);
                width = stride;
            }
            let mut read = 0usize;
            let mut write = 0usize;
            while read < indices.len() {
                let mut last = read;
                while last + 1 < indices.len()
                    && self.task.interp.resident_yielding_roots_total_cmp(
                        self.heap_scope,
                        pairs[indices[last]].0,
                        pairs[indices[last + 1]].0,
                    )? == core::cmp::Ordering::Equal
                {
                    last += 1;
                }
                indices[write] = indices[last];
                write += 1;
                read = last + 1;
            }
            indices.truncate(write);
        } else {
            indices.extend(0..pairs.len());
        }

        let plan = PreparedTermBuildPlan::build(roots.len(), move |builder, local| {
            let mut ordered = Vec::new();
            ordered
                .try_reserve_exact(indices.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for pair in indices {
                let key = builder.existing(
                    local
                        .get(pair * 2)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let value = builder.existing(
                    local
                        .get(pair * 2 + 1)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                ordered.push((key, value));
            }
            let map = builder.canonical_map_from_destination_ordered_roots(&ordered)?;
            builder.select_result(map)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        let built = self.build_plan(plan, &roots)?;
        self.task
            .interp
            .resident_yielding_build_result_partition(target_partition)
            .publish(built);
        self.task
            .interp
            .consume_resident_yielding_canonical_map_roots(pairs);
        Ok(())
    }

    fn install_term_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
        target: dreamvm_error::YieldingBuildTarget,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        #[cfg(all(test, feature = "beam", feature = "test-observability"))]
        bitstring_window_tests::observe_plan(self, local_roots, target);
        #[cfg(all(test, feature = "beam"))]
        subtract_root_tests::before_plan(self, local_roots, target);
        #[cfg(test)]
        if yielding_plan_refusal::refuse_one_plan() {
            return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
        }
        let target = self
            .task
            .interp
            .prepare_resident_yielding_build_target(target)?;
        let built = self.build_plan(plan, local_roots)?;
        self.task
            .interp
            .resident_yielding_build_result_partition(target)
            .publish(built);
        Ok(())
    }

    fn install_return_owned_term_build(
        &mut self,
        value: OwnedTerm,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let mut values = Vec::new();
        values
            .try_reserve_exact(1)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        values.push(value);
        self.install_return_owned_terms_build(values, plan)
    }

    fn install_return_owned_terms_build(
        &mut self,
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;

        let mut owned = Some(owned);
        let mut plan = Some(plan);
        let result = (|| {
            let target = self.task.interp.prepare_resident_yielding_build_target(
                dreamvm_error::YieldingBuildTarget::Return,
            )?;
            let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.resident.process(),
                &self.task.interp,
                x_extent,
                y_extent,
                self.task.parked_apply_task(),
            );
            let atom_table = self.resident.context.state.arc_atom_table();
            let built = self
                .resident
                .with_running_root_inventory(
                    self.task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let mut retained_zero_roots = None;
                        let prepared = self.heap_scope.prepare_guarded_owned_term_term_build(
                            term_lease,
                            &mut owned,
                            &mut plan,
                            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                            |admission| {
                                let inventory = inventory.admit(admission).map_err(|_| ())?;
                                let (roots, zero_roots) = inventory.into_process_region_install_parts();
                                retained_zero_roots = Some(zero_roots);
                                Ok::<_, ()>(roots)
                            },
                        );
                        let prepared = match prepared {
                            Ok(prepared) => prepared,
                            Err(PreparationFailure::Inventory(_)) => {
                                return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                            }
                            Err(PreparationFailure::Build(_)) => {
                                return Err(dreamvm_error::YieldingResumeFailure::Build);
                            }
                            Err(PreparationFailure::TermDomain(_)) => {
                                return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                            }
                            Err(PreparationFailure::RootScratchAllocationFailure) => {
                                return Err(dreamvm_error::YieldingResumeFailure::Allocation);
                            }
                        };
                        let retained_zero_roots = retained_zero_roots
                            .ok_or(dreamvm_error::YieldingResumeFailure::RootInventory)?;
                        let (commit, originals, recipe) = match prepared.install_retaining_recipe() {
                            Ok(result) => result,
                            Err(failure) => {
                                owned = Some(failure.owned);
                                plan = Some(failure.plan);
                                return Err(dreamvm_error::YieldingResumeFailure::Allocation);
                            }
                        };
                        owned = Some(originals);
                        plan = Some(recipe);
                        let (built, _objects, _words, retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::yielding_bif",
                                "owned yielding return committed after contained owner retirement panic"
                            );
                        }
                        Ok(built)
                    },
                )
                .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)??;
            self.task
                .interp
                .resident_yielding_build_result_partition(target)
                .publish(built);
            Ok(())
        })();
        self.task.interp.retain_resident_code_mutation_retirement(
            dreamvm_interp::ResidentCodeMutationRetirement::OwnedBuildRecipe(
                owned.expect("yielding return retains original roles on every result"),
                plan.expect("yielding return retains its original recipe on every result"),
            ),
        );
        result
    }

    fn install_match_spec_diagnostic_bytes(
        &mut self,
        bytes: &[u8],
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .publish_selected_match_spec_diagnostic_bytes(bytes)
    }

    fn install_return_root(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let target = self
            .task
            .interp
            .prepare_resident_yielding_build_target(dreamvm_error::YieldingBuildTarget::Return)?;
        self.task.interp.validate_resident_yielding_roots(&[root])?;
        self.task
            .interp
            .publish_resident_yielding_return_root(target, root);
        Ok(())
    }

    fn install_badarg(&mut self) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.task.interp.publish_resident_yielding_guard_failure()? {
            return Ok(());
        }
        if self.install_bif_exception("badarg", 3, None)? {
            return Ok(());
        }
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
            let roles = builder.tuple(&[reason])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_exception_plan(
            plan,
            &[],
            dreamvm_error::ResidentExceptionInstallMetadata::yielding_badarg(),
        )
    }

    fn install_badopt(&mut self) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.task.interp.publish_resident_yielding_guard_failure()? {
            return Ok(());
        }
        if self.install_bif_exception("badarg", 3, Some("badopt"))? {
            return Ok(());
        }
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
            let cause = builder.atom(erly_symbols::Atom::known("badopt"))?;
            let module = builder.atom(erly_symbols::Atom::known("erl_erts_errors"))?;
            let error_info = builder.ordered_atom_map(&[
                (erly_symbols::Atom::known("cause"), cause),
                (erly_symbols::Atom::known("module"), module),
            ])?;
            let roles = builder.tuple(&[reason, error_info])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_exception_plan(
            plan,
            &[],
            dreamvm_error::ResidentExceptionInstallMetadata::yielding_badopt(),
        )
    }

    fn install_system_limit(&mut self) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.task.interp.resident_yielding_is_call_trace()
            || self.task.interp.resident_yielding_is_match_spec_test()
        {
            return Err(dreamvm_error::YieldingResumeFailure::Build);
        }
        if self.task.interp.publish_resident_yielding_guard_failure()? {
            return Ok(());
        }
        if self.install_bif_exception("system_limit", 15, None)? {
            return Ok(());
        }
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let reason = builder.atom(erly_symbols::Atom::known("system_limit"))?;
            let roles = builder.tuple(&[reason])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_exception_plan(
            plan,
            &[],
            dreamvm_error::ResidentExceptionInstallMetadata::yielding_error(),
        )
    }

    fn install_error_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self
            .task
            .interp
            .publish_selected_call_trace_yielding_exception()?
            || self
                .task
                .interp
                .publish_selected_match_spec_yielding_exception()?
        {
            return Ok(());
        }
        // `raise_error` selects the raw reason graph, not a tuple of
        // exception roles. Publish it whole into the single value role;
        // compound reasons must not be unpacked as the role envelope.
        let built = self.build_plan(plan, local_roots)?;
        let owner_nil = self.heap_scope.nil();
        let mut installed = [owner_nil; dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY];
        built.publish_into(&mut installed[0]);
        let exception = dreamvm_error::ResidentExceptionInstallMetadata::yielding_error()
            .finish_installed(installed, owner_nil);
        self.task.interp.install_resident_exception(exception);
        Ok(())
    }

    fn install_crypto_hash_nif_error(
        &mut self,
        kind: dreamvm_error::CryptoHashNifErrorKind,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        // One-shot and streaming failures share the same exact argument-root
        // and private-NIF identity check before any reason graph is built.
        let Some((bif, argument_roots)) = self.task.interp.resident_yielding_bif_origin() else {
            return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
        };
        let entry = self
            .task
            .interp
            .bif_table
            .as_deref()
            .and_then(|table| table.entry_view(bif))
            .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        if entry.module != "crypto"
            || entry.function != kind.function()
            || entry.arity != kind.arity()
            || entry.visibility != dreamvm_bif_traits::BifVisibility::PrivateNif
            || entry.native_impl != "dreamvm-bif-crypto"
            || usize::try_from(entry.arity).ok() != Some(argument_roots.len())
        {
            return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
        }

        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(argument_roots.len())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        arguments.extend_from_slice(argument_roots);

        let arity = arguments.len();
        let plan = PreparedTermBuildPlan::build(arity, move |builder, roots| {
            let mut args = builder.nil()?;
            for ordinal in (0..arity).rev() {
                let argument = selected_existing_build_root(builder, roots, ordinal)?;
                args = builder.cons(argument, args)?;
            }
            let c_argument = builder.small(kind.c_argument())?;
            let c_file_name = selected_static_charlist(builder, "hash.c")?;
            let c_file_line = builder.small(kind.c_line())?;
            let details = builder.ordered_atom_map(&[
                (erly_symbols::Atom::known("c_file_line_num"), c_file_line),
                (erly_symbols::Atom::known("c_file_name"), c_file_name),
                (erly_symbols::Atom::known("c_function_arg_num"), c_argument),
            ])?;
            let reason_id = builder.atom(erly_symbols::Atom::known(kind.reason_id()))?;
            let message = selected_static_charlist(builder, kind.message())?;
            let reason = builder.tuple(&[reason_id, details, message])?;
            let module = builder.atom(erly_symbols::Atom::known("crypto"))?;
            let function = builder.atom(erly_symbols::Atom::known(kind.function()))?;
            let roles = builder.tuple(&[reason, module, function, args])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        #[cfg(feature = "test-observability")]
        {
            TEST_SELECTED_CRYPTO_HASH_NIF_ERROR_ATTEMPTS
                .with(|attempts| attempts.set(attempts.get().saturating_add(1)));
            if take_test_selected_crypto_hash_nif_error_refusal() {
                return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
            }
        }
        self.install_exception_plan(
            plan,
            &arguments,
            dreamvm_error::ResidentExceptionInstallMetadata::crypto_private_nif_error(false),
        )
    }

    fn install_inet_stats_function_clause(
        &mut self,
        tail: dreamvm_error::YieldingRootId,
        kind: dreamvm_error::InetStatsFunctionClauseKind,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let plan = self
            .task
            .interp
            .prepare_inet_stats_function_clause_plan(kind)?;
        let metadata = dreamvm_error::ResidentExceptionInstallMetadata::function_clause_with_captured_stacktrace();
        match kind {
            dreamvm_error::InetStatsFunctionClauseKind::Argument => {
                // The plan qualifier checks the exact inet:getstat/1,2 origin.
                // /1's default list occupies an existing inventoried root;
                // /2 retains the original Stats argument at that same boundary.
                let (_, arguments) = self
                    .task
                    .interp
                    .resident_yielding_bif_origin()
                    .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
                let socket = arguments
                    .first()
                    .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
                let roots = [*socket, tail];
                self.install_exception_plan(plan, &roots, metadata)
            }
            dreamvm_error::InetStatsFunctionClauseKind::ImproperTail { .. } => {
                self.install_exception_plan(plan, &[tail], metadata)
            }
        }
    }

    fn install_inet_options_function_clause(
        &mut self,
        tail: dreamvm_error::YieldingRootId,
        kind: dreamvm_error::InetOptionsFunctionClauseKind,
        encoded_arities: &[u8],
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let plan = self
            .task
            .interp
            .prepare_inet_options_function_clause_plan(kind, encoded_arities)?;
        let metadata = dreamvm_error::ResidentExceptionInstallMetadata::function_clause_with_captured_stacktrace();
        match kind {
            dreamvm_error::InetOptionsFunctionClauseKind::Argument => {
                let (_, arguments) = self
                    .task
                    .interp
                    .resident_yielding_bif_origin()
                    .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
                let socket = arguments
                    .first()
                    .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
                let roots = [*socket, tail];
                self.install_exception_plan(plan, &roots, metadata)
            }
            dreamvm_error::InetOptionsFunctionClauseKind::ImproperTail => {
                self.install_exception_plan(plan, &[tail], metadata)
            }
        }
    }

    fn install_memory_function_clause(
        &mut self,
        tail: dreamvm_error::YieldingRootId,
        record: dreamvm_error::YieldingMemoryRecord,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let plan = self
            .task
            .interp
            .prepare_memory_function_clause_plan(record)?;
        self.install_exception_plan(
            plan,
            &[tail],
            dreamvm_error::ResidentExceptionInstallMetadata::function_clause_with_captured_stacktrace(),
        )
    }

    fn install_length_badarg(
        &mut self,
        original: dreamvm_error::YieldingRootId,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.task.interp.publish_resident_yielding_guard_failure()? {
            return Ok(());
        }
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let original = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let nil = builder.nil()?;
            let args = builder.cons(original, nil)?;
            let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
            let module = builder.atom(erly_symbols::Atom::known("erlang"))?;
            let function = builder.atom(erly_symbols::Atom::known("length"))?;
            let key = builder.atom(erly_symbols::Atom::known("module"))?;
            let error_module = builder.atom(erly_symbols::Atom::known("erl_erts_errors"))?;
            let error_info = builder.singleton_map(key, error_module)?;
            let roles = builder.tuple(&[reason, module, function, args, error_info])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_exception_plan(
            plan,
            &[original],
            dreamvm_error::ResidentExceptionInstallMetadata::bif_badarg_with_synthetic_frame(),
        )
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
    recipe: dreamvm_nif::SelectedEncodeRecipe,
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
    shutdown_authority: KernelShutdownAuthority,
    /// Narrow VM identity and registered-name authority borrowed by each slot.
    pub(crate) services: ProcessServices,
    atom_table: Arc<AtomTable>,
    host_op_tx: std::sync::mpsc::Sender<HostOp>,
    host_op_rx: std::sync::mpsc::Receiver<HostOp>,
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
    query_tx: std::sync::mpsc::Sender<SubstrateQuery>,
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
    #[cfg(test)]
    native_gc_owner_proof_checks: u64,
    eval_pending: EvalPending,
    live_node: LiveNodeIdentity,
    external_ingress_notify: Arc<tokio::sync::Notify>,
    reply_scope: ReplyScope,
    resource_owner_registry: Arc<ResourceOwnerRegistry>,
    /// VM-wide collection totals used by BEAM-visible system GC requests.
    ///
    /// Native-only kernels cannot receive `erts_internal` system tasks. In a
    /// BEAM scheduler this handle is replaced with the environment's shared
    /// accounting object before the kernel is driven.
    #[cfg(feature = "beam")]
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
    senders: Vec<std::sync::mpsc::Sender<SubstrateQuery>>,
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
                || resident.process().busy_port_send != Some(request)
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
        let (query_tx, query_rx) = std::sync::mpsc::channel();
        let (spawn_child_tx, spawn_child_rx) = std::sync::mpsc::channel();

        let selected_ingress_gate = dreamvm_node_substrate::SelectedIngressGate::new();
        Self {
            state,
            residents,
            shutdown_authority: KernelShutdownAuthority::Standalone,
            services,
            atom_table,
            host_op_tx,
            host_op_rx,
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
            spawn_child_tx,
            spawn_child_rx,
            #[cfg(feature = "beam")]
            retained_spawn_child_request: None,
            host_attachments: HostAttachmentStore::new(identity_domain.clone()),
            #[cfg(feature = "beam")]
            file_device_service: None,
            fibers: NativeFiberRegistry::new(identity_domain.clone()),
            #[cfg(test)]
            native_gc_owner_proof_checks: 0,
            eval_pending: Arc::new(std::sync::Mutex::new(HashMap::new())),
            live_node,
            external_ingress_notify: Arc::new(tokio::sync::Notify::new()),
            reply_scope,
            resource_owner_registry: Arc::new(ResourceOwnerRegistry::new(identity_domain)),
            #[cfg(feature = "beam")]
            gc_accounting: Arc::new(dreamvm_gc::GcAccounting::new()),
            #[cfg(feature = "beam")]
            vm_registries: None,
            #[cfg(feature = "beam")]
            selected_tracer_runtime: None,
            #[cfg(feature = "beam")]
            exclusive_trace_probe: None,
            #[cfg(feature = "beam")]
            persistent_term_table: None,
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
        let resident = seat.install();
        assert!(publication.try_publish(), "runtime helper PID publication");
        let _ = resident.commit();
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

    /// Withdraw one complete ordinary BEAM owner after admitting all source
    /// inverse and transport storage. Explicit bindings must request the exact
    /// destination; ordinary evacuation continues to select unbound owners.
    /// No worker lease leaves this home.
    #[cfg(feature = "beam")]
    fn begin_resident_owner_transfer(
        &mut self,
        home: &mut crate::offline_evacuation::MigrationHome,
        pid: DreamPid,
        destination: usize,
        halt: &crate::environment::SharedHaltCell,
    ) -> Result<bool, ()> {
        use crate::offline_evacuation::{
            MigrationEnvelope, MigrationOffer, SourceMigration, SourceMigrationPhase,
            SourceReseatProof,
        };
        if home.source.is_some() {
            return Ok(false);
        }
        if self
            .with_resident(
                &pid,
                dreamvm_process::Process::has_selected_receive_trace_holder,
            )
            .unwrap_or(false)
        {
            // Do not prepare arrival/timer withdrawal while this home still
            // owns the receiver's admitted trace batch. General Service can
            // settle it locally before the original nomination retries.
            return Err(());
        }
        let directory = self.state.pid_directory_handle();
        let route = directory.resolve_route(&pid).map_err(|_| ())?;
        let sender = home.routes.get(destination).ok_or(())?.sender.clone();
        let wake = Arc::clone(&home.routes.get(destination).ok_or(())?.wake);
        let batch = dreamvm_resources::cross_sched::PreparedOwnedBatch::try_with_capacity(1)
            .map_err(|_| ())?;
        let reply = home.prepare_reply()?;
        let ingress = route.open_arrival_ingress().map_err(|_| ())?;
        let fence = self
            .residents
            .with_resident_mut(&pid, |process| {
                self.state
                    .prepare_owner_transfer_timer_cancellations(process)?;
                let claim = process.take_arrival_owner_claim();
                let fence = ingress.prepare_owner_transfer(claim.as_ref());
                if let Some(claim) = claim {
                    process.restore_arrival_owner_claim(claim);
                }
                fence
            })
            .map_err(|_| ())?
            .ok_or(())??;
        let storage = self
            .residents
            .prepare_migration_body_owner_storage(&route, self.state.term_domain_lease())
            .map_err(|_| ())?;
        let (source, body) = self.residents.withdraw_migration(&route).map_err(|_| ())?;
        // Withdrawal and this observation occur without any callback or Store
        // mutation between them, so they name the same original placeholder.
        let origin = self
            .residents
            .prepare_migration_pending_origin(&source)
            .expect("an exact withdrawal retains its original pending origin");
        let membership = source.membership();
        let prepared = self.residents.prepare_migration_body_owner_transfer(
            &source,
            body,
            storage,
            self.state.term_domain_lease(),
            |parts, admission| {
                admit_beam_owner_transfer_inventory(
                    &self.state,
                    &self.host_attachments,
                    &self.fibers,
                    parts,
                    admission,
                )
            },
        );
        let (flight, inverse) = match prepared {
            Ok(prepared) => prepared,
            Err((error, body, storage)) => {
                tracing::debug!(
                    ?error,
                    "owner transfer preparation retained the original body"
                );
                home.source = Some(SourceMigration {
                    seat: Some(source),
                    phase: SourceMigrationPhase::Reseat {
                        body,
                        proof: SourceReseatProof::Unstarted { route, fence },
                    },
                });
                drop(storage);
                return Err(());
            }
        };
        // All owning values stay outside the halt mutex until admission. A
        // rejected halt boundary leaves the exact sealed flight unstarted.
        let mut fence = Some(fence);
        let mut flight = Some(flight);
        let mut origin = Some(origin);
        let mut reply = Some(reply);
        let mut batch = Some(batch);
        let mut publication = None;
        home.source = Some(SourceMigration {
            seat: Some(source),
            phase: SourceMigrationPhase::Awaiting(inverse),
        });
        let admitted = halt.admit_owner_handoff(|| {
            let migration = match directory.begin_owner_migration(
                route.clone(),
                destination,
                fence.take().expect("the original fence is admitted once"),
            ) {
                Ok(migration) => migration,
                Err((_error, retained)) => {
                    fence = Some(retained);
                    return false;
                }
            };
            let mut prepared = batch
                .take()
                .expect("the original offer storage is admitted once");
            prepared.push_prepared(MigrationEnvelope::Offer(MigrationOffer {
                flight: flight.take().expect("the original flight is admitted once"),
                migration,
                membership,
                origin: origin
                    .take()
                    .expect("the original pending origin is admitted once"),
                reply: reply
                    .take()
                    .expect("the original reply storage is admitted once"),
            }));
            if let Some(router) = &self.host_op_router {
                router.activity.record(router.home);
            }
            publication = Some(sender.commit_prepared(prepared));
            true
        });
        if admitted != Some(true) {
            let source = home
                .source
                .take()
                .expect("unpublished custody retains its source");
            let SourceMigrationPhase::Awaiting(inverse) = source.phase else {
                unreachable!("unpublished custody retains its original inverse")
            };
            home.source = Some(SourceMigration {
                seat: source.seat,
                phase: SourceMigrationPhase::Restore {
                    custody: crate::resident_store::ResidentBodyOwnerRefusedCustody::Transfer(
                        flight.take().expect("refusal retains the original flight"),
                    ),
                    inverse,
                    proof: SourceReseatProof::Unstarted {
                        route,
                        fence: fence.take().expect("refusal retains the original fence"),
                    },
                },
            });
            return Err(());
        }
        match publication.expect("an admitted movement retains its queue outcome") {
            Ok(()) => {
                wake.notify_one();
                Ok(true)
            }
            Err(mut batch) => {
                let Some(MigrationEnvelope::Offer(offer)) = batch.pop_prepared() else {
                    unreachable!("the original offer batch retains exactly one offer")
                };
                let source = home
                    .source
                    .take()
                    .expect("the offer retains source inverse custody");
                let SourceMigrationPhase::Awaiting(inverse) = source.phase else {
                    unreachable!("an unpublished offer retains its original inverse")
                };
                home.source = Some(SourceMigration {
                    seat: source.seat,
                    phase: SourceMigrationPhase::Restore {
                        custody: crate::resident_store::ResidentBodyOwnerRefusedCustody::Transfer(
                            offer.flight,
                        ),
                        inverse,
                        proof: SourceReseatProof::Moving(offer.migration),
                    },
                });
                Err(())
            }
        }
    }

    #[cfg(feature = "beam")]
    fn advance_offline_source_transfer(
        &mut self,
        home: &mut crate::offline_evacuation::MigrationHome,
    ) -> bool {
        use crate::offline_evacuation::{SourceMigrationPhase, SourceReseatProof};
        let Some(mut source) = home.source.take() else {
            return false;
        };
        match source.phase {
            SourceMigrationPhase::Awaiting(inverse) => {
                source.phase = SourceMigrationPhase::Awaiting(inverse);
                home.source = Some(source);
                false
            }
            SourceMigrationPhase::CommitAck { ack, inverse } => {
                let seat = source
                    .seat
                    .take()
                    .expect("an ACK retains its exact source placeholder");
                match self.residents.commit_migration(seat, ack) {
                    Ok(()) => {
                        drop(inverse);
                        true
                    }
                    Err((_error, seat, ack)) => {
                        source.seat = Some(seat);
                        source.phase = SourceMigrationPhase::CommitAck { ack, inverse };
                        home.source = Some(source);
                        false
                    }
                }
            }
            SourceMigrationPhase::Restore {
                custody,
                inverse,
                proof,
            } => match custody.into_original_transfer(self.state.term_domain_lease()) {
                Ok(flight) => match flight
                    .restore_owner_transfer_to_source(self.state.term_domain_lease(), inverse)
                {
                    Ok(body) => {
                        source.phase = SourceMigrationPhase::Reseat { body, proof };
                        home.source = Some(source);
                        true
                    }
                    Err((error, custody, inverse)) => {
                        tracing::debug!(?error, "source owner restore retained original custody");
                        source.phase = SourceMigrationPhase::Restore {
                            custody,
                            inverse,
                            proof,
                        };
                        home.source = Some(source);
                        false
                    }
                },
                Err((_error, custody)) => {
                    source.phase = SourceMigrationPhase::Restore {
                        custody,
                        inverse,
                        proof,
                    };
                    home.source = Some(source);
                    false
                }
            },
            SourceMigrationPhase::Reseat { body, proof } => {
                let seat = source
                    .seat
                    .take()
                    .expect("source refill retains its original placeholder");
                match proof {
                    SourceReseatProof::Unstarted { route, fence } => {
                        match self.residents.abort_prepared_migration(seat, body, &route) {
                            Ok(()) => {
                                drop(fence);
                                true
                            }
                            Err((_error, seat, body)) => {
                                source.seat = Some(seat);
                                source.phase = SourceMigrationPhase::Reseat {
                                    body,
                                    proof: SourceReseatProof::Unstarted { route, fence },
                                };
                                home.source = Some(source);
                                false
                            }
                        }
                    }
                    SourceReseatProof::Moving(mut migration) => {
                        let installed = match migration.prepare_source_restoration() {
                            Ok(restoration) => {
                                match self.residents.restore_migration_gated(
                                    seat,
                                    body,
                                    &restoration,
                                ) {
                                    Ok(restored) => {
                                        restoration.publish();
                                        Ok(restored)
                                    }
                                    Err((_error, seat, body)) => Err((seat, body)),
                                }
                            }
                            Err(_) => Err((seat, body)),
                        };
                        match installed {
                            Ok(restoration) => {
                                source.phase = SourceMigrationPhase::FinishArrival {
                                    restoration,
                                    migration,
                                };
                                home.source = Some(source);
                                true
                            }
                            Err((seat, body)) => {
                                source.seat = Some(seat);
                                source.phase = SourceMigrationPhase::Reseat {
                                    body,
                                    proof: SourceReseatProof::Moving(migration),
                                };
                                home.source = Some(source);
                                false
                            }
                        }
                    }
                }
            }
            SourceMigrationPhase::FinishArrival {
                restoration,
                mut migration,
            } => {
                match self
                    .residents
                    .finish_migration_restoration(restoration, &mut migration)
                {
                    Ok(()) => true,
                    Err((_error, restoration)) => {
                        source.phase = SourceMigrationPhase::FinishArrival {
                            restoration,
                            migration,
                        };
                        home.source = Some(source);
                        false
                    }
                }
            }
        }
    }

    #[cfg(feature = "beam")]
    fn drain_offline_migration_lane(
        &mut self,
        home: &mut crate::offline_evacuation::MigrationHome,
    ) -> bool {
        use crate::offline_evacuation::{
            MigrationEnvelope, SourceMigration, SourceMigrationPhase, SourceReseatProof,
            TargetMigration,
        };
        let mut progressed = false;
        for _ in 0..64 {
            let Some(entry) = home.receiver.take_front() else {
                break;
            };
            match entry {
                MigrationEnvelope::Offer(offer) => {
                    if home.target.is_some() {
                        home.receiver.restore_front(MigrationEnvelope::Offer(offer));
                        break;
                    }
                    home.target = Some(TargetMigration::Offer(offer));
                    progressed = true;
                }
                entry => {
                    let Some(source) = home.source.take() else {
                        home.receiver.restore_front(entry);
                        break;
                    };
                    let SourceMigrationPhase::Awaiting(inverse) = source.phase else {
                        home.source = Some(source);
                        home.receiver.restore_front(entry);
                        break;
                    };
                    let phase = match entry {
                        MigrationEnvelope::Installed(ack) => {
                            SourceMigrationPhase::CommitAck { ack, inverse }
                        }
                        MigrationEnvelope::Refused { flight, migration } => {
                            SourceMigrationPhase::Restore {
                                custody:
                                    crate::resident_store::ResidentBodyOwnerRefusedCustody::Transfer(
                                        flight,
                                    ),
                                inverse,
                                proof: SourceReseatProof::Moving(migration),
                            }
                        }
                        MigrationEnvelope::Offer(_) => {
                            unreachable!("offers retain their target custody")
                        }
                    };
                    home.source = Some(SourceMigration {
                        seat: source.seat,
                        phase,
                    });
                    progressed = true;
                }
            }
        }
        progressed
    }

    #[cfg(feature = "beam")]
    fn advance_offline_target_transfer(
        &mut self,
        home: &mut crate::offline_evacuation::MigrationHome,
    ) -> bool {
        use crate::offline_evacuation::{MigrationEnvelope, TargetMigration};
        let Some(target) = home.target.take() else {
            return false;
        };
        match target {
            TargetMigration::Reply(reply) => match reply.retry(
                self.host_op_router
                    .as_ref()
                    .map(|router| router.activity.as_ref()),
                home.home,
            ) {
                Ok(()) => true,
                Err(reply) => {
                    home.target = Some(TargetMigration::Reply(reply));
                    false
                }
            },
            TargetMigration::Undo {
                custody,
                migration,
                reply,
            } => match custody.into_original_transfer(self.state.term_domain_lease()) {
                Ok(flight) => {
                    match reply.complete(
                        MigrationEnvelope::Refused { flight, migration },
                        self.host_op_router
                            .as_ref()
                            .map(|router| router.activity.as_ref()),
                        home.home,
                    ) {
                        Ok(()) => true,
                        Err(reply) => {
                            home.target = Some(TargetMigration::Reply(reply));
                            false
                        }
                    }
                }
                Err((_error, custody)) => {
                    home.target = Some(TargetMigration::Undo {
                        custody,
                        migration,
                        reply,
                    });
                    false
                }
            },
            TargetMigration::FinishArrival {
                installation,
                mut migration,
                reply,
            } => {
                match self
                    .residents
                    .finish_migration_installation(installation, &mut migration)
                {
                    Ok(ack) => match reply.complete(
                        MigrationEnvelope::Installed(ack),
                        self.host_op_router
                            .as_ref()
                            .map(|router| router.activity.as_ref()),
                        home.home,
                    ) {
                        Ok(()) => true,
                        Err(reply) => {
                            home.target = Some(TargetMigration::Reply(reply));
                            false
                        }
                    },
                    Err((_error, installation)) => {
                        home.target = Some(TargetMigration::FinishArrival {
                            installation,
                            migration,
                            reply,
                        });
                        false
                    }
                }
            }
            TargetMigration::Offer(offer) => {
                let crate::offline_evacuation::MigrationOffer {
                    flight,
                    mut migration,
                    membership,
                    origin,
                    reply,
                } = offer;
                let installed = match migration.prepare_activation() {
                    Ok(activation) => {
                        match self.residents.prepare_migration_flight_seat(
                            &activation,
                            &flight,
                            membership,
                        ) {
                            Ok(seat) => {
                                match seat.restore_and_install(
                                    flight,
                                    self.state.term_domain_lease(),
                                    &origin,
                                    activation,
                                ) {
                                    Ok(installation) => Ok(installation),
                                    Err((error, custody, activation)) => {
                                        tracing::debug!(
                                            ?error,
                                            "target owner restore retained original custody"
                                        );
                                        drop(activation);
                                        Err(custody)
                                    }
                                }
                            }
                            Err(_) => {
                                drop(activation);
                                Err(crate::resident_store::ResidentBodyOwnerRefusedCustody::Transfer(flight))
                            }
                        }
                    }
                    Err(_) => Err(
                        crate::resident_store::ResidentBodyOwnerRefusedCustody::Transfer(flight),
                    ),
                };
                home.target = Some(match installed {
                    Ok(installation) => TargetMigration::FinishArrival {
                        installation,
                        migration,
                        reply,
                    },
                    Err(custody) => TargetMigration::Undo {
                        custody,
                        migration,
                        reply,
                    },
                });
                true
            }
        }
    }

    /// Drive original owner-transfer custody outside every execution lease.
    #[cfg(feature = "beam")]
    pub(crate) fn service_offline_owner_transfers(
        &mut self,
        allow_new_withdrawal: bool,
        halt: &crate::environment::SharedHaltCell,
    ) {
        let Some(mut home) = self.migration_home.take() else {
            return;
        };
        for _ in 0..4 {
            let progressed = self.drain_offline_migration_lane(&mut home)
                | self.advance_offline_target_transfer(&mut home)
                | self.advance_offline_source_transfer(&mut home);
            if !progressed {
                break;
            }
        }
        let online = self
            .vm_registries
            .as_ref()
            .map(|vm| vm.online_schedulers.load(Ordering::Acquire))
            .unwrap_or(1);
        if halt.is_pending() {
            // Halt cancels unstarted handoffs. These nominations own only PID
            // transport; the original bodies remain under ordinary shutdown.
            // A temporary trace pause retains requests instead.
            home.binding_nominations.clear();
        }
        if allow_new_withdrawal
            && home.source.is_none()
            && let Some(pid) = home.binding_nominations.pop_front()
        {
            match self.residents.binding_migration_destination(&pid) {
                Ok(Some(destination)) => {
                    let retry = self
                        .begin_resident_owner_transfer(&mut home, pid.clone(), destination, halt)
                        .is_err();
                    // A pre-withdrawal refusal leaves no source custody. Its
                    // reserved FIFO slot retains the original nomination.
                    if retry && home.source.is_none() {
                        home.binding_nominations.push_front(pid);
                    }
                }
                Err(_) => home.binding_nominations.push_front(pid),
                Ok(None) => {} // The original process already closed or settled.
            }
        }
        if allow_new_withdrawal
            && self.online_transitions.is_some()
            && home.home >= online
            && home.source.is_none()
            && let Ok(Some(pid)) = self.residents.migration_candidate()
        {
            let _ = self.begin_resident_owner_transfer(&mut home, pid, 0, halt);
        }
        if !home.has_pending_custody()
            && let Some(transitions) = self.online_transitions.as_ref()
            && let Some(request) = transitions.home_request(home.home)
        {
            let ready = home.home < request.target()
                || matches!(self.residents.migration_candidate(), Ok(None));
            if ready {
                let _ = transitions.acknowledge_home(home.home, request);
            }
        }
        self.migration_home = Some(home);
    }

    #[cfg(feature = "beam")]
    pub(crate) fn has_pending_owner_transfer(&self) -> bool {
        self.migration_home
            .as_ref()
            .is_some_and(|home| home.has_pending_custody())
            || self.retained_spawn_child_request.is_some()
            || self
                .online_transitions
                .as_ref()
                .is_some_and(|owner| owner.has_pending_request())
            || (self.online_transitions.is_some()
                && self.vm_registries.as_ref().is_some_and(|vm| {
                    self.residents.home() >= vm.online_schedulers.load(Ordering::Acquire)
                })
                && matches!(
                    self.residents.migration_candidate(),
                    Ok(Some(_)) | Err(crate::resident_store::ResidentSeatError::RecoveryPending)
                ))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn install_migration_home(
        &mut self,
        home: Box<crate::offline_evacuation::MigrationHome>,
    ) {
        self.migration_home = Some(home);
    }

    #[cfg(feature = "beam")]
    pub(crate) fn install_online_transitions(
        &mut self,
        transitions: Arc<crate::offline_evacuation::SchedulerOnlineTransitions>,
    ) {
        self.online_transitions = Some(transitions);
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

    /// Keep a failed pre-seating apply's producer through original-owner exit.
    /// Dropping its transport would leave cancellation armed and could turn
    /// an orderly deferred terminal into an untrappable kill.
    #[cfg(feature = "beam")]
    pub(crate) fn select_process_apply_admission_incident(
        &mut self,
        pid: &DreamPid,
        ack: dreamvm_node_substrate::ProcessApplyAck,
        incident: Option<crate::host_attachment::HostPanic>,
    ) -> Result<ResidentTerminalStart, ResidentTerminalPrepareError> {
        // This guard outlives any loan below. When the original hook has
        // already run, or the resident has gone, Closed settles directly.
        let mut ack = TerminalApplyAckRetirement(Some(ack));
        let contained = incident.is_some();
        let mut terminal = self.select_resident_exit_with_mode(
            pid,
            ExitReason::SystemLimit,
            ResidentExitMode::Ordinary,
            incident,
            None,
        )?;
        match &mut terminal {
            ResidentTerminalStart::Ready(selected) => {
                selected.prepared.absorb_holder_drop_panic |= contained;
                assert!(selected.prepared.cleanup.native_apply_ack.is_none());
                selected.prepared.cleanup.native_apply_ack = ack.0.take();
            }
            ResidentTerminalStart::Prepared(prepared) => {
                prepared.prepared.absorb_holder_drop_panic |= contained;
            }
            ResidentTerminalStart::Missing => {}
            ResidentTerminalStart::Deferred => {
                if let Some(mut lease) = self
                    .residents
                    .lease_pid(pid)
                    .map_err(ResidentTerminalPrepareError::Resident)?
                {
                    match lease.body_mut().pending_owner_exit.as_mut() {
                        Some(PendingSelectedResidentTerminal::Admission(admission)) => {
                            admission.containment |= contained;
                            admission.install_apply_ack(ack.0.take().expect("original producer"));
                        }
                        Some(PendingSelectedResidentTerminal::Prepare {
                            prepared,
                            containment,
                            ..
                        }) => {
                            prepared.absorb_holder_drop_panic |= contained;
                            *containment |= contained;
                            assert!(prepared.cleanup.native_apply_ack.is_none());
                            prepared.cleanup.native_apply_ack = ack.0.take();
                        }
                        Some(PendingSelectedResidentTerminal::LivePanic { prepared, .. }) => {
                            prepared.absorb_holder_drop_panic |= contained;
                            assert!(prepared.cleanup.native_apply_ack.is_none());
                            prepared.cleanup.native_apply_ack = ack.0.take();
                        }
                        Some(PendingSelectedResidentTerminal::DeferredOverride { .. })
                        | Some(PendingSelectedResidentTerminal::PreparedContainment { .. }) => {}
                        None => {
                            assert!(
                                !lease.process().has_pending_owner_exit_reason(),
                                "an unnotified retained terminal reason owns its paired pending purpose"
                            );
                        }
                    }
                    lease.finish_parked();
                }
            }
        }
        Ok(terminal)
    }

    /// Coalesce one same-IP lexical semantic Service nomination.
    #[cfg(any(feature = "beam", test))]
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

    #[cfg(feature = "beam")]
    pub(crate) fn begin_process_apply(&mut self, pid: &DreamPid, generation: u64) -> bool {
        if let Some(directory_generation) =
            self.state.pid_directory_handle().directory_generation(pid)
        {
            self.release_runtime_host_gate_for_effect(pid, directory_generation);
        }
        self.host_attachments.begin_process_apply(pid, generation)
    }

    /// Borrow the actual original execution home for one unpublished apply bank.
    #[cfg(feature = "beam")]
    fn with_process_apply_scope(
        &mut self,
        pid: &DreamPid,
        action: impl FnOnce(
            &mut dreamvm_gc::ProcessTermScope<'_>,
            &dreamvm_term::SchedulerTermLease,
            RootScope<'_>,
            RootCountPlan,
        ) -> Result<
            dreamvm_interp::ProcessImpl<crate::LatencyPolicy>,
            ProcessApplyAdmissionFailure,
        >,
    ) -> Result<dreamvm_interp::ProcessImpl<crate::LatencyPolicy>, ProcessApplyAdmissionFailure>
    {
        if let Some(generation) = self.state.pid_directory_handle().directory_generation(pid) {
            self.release_runtime_host_gate_for_effect(pid, generation);
        }
        if let Some((directory, key)) = self.host_attachments.active_identity(pid) {
            let (state, residents, native_owner) = self
                .split_rust_host_gc_owner(pid, directory, RustHostEffectPurpose::Live)
                .map_err(|_| ProcessApplyAdmissionFailure::Closed)?;
            let Some(mut lease) = residents
                .lease_pid(pid)
                .map_err(|_| ProcessApplyAdmissionFailure::Closed)?
            else {
                return Err(ProcessApplyAdmissionFailure::Closed);
            };
            let term_lease = state.term_domain_lease();
            let result = lease
                .with_rust_host_gc_scope(key, |process, mut heap, mut store| {
                    process
                        .prepare_native_process_dictionary()
                        .map_err(|_| ProcessApplyAdmissionFailure::Resources)?;
                    let plan = RootCountPlan::rust_host(process);
                    let roots = RootScope::split_rust_host(
                        process,
                        RustHostResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store: store.reborrow(),
                        },
                        native_owner.reborrow(),
                    );
                    action(&mut heap, term_lease, roots, plan)
                })
                .map_err(|_| ProcessApplyAdmissionFailure::Closed)?;
            lease.finish_parked();
            result
        } else {
            let (state, residents, absence) = self
                .split_resident_gc_owner(pid)
                .map_err(|_| ProcessApplyAdmissionFailure::Closed)?;
            let Some(mut lease) = residents
                .lease_pid(pid)
                .map_err(|_| ProcessApplyAdmissionFailure::Closed)?
            else {
                return Err(ProcessApplyAdmissionFailure::Closed);
            };
            let term_lease = state.term_domain_lease();
            let result = lease
                .with_active_beam(|scope| {
                    let (task, mut heap, store, mut resident) = scope.into_parts();
                    let fiber = resident.process().flags.is_fiber
                        && resident.process().pending_trap.is_some()
                        && task.process_apply_parent.is_none();
                    let callback = !resident.process().flags.is_fiber
                        && resident.process().pending_trap.is_none()
                        && (task.interp.has_parked_direct_process_bif_trap()
                            || task.has_pending_native_crash_report());
                    if !fiber && !callback {
                        return Err(ProcessApplyAdmissionFailure::Closed);
                    }
                    let (x_extent, y_extent) = task.interp.suspended_execution_root_extents();
                    let plan = RootCountPlan::running(
                        resident.process(),
                        &task.interp,
                        x_extent,
                        y_extent,
                        task.parked_apply_task(),
                    );
                    let mut task_roots = task.split_gc_roots();
                    let roots = RootScope::split_running(
                        resident.process_mut(),
                        &mut task_roots,
                        TaskNativeOwnerAuthority { absence },
                        x_extent,
                        y_extent,
                        BeamResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store,
                        },
                    );
                    action(&mut heap, term_lease, roots, plan)
                })
                .map_err(|_| ProcessApplyAdmissionFailure::Closed)?;
            lease.finish_parked();
            result
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_process_apply_interp(
        &mut self,
        pid: &DreamPid,
        arguments: Vec<OwnedTerm>,
    ) -> Result<dreamvm_interp::ProcessImpl<crate::LatencyPolicy>, ProcessApplyAdmissionFailure>
    {
        use dreamvm_gc::ProcessRegionOwnedTermImportBatchInstallPreparationFailure as ImportFailure;
        use dreamvm_interp::ProcessImpl;
        use dreamvm_term::OwnedTermImportBatchPreparationRejection as OwnedFailure;
        use dreamvm_term::RegionSetFragmentInstallRejection as InstallFailure;
        let atoms = Arc::clone(&self.atom_table);
        let argument_count = arguments.len();
        self.with_process_apply_scope(pid, |heap_scope, term_lease, roots, plan| {
            let mut interp =
                ProcessImpl::<crate::LatencyPolicy>::prepare_selected_spawn_in_term_scope(
                    pid.clone(),
                    heap_scope,
                    argument_count,
                )
                .ok_or(ProcessApplyAdmissionFailure::Resources)?;
            if argument_count != 0 {
                let mut retained_zero_roots = None;
                let mut arguments = Some(arguments);
                interp
                    .with_selected_spawn_argument_slots(argument_count, |outputs| {
                        let installer = heap_scope
                            .prepare_guarded_owned_term_import_batch_install(
                                term_lease,
                                &mut arguments,
                                |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                                outputs,
                                |admission| {
                                    let inventory = crate::root_inventory::RootInventory::admit(
                                        roots, plan, admission,
                                    )?;
                                    let (roots, zero_roots) =
                                        inventory.into_process_region_install_parts();
                                    retained_zero_roots = Some(zero_roots);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(
                                        roots,
                                    )
                                },
                            )
                            .map_err(|failure| match failure {
                                ImportFailure::Inventory(
                                    crate::root_inventory::RootInventoryAdmissionError::Allocation,
                                )
                                | ImportFailure::RootScratchAllocationFailure
                                | ImportFailure::OwnedTerm(OwnedFailure::Storage) => {
                                    ProcessApplyAdmissionFailure::Resources
                                }
                                ImportFailure::Inventory(
                                    crate::root_inventory::RootInventoryAdmissionError::Region {
                                        ..
                                    }
                                    | crate::root_inventory::RootInventoryAdmissionError::Inventory(
                                        _,
                                    ),
                                )
                                | ImportFailure::TermDomain(_)
                                | ImportFailure::OutputArity { .. } => {
                                    ProcessApplyAdmissionFailure::Incident(None)
                                }
                                ImportFailure::OwnedTerm(_) => {
                                    ProcessApplyAdmissionFailure::Arguments
                                }
                            })?;
                        let commit = installer.install_import_batch().map_err(|failure| {
                            if failure.retirement_incident {
                                ProcessApplyAdmissionFailure::Incident(None)
                            } else {
                                match failure.rejection {
                                    InstallFailure::Capacity
                                    | InstallFailure::YoungBinaryVHeapAccountingOverflow
                                    | InstallFailure::AllocationFailure => {
                                        ProcessApplyAdmissionFailure::Resources
                                    }
                                    InstallFailure::OwnerStorageInvariant
                                    | InstallFailure::PreparationPanicked
                                    | InstallFailure::TermDomain(_)
                                    | InstallFailure::Root { .. }
                                    | InstallFailure::ExportedRootCountMismatch { .. } => {
                                        ProcessApplyAdmissionFailure::Incident(None)
                                    }
                                    InstallFailure::DestinationVmMismatch
                                    | InstallFailure::SourceVmMismatch
                                    | InstallFailure::InvalidSource => {
                                        ProcessApplyAdmissionFailure::Arguments
                                    }
                                }
                            }
                        })?;
                        drop(retained_zero_roots);
                        if commit.retirement_incident {
                            return Err(ProcessApplyAdmissionFailure::Incident(None));
                        }
                        Ok(())
                    })
                    .ok_or(ProcessApplyAdmissionFailure::Incident(None))??;
            }
            Ok(interp)
        })
    }

    /// Admit one complete encoded MFA argument list into the original heap.
    #[cfg(feature = "beam")]
    pub(crate) fn prepare_process_encoded_apply_interp(
        &mut self,
        pid: &DreamPid,
        arity: usize,
        source: dreamvm_nif::SelectedEncodeSource,
        bridge: Option<(erly_symbols::Atom, erly_symbols::Atom)>,
    ) -> Result<dreamvm_interp::ProcessImpl<crate::LatencyPolicy>, ProcessApplyAdmissionFailure>
    {
        use ProcessApplyAdmissionFailure as Failure;
        use dreamvm_nif::SelectedEncodeRejection as EncodeFailure;

        // Borrow the source through encoding, keeping its destructor separate
        // from every formed owner and from the original resident lease.
        let encoding = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            source.prepare_in(self.state.identity_domain())
        }));
        let mut incident = None;
        let (owned, recipe, rejection) = match encoding {
            Ok(Ok(recipe)) => {
                let (owned, recipe) = recipe.into_parts();
                (Some(owned), Some(recipe), None)
            }
            Ok(Err(failure)) => {
                let (owned, rejection, panic) = failure.into_parts();
                incident = panic;
                let rejection = rejection.map(|rejection| match rejection {
                    EncodeFailure::Storage
                    | EncodeFailure::Plan(
                        dreamvm_term::RegionSetTermBuildRejection::Allocation
                        | dreamvm_term::RegionSetTermBuildRejection::Capacity,
                    ) => Failure::Resources,
                    _ => Failure::Arguments,
                });
                (Some(owned), None, rejection)
            }
            Err(panic) => {
                incident = Some(panic);
                (None, None, None)
            }
        };
        retain_first_panic(
            retire_selected_send_values(source).map_or(Ok(()), Err),
            &mut incident,
        );
        if incident.is_none() && rejection.is_none() {
            return self.prepare_process_recipe_apply_interp(pid, arity, owned, recipe, bridge);
        }
        retain_first_panic(
            retire_selected_send_values(owned).map_or(Ok(()), Err),
            &mut incident,
        );
        retain_first_panic(
            retire_selected_send_values(recipe).map_or(Ok(()), Err),
            &mut incident,
        );
        Err(match incident {
            Some(incident) => Failure::Incident(Some(incident)),
            None => rejection.expect("failed encoding retains its typed rejection"),
        })
    }

    /// Restore caller-sealed inert arguments into the original heap installer.
    #[cfg(feature = "beam")]
    pub(crate) fn prepare_process_prepared_apply_interp(
        &mut self,
        pid: &DreamPid,
        arity: usize,
        recipe: dreamvm_nif::SelectedEncodeRecipeTransfer,
        bridge: Option<(erly_symbols::Atom, erly_symbols::Atom)>,
    ) -> Result<dreamvm_interp::ProcessImpl<crate::LatencyPolicy>, ProcessApplyAdmissionFailure>
    {
        let (owned, recipe) = recipe.restore().into_parts();
        self.prepare_process_recipe_apply_interp(pid, arity, Some(owned), Some(recipe), bridge)
    }

    #[cfg(feature = "beam")]
    fn prepare_process_recipe_apply_interp(
        &mut self,
        pid: &DreamPid,
        arity: usize,
        mut owned: Option<Vec<dreamvm_term::OwnedTerm>>,
        mut recipe: Option<dreamvm_term::PreparedTermBuildPlan>,
        bridge: Option<(erly_symbols::Atom, erly_symbols::Atom)>,
    ) -> Result<dreamvm_interp::ProcessImpl<crate::LatencyPolicy>, ProcessApplyAdmissionFailure>
    {
        use ProcessApplyAdmissionFailure as Failure;
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_term::{
            OwnedTermImportBatchPreparationRejection as OwnedFailure,
            OwnedTermTermBuildPreparationRejection as BuildFailure,
            RegionSetFragmentInstallRejection as InstallFailure,
            RegionSetResidentListCell as ListCell,
            TermBuildPlanPreparationRejection as PlanFailure,
        };

        let mut incident = None;
        let transaction = {
            let atoms = Arc::clone(&self.atom_table);
            let prefix = bridge
                .map(|(module, function)| {
                    Ok::<_, Failure>((
                        atoms
                            .intern(module.as_str())
                            .map_err(|_| Failure::Resources)?,
                        atoms
                            .intern(function.as_str())
                            .map_err(|_| Failure::Resources)?,
                    ))
                })
                .transpose();
            match prefix {
                Err(failure) => Err(failure),
                Ok(prefix) => self.with_process_apply_scope(pid, |scope, term_lease, roots, plan| {
                    let output_count = if prefix.is_some() { 3 } else { arity };
                    let mut interp = dreamvm_interp::ProcessImpl::<crate::LatencyPolicy>::prepare_selected_spawn_in_term_scope(
                        pid.clone(), scope, output_count,
                    ).ok_or(Failure::Resources)?;
                    let mut zero_roots = None;
                    let installer = scope.prepare_guarded_owned_term_term_build(
                        term_lease, &mut owned, &mut recipe,
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                        |admission| {
                            let inventory = crate::root_inventory::RootInventory::admit(roots, plan, admission)?;
                            let (roots, zero) = inventory.into_process_region_install_parts();
                            zero_roots = Some(zero);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                        },
                    ).map_err(|failure| match failure {
                        PreparationFailure::Inventory(crate::root_inventory::RootInventoryAdmissionError::Allocation)
                        | PreparationFailure::RootScratchAllocationFailure
                        | PreparationFailure::Build(BuildFailure::OwnedTerm(OwnedFailure::Storage))
                        | PreparationFailure::Build(BuildFailure::Plan(PlanFailure::Allocation)) => Failure::Resources,
                        PreparationFailure::Build(BuildFailure::OwnedTerm(_)) => Failure::Arguments,
                        _ => Failure::Incident(None),
                    })?;
                    let commit = match installer.install_retaining_recipe() {
                        Ok((commit, source_owned, source_recipe)) => {
                            owned = Some(source_owned);
                            recipe = Some(source_recipe);
                            commit
                        }
                        Err(failure) => {
                            owned = Some(failure.owned);
                            recipe = Some(failure.plan);
                            return Err(if failure.failure.retirement_incident {
                                Failure::Incident(None)
                            } else {
                                match failure.failure.rejection {
                                    InstallFailure::Capacity | InstallFailure::YoungBinaryVHeapAccountingOverflow
                                    | InstallFailure::AllocationFailure => Failure::Resources,
                                    InstallFailure::DestinationVmMismatch | InstallFailure::SourceVmMismatch
                                    | InstallFailure::InvalidSource => Failure::Arguments,
                                    _ => Failure::Incident(None),
                                }
                            });
                        }
                    };
                    let (built, _, _, retirement_incident) = commit.into_parts();
                    if retirement_incident { return Err(Failure::Incident(None)); }
                    let mut list = scope.nil();
                    built.publish_into(&mut list);
                    interp.with_selected_spawn_argument_slots(output_count, |outputs| {
                        let mut tail = list;
                        let mut head = scope.nil();
                        {
                            let mut argument_slots = outputs.iter_mut();
                            for _ in 0..arity {
                                if scope.project_list_cell_into(&mut tail, &mut head)
                                    .map_err(|_| Failure::Incident(None))? != ListCell::Cons {
                                    return Err(Failure::Arguments);
                                }
                                if prefix.is_none() {
                                    *argument_slots.next().expect("admitted argument extent") = head;
                                }
                            }
                        }
                        if scope.project_list_cell_into(&mut tail, &mut head)
                            .map_err(|_| Failure::Incident(None))? != ListCell::Nil {
                            return Err(Failure::Arguments);
                        }
                        if let Some((module, function)) = &prefix {
                            outputs[0] = scope.atom(module).map_err(|_| Failure::Incident(None))?;
                            outputs[1] = scope.atom(function).map_err(|_| Failure::Incident(None))?;
                            outputs[2] = list;
                        }
                        Ok(())
                    }).ok_or(Failure::Incident(None))??;
                    drop(zero_roots);
                    Ok(interp)
                }),
            }
        };
        let transaction = match transaction {
            Err(Failure::Incident(panic)) => {
                retain_first_panic(panic.map_or(Ok(()), Err), &mut incident);
                Err(Failure::Incident(None))
            }
            result => result,
        };
        retain_first_panic(
            retire_selected_send_values(owned).map_or(Ok(()), Err),
            &mut incident,
        );
        retain_first_panic(
            retire_selected_send_values(recipe).map_or(Ok(()), Err),
            &mut incident,
        );
        if let Some(incident) = incident {
            Err(Failure::Incident(Some(incident)))
        } else {
            transaction
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_process_bridge_apply_interp(
        &mut self,
        pid: &DreamPid,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: Vec<OwnedTerm>,
    ) -> Result<dreamvm_interp::ProcessImpl<crate::LatencyPolicy>, ProcessApplyAdmissionFailure>
    {
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;
        use dreamvm_term::{
            OwnedTermImportBatchPreparationRejection as OwnedFailure,
            OwnedTermTermBuildPreparationRejection as BuildFailure,
            RegionSetFragmentInstallRejection as InstallFailure,
            TermBuildPlanPreparationRejection as PlanFailure,
        };
        let mut owned = Some(arguments);
        let prefix_count = match &target {
            dreamvm_messaging::ProcessApplyTarget::Mfa { .. } => 2,
            dreamvm_messaging::ProcessApplyTarget::Fun(_) => 1,
        };
        let entry_arity = prefix_count + 1;
        let mut target = Some(target);
        let mut recipe = None;
        let transaction = (|| {
            let arguments = owned
                .as_mut()
                .expect("original bridge argument source remains owned");
            let role_count = arguments
                .len()
                .checked_add(prefix_count)
                .ok_or(ProcessApplyAdmissionFailure::Resources)?;
            arguments
                .try_reserve(prefix_count)
                .map_err(|_| ProcessApplyAdmissionFailure::Resources)?;
            match target.take().expect("original bridge target remains owned") {
                dreamvm_messaging::ProcessApplyTarget::Mfa { module, function } => {
                    arguments.insert(0, OwnedTerm::portable_atom(function));
                    arguments.insert(0, OwnedTerm::portable_atom(module));
                }
                dreamvm_messaging::ProcessApplyTarget::Fun(fun) => arguments.insert(0, fun),
            }
            recipe = Some(
                PreparedTermBuildPlan::build(role_count, |builder, roots| {
                    let first =
                        builder.existing(roots.first().ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    let mut list = builder.nil()?;
                    for ordinal in (prefix_count..role_count).rev() {
                        let argument = builder.existing(roots.get(ordinal).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                        list = builder.cons(argument, list)?;
                    }
                    let entry_inputs = if prefix_count == 2 {
                        let function = builder.existing(roots.get(1).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                        builder.tuple(&[first, function, list])?
                    } else {
                        builder.tuple(&[first, list])?
                    };
                    builder.select_result(entry_inputs)
                })
                .map_err(|failure| match failure {
                    dreamvm_term::RegionSetTermBuildRejection::Allocation
                    | dreamvm_term::RegionSetTermBuildRejection::Capacity => {
                        ProcessApplyAdmissionFailure::Resources
                    }
                    _ => ProcessApplyAdmissionFailure::Incident(None),
                })?,
            );
            let atoms = Arc::clone(&self.atom_table);
            self.with_process_apply_scope(pid, |scope, term_lease, roots, plan| {
                let mut interp = dreamvm_interp::ProcessImpl::<crate::LatencyPolicy>::prepare_selected_spawn_in_term_scope(
                    pid.clone(), scope, entry_arity).ok_or(ProcessApplyAdmissionFailure::Resources)?;
                let mut zero_roots = None;
                let installer = scope.prepare_guarded_owned_term_term_build(
                    term_lease, &mut owned, &mut recipe,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    |admission| {
                        let inventory = crate::root_inventory::RootInventory::admit(roots, plan, admission)?;
                        let (roots, zero) = inventory.into_process_region_install_parts();
                        zero_roots = Some(zero);
                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                    },
                ).map_err(|failure| match failure {
                    PreparationFailure::Inventory(crate::root_inventory::RootInventoryAdmissionError::Allocation)
                    | PreparationFailure::RootScratchAllocationFailure
                    | PreparationFailure::Build(BuildFailure::OwnedTerm(OwnedFailure::Storage))
                    | PreparationFailure::Build(BuildFailure::Plan(PlanFailure::Allocation)) => ProcessApplyAdmissionFailure::Resources,
                    PreparationFailure::Build(BuildFailure::OwnedTerm(_)) => ProcessApplyAdmissionFailure::Arguments,
                    _ => ProcessApplyAdmissionFailure::Incident(None),
                })?;
                let commit = match installer.install_retaining_recipe() {
                    Ok((commit, source_owned, source_recipe)) => {
                        owned = Some(source_owned);
                        recipe = Some(source_recipe);
                        commit
                    }
                    Err(failure) => {
                        owned = Some(failure.owned);
                        recipe = Some(failure.plan);
                        return Err(if failure.failure.retirement_incident {
                            ProcessApplyAdmissionFailure::Incident(None)
                        } else {
                            match failure.failure.rejection {
                                InstallFailure::Capacity | InstallFailure::YoungBinaryVHeapAccountingOverflow
                                | InstallFailure::AllocationFailure => ProcessApplyAdmissionFailure::Resources,
                                InstallFailure::DestinationVmMismatch | InstallFailure::SourceVmMismatch
                                | InstallFailure::InvalidSource => ProcessApplyAdmissionFailure::Arguments,
                                _ => ProcessApplyAdmissionFailure::Incident(None),
                            }
                        });
                    }
                };
                let (built, _, _, incident) = commit.into_parts();
                if incident { return Err(ProcessApplyAdmissionFailure::Incident(None)); }
                let mut entry_inputs = scope.nil();
                built.publish_into(&mut entry_inputs);
                interp.with_selected_spawn_argument_slots(entry_arity, |outputs| {
                    for (ordinal, output) in outputs.iter_mut().enumerate() {
                        if !scope.project_tuple_element_into(entry_inputs, ordinal, output)
                            .map_err(|_| ProcessApplyAdmissionFailure::Incident(None))? {
                            return Err(ProcessApplyAdmissionFailure::Incident(None));
                        }
                    }
                    Ok(())
                }).ok_or(ProcessApplyAdmissionFailure::Incident(None))??;
                drop(zero_roots);
                Ok(interp)
            })
        })();
        let recipe_incident = retire_selected_device_apply_attempt(&mut owned, &mut recipe);
        let target_incident = retire_selected_send_values(target);
        if let Some(incident) = target_incident {
            return Err(ProcessApplyAdmissionFailure::Incident(Some(incident)));
        }
        if recipe_incident {
            return Err(ProcessApplyAdmissionFailure::Incident(None));
        }
        transaction
    }

    #[cfg(feature = "beam")]
    pub(crate) fn enter_callback_apply(
        &mut self,
        pid: &DreamPid,
        task: crate::Task<crate::LatencyPolicy>,
        resume: dreamvm_process::SelectedProcessApplyContinuation,
    ) -> Result<
        (),
        (
            dreamvm_messaging::ProcessApplyError,
            dreamvm_process::SelectedProcessApplyContinuation,
        ),
    > {
        match self.enter_process_apply_child(
            pid,
            task,
            crate::task::ProcessApplyResume::Native(resume),
        ) {
            Ok(()) => Ok(()),
            Err((error, crate::task::ProcessApplyResume::Native(resume))) => Err((error, resume)),
            Err(_) => unreachable!("native entry retains native continuation"),
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn enter_process_apply_child(
        &mut self,
        pid: &DreamPid,
        task: crate::Task<crate::LatencyPolicy>,
        resume: crate::task::ProcessApplyResume,
    ) -> Result<
        (),
        (
            dreamvm_messaging::ProcessApplyError,
            crate::task::ProcessApplyResume,
        ),
    > {
        use dreamvm_messaging::ProcessApplyError;
        let mut task_storage = Vec::new();
        let mut parent_storage = Vec::new();
        if task_storage.try_reserve_exact(1).is_err()
            || parent_storage.try_reserve_exact(1).is_err()
            || task_storage.capacity() != 1
            || parent_storage.capacity() != 1
        {
            return Err((ProcessApplyError::Resources, resume));
        }
        let Ok(Some(mut lease)) = self.residents.lease_pid(pid) else {
            return Err((ProcessApplyError::Closed, resume));
        };
        let eligible = !lease.process().flags.is_fiber
            && lease.process().pending_trap.is_none()
            && lease
                .with_active_beam(|scope| {
                    let (caller, _, _, _) = scope.into_parts();
                    match &resume {
                        crate::task::ProcessApplyResume::Native(_) => {
                            caller.interp.has_parked_direct_process_bif_trap()
                        }
                        crate::task::ProcessApplyResume::DiagnosticQuery => {
                            caller.has_pending_native_crash_report()
                        }
                    }
                })
                .unwrap_or(false);
        if !eligible {
            lease.finish_parked();
            return Err((ProcessApplyError::Closed, resume));
        }
        lease.enter_callback_apply(task, task_storage, parent_storage, resume);
        assert!(lease.finish_queued(false));
        Ok(())
    }

    /// Invoke an owned native continuation only after original task restoration.
    #[cfg(feature = "beam")]
    pub(crate) fn finish_process_callback_apply(
        &mut self,
        pid: &DreamPid,
        result: dreamvm_messaging::ProcessApplyResult,
        resume: dreamvm_process::SelectedProcessApplyContinuation,
    ) {
        let recipe = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| resume(result)))
        {
            Ok(recipe) => recipe,
            Err(incident) => {
                let selected = self
                    .select_resident_exit_with_mode(
                        pid,
                        ExitReason::SystemLimit,
                        ResidentExitMode::Ordinary,
                        Some(incident),
                        None,
                    )
                    .expect("an original native callback retains its terminal owner");
                match selected {
                    ResidentTerminalStart::Ready(selected) => {
                        self.finish_selected_resident_terminal(selected)
                    }
                    ResidentTerminalStart::Prepared(prepared) => {
                        self.finish_prepared_selected_resident_terminal(prepared)
                    }
                    ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {}
                }
                return;
            }
        };
        let future: dreamvm_error::TrapFuture =
            Box::pin(async move { dreamvm_error::TrapCompletion::Resume(recipe) });
        let installed = {
            let mut context = ResidentCallbackContext {
                state: &mut self.state,
                residents: ResidentAccess::Unleased(&mut self.residents),
                current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
            };
            context.install_pending_direct_process_bif_trap(pid, future)
        };
        if let Err(future) = installed {
            let mut future = Some(future);
            if let Ok(Some(mut lease)) = self.residents.lease_pid(pid) {
                let installed = lease
                    .with_active_beam(|scope| {
                        let (task, _, _, _) = scope.into_parts();
                        if !task.interp.has_parked_direct_process_bif_trap() {
                            return false;
                        }
                        assert!(task.pending_resident_materialization.is_none());
                        task.pending_resident_materialization.set(Some(
                            crate::task::PendingResidentMaterialization::CallbackResume(
                                future.take().expect("one completed callback recipe"),
                            ),
                        ));
                        true
                    })
                    .unwrap_or(false);
                if installed {
                    lease.process_mut().status = ProcessStatus::Runnable;
                    assert!(lease.finish_queued(false));
                } else {
                    lease.finish_parked();
                }
            }
            if let Some(incident) = retire_selected_send_values(future) {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn enter_rust_apply(
        &mut self,
        pid: &DreamPid,
        mut task: crate::Task<crate::LatencyPolicy>,
        generation: u64,
        caught: bool,
        ack: dreamvm_node_substrate::ProcessApplyAck,
    ) -> Result<(), ()> {
        let mut task_storage = Vec::new();
        let mut parent_storage = Vec::new();
        if task_storage.try_reserve_exact(1).is_err()
            || parent_storage.try_reserve_exact(1).is_err()
            || task_storage.capacity() != 1
            || parent_storage.capacity() != 1
        {
            ack.complete(Err(dreamvm_node_substrate::ProcessApplyError::Resources));
            return Err(());
        }
        let Some((_, key)) = self.host_attachments.active_identity(pid) else {
            ack.complete(Err(dreamvm_node_substrate::ProcessApplyError::Closed));
            return Err(());
        };
        let Ok(Some(mut lease)) = self.residents.lease_pid(pid) else {
            ack.complete(Err(dreamvm_node_substrate::ProcessApplyError::Resources));
            return Err(());
        };
        let Some(home) = self.host_attachments.park_for_apply(pid, key) else {
            lease.finish_parked();
            ack.complete(Err(dreamvm_node_substrate::ProcessApplyError::Resources));
            return Err(());
        };
        task.interp.install_process_dictionary_for_home(
            lease.process_mut().take_native_process_dictionary(),
        );
        parent_storage.push(crate::task::ProcessApplyParent {
            home: crate::task::ProcessApplyHome::Rust {
                home,
                generation,
                ack,
            },
            caught,
            result: None,
        });
        let boxed_parent: Box<[crate::task::ProcessApplyParent; 1]> = parent_storage
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| panic!("one preadmitted parent slot"));
        task.process_apply_parent = Some(boxed_parent);
        lease.enter_rust_apply(key, task, task_storage);
        assert!(lease.finish_queued(false));
        Ok(())
    }

    /// Restore the original host before selecting its ordinary terminal.
    #[cfg(feature = "beam")]
    fn restore_rust_apply_for_terminal(
        &mut self,
        pid: &DreamPid,
    ) -> Result<Option<RestoredRustApplyTerminal>, ()> {
        let applied = matches!(
            self.residents
                .with_beam_task(pid, |task| { task.original_rust_apply_parent().is_some() }),
            Ok(Some(true))
        );
        if !applied {
            return Ok(None);
        }
        if !self.host_attachments.reserve_apply_restore() {
            return Err(());
        }
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .expect("original terminal resident")
        else {
            return Ok(None);
        };
        let original_status = lease.process().status.clone();
        let (mut task, mut parent) = lease.leave_rust_apply();
        lease
            .process_mut()
            .restore_native_process_dictionary(task.interp.take_process_dictionary_for_home());
        let crate::task::ProcessApplyHome::Rust { home, ack, .. } = parent.home else {
            unreachable!("only an opaque Rust parent enters native terminal restoration")
        };
        let mut cleanup = task.take_terminal_cleanup();
        cleanup.native_apply_ack = Some(ack);
        self.host_attachments.restore_after_apply(home);
        lease.process_mut().status = original_status;
        lease.finish_parked();
        let (reason, force_immediate, returned, containment_retirement, mut incident) =
            match parent.result.take() {
                Some(crate::task::ProcessApplySettlement::Terminal {
                    reason,
                    force_immediate,
                    containment_retirement,
                    completion,
                    incident,
                }) => {
                    cleanup.active_completion = Some(completion);
                    (
                        Some(reason),
                        force_immediate,
                        None,
                        containment_retirement,
                        incident,
                    )
                }
                Some(crate::task::ProcessApplySettlement::Returned(result)) => {
                    (None, false, Some(result), None, None)
                }
                None => (None, false, None, None, None),
            };
        if let Some(retirement) = containment_retirement {
            let crate::task::ProcessApplyPostpublicationRetirement { containment, trap } =
                retirement;
            if let Some(later) = retire_selected_send_values(trap) {
                retain_first_panic(Err(later), &mut incident);
            }
            if let Some(later) = retire_selected_send_values(containment) {
                retain_first_panic(Err(later), &mut incident);
            }
        }
        if let Some(later) = task.retire_apply_continuations() {
            retain_first_panic(Err(later), &mut incident);
        }
        if let Some(later) = retire_selected_send_values(task) {
            retain_first_panic(Err(later), &mut incident);
        }
        if let Some(later) = retire_selected_send_values(returned) {
            retain_first_panic(Err(later), &mut incident);
        }
        Ok(Some(RestoredRustApplyTerminal {
            cleanup,
            reason,
            force_immediate,
            incident,
        }))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn restore_process_apply_parent(&mut self, pid: &DreamPid) -> bool {
        let Ok(Some(Some((rust_parent, uncaught)))) = self.residents.with_beam_task(pid, |task| {
            let parent = &task.process_apply_parent.as_ref()?[0];
            let result = parent.result.as_ref()?;
            let rust_parent = parent.rust_home_key().is_some();
            let uncaught = matches!(result, crate::task::ProcessApplySettlement::Terminal { .. })
                && task.original_rust_apply_parent().is_some();
            Some((rust_parent, uncaught))
        }) else {
            return false;
        };
        if uncaught {
            if !self.advance_native_crash_report(pid).0 {
                self.nominate_pending_resident_service(pid, 0, dreamvm_timer::now_ms())
                    .expect("the original diagnostic retains its Service seat");
                return true;
            }
            let Ok(Some(restored)) = self.restore_rust_apply_for_terminal(pid) else {
                if let Ok(Some(mut lease)) = self.residents.lease_pid(pid) {
                    lease.process_mut().status = ProcessStatus::Runnable;
                    assert!(lease.finish_queued(false));
                }
                return false;
            };
            let RestoredRustApplyTerminal {
                cleanup,
                reason,
                force_immediate,
                incident,
            } = restored;
            let selected = self
                .select_owned_replacement_host_exit_with_cleanup(
                    pid,
                    reason.expect("an uncaught settlement retains its exact exit reason"),
                    Some(cleanup),
                    incident,
                    force_immediate,
                )
                .expect("the original host retains its terminal authority");
            // The restored native terminal retains its original BEAM completion.
            // Scheduler cleanup must settle that completion after physical close,
            // including its already prepared logger event. Kernel-only close
            // would retire the completion without publishing its post-effect.
            match selected {
                ResidentTerminalStart::Ready(selected) => {
                    self.park_selected_owner_exit_retry(selected, 0, dreamvm_timer::now_ms());
                }
                ResidentTerminalStart::Prepared(prepared) => {
                    self.park_prepared_selected_owner_exit_retry(
                        prepared,
                        0,
                        dreamvm_timer::now_ms(),
                    );
                }
                ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {}
            }
            return true;
        }
        if rust_parent && !self.host_attachments.reserve_apply_restore() {
            if let Ok(Some(mut lease)) = self.residents.lease_pid(pid) {
                lease.process_mut().status = ProcessStatus::Runnable;
                assert!(lease.finish_queued(false));
            }
            return false;
        }
        let Some(mut lease) = self
            .residents
            .lease_pid(pid)
            .expect("a parked child retains its resident")
        else {
            return false;
        };
        if rust_parent {
            let (mut task, mut parent) = lease.leave_rust_apply();
            lease
                .process_mut()
                .restore_native_process_dictionary(task.interp.take_process_dictionary_for_home());
            let crate::task::ProcessApplyHome::Rust { home, ack, .. } = parent.home else {
                unreachable!("the Rust home restore only consumes its original host")
            };
            self.host_attachments.restore_after_apply(home);
            lease.finish_parked();
            let crate::task::ProcessApplySettlement::Returned(result) = parent
                .result
                .take()
                .expect("one completed child owns one terminal")
            else {
                unreachable!("uncaught native settlements select an original terminal")
            };
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(task)))
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
            // A receive prompt can have reached Service while this original
            // host was parked behind its applied BEAM task. Restore discovery
            // before returning the result, so its owner acknowledges that
            // prompt and observes any next receive intent without idle polls.
            self.residents
                .nominate_pending_service(pid, 0, dreamvm_timer::now_ms())
                .expect("a restored native home retains its reserved Service seat");
            ack.complete(result);
        } else if lease
            .with_active_beam(|scope| {
                let (task, _, _, _) = scope.into_parts();
                matches!(
                    task.process_apply_parent
                        .as_ref()
                        .map(|parent| &parent[0].home),
                    Some(crate::task::ProcessApplyHome::Callback { .. })
                )
            })
            .unwrap_or(false)
        {
            let (task, result, resume) = lease.leave_callback_apply();
            lease.finish_parked();
            let retirement_incident = retire_selected_send_values(task);
            if matches!(resume, crate::task::ProcessApplyResume::DiagnosticQuery) {
                // Diagnostics cannot replace the already selected terminal.
                if let Some(incident) = retirement_incident {
                    if let Some(later) = retire_selected_send_values(result) {
                        crate::host_attachment::retire_panic_contained(later);
                    }
                    crate::host_attachment::retire_panic_contained(incident);
                    self.finish_native_crash_query(
                        pid,
                        Err(dreamvm_messaging::ProcessApplyError::Resources),
                    );
                } else {
                    self.finish_native_crash_query(pid, result);
                }
                return true;
            }
            if let Some(incident) = retirement_incident {
                if let Some(later) = retire_selected_send_values(result) {
                    crate::host_attachment::retire_panic_contained(later);
                }
                if let Some(later) = retire_selected_send_values(resume) {
                    crate::host_attachment::retire_panic_contained(later);
                }
                let selected = self
                    .select_resident_exit_with_mode(
                        pid,
                        ExitReason::SystemLimit,
                        ResidentExitMode::Ordinary,
                        Some(incident),
                        None,
                    )
                    .expect("a restored callback retains its original terminal");
                match selected {
                    ResidentTerminalStart::Ready(selected) => {
                        self.finish_selected_resident_terminal(selected)
                    }
                    ResidentTerminalStart::Prepared(prepared) => {
                        self.finish_prepared_selected_resident_terminal(prepared)
                    }
                    ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {}
                }
            } else {
                match resume {
                    crate::task::ProcessApplyResume::Native(resume) => {
                        self.finish_process_callback_apply(pid, result, resume)
                    }
                    crate::task::ProcessApplyResume::DiagnosticQuery => {
                        self.finish_native_crash_query(pid, result)
                    }
                }
            }
        } else {
            let (task, result) = lease.leave_fiber_apply();
            lease
                .process_mut()
                .set_fiber_park(dreamvm_process::FiberPark::Deliver(
                    dreamvm_process::FiberDeliver::ApplyResult(result),
                ));
            lease.finish_parked();
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(task)))
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
            assert!(self.publish_pending_trap(pid));
        }
        true
    }

    #[cfg(feature = "beam")]
    pub(crate) fn cancel_rust_apply(&mut self, pid: &DreamPid, generation: u64) {
        let matches = self.residents.with_beam_task(pid, |task| {
            task.original_rust_apply_parent()
                .is_some_and(|parent| matches!(&parent.home, crate::task::ProcessApplyHome::Rust {generation: active, ..} if *active == generation))
        });
        if matches!(matches, Ok(Some(true)))
            || self.host_attachments.matches_process_apply(pid, generation)
        {
            self.retain_selected_signal_exit_for_scheduler(pid, ExitReason::Kill);
        }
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
    ) {
        assert!(self.pending_selected_host_relationship.is_none());
        self.pending_selected_host_relationship = Some(
            PendingSelectedHostRelationship::from_operation(Some(HostOp::ClassicDriverFailed {
                port,
                reason,
                emit_closed,
                closed_receipt,
            })),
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

    #[cfg(not(feature = "beam"))]
    fn finish_selected_native_call_no_process(
        &mut self,
        caller: &DreamPid,
        continuation: NativeCallAdmissionContinuation,
        progressed: &mut bool,
    ) -> Option<Option<Resume>> {
        let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("noproc"));
        match continuation {
            NativeCallAdmissionContinuation::Single => Some(Some(Resume::CallFailed(reason))),
            NativeCallAdmissionContinuation::Multi(mut scatter) => {
                scatter.outcomes[scatter.next_index].1 =
                    dreamvm_fiber::channel::MultiCallCompletion::ServerDown(reason);
                scatter.next_index += 1;
                *progressed = true;
                self.restore_fiber_park(caller, NativeFiberPark::MultiCallPrepare(scatter));
                None
            }
        }
    }
}

#[cfg(not(feature = "beam"))]
fn selected_native_gen_call_outcome(
    message: OwnedTerm,
    kind: dreamvm_process::ResidentFiberReceiveMatchKind,
) -> Result<Resume, OwnedTerm> {
    use dreamvm_process::ResidentFiberReceiveMatchKind;

    let field = match kind {
        ResidentFiberReceiveMatchKind::Reply => 1,
        ResidentFiberReceiveMatchKind::Down => 4,
        ResidentFiberReceiveMatchKind::Other => return Ok(Resume::Message(message)),
    };
    let path = match dreamvm_term::OwnedTermRolePath::root().tuple_field(field) {
        Ok(path) => path,
        Err(_) => return Err(message),
    };
    let mut paths = Vec::new();
    if paths.try_reserve_exact(1).is_err() {
        return Err(message);
    }
    paths.push(path);
    let selected = match message.select_same_backing_roles(paths.into_boxed_slice()) {
        Ok(selected) => selected,
        Err(failure)
            if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
        {
            return Err(failure.source);
        }
        Err(failure) => {
            panic!(
                "a classified native gen-call payload retains its selected role: {:?}",
                failure.rejection
            );
        }
    };
    let mut roles = selected.into_roles();
    let value = roles
        .pop()
        .expect("one native gen-call result selects exactly one owned role");
    debug_assert!(roles.is_empty());
    Ok(match kind {
        ResidentFiberReceiveMatchKind::Reply => Resume::Message(value),
        ResidentFiberReceiveMatchKind::Down => Resume::CallFailed(value),
        ResidentFiberReceiveMatchKind::Other => unreachable!(),
    })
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
