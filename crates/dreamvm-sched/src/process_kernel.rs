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
mod tests {

    #[cfg(not(feature = "beam"))]
    use dreamvm_bif_traits::Sig;
    use dreamvm_fiber::selected_normal_completion;
    #[cfg(not(feature = "beam"))]
    use dreamvm_fiber::{CallError, Timeout};
    use dreamvm_fiber::{DEFAULT_STACK_BYTES, FiberBuild};
    #[cfg(not(feature = "beam"))]
    use dreamvm_messaging::ProcessEffectError;
    #[cfg(not(feature = "beam"))]
    use dreamvm_messaging::Request;
    #[cfg(not(feature = "beam"))]
    use dreamvm_nif::{Decode, Encode};
    use dreamvm_node_substrate::ProcessEffectAck;
    #[cfg(not(feature = "beam"))]
    use dreamvm_node_substrate::ResidentHostOp;
    use dreamvm_process::SpawnOpts;
    use dreamvm_process::signal_queue::MonitorObject;
    use dreamvm_term::{ErasedResource, ResourceRef};
    use std::any::Any;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;

    /// This is a custody control: the peer owns actual routed frames but does
    /// not execute a driver. The CLI oracle separately executes file output.
    #[cfg(feature = "beam")]
    #[test]
    fn committed_name_trace_suffix_survives_original_caller_exit() {
        use crate::task::{
            PendingResidentMaterialization as Purpose, PendingResidentNameRegistry as Name,
            PendingResidentNameRegistryTrace as Event,
        };
        fn drive_original_terminal(scheduler: &mut crate::Scheduler) {
            if let Some(due) = scheduler.kernel.pending_owner_exit_retry_deadline() {
                match scheduler.kernel.drive_due_pending_owner_exit(due) {
                    Some(
                        PendingSelectedOwnerExitDrive::Prepared(terminal)
                        | PendingSelectedOwnerExitDrive::Contained(terminal),
                    ) => {
                        let _ = scheduler.finish_prepared_selected_process_immediately(terminal);
                    }
                    Some(
                        PendingSelectedOwnerExitDrive::Deferred
                        | PendingSelectedOwnerExitDrive::Reparked,
                    )
                    | None => {}
                }
            }
        }
        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "selected_send_destinations",
        ))
        .unwrap();
        let module =
            dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        let owner = scheduler.spawn_activated_module(
            module,
            crate::EntryPoint {
                function: scheduler.atom_table().intern("receive_two").unwrap(),
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        let mut waiting = false;
        for _ in 0..32 {
            if matches!(scheduler.run_one(), crate::RunResult::Waiting(ref pid) if pid == &owner) {
                waiting = true;
                break;
            }
        }
        assert!(
            waiting,
            "the original caller parks before terminal custody is installed"
        );
        let tracer = scheduler.kernel.spawn_resident(SpawnOpts::default());
        let port = scheduler
            .io
            .port_table
            .register_ram_file(true, tracer)
            .unwrap();
        let name = scheduler
            .atom_table()
            .intern("committed_name_trace_suffix")
            .unwrap();
        scheduler
            .register_name(name.clone(), owner.clone())
            .unwrap();
        let result = scheduler.atom_table().intern("true").unwrap();
        let domain = scheduler.vm_identity_domain().clone();
        let (send, receive) = std::sync::mpsc::channel();
        let sender =
            dreamvm_node_substrate::HostOpSender::without_wake_in_domain(send, domain.clone());
        let mut routes = Vec::new();
        for _ in 0..2 {
            let recipe = dreamvm_process::ResidentCallTraceRecipe::name_event(
                owner.clone(),
                name.atom().clone(),
                true,
                dreamvm_trace::message::TraceTimestampSnapshot::None,
            );
            let mut event = crate::task::PendingSelectedPortTrace::new(
                port.clone(),
                recipe.into_selected_port_parts(),
            );
            assert!(matches!(
                event.advance(4096),
                crate::task::SelectedPortTraceAdvance::Ready { .. }
            ));
            let (completion, receiver) = std::sync::mpsc::channel();
            routes.push(crate::task::PendingRoutedPortTrace {
                sender: sender.clone(),
                frame: Some(
                    dreamvm_node_substrate::selected_port_trace::SelectedPortTraceFrame {
                        port: port.clone(),
                        domain: domain.clone(),
                        payload: event.ready.take(),
                        encoded: [event.first.take(), event.second.take(), event.third.take()],
                        parts: Some(event.parts),
                        completion: Some(completion),
                    },
                ),
                completion: receiver,
                disposition: None,
            });
        }
        assert!(!routes[0].advance(&scheduler.io.port_table));
        let HostOp::SelectedPortTraceFrame(first) = receive.try_recv().unwrap() else {
            panic!("first original frame");
        };
        let expected = first.payload.clone();
        scheduler
            .kernel
            .with_beam_task_mut(&owner, |task| {
                task.pending_resident_materialization.try_admit().unwrap();
                task.pending_resident_materialization
                    .set(Some(Purpose::NameRegistry(Name {
                        operation: None,
                        port_home: None,
                        expected_target: None,
                        documents_ready: true,
                        call: None,
                        failure: None,
                        retired_routes: Vec::new(),
                        result,
                        events: routes
                            .into_iter()
                            .map(|route| Some(Event::RoutedPort(route)))
                            .collect(),
                        next: 0,
                        port_batch: None,
                    })));
            })
            .unwrap();
        scheduler.terminate_process_immediately(&owner, ExitReason::Killed);
        first.retire(true).unwrap();
        let mut second = None;
        for _ in 0..64 {
            drive_original_terminal(&mut scheduler);
            if let Ok(HostOp::SelectedPortTraceFrame(frame)) = receive.try_recv() {
                second = Some(frame);
                break;
            }
        }
        let second = second.expect("the committed suffix leaves the original terminal owner");
        assert_eq!(second.port, port);
        assert_eq!(
            second.payload, expected,
            "the routed suffix retains its exact name payload"
        );
        second.retire(true).unwrap();
        for _ in 0..64 {
            drive_original_terminal(&mut scheduler);
            if !scheduler.kernel.contains_resident(&owner) {
                break;
            }
        }
        assert!(!scheduler.kernel.contains_resident(&owner));
        assert!(
            receive.try_recv().is_err(),
            "no completed prefix is replayed"
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn prepared_send_trace_cursor_type_layout() {
        use crate::task::{
            PendingResidentMaterialization, PendingResidentMaterializationFlight,
            PendingResidentSend, PendingResidentSendFlight, PreparedResidentSendTraces,
            ResidentMaterializationSeat, ResidentMaterializationSeatFlight,
        };

        let layouts = [
            (
                "PreparedResidentSendTraces",
                std::mem::size_of::<PreparedResidentSendTraces>(),
                std::mem::align_of::<PreparedResidentSendTraces>(),
            ),
            (
                "PendingResidentSend",
                std::mem::size_of::<PendingResidentSend>(),
                std::mem::align_of::<PendingResidentSend>(),
            ),
            (
                "PendingResidentSendFlight",
                std::mem::size_of::<PendingResidentSendFlight>(),
                std::mem::align_of::<PendingResidentSendFlight>(),
            ),
            (
                "PendingResidentMaterialization",
                std::mem::size_of::<PendingResidentMaterialization>(),
                std::mem::align_of::<PendingResidentMaterialization>(),
            ),
            (
                "Option<PendingResidentMaterialization>",
                std::mem::size_of::<Option<PendingResidentMaterialization>>(),
                std::mem::align_of::<Option<PendingResidentMaterialization>>(),
            ),
            (
                "PendingResidentMaterializationFlight",
                std::mem::size_of::<PendingResidentMaterializationFlight>(),
                std::mem::align_of::<PendingResidentMaterializationFlight>(),
            ),
            (
                "Option<PendingResidentMaterializationFlight>",
                std::mem::size_of::<Option<PendingResidentMaterializationFlight>>(),
                std::mem::align_of::<Option<PendingResidentMaterializationFlight>>(),
            ),
            (
                "ResidentMaterializationSeat",
                std::mem::size_of::<ResidentMaterializationSeat>(),
                std::mem::align_of::<ResidentMaterializationSeat>(),
            ),
            (
                "ResidentMaterializationSeatFlight",
                std::mem::size_of::<ResidentMaterializationSeatFlight>(),
                std::mem::align_of::<ResidentMaterializationSeatFlight>(),
            ),
        ];

        println!(
            "schema=dreamvm-private-type-layout-v1 composition=unit-test types=9 claim=listed-types-only excludes=Task,ProcessImpl,RSS"
        );
        for (name, size, align) in layouts {
            println!("type={name} size={size} align={align}");
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn prepared_send_trace_cursor_survives_later_port_retry_and_owner_transfer() {
        use crate::task::{
            PendingResidentMaterialization as Purpose, PendingResidentOrdinarySendTrace as Trace,
            PendingResidentSend, PendingResidentSendCompletion, PendingResidentSendPayload,
        };

        fn spawn_waiting(
            scheduler: &mut crate::Scheduler,
            module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
        ) -> DreamPid {
            let pid = scheduler.spawn_activated_module(
                Arc::clone(module),
                crate::EntryPoint {
                    function: scheduler.atom_table().intern("receive_two").unwrap(),
                    args: Vec::new(),
                },
                SpawnOpts::default(),
            );
            for _ in 0..32 {
                if matches!(
                    scheduler.run_one(),
                    crate::RunResult::Waiting(ref parked) if parked == &pid
                ) {
                    return pid;
                }
            }
            panic!("the real fixture receiver reaches its waiting state");
        }

        fn settle(
            scheduler: &mut crate::Scheduler,
            vm: &dreamvm_bif_erlang::VmRegistries,
            sender: &DreamPid,
            pending: PendingResidentSend,
        ) -> RustHostResidentSendSettlement {
            scheduler.kernel.with_resident_owner(|context| {
                ActiveBeamKernelResidentScope::settle_rust_host_selected_send_in(
                    context,
                    Some(&mut scheduler.io.port_table),
                    Some(vm),
                    sender,
                    pending,
                )
            })
        }

        fn transfer_and_restore_under_owner_lease(
            scheduler: &mut crate::Scheduler,
            pid: &DreamPid,
            pending: PendingResidentSend,
        ) -> PendingResidentSend {
            let term_lease = scheduler.kernel.state.term_domain_lease();
            let mut lease = scheduler
                .kernel
                .residents
                .lease_pid(pid)
                .unwrap()
                .expect("the original fixture task retains its resident");
            let restored = lease
                .with_active_beam(|scope| {
                    let (task, mut heap_scope, _roots, _resident) = scope.into_parts();
                    assert!(task.pending_resident_materialization.is_none());
                    task.pending_resident_materialization.try_admit().unwrap();
                    task.pending_resident_materialization
                        .set(Some(Purpose::Send(pending)));

                    let forward = task
                        .pending_resident_materialization
                        .prepare_owner_transfer_storage(&mut heap_scope, term_lease)
                        .unwrap_or_else(|_| panic!("the admitted send has transfer storage"));
                    let seat = task.pending_resident_materialization.withdraw();
                    let (flight, inverse) = seat.into_prepared_owner_transfer(forward);
                    let restore = flight
                        .prepare_owner_restore_storage(&mut heap_scope, term_lease)
                        .unwrap_or_else(|_| panic!("the prepared send has restore storage"));
                    task.pending_resident_materialization =
                        flight.into_prepared_owner_restore(restore);
                    drop(inverse);

                    match task.pending_resident_materialization.take() {
                        Some(Purpose::Send(pending)) => pending,
                        _ => panic!("the restored task retains the same prepared send"),
                    }
                })
                .unwrap_or_else(|_| panic!("the fixture owner is a live BEAM task"));
            lease
                .restore_origin()
                .expect("the exact owner membership is restored after the heap lease");
            restored
        }

        fn cursor(pending: &PendingResidentSend) -> usize {
            let PendingResidentSend::Prepared { ordinary, .. } = pending else {
                panic!("the retry retains its prepared-send owner")
            };
            ordinary.next_to_advance()
        }

        fn flatten_bytes(trace: &Trace) -> Option<usize> {
            let event = match trace {
                Trace::Port(event) | Trace::PortBatched(event) => event,
                Trace::PortBatch { event, .. } => event,
                _ => return None,
            };
            event.flatten.as_ref().map(|flatten| flatten.output.len())
        }

        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "selected_send_destinations",
        ))
        .unwrap();
        let module =
            dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        let owner = spawn_waiting(&mut scheduler, &module);
        let tracer = spawn_waiting(&mut scheduler, &module);
        let port = scheduler
            .io
            .port_table
            .register_ram_file(true, tracer.clone())
            .unwrap();

        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            let message = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(vec![
                0x5a;
                64 * 1024
            ]))?;
            builder.select_result(message)
        })
        .expect("the test message has a valid detached binary plan");
        let (large_message, retirement_incident) =
            dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                scheduler.kernel.state.term_domain_lease(),
                plan,
                |atom: erly_symbols::Atom| scheduler.atom_table().intern(atom.as_str()),
            )
            .expect("the large trace message is owned by this VM");
        assert!(!retirement_incident);

        let first = dreamvm_process::ResidentSendTraceRecipe::new(
            dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("trace_message")),
            owner.clone(),
            dreamvm_process::ResidentSendTraceTarget::Pid(tracer.clone()),
            dreamvm_process::ResidentSendTraceOperation::Send,
            dreamvm_trace::message::TraceTimestampSnapshot::None,
        );
        let port_parts = dreamvm_process::ResidentSendTraceRecipe::new(
            large_message,
            owner.clone(),
            dreamvm_process::ResidentSendTraceTarget::Pid(tracer.clone()),
            dreamvm_process::ResidentSendTraceOperation::Send,
            dreamvm_trace::message::TraceTimestampSnapshot::None,
        )
        .into_selected_port_parts();
        let pending = PendingResidentSend::Prepared {
            admission: None,
            completion: PendingResidentSendCompletion::RustHost,
            ordinary: vec![
                Trace::Recipe {
                    tracer: dreamvm_trace::registry::SelectedTraceDestination::Process(
                        tracer.clone(),
                    ),
                    recipe: first,
                    flags: 0,
                },
                Trace::Port(crate::task::PendingSelectedPortTrace::new(port, port_parts)),
            ]
            .into(),
            seq_trace: None,
            payload: PendingResidentSendPayload::Dropped,
        };
        let vm = scheduler.vm_registries();
        let pending = match settle(&mut scheduler, &vm, &owner, pending) {
            RustHostResidentSendSettlement::Retry(pending) => pending,
            _ => panic!("the later large Port trace suspends the real send driver"),
        };
        assert_eq!(cursor(&pending), 1, "the process trace became Ready first");
        let PendingResidentSend::Prepared { ordinary, .. } = &pending else {
            unreachable!()
        };
        assert!(matches!(&ordinary[0], Trace::Ready(_)));
        let Trace::Port(event) = &ordinary[1] else {
            panic!("the large Port trace retains its unfinished source")
        };
        assert!(
            event.encoding.is_some(),
            "the Port encoder retains its cursor"
        );
        assert!(
            event.role(0).is_some(),
            "the original trace message stays rooted"
        );

        let mut pending = transfer_and_restore_under_owner_lease(&mut scheduler, &owner, pending);
        assert_eq!(
            cursor(&pending),
            1,
            "owner transfer preserves the retry index"
        );
        let PendingResidentSend::Prepared { ordinary, .. } = &pending else {
            unreachable!()
        };
        assert!(matches!(&ordinary[0], Trace::Ready(_)));
        assert!(matches!(&ordinary[1], Trace::Port(event) if event.encoding.is_some()));

        let mut retries = 0;
        let mut largest_flattened_prefix = 0;
        let mut suffix_reached_batch = false;
        for _ in 0..32 {
            let RustHostResidentSendSettlement::Retry(next) =
                settle(&mut scheduler, &vm, &owner, pending)
            else {
                panic!("the prepared owner remains on the existing retry path");
            };
            retries += 1;
            let PendingResidentSend::Prepared { ordinary, .. } = &next else {
                unreachable!()
            };
            assert!(matches!(&ordinary[0], Trace::Ready(_)));
            largest_flattened_prefix = largest_flattened_prefix
                .max(ordinary.get(1).and_then(flatten_bytes).unwrap_or_default());
            if ordinary.next_to_advance() == 2 {
                assert!(matches!(&ordinary[1], Trace::PortBatch { .. }));
                suffix_reached_batch = true;
                break;
            }
            assert_eq!(ordinary.next_to_advance(), 1);
            pending = next;
        }
        assert!(
            suffix_reached_batch,
            "the retained suffix finishes its bounded encoding"
        );
        assert!(
            retries >= 4,
            "the large Port event spans bounded retry turns"
        );
        assert!(
            largest_flattened_prefix > 4_096,
            "the resumed Port source advances through multiple output slices"
        );
    }

    macro_rules! test_fiber_normal_completion {
        () => {{ selected_normal_completion() }};
    }
    #[cfg(feature = "beam")]
    use dreamvm_interp::ProcessImpl as InterpreterProcess;
    fn claimed_kernel() -> ProcessKernel {
        let mut kernel = ProcessKernel::new();
        kernel
            .claim_resident_home()
            .expect("the unit fixture starts on its final owner thread");
        kernel
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[test]
    fn owner_local_direct_inbox_keeps_empty_frontier_and_older_arrival_order() {
        for (older_arrival, trace_receive) in [(false, false), (false, true), (true, false)] {
            let mut bifs = dreamvm_bif_erlang::BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
            let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "selected_send_destinations",
            ))
            .unwrap();
            let portable =
                dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref())
                    .unwrap();
            let module = scheduler
                .activate_portable_module(Arc::new(portable))
                .unwrap();
            let receiver = scheduler.spawn_activated_module(
                Arc::clone(&module),
                crate::EntryPoint {
                    function: scheduler.atom_table().intern("receive_two").unwrap(),
                    args: Vec::new(),
                },
                SpawnOpts::default(),
            );
            let mut waiting = false;
            for _ in 0..32 {
                if matches!(scheduler.run_one(), crate::RunResult::Waiting(ref pid) if pid == &receiver)
                {
                    waiting = true;
                    break;
                }
            }
            assert!(waiting, "the original BEAM receiver parks before arrival");
            let tracer = if !trace_receive {
                None
            } else {
                use dreamvm_trace::flags::TRACE_RECEIVE;
                use dreamvm_trace::registry::{
                    SESSION_DEFAULT, SelectedTraceDestination, SelectedTraceeAssociation,
                };

                let tracer = scheduler.kernel.spawn_resident(SpawnOpts::default());
                let vm = scheduler.vm_registries();
                let mut sessions = vm.trace.write().expect("test trace registry");
                let reservation = sessions
                    .reserve_selected_tracee(SESSION_DEFAULT, 1)
                    .expect("test receive membership reserves");
                sessions
                    .publish_selected_tracee(
                        &reservation,
                        receiver.clone(),
                        dreamvm_trace::registry::SelectedTraceePublication::Set {
                            flags: TRACE_RECEIVE,
                            association: SelectedTraceeAssociation::Direct(
                                SelectedTraceDestination::Process(tracer.clone()),
                            ),
                        },
                    )
                    .expect("test receive membership publishes");
                Some(tracer)
            };
            if older_arrival {
                assert!(scheduler.kernel.test_deliver_owned_message(
                    &receiver,
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("older_arrival")),
                ));
                assert_eq!(
                    scheduler
                        .kernel
                        .with_resident(&receiver, |process| process.inbox.message_len()),
                    Some(0),
                    "the older accepted FIFO row is not yet a mailbox message",
                );
            }
            let entry = scheduler
                .prepare_selected_direct_entry(
                    scheduler.atom_table().intern("bang_wait").unwrap(),
                    &[erly_etf::Term::Pid(receiver.to_erly()), erly_etf::Term::Nil],
                )
                .unwrap();
            let sender = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
            let address = scheduler
                .kernel
                .residents
                .observe(&sender)
                .unwrap()
                .unwrap();
            let limit = std::sync::atomic::AtomicU64::new(0);
            let driven = scheduler
                .kernel
                .drive_selected_beam(
                    None,
                    usize::MAX,
                    Some((&sender, address)),
                    false,
                    &Cell::new(true),
                    &limit,
                    None,
                    |scope| {
                        let (_task, mut source, mut resident) = scope.into_parts();
                        assert_eq!(&resident.process().pid, &sender);
                        let route = resident
                            .context
                            .state
                            .prepare_resident_delivery_route(&receiver)
                            .unwrap()
                            .unwrap();
                        let mut containment = resident
                            .prepare_running_process_bif_postpublication_containment()
                            .unwrap();
                        let message = source.nil();
                        assert!(
                            resident
                                .try_running_same_owner_send_copy(
                                    &mut containment,
                                    &mut source,
                                    route,
                                    false,
                                    message,
                                )
                                .is_err(),
                            "the original owner accepts this copied arrival exactly once"
                        );
                        assert!(containment.terminal.holder_drop_panic.is_none());
                        // Inspect before the outer Action fold. The original peer
                        // loan is complete and restored, with no receiver opcode.
                        resident
                            .context
                            .residents
                            .with_stopped_peer_terms(&receiver, |process, _, _| {
                                assert_eq!(
                                    process.inbox.message_len(),
                                    usize::from(!older_arrival)
                                );
                                let mut roots = 0;
                                process
                                    .inbox
                                    .visit_roots_mut(|kind, word| {
                                        assert_eq!(kind, dreamvm_process::InboxRootKind::Message);
                                        assert_eq!(*word, message);
                                        roots += 1;
                                    })
                                    .retain();
                                assert_eq!(
                                    roots, 1,
                                    "the original Inbox retains the accepted root"
                                );
                                assert_eq!(process.has_staged_arrival(), older_arrival);
                                assert_eq!(
                                    process.has_selected_receive_trace_holder(),
                                    tracer.is_some(),
                                    "direct publication installs its preadmitted receive trace"
                                );
                                if tracer.is_some() {
                                    let trace = process
                                        .selected_receive_trace_holder()
                                        .expect("direct message retains its receive event");
                                    assert_eq!(
                                        trace.from,
                                        dreamvm_resources::SelectedMessageFrom::Process(
                                            sender.clone()
                                        )
                                    );
                                    assert_eq!(trace.routes.len(), 1);
                                }
                            })
                            .unwrap()
                            .unwrap();
                    },
                    |_, _, _| {},
                )
                .unwrap()
                .unwrap();
            assert!(driven.prepared_terminal.is_none());
            assert_eq!(
                scheduler.kernel.test_resident_has_pending_action(&receiver),
                older_arrival || trace_receive,
                "older work or a pending receive trace retains the original Action"
            );
            if let Some(tracer) = &tracer {
                assert!(matches!(
                    scheduler
                        .kernel
                        .service_selected_receive_trace(&receiver, None, None, None),
                    SelectedReceiveTraceService::Completed
                ));
                assert!(matches!(
                    scheduler
                        .kernel
                        .drain_selected_resident_staging(tracer, None),
                    ResidentStagedDrainOutcome::Drained {
                        retirement_incident: false
                    }
                ));
                assert_eq!(
                    scheduler
                        .kernel
                        .with_resident(tracer, |process| process.inbox.message_len()),
                    Some(1),
                    "direct receive tracing publishes one event to its original tracer"
                );
            }
            assert!(matches!(
                scheduler
                    .kernel
                    .drain_selected_resident_staging(&receiver, None),
                ResidentStagedDrainOutcome::Drained {
                    retirement_incident: false
                }
            ));
            assert_eq!(
                scheduler.kernel.with_resident(&receiver, |process| {
                    (process.inbox.message_len(), process.has_staged_arrival())
                }),
                Some((1 + usize::from(older_arrival), false))
            );
            assert!(
                !scheduler.kernel.test_resident_has_pending_action(&receiver),
                "trace service and arrival drain complete the retained Action"
            );
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn decided_spawn_quota_refusal_survives_storage_retry_and_quota_release() {
        let Some(erlc) = dreamvm_test_toolchain::OtpInstallation::discover()
            .ok()
            .and_then(|otp| otp.executable("erlc").ok())
        else {
            eprintln!("skipping: pinned OTP erlc not installed");
            return;
        };
        let directory = std::env::temp_dir().join(format!(
            "dreamvm-spawn-quota-retry-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let source = directory.join("spawn_quota_retry.erl");
        std::fs::write(&source, "-module(spawn_quota_retry).\n-export([run/0, child/0]).\nrun() -> try spawn(?MODULE, child, []) of _ -> wrongly_spawned catch error:system_limit -> system_limit end.\nchild() -> receive stop -> ok end.\n").unwrap();
        assert!(
            std::process::Command::new(erlc)
                .arg("-o")
                .arg(&directory)
                .arg(&source)
                .status()
                .unwrap()
                .success()
        );
        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        bifs.extend_process_bif_resolver();
        let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
        for fixture in ["otp/erlang", "otp/erts_internal"] {
            let beam =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture)).unwrap();
            let module =
                dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref())
                    .unwrap();
            scheduler
                .activate_portable_module(Arc::new(module))
                .unwrap();
        }
        let bytes = std::fs::read(directory.join("spawn_quota_retry.beam")).unwrap();
        let beam = dreamvm_loader::parse_beam(&bytes).unwrap();
        let module =
            dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap();
        let entry = scheduler
            .prepare_selected_direct_entry(scheduler.atom_table().intern("run").unwrap(), &[])
            .unwrap();
        let baseline = scheduler.test_resident_count();
        let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
        let full = scheduler.test_resident_count();
        assert_eq!(full, baseline + 1);
        scheduler.set_max_processes(full as u32);
        REJECT_NEXT_SPAWN_LIMIT_ARGUMENT_STORAGE.with(|reject| reject.set(true));
        let mut refused = None;
        for _ in 0..400 {
            match scheduler.run_one() {
                crate::RunResult::Exception(target, failure) if target == pid => {
                    panic!("quota refusal must remain catchable: {failure:?}")
                }
                crate::RunResult::Exited(target, _, _) if target == pid => {
                    panic!("exception storage must refuse before completion")
                }
                _ => {}
            }
            refused = scheduler
                .kernel
                .with_beam_task(&pid, |task| {
                    match task.pending_resident_materialization.as_ref() {
                        Some(crate::task::PendingResidentMaterialization::LocalSpawn(pending))
                            if matches!(
                                pending.phase,
                                crate::task::PendingResidentLocalSpawnPhase::QuotaRefused
                            ) =>
                        {
                            Some((
                                task.interp.ip,
                                pending
                                    .call
                                    .as_ref()
                                    .expect("original call retained through allocation refusal")
                                    .bif()
                                    .slot(),
                            ))
                        }
                        _ => None,
                    }
                })
                .flatten();
            if refused.is_some() {
                break;
            }
        }
        assert!(
            refused.is_some(),
            "real quota decision must retain its refused exception builder"
        );
        assert!(
            !REJECT_NEXT_SPAWN_LIMIT_ARGUMENT_STORAGE.with(Cell::get),
            "actual exception argument reservation consumed its storage refusal"
        );
        assert_eq!(scheduler.test_resident_count(), full);
        assert!(scheduler.kernel.resident_pid(&pid).is_some());
        // Reopening quota must not turn this original decided refusal into birth.
        scheduler.set_max_processes(full as u32 + 1);
        let mut result = None;
        for _ in 0..400 {
            assert!(
                scheduler.test_resident_count() <= full,
                "decided refusal never admits a child after quota release"
            );
            match scheduler.run_one() {
                crate::RunResult::Exited(target, _, value) if target == pid => {
                    result = Some(dreamvm_etf::owned_to_etf(value).unwrap());
                    break;
                }
                crate::RunResult::Exception(target, failure) if target == pid => {
                    panic!("retained refusal must reach real catch handler: {failure:?}")
                }
                _ => {}
            }
        }
        assert!(
            matches!(result, Some(erly_etf::Term::Atom(ref atom)) if atom.as_str() == "system_limit")
        );
        assert_eq!(scheduler.test_resident_count(), baseline);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(feature = "beam")]
    #[test]
    fn real_beam_body_flight_crosses_thread_and_preserves_pending_source_rollback() {
        fn assert_multicall(
            task: &mut crate::Task<crate::LatencyPolicy>,
            retained_kind: u8,
            original_pointer: Option<(usize, usize)>,
        ) {
            use crate::task::{
                PendingNativeFiberSendSuccess, PendingResidentFiberMultiCall,
                PendingResidentMaterialization, PendingResidentSend, PendingResidentSendOutcome,
            };
            if retained_kind == 0 {
                return;
            }
            let pending = task
                .pending_resident_materialization
                .take()
                .expect("same original retained phase");
            let unprepared = match (retained_kind, pending) {
                (
                    1,
                    PendingResidentMaterialization::FiberMultiCall(
                        PendingResidentFiberMultiCall::Unprepared(value),
                    ),
                ) => value,
                (
                    2,
                    PendingResidentMaterialization::Send(PendingResidentSend::Retired(
                        PendingResidentSendOutcome::NativeFiber(
                            PendingNativeFiberSendSuccess::ContinueMultiCall(
                                PendingResidentFiberMultiCall::Unprepared(value),
                            ),
                        ),
                    )),
                ) => value,
                _ => panic!("original direct or committed-send multicall phase"),
            };
            let (servers, request, deadline) = unprepared.into_parts();
            assert_eq!(deadline, Some(4242));
            assert_eq!(servers.len(), 2);
            assert!(matches!(&servers[0], dreamvm_messaging::Dest::Global(_)));
            assert!(
                matches!(&servers[1], dreamvm_messaging::Dest::Via(module, _) if module == &erly_symbols::Atom::known("flight_registry"))
            );
            assert!(matches!(
                request,
                crate::selected_timer_arm::PendingNativeResidentSendSource::Build { .. }
            ));
            if let Some((original_pointer, original_capacity)) = original_pointer {
                assert_eq!(servers.as_ptr() as usize, original_pointer);
                assert_eq!(servers.capacity(), original_capacity);
            }
        }
        for (target_accepts, refuse_heap, retained_kind) in [
            (false, false, 0_u8),
            (true, false, 0),
            (true, true, 0),
            (false, false, 1),
            (true, false, 1),
            (false, false, 2),
            (true, false, 2),
        ] {
            let mut bifs = dreamvm_bif_erlang::BifTable::new();
            bifs.extend_process_bif_resolver();
            let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
            scheduler.kernel.claim_resident_home().unwrap();
            // The real worker transfer uses scheduler-set routes, whereas this
            // standalone constructor leaves sibling routing disabled.
            let routes = scheduler
                .kernel
                .state
                .pid_directory_handle()
                .enable_inbox_routes();
            scheduler.kernel.state.install_inbox_directory(routes);
            scheduler.publish_initial_resident_routes(0);
            let environment = scheduler.arc_environment();
            let target_lease = environment.acquire_scheduler_term_lease().unwrap();
            let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "fairness_spawn_burst",
            ))
            .unwrap();
            let portable = dreamvm_ir::lower(&beam, environment.bifs.bif_table.as_ref()).unwrap();
            let module = scheduler
                .activate_portable_module(Arc::new(portable))
                .unwrap();
            let entry = scheduler
                .prepare_selected_direct_entry(scheduler.atom_table().intern("child").unwrap(), &[])
                .unwrap();
            let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
            let kernel = &mut scheduler.kernel;
            let directory = kernel.state.pid_directory_handle();
            let route = directory.resolve_route(&pid).unwrap();
            let retry = kernel
                .residents
                .prepare_pending_pid(&pid, crate::resident_store::PendingResidentKind::OwnerExit)
                .unwrap();
            let original_address = retry.address();
            let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
            let (original_ip, original_servers) = lease
                .with_active_beam(|scope| {
                    let (task, _, _, resident) = scope.into_parts();
                    let ip = task.interp.ip;
                    task.pending_resident_materialization.try_admit().unwrap();
                    if retained_kind == 0 {
                        let terminal = prepare_active_resident_terminal(
                            &resident,
                            &kernel.host_attachments,
                            &kernel.fibers,
                        )
                        .unwrap();
                        let ip = task.interp.ip;
                        task.pending_resident_materialization.set(Some(
                            crate::task::PendingResidentMaterialization::PortHome(
                                crate::port_home_operation::PendingResidentPortHome {
                                    port: kernel.state.identity_domain().mint_port(1).unwrap(),
                                    home: 0,
                                    request: None,
                                    bang: Some(crate::port_home_operation::PortHomeBangCaller {
                                        request: None,
                                        containment: Some(PreparedRunningProcessBifContainment {
                                            retry,
                                            terminal,
                                        }),
                                        sources: [None, None],
                                        resume_ip: ip,
                                    }),
                                    phase: crate::port_home_operation::PortHomePhase::Withdrawn,
                                    link_trace: None,
                                    link: None,
                                    demonitor_ack: None,
                                },
                            ),
                        ));

                        (ip, None)
                    } else {
                        use crate::task::{
                            PendingNativeFiberSendSuccess, PendingResidentFiberMultiCall,
                            PendingResidentFiberMultiCallUnprepared,
                            PendingResidentMaterialization, PendingResidentSend,
                            PendingResidentSendOutcome,
                        };
                        let mut servers = Vec::with_capacity(7);
                        servers.push(
                            dreamvm_messaging::Dest::global(17_i64)
                                .unwrap_or_else(|_| panic!("integer global recipe")),
                        );
                        servers.push(
                            dreamvm_messaging::Dest::via(
                                erly_symbols::Atom::known("flight_registry"),
                                23_i64,
                            )
                            .unwrap_or_else(|_| panic!("integer via recipe")),
                        );
                        let pointer = (servers.as_ptr() as usize, servers.capacity());
                        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                            let value = builder.small(31)?;
                            builder.select_result(value)
                        })
                        .unwrap();
                        let pending = PendingResidentFiberMultiCall::Unprepared(
                            PendingResidentFiberMultiCallUnprepared::new(
                                servers,
                                crate::selected_timer_arm::PendingNativeResidentSendSource::Build {
                                    owned: Vec::new(),
                                    plan,
                                },
                                Some(4242),
                            ),
                        );
                        let pending = if retained_kind == 1 {
                            PendingResidentMaterialization::FiberMultiCall(pending)
                        } else {
                            PendingResidentMaterialization::Send(PendingResidentSend::Retired(
                                PendingResidentSendOutcome::NativeFiber(
                                    PendingNativeFiberSendSuccess::ContinueMultiCall(pending),
                                ),
                            ))
                        };
                        task.pending_resident_materialization.set(Some(pending));
                        (ip, Some(pointer))
                    }
                })
                .unwrap();
            lease.finish_parked();
            let storage = kernel
                .residents
                .prepare_migration_body_owner_storage(&route, kernel.state.term_domain_lease())
                .unwrap_or_else(|error| panic!("source preadmission: {error:?}"));
            let fence = route
                .open_arrival_ingress()
                .unwrap()
                .prepare_owner_transfer(None)
                .unwrap();
            let (source, body) = kernel.residents.withdraw_migration(&route).unwrap();
            let origin = kernel
                .residents
                .prepare_migration_pending_origin(&source)
                .unwrap();
            let membership = source.membership();
            let (flight, inverse) = kernel
                .residents
                .prepare_migration_body_owner_transfer(
                    &source,
                    body,
                    storage,
                    kernel.state.term_domain_lease(),
                    |parts, admission| {
                        admit_beam_owner_transfer_inventory(
                            &kernel.state,
                            &kernel.host_attachments,
                            &kernel.fibers,
                            parts,
                            admission,
                        )
                    },
                )
                .unwrap_or_else(|(error, _, _)| panic!("canonical whole inventory: {error:?}"));
            let migration = directory
                .begin_owner_migration(route, 1, fence)
                .unwrap_or_else(|_| panic!("exact original ingress fence"));
            let domain = kernel.state.identity_domain().clone();
            let target_pid = pid.clone();
            let (result_tx, result_rx) = std::sync::mpsc::sync_channel(1);
            let (finish_tx, finish_rx) = std::sync::mpsc::sync_channel(1);
            let worker = std::thread::spawn(move || {
                let mut target =
                    ResidentStore::new(domain, directory, if target_accepts { 1 } else { 2 });
                target.claim_current_thread().unwrap();
                let mut migration = migration;
                let activation = migration.prepare_activation().unwrap();
                let mut seat =
                    match target.prepare_migration_flight_seat(&activation, &flight, membership) {
                        Ok(seat) => seat,
                        Err(error) => {
                            assert!(matches!(error, ResidentSeatError::AdmissionMismatch));
                            drop(activation);
                            result_tx
                                .send(Err((flight, migration)))
                                .unwrap_or_else(|_| panic!("source retains refusal"));
                            return;
                        }
                    };
                if refuse_heap {
                    // A real foreign runtime lease refuses after target seating
                    // and pending-ticket preflight, preserving the whole flight.
                    let foreign = claimed_kernel();
                    let (error, custody) = match flight.restore_owner_transfer(
                        foreign.state.term_domain_lease(),
                        &mut seat,
                        &origin,
                    ) {
                        Ok(_) => panic!("a foreign runtime cannot install the original heap"),
                        Err(refusal) => refusal,
                    };
                    assert!(matches!(
                        error,
                        crate::resident_store::ResidentBodyOwnerRestoreError::Heap(
                            dreamvm_gc::ProcessHeapOwnerTransferFailure::TermDomain(_)
                        )
                    ));
                    let flight = custody
                        .into_original_transfer(&target_lease)
                        .unwrap_or_else(|(error, _)| {
                            panic!("restore refusal retains original custody: {error:?}")
                        });
                    drop(seat);
                    drop(activation);
                    result_tx
                        .send(Err((flight, migration)))
                        .unwrap_or_else(|_| panic!("source receives original restore refusal"));
                    return;
                }
                let body = flight
                    .restore_owner_transfer(&target_lease, &mut seat, &origin)
                    .unwrap_or_else(|(error, _)| panic!("all target holders admitted: {error:?}"));
                let ack = seat
                    .publish(body, activation)
                    .unwrap_or_else(|_| panic!("actual target body installation"));
                migration.finish_arrival_transfer(None).unwrap();
                let address = target.observe(&target_pid).unwrap().unwrap();
                let mut lease = target.lease_pid(&target_pid).unwrap().unwrap();
                lease
                    .with_active_beam(|scope| {
                        let (task, _, _, _) = scope.into_parts();
                        assert_eq!(task.pid, target_pid);
                        assert_eq!(task.interp.ip, original_ip);
                        let mut tickets = Vec::new();
                        task.apply_pending_reservations(&mut |ticket| {
                            tickets.push(ticket.address())
                        });
                        if retained_kind == 0 {
                            assert_eq!(tickets, vec![address]);
                            assert_ne!(address, original_address);
                        } else {
                            assert!(tickets.is_empty());
                        }
                        assert_multicall(task, retained_kind, None);
                    })
                    .unwrap();
                lease.finish_parked();
                result_tx
                    .send(Ok((ack, migration)))
                    .unwrap_or_else(|_| panic!("original source receives ACK"));
                finish_rx.recv().unwrap();
            });
            match result_rx.recv().unwrap() {
                Ok((ack, _migration)) => {
                    assert!(target_accepts);
                    kernel
                        .residents
                        .commit_migration(source, ack)
                        .unwrap_or_else(|_| panic!("exact source ACK"));
                    drop(inverse);
                    finish_tx.send(()).unwrap();
                }
                Err((flight, mut migration)) => {
                    assert!(!target_accepts || refuse_heap);
                    let restoration = migration.prepare_source_restoration().unwrap();
                    let body = flight
                        .restore_owner_transfer_to_source(kernel.state.term_domain_lease(), inverse)
                        .unwrap_or_else(|(error, _, _)| {
                            panic!("original source inverse needs no allocation: {error:?}")
                        });
                    kernel
                        .residents
                        .restore_migration(source, body, &restoration)
                        .unwrap_or_else(|_| panic!("original source slot"));
                    restoration.publish();
                    migration.finish_arrival_transfer(None).unwrap();
                    let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
                    lease
                        .with_active_beam(|scope| {
                            let (task, _, _, _) = scope.into_parts();
                            assert_eq!(task.interp.ip, original_ip);
                            let mut tickets = Vec::new();
                            task.apply_pending_reservations(&mut |ticket| {
                                tickets.push(ticket.address())
                            });
                            if retained_kind == 0 {
                                assert_eq!(tickets, vec![original_address]);
                            } else {
                                assert!(tickets.is_empty());
                            }
                            assert_multicall(task, retained_kind, original_servers);
                        })
                        .unwrap();
                    lease.finish_parked();
                }
            }
            worker.join().unwrap();
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_pending_work_overflow_retries_inventory_then_closes_with_exact_reason() {
        use dreamvm_term::{OwnedTermVisitEvent, OwnedTermVisitor};

        #[derive(Default)]
        struct ReasonVisitor {
            tuple_arity: Option<usize>,
            atom: Option<erly_symbols::Atom>,
            limit: Option<i64>,
        }

        impl OwnedTermVisitor for ReasonVisitor {
            type Error = ();

            fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
                match event {
                    OwnedTermVisitEvent::BeginTuple { arity } => self.tuple_arity = Some(arity),
                    OwnedTermVisitEvent::Atom(atom) => self.atom = Some(atom),
                    OwnedTermVisitEvent::Small(limit) => self.limit = Some(limit),
                    OwnedTermVisitEvent::End => {}
                    _ => return Err(()),
                }
                Ok(())
            }
        }

        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let limit = dreamvm_process::PendingWorkLimit::new(17).expect("positive limit");
        assert!(matches!(
            kernel.select_pending_work_overflow_exit(
                &pid,
                dreamvm_process::PendingWorkKind::PendingMessages,
                limit,
            ),
            Ok(ResidentTerminalStart::Deferred)
        ));
        assert_eq!(kernel.pending_owner_exit_retry_len(), 1);

        FAIL_NEXT_PENDING_WORK_OVERFLOW_INVENTORY.with(|fail| fail.set(true));
        let first_due = kernel
            .pending_owner_exit_retry_deadline()
            .expect("the overflow exit retains one due entry");
        assert!(matches!(
            kernel.drive_due_pending_owner_exit(first_due),
            Some(PendingSelectedOwnerExitDrive::Reparked)
        ));
        assert_eq!(kernel.pending_owner_exit_retry_len(), 1);
        assert!(kernel.resident_has_pending_owner_exit(&pid));

        let retry_due = kernel
            .pending_owner_exit_retry_deadline()
            .expect("inventory refusal preserves the exact retry");
        let prepared = match kernel.drive_due_pending_owner_exit(retry_due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(prepared)) => prepared,
            Some(PendingSelectedOwnerExitDrive::Contained(_)) => {
                panic!("a successful rootless build does not require containment")
            }
            Some(PendingSelectedOwnerExitDrive::Deferred)
            | Some(PendingSelectedOwnerExitDrive::Reparked)
            | None => panic!("the released overflow reason becomes terminal-ready"),
        };
        let mut visitor = ReasonVisitor::default();
        prepared
            .reason()
            .clone()
            .visit_consuming(&mut visitor)
            .unwrap_or_else(|_| panic!("the built reason has a closed semantic projection"));
        assert_eq!(visitor.tuple_arity, Some(2));
        assert_eq!(
            visitor.atom.as_ref().map(erly_symbols::Atom::as_str),
            Some("message_queue_overflow")
        );
        assert_eq!(visitor.limit, Some(17));
        kernel.finish_prepared_selected_resident_terminal(prepared);
        assert!(!kernel.contains_resident(&pid));
        assert_eq!(kernel.pending_owner_exit_retry_len(), 0);
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_self_exit_ack_reports_only_fatal_canonical_reasons() {
        fn settle(reason: OwnedTerm, trap_exit: bool) -> bool {
            let mut kernel = claimed_kernel();
            let pid = kernel.spawn_resident(SpawnOpts::default());
            kernel
                .with_resident_mut(&pid, |process| process.flags.trap_exit = trap_exit)
                .expect("the selected self-exit target remains resident");
            let generation = kernel
                .state()
                .pid_directory_handle()
                .directory_generation(&pid)
                .expect("the selected self-exit source has one generation");
            let (ack, reply) = ProcessEffectAck::channel();

            assert!(kernel.settle_selected_host_exit(
                pid.clone(),
                generation,
                pid,
                reason,
                Some(ack),
            ));
            match reply
                .blocking_recv()
                .expect("the self-exit acknowledgement is delivered")
                .expect("the self-exit publication succeeds")
            {
                ProcessEffectOutcome::ExitAccepted { fatal_self } => fatal_self,
                other => panic!("expected an exit acknowledgement, got {other:?}"),
            }
        }

        assert!(
            settle(
                OwnedTerm::portable_atom(erly_symbols::Atom::known("kill")),
                true,
            ),
            "kill is fatal even while trapping exits"
        );

        assert!(
            settle(
                OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
                false,
            ),
            "a non-trapping self normal is terminal"
        );

        assert!(
            !settle(
                OwnedTerm::portable_atom(erly_symbols::Atom::known("shutdown")),
                true,
            ),
            "a trapped self abnormal exit is delivered without unwinding its host"
        );
    }

    #[cfg(feature = "beam")]
    struct TraceBlockedSelectedHost {
        pid: DreamPid,
        pending_message: Option<OwnedTerm>,
        callbacks: Arc<AtomicUsize>,
        exits: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
        retired_messages: Arc<AtomicUsize>,
    }

    #[cfg(feature = "beam")]
    impl Drop for TraceBlockedSelectedHost {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
            if self.pending_message.take().is_some() {
                self.retired_messages.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    #[cfg(feature = "beam")]
    impl dreamvm_rust_process::DriveRustProcess for TraceBlockedSelectedHost {
        fn pid(&self) -> &DreamPid {
            &self.pid
        }

        fn type_name(&self) -> &'static str {
            "trace-blocked-selected-host"
        }

        fn drive(
            &mut self,
            _residents: &mut dreamvm_process::ResidentOps<'_>,
        ) -> dreamvm_rust_process::DriveOutcome {
            self.callbacks.fetch_add(1, Ordering::SeqCst);
            let message = self
                .pending_message
                .take()
                .expect("the selected callback owns one retained message");
            drop(message);
            dreamvm_rust_process::DriveOutcome {
                messages: 1,
                receive_trace: None,
                stop: dreamvm_rust_process::SelectedRustProcessDriveStop::MessageDispatched,
            }
        }

        fn has_pending_selected_message(&self) -> bool {
            self.pending_message.is_some()
        }

        fn exit_owned(&mut self, _reason: OwnedTerm) -> dreamvm_rust_process::ExitDisposition {
            self.exits.fetch_add(1, Ordering::SeqCst);
            dreamvm_rust_process::ExitDisposition::Immediate
        }

        fn is_closed(&self) -> bool {
            false
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn receive_trace_batch_settles_before_bound_owner_migration() {
        use dreamvm_trace::flags::TRACE_RECEIVE;
        use dreamvm_trace::registry::{
            SESSION_DEFAULT, SelectedTraceDestination, SelectedTraceeAssociation,
        };

        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        bifs.extend_process_bif_resolver();
        let primary = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
        let mut schedulers =
            crate::SchedulerSet::build_with_online(primary, 2, 2).into_schedulers();
        let scheduler = &mut schedulers[1];
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "selected_send_destinations",
        ))
        .unwrap();
        let portable =
            dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(portable))
            .unwrap();
        let receiver = scheduler.spawn_activated_module(
            module,
            crate::EntryPoint {
                function: scheduler.atom_table().intern("receive_two").unwrap(),
                args: Vec::new(),
            },
            SpawnOpts::default(),
        );
        let mut waiting = false;
        for _ in 0..32 {
            if matches!(scheduler.run_one(), crate::RunResult::Waiting(ref pid) if pid == &receiver)
            {
                waiting = true;
                break;
            }
        }
        assert!(
            waiting,
            "the real BEAM receiver activates and parks before arrival"
        );
        let tracer = scheduler.kernel.spawn_resident(SpawnOpts::default());
        {
            let vm = scheduler.vm_registries();
            let mut sessions = vm.trace.write().unwrap();
            let reservation = sessions
                .reserve_selected_tracee(SESSION_DEFAULT, 1)
                .unwrap();
            sessions
                .publish_selected_tracee(
                    &reservation,
                    receiver.clone(),
                    dreamvm_trace::registry::SelectedTraceePublication::Set {
                        flags: TRACE_RECEIVE,
                        association: SelectedTraceeAssociation::Direct(
                            SelectedTraceDestination::Process(tracer.clone()),
                        ),
                    },
                )
                .unwrap();
        }
        let kernel = &mut scheduler.kernel;
        kernel
            .publish_selected_mailbox_payload(
                &receiver,
                SelectedMailboxPayload::Owned(OwnedTerm::portable_small(73).unwrap()),
                dreamvm_process::InboxMessageTokenPurpose::Preserve,
                false,
                true,
                Some(dreamvm_resources::SelectedMessageFrom::Process(tracer)),
                None,
            )
            .unwrap()
            .unwrap();

        // Prepare the actual batch without publishing its trace destinations.
        // The original resident holder must retain this kernel-local cursor.
        let term_lease = kernel.state.term_domain_lease();
        let mut lease = kernel.residents.lease_pid(&receiver).unwrap().unwrap();
        let batch = lease
            .with_active_beam(|scope| {
                let (_, mut heap_scope, _, mut resident) = scope.into_parts();
                prepare_selected_receive_trace_batch(
                    &kernel.state,
                    resident.process_mut(),
                    &mut heap_scope,
                    term_lease,
                    None,
                    None,
                    None,
                )
            })
            .unwrap();
        let SelectedReceiveTracePreparation::Ready(batch) = batch else {
            panic!("the actual receive batch is prepared before migration");
        };
        lease.restore_origin().unwrap();
        assert!(
            kernel
                .pending_selected_receive_traces
                .insert(receiver.clone(), batch)
                .is_none()
        );
        assert!(kernel.residents.migration_candidate().is_err());
        kernel.with_resident_mut(&receiver, |process| process.set_scheduler_binding(1));
        assert!(
            kernel
                .residents
                .binding_migration_destination(&receiver)
                .is_err()
        );
        let route = kernel
            .state
            .pid_directory_handle()
            .resolve_route(&receiver)
            .unwrap();
        assert!(kernel.residents.withdraw_migration(&route).is_err());

        // Evacuation must retain the original local service frontier even
        // after its physical home stops admitting ordinary BEAM slices.
        kernel.with_resident_mut(&receiver, |process| process.set_scheduler_binding(0));
        let transitions = Arc::clone(kernel.online_transitions.as_ref().unwrap());
        let (request, mut completion) = transitions.prepare(1, &kernel.state, &receiver).unwrap();
        request.publish();
        let environment = scheduler.arc_environment();
        scheduler
            .kernel
            .service_offline_owner_transfers(true, &environment.halt_cell);
        assert!(
            transitions.home_request(1).is_some(),
            "the old home cannot acknowledge its retained receive transaction"
        );
        assert!(completion.poll().unwrap().is_none());
        scheduler
            .kernel
            .residents
            .nominate_pending_service(&receiver, 0, 0)
            .unwrap();
        assert!(!scheduler.is_online());
        let _ = scheduler.run_one();
        let kernel = &mut scheduler.kernel;
        kernel.with_resident_mut(&receiver, |process| process.set_scheduler_binding(1));
        assert!(
            !kernel
                .pending_selected_receive_traces
                .contains_key(&receiver)
        );
        assert_eq!(
            kernel.with_resident(&receiver, |process| process
                .has_selected_receive_trace_holder()),
            Some(false)
        );
        assert_eq!(
            kernel
                .residents
                .binding_migration_destination(&receiver)
                .unwrap(),
            Some(0)
        );
        let (source, body) = kernel.residents.withdraw_migration(&route).unwrap();
        kernel
            .residents
            .abort_prepared_migration(source, body, &route)
            .unwrap_or_else(|_| panic!("the exact original body restores after qualification"));
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_native_receive_trace_settles_before_next_arrival() {
        use dreamvm_trace::flags::TRACE_RECEIVE;
        use dreamvm_trace::registry::{
            SESSION_DEFAULT, SelectedTraceDestination, SelectedTraceeAssociation,
        };

        let spawn_defaults = Arc::new(SpawnDefaultsStore::new());
        let atom_table = Arc::new(AtomTable::default());
        let state = ProcessState::new_with_runtime_limits(
            Arc::clone(&atom_table),
            Arc::clone(&spawn_defaults),
            Arc::new(PendingWorkDefaultsStore::with_limits(
                PendingWorkLimits::new(),
            )),
            ProcessLimit::default(),
        );
        let mut kernel = ProcessKernel::from_state(atom_table, state, 0);
        kernel
            .claim_resident_home()
            .expect("the test owns its final Home");
        let taskless = kernel.spawn_resident(SpawnOpts::default());
        let host = kernel.spawn_resident(SpawnOpts::default());
        let tracer = kernel.spawn_resident(SpawnOpts::default());
        let directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&host)
            .expect("the host keeps its exact directory generation");
        let count = Arc::new(AtomicUsize::new(0));
        let prepared = kernel
            .host_attachments
            .prepare_active(
                Box::new(TraceBlockedSelectedHost {
                    pid: host.clone(),
                    pending_message: None,
                    callbacks: Arc::clone(&count),
                    exits: Arc::clone(&count),
                    drops: Arc::clone(&count),
                    retired_messages: Arc::clone(&count),
                }),
                directory,
            )
            .expect("the test host attachment reserves");
        let key = kernel.host_attachments.install_prepared_active(prepared);
        let mut lease = kernel
            .residents
            .lease_pid(&host)
            .expect("the test Store remains coherent")
            .expect("the host remains resident");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        lease.finish_parked();

        let vm = Arc::new(
            dreamvm_bif_erlang::VmRegistries::with_spawn_defaults_environment_and_identity(
                spawn_defaults,
                Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
                kernel.state.identity_domain().clone(),
            )
            .expect("qualified original test VM clock"),
        );
        {
            let mut sessions = vm.trace.write().expect("test trace registry");
            for target in [&taskless, &host] {
                let reservation = sessions
                    .reserve_selected_tracee(SESSION_DEFAULT, 1)
                    .expect("test membership reserves");
                sessions
                    .publish_selected_tracee(
                        &reservation,
                        target.clone(),
                        dreamvm_trace::registry::SelectedTraceePublication::Set {
                            flags: TRACE_RECEIVE,
                            association: SelectedTraceeAssociation::Direct(
                                SelectedTraceDestination::Process(tracer.clone()),
                            ),
                        },
                    )
                    .expect("test membership publishes");
            }
        }
        kernel.set_vm_registries(vm);

        for (target, value) in [(&taskless, 73), (&host, 74)] {
            kernel
                .publish_selected_mailbox_payload(
                    target,
                    SelectedMailboxPayload::Owned(OwnedTerm::portable_small(value).unwrap()),
                    dreamvm_process::InboxMessageTokenPurpose::Preserve,
                    false,
                    true,
                    Some(dreamvm_resources::SelectedMessageFrom::Process(
                        tracer.clone(),
                    )),
                    None,
                )
                .expect("native destination publishes the source message")
                .expect("native destination remains live");
            assert_eq!(
                kernel.with_resident(target, |process| process.inbox.message_len()),
                Some(1),
                "a receive event starts after its source is visible"
            );
            assert_eq!(
                kernel.with_resident(target, |process| process
                    .has_selected_receive_trace_holder()),
                Some(true),
            );
            assert!(matches!(
                kernel.service_selected_receive_trace(target, None, None, None),
                SelectedReceiveTraceService::Completed
            ));
            assert_eq!(
                kernel.with_resident(target, |process| process
                    .has_selected_receive_trace_holder()),
                Some(false),
            );
        }
        assert_eq!(
            kernel.with_resident(&tracer, |process| process.inbox.message_len()),
            Some(0),
            "trace events remain staged until their destination owner drains"
        );
        assert!(matches!(
            kernel.drain_selected_resident_staging(&tracer, None),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert_eq!(
            kernel.with_resident(&tracer, |process| process.inbox.message_len()),
            Some(2),
            "taskless and RustHost arrivals each publish one receive event"
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn exact_slot_restoration_finishes_before_offline_binding_suspends() {
        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        bifs.extend_process_bif_resolver();
        let primary = crate::Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs)
            .expect("qualified test VM clock");
        let mut schedulers =
            crate::SchedulerSet::build_with_online(primary, 2, 2).into_schedulers();
        let scheduler = &mut schedulers[1];
        let environment = scheduler.arc_environment();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "fairness_spawn_burst",
        ))
        .expect("parse committed spin fixture");
        let module = dreamvm_ir::lower(&beam, environment.bifs.bif_table.as_ref())
            .expect("lower spin fixture");
        let module = scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate spin fixture");
        let function = scheduler.atom_table().intern("child").unwrap();
        let entry = scheduler
            .prepare_selected_direct_entry(function, &[])
            .expect("prepare bound spin entry");
        let pid = scheduler.spawn_activated_module(
            module,
            entry,
            SpawnOpts {
                scheduler_binding: core::num::NonZeroUsize::new(2),
                ..SpawnOpts::default()
            },
        );
        scheduler
            .kernel
            .drive_next_beam_slot(
                2,
                &Cell::new(true),
                &environment.dist_buf_busy_limit,
                None,
                |_scope| (),
                |_, _, _| {},
            )
            .expect("withdraw the original slot for cleanup")
            .expect("the online bound resident is eligible");
        let address = scheduler.kernel.residents.observe(&pid).unwrap().unwrap();
        let restored = scheduler
            .kernel
            .drive_same_beam_slot(
                1,
                &pid,
                address,
                &Cell::new(true),
                &environment.dist_buf_busy_limit,
                None,
                |_scope| true,
                |_, _, _| {},
            )
            .expect("restore exact open slot")
            .expect("offline binding cannot erase open settlement");
        assert!(restored.value);
        let next = scheduler
            .kernel
            .drive_next_beam_slot(
                1,
                &Cell::new(false),
                &environment.dist_buf_busy_limit,
                None,
                |_scope| panic!("an offline binding cannot start another slot"),
                |_, _, _| {},
            )
            .expect("retain suspended bound queue membership");
        assert!(next.is_none());
        environment
            .vm_registries
            .online_schedulers
            .store(1, Ordering::Relaxed);
        assert!(!scheduler.has_runnable_work());
        assert!(matches!(scheduler.run_one(), crate::RunResult::Drained));
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_active_halt_scope_panic_closes_before_resuming_original_incident() {
        let outcome = std::thread::Builder::new()
            .name("active-halt-unwind".into())
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                let mut bifs = dreamvm_bif_erlang::BifTable::new();
                bifs.extend_process_bif_resolver();
                let mut scheduler = crate::Scheduler::new(
                    dreamvm_atom_table::AtomTable::default(),
                    bifs,
                ).expect("qualified test VM clock");
                let environment = scheduler.arc_environment();
                let beam = dreamvm_loader::parse_beam(
                    dreamvm_test_fixtures::fixture_bytes("arith"),
                ).expect("parse committed arithmetic fixture");
                let module = dreamvm_ir::lower(&beam, environment.bifs.bif_table.as_ref())
                    .expect("lower arithmetic fixture");
                let module = scheduler.activate_portable_module(Arc::new(module))
                    .expect("activate arithmetic fixture");
                let function = scheduler.atom_table().intern("add").unwrap();
                let entry = scheduler.prepare_selected_direct_entry(
                    function,
                    &[erly_etf::Term::SmallInteger(1), erly_etf::Term::SmallInteger(2)],
                ).expect("prepare selected arithmetic arguments");
                let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
                // Activate the genuine Task without executing its entry producer.
                reject_next_terminal_cleanup_allocation_for_test();
                assert!(matches!(scheduler.run_one(), crate::RunResult::Yielded(ref target) if target == &pid));
                let directory = scheduler.kernel.state.pid_directory_handle();
                assert!(directory.directory_generation(&pid).is_some());
                let cleaned = Cell::new(false);
                let original = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = scheduler.kernel.drive_next_beam_slot(
                        usize::MAX,
                        &Cell::new(false),
                        &environment.dist_buf_busy_limit,
                        None,
                        |scope| {
                            let (_task, _heap, mut active) = scope.into_parts();
                            active.remove_halted().expect("select transient Halt");
                            std::panic::panic_any("active Halt scope incident");
                        },
                        |kernel, target, _halt| {
                            assert_eq!(target, &pid);
                            assert!(!cleaned.replace(true), "halt cleanup runs once");
                            let lease = kernel.residents.lease_pid(target).unwrap().expect(
                                "cleanup borrows the restored seat before physical close",
                            );
                            assert_eq!(lease.address().directory_generation(), directory.directory_generation(target).unwrap());
                            lease.finish_parked();
                            std::panic::panic_any("postlease Halt cleanup incident");
                        },
                    );
                })).expect_err("selected Halt resumes the original scope incident");
                assert_eq!(original.downcast_ref::<&str>(), Some(&"active Halt scope incident"));
                assert!(cleaned.get());
                assert!(directory.directory_generation(&pid).is_none());
                assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 0);
                assert!(scheduler.kernel.resident_pid(&pid).is_none());
            })
            .expect("spawn canonical interpreter stack")
            .join();
        if let Err(incident) = outcome {
            std::panic::resume_unwind(incident);
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn terminal_cleanup_refusal_retains_inputs_until_once_only_close() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let directory = kernel.state().pid_directory_handle();
        let generation = directory.directory_generation(&pid).unwrap();
        let callbacks = Arc::new(AtomicUsize::new(0));
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let attachment = kernel
            .host_attachments
            .prepare_active(
                Box::new(TraceBlockedSelectedHost {
                    pid: pid.clone(),
                    pending_message: None,
                    callbacks: Arc::clone(&callbacks),
                    exits: Arc::clone(&exits),
                    drops: Arc::clone(&drops),
                    retired_messages: Arc::new(AtomicUsize::new(0)),
                }),
                generation,
            )
            .unwrap();
        let key = kernel.host_attachments.install_prepared_active(attachment);
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        lease.finish_parked();

        REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION.with(|reject| reject.set(true));
        assert!(matches!(
            kernel.select_resident_exit(&pid, ExitReason::Normal),
            Ok(ResidentTerminalStart::Deferred)
        ));
        assert!(kernel.residents.pending_owner_exit_is_admission(&pid));
        assert_eq!(kernel.pending_owner_exit_retry_len(), 1);
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert_eq!(directory.directory_generation(&pid), Some(generation));

        REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION.with(|reject| reject.set(true));
        let due = kernel.pending_owner_exit_retry_deadline().unwrap();
        assert!(matches!(
            kernel.drive_due_pending_owner_exit(due),
            Some(PendingSelectedOwnerExitDrive::Reparked)
        ));
        assert!(kernel.residents.pending_owner_exit_is_admission(&pid));
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert_eq!(kernel.pending_owner_exit_retry_len(), 1);

        let mut prepared = None;
        for _ in 0..8 {
            let due = kernel.pending_owner_exit_retry_deadline().unwrap();
            match kernel.drive_due_pending_owner_exit(due) {
                Some(PendingSelectedOwnerExitDrive::Prepared(terminal)) => {
                    prepared = Some(terminal);
                    break;
                }
                Some(PendingSelectedOwnerExitDrive::Reparked) => {}
                _ => panic!("the retained normal terminal must complete normally"),
            }
        }
        let prepared = prepared.expect("bounded terminal admission and fanout complete");
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);
        let retry_due = dreamvm_timer::now_ms();
        kernel.park_prepared_selected_owner_exit_retry(prepared, 0, retry_due);
        assert!(
            !kernel.resident_pids().contains(&pid),
            "a qualified retained closing seat is absent from live idle enumeration"
        );
        kernel.residents.visit_any_process(&pid, &mut |process| {
            assert!(
                process.is_none(),
                "closing authority does not grant an idle live read"
            );
        });
        assert_eq!(kernel.pending_owner_exit_retry_deadline(), Some(retry_due));
        let prepared = match kernel.drive_due_pending_owner_exit(retry_due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(prepared)) => prepared,
            _ => panic!("the exact closing purpose remains driveable after live enumeration"),
        };
        assert_eq!(
            exits.load(Ordering::SeqCst),
            1,
            "retry never repeats the accepted host exit"
        );
        kernel.finish_prepared_selected_resident_terminal(prepared);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(directory.directory_generation(&pid).is_none());
        assert_eq!(kernel.pending_owner_exit_retry_len(), 0);

        // A committed halt must close even while ordinary cold allocation refuses.
        let halted = kernel.spawn_resident(SpawnOpts::default());
        REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION.with(|reject| reject.set(true));
        let selected = match kernel.select_resident_halt(&halted).unwrap() {
            ResidentHaltStart::Ready(selected) => selected,
            _ => panic!("halt selects an allocation-free close"),
        };
        assert!(REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION.with(|reject| reject.replace(false)));
        kernel.finish_selected_halt_terminal(selected);
        assert!(directory.directory_generation(&halted).is_none());

        struct HaltReasonProbe {
            directory: Arc<dreamvm_process::PidDirectory>,
            pid: DreamPid,
            drops: Arc<AtomicUsize>,
            closed_at_drop: Arc<std::sync::atomic::AtomicBool>,
        }
        impl Drop for HaltReasonProbe {
            fn drop(&mut self) {
                self.closed_at_drop.store(
                    self.directory.directory_generation(&self.pid).is_none(),
                    Ordering::SeqCst,
                );
                self.drops.fetch_add(1, Ordering::SeqCst);
            }
        }
        impl ErasedResource for HaltReasonProbe {
            fn is_closed(&self) -> bool {
                false
            }
            fn force_close(&self) {}
            fn as_any(&self) -> &dyn Any {
                self
            }
        }

        let panic_pid = kernel.spawn_resident(SpawnOpts::default());
        let reason_drops = Arc::new(AtomicUsize::new(0));
        let closed_at_drop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let resource = ResourceRef::from_erased(
            Arc::new(HaltReasonProbe {
                directory: Arc::clone(&directory),
                pid: panic_pid.clone(),
                drops: Arc::clone(&reason_drops),
                closed_at_drop: Arc::clone(&closed_at_drop),
            }),
            "halted_live_panic_reason",
        );
        let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
            let value = builder.resource(resource)?;
            builder.select_result(value)
        })
        .unwrap();
        let (reason, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            kernel.state.term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| kernel.atom_table.intern(atom.as_str()),
        )
        .unwrap();
        assert!(!incident);
        let selected = match kernel
            .select_resident_exit(&panic_pid, ExitReason::Normal)
            .unwrap()
        {
            ResidentTerminalStart::Ready(selected) => selected,
            _ => panic!("taskless panic seed selects its existing retry owner"),
        };
        kernel.park_live_panic_owner_exit_retry(
            selected,
            LivePanicOwnerExitPayload::Owned {
                reason: Some(reason),
            },
            0,
            0,
        );
        assert_eq!(reason_drops.load(Ordering::SeqCst), 0);
        REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION.with(|reject| reject.set(true));
        let selected = match kernel.select_resident_halt(&panic_pid).unwrap() {
            ResidentHaltStart::Ready(selected) => selected,
            _ => panic!("halt reuses the admitted live-panic cleanup owner"),
        };
        assert!(REJECT_NEXT_TERMINAL_CLEANUP_ALLOCATION.with(|reject| reject.replace(false)));
        assert_eq!(reason_drops.load(Ordering::SeqCst), 0);
        assert!(directory.directory_generation(&panic_pid).is_some());
        kernel.finish_selected_halt_terminal(selected);
        assert_eq!(reason_drops.load(Ordering::SeqCst), 1);
        assert!(closed_at_drop.load(Ordering::SeqCst));
        assert!(directory.directory_generation(&panic_pid).is_none());
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_receive_trace_settles_before_first_terminal_and_retires_callback() {
        use dreamvm_process::ResidentSeqTraceReceiveRecipe;
        use dreamvm_trace::message::TraceTimestampSnapshot;

        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let tracer = kernel.spawn_resident(SpawnOpts::default());
        let directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .expect("the selected host has one directory generation");
        let callbacks = Arc::new(AtomicUsize::new(0));
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let retired_messages = Arc::new(AtomicUsize::new(0));
        let prepared = kernel
            .host_attachments
            .prepare_active(
                Box::new(TraceBlockedSelectedHost {
                    pid: pid.clone(),
                    pending_message: Some(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                        "callback_message",
                    ))),
                    callbacks: Arc::clone(&callbacks),
                    exits: Arc::clone(&exits),
                    drops: Arc::clone(&drops),
                    retired_messages: Arc::clone(&retired_messages),
                }),
                directory,
            )
            .expect("the selected host attachment reserves");
        let key = kernel.host_attachments.install_prepared_active(prepared);
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the fixture Store remains coherent")
            .expect("the selected host remains resident");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        lease.finish_parked();
        kernel
            .host_attachments
            .install_pending_receive_recipe_for_test(
                &pid,
                tracer,
                ResidentSeqTraceReceiveRecipe::new(
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("trace_message")),
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("trace_label")),
                    9,
                    10,
                    None,
                    pid.clone(),
                    TraceTimestampSnapshot::None,
                ),
            );

        assert!(matches!(
            kernel.select_resident_exit(&pid, ExitReason::SystemLimit),
            Ok(ResidentTerminalStart::Deferred)
        ));
        assert_eq!(kernel.pending_owner_exit_retry_len(), 1);
        assert!(kernel.resident_has_pending_owner_exit(&pid));
        assert!(matches!(
            kernel.select_resident_exit(&pid, ExitReason::Kill),
            Ok(ResidentTerminalStart::Deferred)
        ));
        assert_eq!(kernel.pending_owner_exit_retry_len(), 1);
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);

        let first_due = kernel
            .pending_owner_exit_retry_deadline()
            .expect("the trace-blocked exit has one deadline");
        assert!(matches!(
            kernel.drive_due_pending_owner_exit(first_due),
            Some(PendingSelectedOwnerExitDrive::Reparked)
        ));
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);

        // Live enumeration excludes this exiting resident; its selected
        // service still settles the receive event before terminal delivery.
        let (progressed, returned_exits, retry) = kernel.drive_rust_host_with(&pid, |_, _, _| {});
        assert!(progressed);
        assert!(returned_exits.is_empty());
        assert!(!retry);
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);
        assert!(!kernel.host_attachments.receive_trace_pending(&pid));

        let released_due = kernel
            .pending_owner_exit_retry_deadline()
            .expect("trace settlement releases the exact owner exit");
        let prepared = match kernel.drive_due_pending_owner_exit(released_due) {
            Some(PendingSelectedOwnerExitDrive::Prepared(prepared))
            | Some(PendingSelectedOwnerExitDrive::Contained(prepared)) => prepared,
            Some(PendingSelectedOwnerExitDrive::Deferred) => {
                panic!("the immediate fixture host cannot defer its terminal")
            }
            Some(PendingSelectedOwnerExitDrive::Reparked) | None => {
                panic!("the released owner exit must become terminal-ready")
            }
        };
        kernel.finish_prepared_selected_resident_terminal(prepared);
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(retired_messages.load(Ordering::SeqCst), 1);
        assert!(kernel.resident_pid(&pid).is_none());
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_host_reply_fatal_closes_before_callback_and_releases_cutoff() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .expect("the selected host has one directory generation");
        let callbacks = Arc::new(AtomicUsize::new(0));
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let retired_messages = Arc::new(AtomicUsize::new(0));
        let prepared = kernel
            .host_attachments
            .prepare_active(
                Box::new(TraceBlockedSelectedHost {
                    pid: pid.clone(),
                    pending_message: Some(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                        "retained_callback_message",
                    ))),
                    callbacks: Arc::clone(&callbacks),
                    exits: Arc::clone(&exits),
                    drops: Arc::clone(&drops),
                    retired_messages: Arc::clone(&retired_messages),
                }),
                directory,
            )
            .expect("the selected host attachment reserves");
        let key = kernel.host_attachments.install_prepared_active(prepared);
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the fixture Store remains coherent")
            .expect("the selected host remains resident");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        lease.finish_parked();

        let reply = dreamvm_messaging::ReplyTo::from_selected_parts(
            pid.clone(),
            kernel.state().mint_ref(),
            OwnedTerm::portable_atom(erly_symbols::Atom::known("reply_tag")),
            false,
        );
        let (target, source) = reply
            .into_unscoped_node_reply_source(29_i64)
            .unwrap_or_else(|_| panic!("the unscoped reply retains one semantic source"));
        kernel.accept_selected_rust_host_reply_source(pid.clone(), directory, target, source);
        assert!(kernel.selected_host_op_cutoff_active());

        // No VM registry authority makes destination preflight terminal. The
        // send source retires, owner exit wins, and the retained callback
        // argument is destroyed with the attachment without being dispatched.
        let (progressed, legacy_exits) = kernel.drive_rust_hosts_with(None, |_, _, _| {});
        assert!(progressed);
        assert!(legacy_exits.is_empty());
        assert!(!kernel.selected_host_op_cutoff_active());
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);
        // The original selected terminal may need complete-root preparation.
        // Advance that same owner-exit purpose, as the scheduler service does.
        for _ in 0..64 {
            if kernel
                .state()
                .pid_directory_handle()
                .directory_generation(&pid)
                .is_none()
            {
                break;
            }
            let due = kernel
                .pending_owner_exit_retry_deadline()
                .expect("a retained fatal host owns its terminal retry");
            match kernel.drive_due_pending_owner_exit(due) {
                Some(PendingSelectedOwnerExitDrive::Prepared(terminal)) => {
                    kernel.finish_prepared_selected_resident_terminal(terminal);
                }
                Some(PendingSelectedOwnerExitDrive::Reparked) => {}
                _ => panic!("the original fatal owner terminal must remain driveable"),
            }
            assert_eq!(callbacks.load(Ordering::SeqCst), 0);
        }
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(retired_messages.load(Ordering::SeqCst), 1);
        assert!(kernel.resident_pid(&pid).is_none());
    }

    #[cfg(feature = "beam")]
    #[test]
    fn retain_first_panic_contains_later_destructor_and_attempts_suffix() {
        struct HostilePayload(std::sync::Arc<AtomicUsize>);

        impl Drop for HostilePayload {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
                panic!("hostile caught-panic payload destructor");
            }
        }

        let attempts = AtomicUsize::new(0);
        let hostile_drops = std::sync::Arc::new(AtomicUsize::new(0));
        let mut first = None;

        attempts.fetch_add(1, Ordering::SeqCst);
        retain_first_panic(
            Err(Box::new("chronological first") as crate::host_attachment::HostPanic),
            &mut first,
        );
        attempts.fetch_add(1, Ordering::SeqCst);
        retain_first_panic(
            Err(
                Box::new(HostilePayload(std::sync::Arc::clone(&hostile_drops)))
                    as crate::host_attachment::HostPanic,
            ),
            &mut first,
        );
        attempts.fetch_add(1, Ordering::SeqCst);
        retain_first_panic(Ok(()), &mut first);

        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        assert_eq!(hostile_drops.load(Ordering::SeqCst), 1);
        crate::host_attachment::retire_panic_contained(
            first.expect("the chronological first incident stays retained"),
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_routed_ready_link_drains_through_taskless_arrival_claim() {
        use dreamvm_resources::cross_sched::Channel;

        let mut kernel = claimed_kernel();
        // This proof exercises routed publication. Standalone kernels leave
        // sibling routing disabled; join its canonical facade before birth.
        let directory = kernel.state().pid_directory_handle().enable_inbox_routes();
        kernel.state_mut().install_inbox_directory(directory);
        let parent = kernel.spawn_resident(SpawnOpts::default());
        let child = kernel.spawn_resident(SpawnOpts::default());
        let route = kernel
            .state()
            .pid_directory_handle()
            .resolve_route(&parent)
            .expect("the published parent retains one exact active route");
        let (raw_sender, _raw_receiver) = Channel::<CrossSchedSignal>::new();
        kernel
            .state_mut()
            .install_cross_sched_outbox(0, vec![raw_sender], Box::new(|_| 0));
        let (arrival_sender, arrival_receiver) =
            Channel::<dreamvm_process::ArrivalWakeNotice>::new();
        kernel
            .state_mut()
            .install_arrival_cross_sched_outbox(vec![arrival_sender]);

        assert!(
            kernel
                .with_resident_mut(&child, |process| process.try_reserve_ready_link().is_ok())
                .unwrap_or(false)
        );
        assert_eq!(
            kernel.state().stage_exact_ready_link(&child, route),
            Some(parent.clone())
        );
        kernel
            .with_resident_mut(&child, |process| {
                process.rare_mut().links.insert(parent.clone());
            })
            .expect("the child retains its reserved ready-link half");
        let notice = arrival_receiver
            .take_front()
            .expect("the first accepted arrival publishes one exact notice");
        assert!(arrival_receiver.is_empty());
        assert_eq!(notice.route().key().pid(), &parent);
        let claim = notice
            .into_owner_claim()
            .expect("the exact posted notice becomes one resident owner claim");
        kernel.with_resident_owner(|owner| {
            dreamvm_process::ResidentOwner::commit_arrival_owner_claim(owner, claim)
        });
        assert!(
            kernel
                .residents
                .resident_has_pending_action(&parent)
                .expect("the parent retains its reserved Action seat")
        );
        assert!(kernel.resident_has_staged_ingress(&parent));
        assert!(matches!(
            kernel.drain_selected_resident_staging(&parent, None),
            ResidentStagedDrainOutcome::SignalBoundary {
                retirement_incident: false,
            }
        ));
        assert!(kernel.drain_native_process_signals(&parent));
        assert!(matches!(
            kernel.drain_selected_resident_staging(&parent, None),
            ResidentStagedDrainOutcome::Drained {
                retirement_incident: false,
            }
        ));
        assert!(!kernel.resident_has_staged_ingress(&parent));

        assert!(
            kernel
                .with_resident(&parent, |process| {
                    process
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&child))
                })
                .unwrap_or(false)
        );
    }

    #[cfg(feature = "beam")]
    fn stage_taskless_test_gc(
        kernel: &mut ProcessKernel,
        requester: &DreamPid,
        target: &DreamPid,
        id: i64,
    ) {
        let route = kernel
            .state
            .prepare_resident_delivery_route(target)
            .unwrap()
            .unwrap();
        // Request IDs are arbitrary terms. A boxed tuple forces this existing
        // full-GC proof to carry a collector-rewritten resident root, unlike
        // the previous nonmoving Small identifier.
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let tag = builder.atom(erly_symbols::Atom::known("gc_request"))?;
            let value = builder.small(id)?;
            let tuple = builder.tuple(&[tag, value])?;
            builder.select_result(tuple)
        })
        .unwrap();
        let (id, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            kernel.state.term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| kernel.atom_table.intern(atom.as_str()),
        )
        .unwrap();
        assert!(!incident);
        let mut roles = dreamvm_term::OwnedTermCohort::reserve_exact_storage(1).unwrap();
        roles.push(id);
        let roles = dreamvm_term::OwnedTermCohort::from_preallocated(roles).unwrap();
        let delivery = route
            .prepare_system_task(
                roles,
                requester.clone(),
                SystemTaskKind::GarbageCollect {
                    mode: dreamvm_process::GcRequest::Major,
                },
                None,
            )
            .unwrap();
        assert!(
            kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })
                .unwrap()
        );
        assert!(matches!(
            kernel.drain_selected_resident_staging(target, None),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert!(kernel.drain_native_process_signals_without_service(target));
        assert!(
            kernel
                .with_resident(target, dreamvm_process::Process::has_pending_system_gc)
                .unwrap()
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_owner_exit_retires_folded_and_queued_introspection_once() {
        use dreamvm_resources::{
            IntrospectItems, ResidentIntrospectReplyAck, ResidentIntrospectResult,
        };
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        let mut kernel = claimed_kernel();
        let requester = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        kernel
            .with_resident_mut(&target, |process| {
                process.status = ProcessStatus::Runnable;
            })
            .unwrap();
        let mut waits = Vec::new();
        for ordinal in 0..2 {
            let (ack, wait) = ResidentIntrospectReplyAck::channel();
            waits.push(wait);
            let reply = kernel
                .state
                .prepare_resident_delivery_route(&requester)
                .unwrap()
                .unwrap()
                .prepare_introspect_reply(ack)
                .unwrap();
            let request = kernel
                .state
                .prepare_resident_delivery_route(&target)
                .unwrap()
                .unwrap()
                .prepare_introspect_request(IntrospectItems::CurrentFunction, reply, false)
                .unwrap();
            assert!(
                kernel
                    .with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, request)
                    })
                    .unwrap()
            );
            if ordinal == 0 {
                assert!(matches!(
                    kernel.drain_selected_resident_staging(&target, None),
                    ResidentStagedDrainOutcome::SignalBoundary { .. }
                ));
            }
        }
        assert_eq!(
            kernel.with_resident(&target, |process| process.status.clone()),
            Some(ProcessStatus::Runnable)
        );
        kernel.exit_process(&target, ExitReason::Kill);
        if kernel.contains_resident(&target) {
            let due = kernel.pending_owner_exit_retry_deadline().unwrap();
            let prepared = match kernel.drive_due_pending_owner_exit(due) {
                Some(PendingSelectedOwnerExitDrive::Prepared(prepared)) => prepared,
                _ => panic!("the exact owner exit completes its sealed prefix"),
            };
            kernel.finish_prepared_selected_resident_terminal(prepared);
        }
        assert!(!kernel.contains_resident(&target));
        // Each original terminal reply reaches the same signal-service
        // boundary before intake can publish its later producer suffix.
        for _ in &waits {
            assert!(matches!(
                kernel.drain_selected_resident_staging(&requester, None),
                ResidentStagedDrainOutcome::SignalBoundary { .. }
            ));
            assert!(kernel.drain_native_process_signals_without_service(&requester));
        }
        assert!(matches!(
            kernel.drain_selected_resident_staging(&requester, None),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        let mut context = Context::from_waker(Waker::noop());
        for wait in &mut waits {
            assert!(matches!(
                std::pin::Pin::new(wait).poll(&mut context),
                Poll::Ready(ResidentIntrospectResult::Undefined)
            ));
        }
        assert!(!kernel.resident_has_staged_ingress(&requester));
        assert!(!kernel.drain_native_process_signals_without_service(&requester));
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_service_retry_redrives_taskless_reply_exactly_once() {
        let mut kernel = claimed_kernel();
        let requester = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        stage_taskless_test_gc(&mut kernel, &requester, &target, 71);
        kernel
            .nominate_pending_resident_service(&target, 0, 10)
            .expect("resident admission pre-reserved Service capacity");

        let first = kernel
            .pending_resident_service_due(10)
            .expect("the first Service observation is due");
        kernel
            .renew_pending_resident_service(&first, 1, 20)
            .expect("a retry preserves the exact indexed resident");
        assert_eq!(kernel.pending_resident_service_len(), 1);
        assert!(
            kernel
                .with_resident(&target, dreamvm_process::Process::has_pending_system_gc)
                .unwrap_or(false)
        );
        assert!(kernel.pending_resident_service_due(19).is_none());

        // An unrelated wake may still fold native signals, but the retained
        // marker is the sole authority allowed to consume the accepted task.
        assert!(!kernel.drain_native_process_signals_without_service(&target));
        assert!(
            kernel
                .with_resident(&target, dreamvm_process::Process::has_pending_system_gc)
                .unwrap_or(false)
        );
        assert_eq!(kernel.pending_resident_service_len(), 1);

        let due = kernel
            .pending_resident_service_due(20)
            .expect("the renewed Service observation becomes due");
        assert!(matches!(
            kernel.complete_taskless_selected_system_tasks(&target),
            SelectedSystemTaskService::Completed
        ));
        assert!(matches!(
            kernel.complete_pending_resident_service(&due),
            Ok(true)
        ));
        assert!(
            !kernel
                .with_resident(&target, dreamvm_process::Process::has_pending_system_gc)
                .unwrap_or(true)
        );
        assert_eq!(kernel.pending_resident_service_len(), 0);
        assert!(kernel.resident_has_staged_ingress(&requester));
        assert!(matches!(
            kernel.drain_selected_resident_staging(&requester, None),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert_eq!(
            kernel.with_resident(&requester, dreamvm_process::Process::pending_message_len),
            Some(1)
        );

        assert!(matches!(
            kernel.complete_taskless_selected_system_tasks(&target),
            SelectedSystemTaskService::Completed
        ));
        assert!(!kernel.resident_has_staged_ingress(&requester));
        assert_eq!(
            kernel.with_resident(&requester, dreamvm_process::Process::pending_message_len),
            Some(1),
            "one retained request produces one reply"
        );
        let reply = kernel
            .test_take_mailbox_message(&requester)
            .unwrap()
            .expect("the executed collection retains its boxed request ID");
        assert_eq!(
            dreamvm_etf::owned_to_etf(reply).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("garbage_collect")),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(erly_symbols::Atom::known("gc_request")),
                    erly_etf::Term::SmallInteger(71),
                ]),
                erly_etf::Term::Atom(erly_symbols::Atom::known("true")),
            ]),
            "the detached original ID survives the target's moving collection"
        );
        assert!(
            kernel
                .test_take_mailbox_message(&requester)
                .unwrap()
                .is_none()
        );
        assert!(kernel.residents.dequeue().unwrap().is_none());
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_taskless_kill_cancels_service_before_success() {
        let mut kernel = claimed_kernel();
        let requester = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        stage_taskless_test_gc(&mut kernel, &requester, &target, 72);
        kernel
            .with_resident_mut(&target, |process| {
                process.push_signal(Signal::Exit {
                    from: requester.clone(),
                    origin: dreamvm_process::ResidentSignalExitOrigin::LocalSource,
                    reason: ExitReason::Kill,
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
            })
            .expect("the taskless target is live");
        kernel
            .nominate_pending_resident_service(&target, 0, 10)
            .expect("resident admission pre-reserved Service capacity");

        assert!(kernel.drain_native_process_signals_without_service(&target));
        assert_eq!(kernel.pending_resident_service_len(), 0);
        assert!(kernel.pending_resident_service_due(u64::MAX).is_none());
        assert!(
            !kernel.resident_is_alive(&target) || kernel.pending_owner_exit_retry_len() == 1,
            "the fatal signal owns retirement before a retained task can reply true"
        );
        // Fatal selection removes Service eligibility immediately, but the
        // original owner-exit purpose still drives its sealed prefix and
        // admits the boxed request's false reply before physical retirement.
        for _ in 0..64 {
            if !kernel.contains_resident(&target) {
                break;
            }
            let due = kernel
                .pending_owner_exit_retry_deadline()
                .expect("the selected fatal exit retains its original retry");
            match kernel.drive_due_pending_owner_exit(due) {
                Some(PendingSelectedOwnerExitDrive::Prepared(terminal)) => {
                    kernel.finish_prepared_selected_resident_terminal(terminal);
                }
                Some(PendingSelectedOwnerExitDrive::Reparked) => {}
                _ => panic!("the original fatal terminal remains driveable"),
            }
        }
        assert!(
            !kernel.contains_resident(&target),
            "the original fatal terminal settles"
        );
        assert!(
            !kernel
                .with_resident(&target, dreamvm_process::Process::has_pending_system_gc)
                .unwrap_or(false),
            "owner exit consumes the accepted request into its false-reply batch"
        );
        assert!(kernel.resident_has_staged_ingress(&requester));
        assert!(matches!(
            kernel.drain_selected_resident_staging(&requester, None),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        let reply = kernel
            .test_take_mailbox_message(&requester)
            .unwrap()
            .expect("the cancelled collection publishes its original false reply");
        assert_eq!(
            dreamvm_etf::owned_to_etf(reply).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("garbage_collect")),
                erly_etf::Term::Tuple(vec![
                    erly_etf::Term::Atom(erly_symbols::Atom::known("gc_request")),
                    erly_etf::Term::SmallInteger(72),
                ]),
                erly_etf::Term::Atom(erly_symbols::Atom::known("false")),
            ])
        );
        assert!(
            kernel
                .test_take_mailbox_message(&requester)
                .unwrap()
                .is_none()
        );
    }

    #[cfg(feature = "beam")]
    fn install_selected_relationship_test_task(
        lease: &mut crate::resident_store::RunLease<'_>,
        state: &ProcessState,
    ) {
        let pid = lease.process().pid.clone();
        let module = crate::activate_test_module_for_state(
            state,
            crate::portable_return_test_module("selected_relationship_scope"),
        );
        let interp = lease
            .with_taskless_gc_scope(|_, heap, _| {
                InterpreterProcess::new_in_term_scope(pid.clone(), heap)
            })
            .expect("the relationship fixture initializes under its resident heap");
        lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::Beam(
                crate::resident_store::BeamTaskOwner::new(crate::Task::new(pid, interp, module)),
            ),
        ));
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_self_demonitor_cleans_current_and_unleased_relationships() {
        for current in [false, true] {
            let mut kernel = claimed_kernel();
            let pid = kernel.spawn_resident(SpawnOpts::default());
            let reference = kernel.state.mint_ref();
            let exercise = |context: &mut ResidentCallbackContext<'_, '_>| {
                assert!(
                    context
                        .monitor(&pid, &pid, reference.clone(), None)
                        .is_some()
                );
                context.mark_monitor_priority(&pid, &reference);
                context.state.insert_alias(reference.clone(), pid.clone());
                context.write_process(&pid, |process| {
                    let process = process.unwrap();
                    process.try_reserve_selected_monitor_tag().unwrap();
                    let rare = process.rare_mut();
                    rare.alias_monitors_out.insert(
                        reference.clone(),
                        dreamvm_process::AliasMonitorMode::Demonitor,
                    );
                    rare.selected_monitor_tags.insert(
                        reference.clone(),
                        OwnedTerm::portable_atom(erly_symbols::Atom::known("mine")),
                    );
                });
                let route = context
                    .state
                    .prepare_resident_delivery_route(&pid)
                    .unwrap()
                    .unwrap();
                let mut roots = dreamvm_term::OwnedTermCohort::reserve_exact_storage(1).unwrap();
                roots.push(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                    "noproc",
                )));
                let roots = dreamvm_term::OwnedTermCohort::from_preallocated(roots).unwrap();
                let recipe = dreamvm_process::ResidentSignalPublicationRecipe::down(
                    reference.clone(),
                    MonitorObject::Pid(pid.clone()),
                    roots,
                )
                .unwrap();
                let delivery = route
                    .prepare_signal_recipe_recover(recipe)
                    .unwrap_or_else(|_| panic!("the self DOWN is admitted"));
                assert!(
                    dreamvm_process::commit_prepared_resident_signal_delivery(context, delivery)
                        .unwrap()
                );
                context.read_process(&pid, |process| {
                    assert!(
                        process.unwrap().has_staged_arrival(),
                        "the exact DOWN is pending before demonitor"
                    );
                });
                assert!(context.commit_selected_process_demonitor(
                    &pid,
                    Some(&pid),
                    &reference,
                    true
                ));
                assert!(context.state.resolve_alias(&reference).is_none());
                context.read_process(&pid, |process| {
                    let process = process.unwrap();
                    let rare = process.rare_opt().unwrap();
                    assert!(!rare.monitors_out.contains_key(&reference));
                    assert!(!rare.monitors_in.contains_key(&reference));
                    assert!(!rare.priority_monitors_out.contains(&reference));
                    assert!(!rare.alias_monitors_out.contains_key(&reference));
                    assert!(!rare.selected_monitor_tags.contains_key(&reference));
                    assert_eq!(process.inbox.signal_len(), 0);
                    assert_eq!(process.inbox.message_len(), 0);
                });
            };
            if current {
                let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
                install_selected_relationship_test_task(&mut lease, &kernel.state);
                lease
                    .with_active_beam(|scope| {
                        let (_, _, _, resident) = scope.into_parts();
                        let mut context = ResidentCallbackContext {
                            state: &mut kernel.state,
                            residents: ResidentAccess::Current(resident),
                            current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                        };
                        exercise(&mut context);
                    })
                    .unwrap();
                lease.finish_parked();
            } else {
                let mut context = ResidentCallbackContext {
                    state: &mut kernel.state,
                    residents: ResidentAccess::Unleased(&mut kernel.residents),
                    current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                };
                exercise(&mut context);
            }
            kernel.drain_native_process_signals(&pid);
            assert_eq!(
                kernel.with_resident(&pid, |process| process.inbox.message_len()),
                Some(0),
                "the cancelled in-flight DOWN cannot reappear after owner draining"
            );
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_monitor_projects_two_noncurrent_peer_endpoints() {
        let mut kernel = claimed_kernel();
        let current = kernel.spawn_resident(SpawnOpts::default());
        let observer = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        let reference = kernel.state.mint_ref();
        let mut lease = kernel.residents.lease_pid(&current).unwrap().unwrap();
        install_selected_relationship_test_task(&mut lease, &kernel.state);
        lease
            .with_active_beam(|scope| {
                let (_, _, _, resident) = scope.into_parts();
                let mut context = ResidentCallbackContext {
                    state: &mut kernel.state,
                    residents: ResidentAccess::Current(resident),
                    current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                };
                assert!(
                    context
                        .monitor(&observer, &target, reference.clone(), None)
                        .is_some()
                );
                context.read_process(&observer, |process| {
                    assert_eq!(
                        process
                            .unwrap()
                            .rare_opt()
                            .unwrap()
                            .monitors_out
                            .get(&reference),
                        Some(&dreamvm_process::OutgoingMonitorTarget::Pid(target.clone()))
                    );
                });
                context.read_process(&target, |process| {
                    assert_eq!(
                        process
                            .unwrap()
                            .rare_opt()
                            .unwrap()
                            .monitors_in
                            .get(&reference),
                        Some(&observer)
                    );
                });
                assert!(context.commit_selected_process_demonitor(
                    &observer,
                    Some(&target),
                    &reference,
                    true
                ));
                context.read_process(&observer, |process| {
                    assert!(
                        !process
                            .unwrap()
                            .rare_opt()
                            .unwrap()
                            .monitors_out
                            .contains_key(&reference)
                    );
                });
                context.read_process(&target, |process| {
                    assert!(
                        !process
                            .unwrap()
                            .rare_opt()
                            .unwrap()
                            .monitors_in
                            .contains_key(&reference)
                    );
                });
            })
            .unwrap();
        lease.finish_parked();
        assert!(kernel.contains_resident(&current));
        assert!(kernel.contains_resident(&observer));
        assert!(kernel.contains_resident(&target));
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_peer_down_consumes_custom_tag_once() {
        let mut kernel = claimed_kernel();
        let target = kernel.spawn_resident(SpawnOpts::default());
        let observer = kernel.spawn_resident(SpawnOpts::default());
        let reference = kernel.state.mint_ref();
        kernel
            .with_resident_mut(&observer, |process| {
                process.try_reserve_selected_monitor_tag().unwrap();
                process.rare_mut().selected_monitor_tags.insert(
                    reference.clone(),
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("mine")),
                );
            })
            .unwrap();
        for tag in ["mine", "DOWN"] {
            assert!(matches!(
                kernel.publish_selected_immediate_monitor_down(
                    &observer,
                    &reference,
                    dreamvm_process::signal_queue::MonitorObject::Pid(target.clone()),
                    erly_symbols::Atom::known("noproc")
                ),
                SelectedInboundMonitorExitPublication::Settled { incident: None, .. }
            ));
            // Publication first stages the original signal arrival. Fold only
            // after its exact resident Action has installed that prefix.
            assert!(matches!(
                kernel.drain_selected_resident_staging(&observer, None),
                ResidentStagedDrainOutcome::SignalBoundary {
                    retirement_incident: false
                }
            ));
            for _ in 0..64 {
                if kernel
                    .with_resident(&observer, |process| {
                        process.inbox.signal_len() == 0
                            && process.resident_signal_fold_request().is_none()
                    })
                    .unwrap()
                {
                    break;
                }
                kernel.drain_native_process_signals(&observer);
            }
            assert!(
                kernel
                    .with_resident(&observer, |process| {
                        process.inbox.signal_len() == 0
                            && process.resident_signal_fold_request().is_none()
                    })
                    .unwrap(),
                "the original DOWN fold settles"
            );
            assert!(matches!(
                kernel.drain_selected_resident_staging(&observer, None),
                ResidentStagedDrainOutcome::Drained {
                    retirement_incident: false,
                }
            ));
            assert!(!kernel.resident_has_staged_ingress(&observer));
            let message = kernel
                .test_take_mailbox_message(&observer)
                .unwrap()
                .expect("the observer receives its DOWN");
            let erly_etf::Term::Tuple(ref fields) = dreamvm_etf::owned_to_etf(message).unwrap()
            else {
                panic!("DOWN is a tuple");
            };
            assert_eq!(fields.len(), 5);
            assert_eq!(
                fields[0],
                erly_etf::Term::Atom(erly_symbols::Atom::known(tag))
            );
            assert_eq!(
                fields[4],
                erly_etf::Term::Atom(erly_symbols::Atom::known("noproc"))
            );
            kernel
                .with_resident(&observer, |process| {
                    let rare = process.rare_opt().unwrap();
                    assert!(!rare.selected_monitor_tags.contains_key(&reference));
                    assert!(!rare.monitors_out.contains_key(&reference));
                })
                .unwrap();
            assert!(
                kernel
                    .test_take_mailbox_message(&observer)
                    .unwrap()
                    .is_none()
            );
        }
    }

    /// Exercise the original exit-release and direct signal consumer together.
    /// This constructed owner boundary complements the paired real BEAM laws.
    #[cfg(feature = "beam")]
    #[test]
    fn final_suspender_exit_rearms_before_direct_timer_arm_and_preserves_kill() {
        fn finish_exit(kernel: &mut ProcessKernel, pid: &DreamPid) {
            for _ in 0..64 {
                if !kernel.contains_resident(pid) {
                    return;
                }
                let due = kernel.pending_owner_exit_retry_deadline().unwrap();
                match kernel.drive_due_pending_owner_exit(due) {
                    Some(PendingSelectedOwnerExitDrive::Prepared(terminal)) => {
                        kernel.finish_prepared_selected_resident_terminal(terminal);
                    }
                    Some(PendingSelectedOwnerExitDrive::Reparked) => {}
                    _ => panic!("the original terminal remains driveable"),
                }
            }
            panic!("the original terminal did not finish");
        }
        for (fatal, restored_trap) in [(false, false), (false, true), (true, false)] {
            let mut kernel = claimed_kernel();
            let suspender = kernel.spawn_resident(SpawnOpts::default());
            let target = kernel.spawn_resident(SpawnOpts::default());
            kernel
                .with_resident_mut(&suspender, |process| {
                    let receipt = process
                        .prepare_selected_suspend_origin(target.clone(), false, false)
                        .unwrap()
                        .unwrap();
                    process.commit_selected_suspend_origin(receipt);
                    process.activate_selected_suspend_origin(&target);
                })
                .unwrap();
            kernel
                .with_rescheduled_resident_mut(&target, |process| {
                    let hold = process
                        .prepare_selected_suspend_hold(suspender.clone())
                        .unwrap();
                    process.commit_selected_suspend_hold(hold);
                    process.status = ProcessStatus::Suspended;
                    process.prepare_recipient_bif_timer().unwrap();
                })
                .unwrap();
            let old = kernel.state.reserve_selected_timer_ref();
            kernel.state.reserve_selected_timer_insertion().unwrap();
            kernel
                .state
                .commit_selected_timer(
                    old.clone(),
                    u64::MAX - 1,
                    dreamvm_timer::SelectedTimerDestination::Pid(target.clone()),
                    OwnedTerm::portable_small(41).unwrap(),
                    dreamvm_timer::DeliveryKind::Bare,
                )
                .unwrap();
            let timer = kernel
                .state
                .timers_mut()
                .take_selected_for_pause(&old, &target, dreamvm_timer::now_ms())
                .unwrap();
            kernel
                .with_resident_mut(&target, |process| {
                    process.commit_recipient_bif_timer(
                        old.clone(),
                        dreamvm_process::ResidentBifTimer::Paused(timer),
                    );
                })
                .unwrap();

            kernel.exit_process(&suspender, ExitReason::Normal);
            finish_exit(&mut kernel, &suspender);
            if restored_trap {
                // A separate original trap owner can restore its parked status
                // before the admitted timer Service runs. Custody still gates it.
                kernel.with_resident_owner(|owner| {
                    assert!(owner.install_pending_trap(&target, Box::pin(std::future::pending())));
                });
            }
            kernel
                .with_resident(&target, |process| {
                    assert_eq!(process.suspend_count(), 0);
                    assert_eq!(
                        process.status,
                        if restored_trap {
                            ProcessStatus::TrapWaiting
                        } else {
                            ProcessStatus::Suspended
                        }
                    );
                    assert_eq!(process.recipient_paused_timer_count(), 1);
                })
                .unwrap();
            assert!(kernel.resident_has_pending_service(&target));

            let (ack, _wait) =
                dreamvm_resources::SelectedTimerArmAck::channel(kernel.state.mint_ref());
            let delivery = kernel
                .state
                .prepare_resident_delivery_route(&target)
                .unwrap()
                .unwrap()
                .prepare_recipient_timer_arm(
                    u64::MAX - 1,
                    OwnedTerm::portable_small(42).unwrap(),
                    dreamvm_timer::DeliveryKind::Bare,
                    ack,
                )
                .unwrap();
            kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })
                .unwrap();
            assert!(matches!(
                kernel.drain_selected_resident_staging(&target, None),
                ResidentStagedDrainOutcome::SignalBoundary {
                    retirement_incident: false
                }
            ));
            if fatal {
                kernel
                    .with_resident_mut(&target, |process| {
                        process.push_signal(Signal::Exit {
                            from: suspender.clone(),
                            origin: dreamvm_process::ResidentSignalExitOrigin::LocalSource,
                            reason: ExitReason::Kill,
                            link_exit: false,
                            normal_kills: false,
                            trace_token: None,
                            priority: false,
                        });
                    })
                    .unwrap();
            }
            // Deliberately call the direct canonical consumer, without the
            // scheduler wake callback that also owns normal Service progress.
            kernel.drain_native_process_signals_without_service(&target);
            if fatal {
                finish_exit(&mut kernel, &target);
                assert!(!kernel.contains_resident(&target));
                assert!(kernel.state.timers().is_empty());
            } else {
                kernel
                    .with_resident(&target, |process| {
                        assert_eq!(
                            process.status,
                            if restored_trap {
                                assert!(process.pending_trap.is_some());
                                ProcessStatus::TrapWaiting
                            } else {
                                ProcessStatus::Runnable
                            }
                        );
                        assert_eq!(process.recipient_paused_timer_count(), 0);
                        let active = process.prepare_recipient_active_timer_snapshot().unwrap();
                        assert_eq!(active.len(), 2);
                        for (reference, _) in active {
                            assert_ne!(reference, old);
                            assert!(
                                kernel
                                    .state
                                    .timers()
                                    .read(&reference, dreamvm_timer::now_ms())
                                    .is_some()
                            );
                        }
                    })
                    .unwrap();
            }
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_exit_releases_both_suspend_directions_and_preserves_named_down_fifo() {
        let mut kernel = claimed_kernel();
        let dying = kernel.spawn_resident(SpawnOpts::default());
        let peer = kernel.spawn_resident(SpawnOpts::default());
        let observer = kernel.spawn_resident(SpawnOpts::default());
        let reference = kernel.state.mint_ref();
        let name = kernel.atom_table.intern("dying").unwrap();
        {
            let mut context = ResidentCallbackContext {
                state: &mut kernel.state,
                residents: ResidentAccess::Unleased(&mut kernel.residents),
                current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
            };
            context.register_name(name.clone(), dying.clone()).unwrap();
            assert!(
                context
                    .monitor(&observer, &dying, reference.clone(), Some(name.clone()))
                    .is_some()
            );
        }
        for (origin, target) in [(&dying, &peer), (&peer, &dying)] {
            kernel
                .with_resident_mut(origin, |process| {
                    let receipt = process
                        .prepare_selected_suspend_origin(target.clone(), false, false)
                        .unwrap()
                        .unwrap();
                    process.commit_selected_suspend_origin(receipt);
                    process.activate_selected_suspend_origin(target);
                })
                .unwrap();
            kernel
                .with_rescheduled_resident_mut(target, |process| {
                    let receipt = process
                        .prepare_selected_suspend_hold(origin.clone())
                        .unwrap();
                    process.commit_selected_suspend_hold(receipt);
                    process.status = ProcessStatus::Suspended;
                })
                .unwrap();
        }
        let earlier = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(71)?;
            builder.select_result(value)
        })
        .unwrap();
        assert!(
            kernel
                .publish_selected_message_build_plan(&observer, earlier, false)
                .unwrap()
                .is_some()
        );
        kernel.exit_process(&dying, ExitReason::Normal);

        // Normal exit retains the original sealed owner-exit purpose on BEAM.
        #[cfg(feature = "beam")]
        for _ in 0..64 {
            if !kernel.contains_resident(&dying) {
                break;
            }
            let due = kernel
                .pending_owner_exit_retry_deadline()
                .expect("the original terminal retains its indexed retry");
            match kernel.drive_due_pending_owner_exit(due) {
                Some(PendingSelectedOwnerExitDrive::Prepared(terminal)) => {
                    kernel.finish_prepared_selected_resident_terminal(terminal);
                }
                Some(PendingSelectedOwnerExitDrive::Reparked) => {}
                _ => panic!("the original owner terminal remains driveable"),
            }
        }
        assert!(!kernel.contains_resident(&dying));
        kernel
            .with_resident(&peer, |process| {
                assert_eq!(process.suspend_count(), 0);
                assert_eq!(process.selected_suspend_origin_count(&dying), 0);
                assert_ne!(process.status, ProcessStatus::Suspended);
            })
            .unwrap();
        // The original DOWN remains a signal until its bounded selected
        // fold publishes the mailbox message. Preserve FIFO while driving
        // the same retained fold through its admission retries.
        for _ in 0..64 {
            if kernel.resident_has_staged_ingress(&observer) {
                assert!(matches!(
                    kernel.drain_selected_resident_staging(&observer, None),
                    ResidentStagedDrainOutcome::SignalBoundary {
                        retirement_incident: false
                    } | ResidentStagedDrainOutcome::Drained {
                        retirement_incident: false
                    }
                ));
            }
            if kernel
                .with_resident(&observer, |process| {
                    process.inbox.signal_len() == 0
                        && process.resident_signal_fold_request().is_none()
                })
                .unwrap()
                && !kernel.resident_has_staged_ingress(&observer)
            {
                break;
            }
            kernel.drain_native_process_signals(&observer);
        }
        assert!(matches!(
            kernel.drain_selected_resident_staging(&observer, None),
            ResidentStagedDrainOutcome::Drained {
                retirement_incident: false,
            }
        ));
        assert!(!kernel.resident_has_staged_ingress(&observer));
        assert!(
            kernel
                .with_resident(&observer, |process| {
                    process.inbox.signal_len() == 0
                        && process.resident_signal_fold_request().is_none()
                })
                .unwrap(),
            "the original named DOWN fold settles"
        );
        assert_eq!(
            kernel
                .test_take_mailbox_message(&observer)
                .unwrap()
                .expect("the earlier message remains first")
                .as_portable_small(),
            Some(71)
        );
        let down = kernel
            .test_take_mailbox_message(&observer)
            .unwrap()
            .expect("named monitor receives terminal DOWN");
        let erly_etf::Term::Tuple(ref fields) = dreamvm_etf::owned_to_etf(down).unwrap() else {
            panic!("DOWN is a tuple");
        };
        assert_eq!(fields.len(), 5);
        assert_eq!(
            fields[0],
            erly_etf::Term::Atom(erly_symbols::Atom::known("DOWN"))
        );
        let erly_etf::Term::Tuple(object) = &fields[3] else {
            panic!("named DOWN retains name and node");
        };
        assert_eq!(object.len(), 2);
        assert_eq!(
            object[0],
            erly_etf::Term::Atom(erly_symbols::Atom::known("dying"))
        );
        assert_eq!(
            fields[4],
            erly_etf::Term::Atom(erly_symbols::Atom::known("normal"))
        );
        assert!(
            kernel
                .test_take_mailbox_message(&observer)
                .unwrap()
                .is_none()
        );
    }

    /// A fiber attachment key names one exact installation, not a pid.
    ///
    /// The composite resident close detaches the payload by key after its
    /// directory close claim. A stale key - a reinstalled fiber at the same
    /// wire-equal pid - must not authorize that detach, or a close would
    /// destroy a live successor's coroutine.
    #[test]
    fn a_stale_fiber_attachment_key_cannot_detach_a_reinstalled_fiber() {
        fn stub_fiber(label: &str) -> FiberFuture {
            FiberFuture::from_body(
                FiberBuild {
                    label: label.to_owned(),
                    stack_bytes: DEFAULT_STACK_BYTES,
                    on_init_ack: None,
                    on_pre_ack_fault: None,
                },
                |_fiber| test_fiber_normal_completion!(),
            )
            .expect("fiber stack allocation")
        }

        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_fiber(stub_fiber("first"), SpawnOpts::default());
        let first = kernel
            .fibers
            .exact_key(&pid)
            .expect("the installed fiber has one exact key");
        let directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .expect("the fiber resident holds one directory generation");
        assert!(kernel.fibers.exact_terminal_matches(&pid, directory, first));

        // Reinstall at the same pid: the entry is replaced and the attachment
        // generation advances, so the retained key is stale.
        let replaced = kernel.fibers.insert(
            pid.clone(),
            directory,
            NativeFiber {
                future: stub_fiber("second"),
                resume: Resume::Start,
                park: NativeFiberPark::Ready,
                terminal_drop_probe: None,
            },
        );
        assert!(replaced.is_some(), "the fixture replaced the first fiber");
        let second = kernel
            .fibers
            .exact_key(&pid)
            .expect("the reinstalled fiber has one exact key");
        assert_ne!(first, second);

        assert!(!kernel.fibers.exact_terminal_matches(&pid, directory, first));
        assert!(kernel.fibers.take_exact(&pid, directory, first).is_none());
        assert!(
            kernel
                .fibers
                .exact_terminal_matches(&pid, directory, second)
        );
        let detached = kernel
            .fibers
            .take_exact(&pid, directory, second)
            .expect("the current exact key detaches its own fiber");
        assert!(kernel.fibers.exact_key(&pid).is_none());

        // The stale-key assertion deliberately exercised the registry below
        // the composite join. Restore a coherent attachment-free resident
        // before fixture destruction so Drop does not mistake that synthetic
        // mismatch for a production terminal state.
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the fixture Store remains coherent")
            .expect("the fiber resident remains live");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::Taskless));
        lease.finish_parked();
        drop(detached);
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn completed_native_fiber_stays_installed_until_composite_close() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).expect("the fixture process limit is valid"),
            PendingWorkLimits::new(),
        );
        let fiber = FiberFuture::from_body(
            FiberBuild {
                label: "exact-close".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            |_fiber| test_fiber_normal_completion!(),
        )
        .expect("the fixture allocates a fiber stack");
        let pid = kernel.spawn_fiber(fiber, SpawnOpts::default());
        let (status, is_fiber, off_heap) = kernel
            .with_resident(&pid, |process| {
                (
                    process.status.clone(),
                    process.flags.is_fiber,
                    process.flags.message_queue_data_off_heap,
                )
            })
            .expect("the root native fiber is resident after publication");
        assert_eq!(status, ProcessStatus::TrapWaiting);
        assert!(is_fiber, "Store admission marks the native execution kind");
        assert!(
            off_heap,
            "root native fibers retain their required mailbox policy"
        );
        let directory = kernel.state().pid_directory_handle();
        let generation = directory
            .directory_generation(&pid)
            .expect("the native fiber resident is live");
        let key = kernel
            .fibers
            .exact_key(&pid)
            .expect("the native fiber has one exact attachment");
        let exited = Arc::new(AtomicBool::new(false));
        let dropped = Arc::new(AtomicBool::new(false));
        kernel
            .fibers
            .get_mut(&pid)
            .expect("the native fiber remains installed before its poll")
            .install_terminal_drop_probe(Arc::clone(&exited), Arc::clone(&dropped), None);
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the native fiber Store remains coherent")
            .expect("the native fiber remains seated before its poll");
        lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&exited));
        lease.finish_parked();
        assert!(kernel.fibers.exact_terminal_matches(&pid, generation, key));

        assert_eq!(kernel.run_one(), RunResult::Progress);

        assert!(exited.load(Ordering::Acquire));
        assert!(dropped.load(Ordering::Acquire));
        assert!(!kernel.fibers.exact_terminal_matches(&pid, generation, key));
        assert!(directory.directory_generation(&pid).is_none());
        let replacement = kernel
            .try_spawn_resident(SpawnOpts::default())
            .expect("the native fiber composite close releases its +P seat");
        assert!(directory.directory_generation(&replacement).is_some());
    }

    /// Seat one taskless runtime resident in `store` and return its pid.
    fn seat_runtime_resident(
        state: &mut dreamvm_process::ProcessState,
        store: &mut crate::resident_store::ResidentStore,
    ) -> DreamPid {
        let reserved = state
            .reserve_direct_process(SpawnOpts::default(), store.home())
            .expect("the fixture reserves a private active process");
        let (candidate, mut publication) = reserved
            .into_runtime_admission()
            .expect("a direct reservation carries a runtime admission");
        let pid = candidate.pid().clone();
        let seat = store
            .prepare_runtime_seat(
                candidate,
                &publication,
                crate::resident_store::ResidentExecution::Active(
                    crate::resident_store::ActiveExecution::Taskless,
                ),
                crate::resident_store::InitialMembership::Parked,
            )
            .expect("the matching runtime seat preflights");
        let resident = seat.install();
        assert!(publication.try_publish());
        let _ = resident.commit();
        pid
    }

    struct CompositeTerminalFixture {
        state: dreamvm_process::ProcessState,
        store: crate::resident_store::ResidentStore,
        hosts: HostAttachmentStore,
        fibers: NativeFiberRegistry,
        directory: Arc<dreamvm_process::PidDirectory>,
    }

    impl CompositeTerminalFixture {
        fn new(limit: u32) -> Self {
            let state = dreamvm_process::ProcessState::new_with_runtime_limits(
                Arc::new(AtomTable::default()),
                Arc::new(SpawnDefaultsStore::new()),
                Arc::new(PendingWorkDefaultsStore::new()),
                ProcessLimit::new(limit).expect("the fixture process limit is valid"),
            );
            let directory = state.pid_directory_handle();
            let identity_domain = state.identity_domain().clone();
            let mut store = crate::resident_store::ResidentStore::new(
                identity_domain.clone(),
                Arc::clone(&directory),
                0,
            );
            store
                .claim_current_thread()
                .expect("the terminal fixture stays on its owner thread");
            Self {
                state,
                store,
                hosts: HostAttachmentStore::new(identity_domain.clone()),
                fibers: NativeFiberRegistry::new(identity_domain),
                directory,
            }
        }

        fn seat_taskless(&mut self) -> DreamPid {
            seat_runtime_resident(&mut self.state, &mut self.store)
        }

        fn install_host(
            &mut self,
            pid: &DreamPid,
            host: Box<dyn dreamvm_rust_process::DriveRustProcess>,
        ) -> HostAttachmentKey {
            let directory = self
                .directory
                .directory_generation(pid)
                .expect("the fixture host resident is live");
            let prepared = self
                .hosts
                .prepare_active(host, directory)
                .expect("the fixture reserves host capacity");
            let key = self.hosts.install_prepared_active(prepared);
            let mut lease = self
                .store
                .lease_pid(pid)
                .expect("the fixture store remains coherent")
                .expect("the fixture host resident is seated");
            lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
                crate::resident_store::ActiveExecution::RustHost(key),
            ));
            lease.finish_parked();
            key
        }

        fn install_fiber(&mut self, pid: &DreamPid, fiber: NativeFiber) -> FiberAttachmentKey {
            let directory = self
                .directory
                .directory_generation(pid)
                .expect("the fixture fiber resident is live");
            let prepared = self
                .fibers
                .prepare(pid.clone(), directory, fiber)
                .expect("the fixture reserves fiber capacity");
            let key = prepared.key();
            let installed = self.fibers.install_private(prepared);
            assert_eq!(installed.commit(), key);
            let mut lease = self
                .store
                .lease_pid(pid)
                .expect("the fixture store remains coherent")
                .expect("the fixture fiber resident is seated");
            lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
                crate::resident_store::ActiveExecution::Fiber(key),
            ));
            lease.finish_parked();
            key
        }
    }

    struct CompositeTerminalHost {
        pid: DreamPid,
        disposition: dreamvm_rust_process::ExitDisposition,
        callback_panic: Option<&'static str>,
        drop_panic: Option<&'static str>,
        closed: bool,
        exited: Option<Arc<AtomicBool>>,
        exits: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
        reasons: Arc<std::sync::Mutex<Vec<OwnedTerm>>>,
        order: Arc<std::sync::Mutex<Vec<&'static str>>>,
    }

    impl Drop for CompositeTerminalHost {
        fn drop(&mut self) {
            if let Some(exited) = &self.exited {
                assert!(
                    exited.load(Ordering::Acquire),
                    "the resident reaches Exited before its host is destroyed"
                );
            }
            self.drops.fetch_add(1, Ordering::SeqCst);
            self.order
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push("host");
            if let Some(label) = self.drop_panic {
                panic!("{label}");
            }
        }
    }

    impl dreamvm_rust_process::DriveRustProcess for CompositeTerminalHost {
        fn pid(&self) -> &DreamPid {
            &self.pid
        }

        fn type_name(&self) -> &'static str {
            "CompositeTerminalHost"
        }

        fn drive(
            &mut self,
            _residents: &mut ResidentOps<'_>,
        ) -> dreamvm_rust_process::DriveOutcome {
            unreachable!("a terminal fixture never drives its host")
        }

        fn has_pending_selected_message(&self) -> bool {
            false
        }

        fn exit_owned(&mut self, reason: OwnedTerm) -> dreamvm_rust_process::ExitDisposition {
            self.exits.fetch_add(1, Ordering::SeqCst);
            self.reasons
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(reason);
            self.order
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push("callback");
            if let Some(label) = self.callback_panic {
                panic!("{label}");
            }
            self.disposition
        }

        fn is_closed(&self) -> bool {
            self.closed
        }
    }

    struct CompositeHostProbe {
        exits: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
        reasons: Arc<std::sync::Mutex<Vec<OwnedTerm>>>,
        order: Arc<std::sync::Mutex<Vec<&'static str>>>,
    }

    fn composite_host(
        pid: DreamPid,
        disposition: dreamvm_rust_process::ExitDisposition,
        callback_panic: Option<&'static str>,
        drop_panic: Option<&'static str>,
        exited: Option<Arc<AtomicBool>>,
    ) -> (
        Box<dyn dreamvm_rust_process::DriveRustProcess>,
        CompositeHostProbe,
    ) {
        composite_host_with_closed(pid, disposition, callback_panic, drop_panic, false, exited)
    }

    fn composite_host_with_closed(
        pid: DreamPid,
        disposition: dreamvm_rust_process::ExitDisposition,
        callback_panic: Option<&'static str>,
        drop_panic: Option<&'static str>,
        closed: bool,
        exited: Option<Arc<AtomicBool>>,
    ) -> (
        Box<dyn dreamvm_rust_process::DriveRustProcess>,
        CompositeHostProbe,
    ) {
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let reasons = Arc::new(std::sync::Mutex::new(Vec::new()));
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        (
            Box::new(CompositeTerminalHost {
                pid,
                disposition,
                callback_panic,
                drop_panic,
                closed,
                exited,
                exits: Arc::clone(&exits),
                drops: Arc::clone(&drops),
                reasons: Arc::clone(&reasons),
                order: Arc::clone(&order),
            }),
            CompositeHostProbe {
                exits,
                drops,
                reasons,
                order,
            },
        )
    }

    fn panic_label(result: std::thread::Result<()>) -> String {
        let payload = result.expect_err("the fixture injects one contained panic");
        if let Some(label) = payload.downcast_ref::<&'static str>() {
            (*label).to_owned()
        } else if let Some(label) = payload.downcast_ref::<String>() {
            label.clone()
        } else {
            "non-string panic".to_owned()
        }
    }

    // These contained-close fixtures select detached holder roles directly;
    // the kernel fixtures exercise the complete owner-exit fanout separately.
    fn select_composite_owned_host_exit(
        prepared: &mut PreparedResidentTerminal,
        lease: &mut RunLease<'_>,
        hosts: &mut HostAttachmentStore,
        reason: OwnedTerm,
        kill: bool,
    ) -> Result<ResidentTerminalSelection, ResidentTerminalPrepareError> {
        let is_normal = reason
            .as_portable_atom()
            .is_some_and(|atom| atom.as_str() == "normal");
        if lease.body().startup_cleanup.is_some()
            && !lease.select_owned_startup_terminal(
                dreamvm_process::SelectedStartupCloseReason::from_owned(reason.clone()),
            )
        {
            return Err(ResidentTerminalPrepareError::StartupTerminalChanged);
        }
        prepared.startup_selected = true;
        let PreparedTerminalAttachment::RustHost(host) = &prepared.attachment else {
            return Err(ResidentTerminalPrepareError::HostTerminalNotRustHost);
        };
        hosts
            .select_terminal_exit_owned(
                host,
                dreamvm_process::SelectedRustHostCallbackReason::from_owned(reason.clone()),
                dreamvm_process::SelectedRustHostAttachmentReason::from_owned(reason),
                kill,
                if kill {
                    crate::host_attachment::HostTerminalExitPolicy::UntrappableKill
                } else {
                    crate::host_attachment::HostTerminalExitPolicy::Orderly
                },
                || {
                    lease
                        .process_mut()
                        .transition_to_exiting(ExitStatusReason { is_normal })
                },
            )
            .map(|selection| match selection {
                HostTerminalSelection::Immediate => ResidentTerminalSelection::Continue,
                HostTerminalSelection::Deferred => ResidentTerminalSelection::Deferred,
            })
            .map_err(|()| ResidentTerminalPrepareError::HostTerminalChanged)
    }

    fn stub_native_fiber(label: &str) -> NativeFiber {
        NativeFiber {
            future: FiberFuture::from_body(
                FiberBuild {
                    label: label.to_owned(),
                    stack_bytes: DEFAULT_STACK_BYTES,
                    on_init_ack: None,
                    on_pre_ack_fault: None,
                },
                |_fiber| test_fiber_normal_completion!(),
            )
            .expect("the fixture allocates a fiber stack"),
            resume: Resume::Start,
            park: NativeFiberPark::Ready,
            terminal_drop_probe: None,
        }
    }

    #[test]
    fn composite_immediate_terminal_runs_callback_once_then_releases_capacity() {
        let mut fixture = CompositeTerminalFixture::new(1);
        let pid = fixture.seat_taskless();
        let exited = Arc::new(AtomicBool::new(false));
        let (host, probe) = composite_host(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Immediate,
            None,
            None,
            Some(Arc::clone(&exited)),
        );
        fixture.install_host(&pid, host);
        let directory = Arc::clone(&fixture.directory);

        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(&pid)
            .expect("the fixture store remains coherent")
            .expect("the immediate host resident is seated");
        lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&exited));
        let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
            .expect("the complete terminal join prevalidates");
        assert_eq!(
            select_composite_owned_host_exit(
                &mut prepared,
                &mut lease,
                hosts,
                OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
                false
            )
            .expect("the host terminal phase remains exact"),
            ResidentTerminalSelection::Continue
        );
        assert!(matches!(lease.process().status, ProcessStatus::Exiting(_)));
        assert!(!hosts.contains(&pid));
        assert!(hosts.pids().all(|candidate| candidate != &pid));
        let (progressed, fatal) = hosts.drive_selected_with(
            |_, _| panic!("a terminal-pending host is not drivable"),
            |_, _, _| {},
        );
        assert!(!progressed);
        assert!(fatal.is_empty());
        assert!(
            finish_prepared_resident_terminal_with_test_claim(
                lease, prepared, hosts, fibers, &directory, false,
            )
            .is_ok()
        );

        assert!(exited.load(Ordering::Acquire));
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
        assert_eq!(
            *probe
                .order
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec!["callback", "host"]
        );
        assert!(directory.directory_generation(&pid).is_none());
        let replacement = fixture.seat_taskless();
        assert!(directory.directory_generation(&replacement).is_some());
    }

    #[test]
    fn closed_host_remains_exact_until_composite_close_releases_capacity() {
        let mut fixture = CompositeTerminalFixture::new(1);
        let pid = fixture.seat_taskless();
        let exited = Arc::new(AtomicBool::new(false));
        let (host, probe) = composite_host_with_closed(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Immediate,
            None,
            None,
            true,
            Some(Arc::clone(&exited)),
        );
        let key = fixture.install_host(&pid, host);
        let generation = fixture
            .directory
            .directory_generation(&pid)
            .expect("the closed host resident is still live");
        let (progressed, fatal) = fixture.hosts.drive_selected_with(
            |_, _| {
                crate::host_attachment::SelectedHostServiceOutcome::Drive(Some(
                    dreamvm_rust_process::DriveOutcome {
                        messages: 0,
                        receive_trace: None,
                        stop: dreamvm_rust_process::SelectedRustProcessDriveStop::Fatal(
                            dreamvm_rust_process::RustHostFatalExit::Closed,
                        ),
                    },
                ))
            },
            |_, _, _| {},
        );
        assert!(!progressed);
        assert!(
            matches!(fatal.as_slice(), [(target, crate::host_attachment::SelectedHostDriveExit::RustFatal(dreamvm_rust_process::RustHostFatalExit::Closed))] if target == &pid)
        );
        assert!(fixture.hosts.exact_terminal_matches(&pid, generation, key));

        {
            let CompositeTerminalFixture {
                store,
                hosts,
                fibers,
                directory,
                ..
            } = &mut fixture;
            let mut lease = store
                .lease_pid(&pid)
                .expect("the Store remains coherent")
                .expect("the closed host remains resident through terminal selection");
            lease
                .body_mut()
                .install_terminal_status_drop_probe(Arc::clone(&exited));
            let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
                .expect("the closed host still has its exact attachment");
            assert_eq!(
                select_composite_owned_host_exit(
                    &mut prepared,
                    &mut lease,
                    hosts,
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
                    false
                )
                .expect("the exact host terminal remains installed"),
                ResidentTerminalSelection::Continue
            );
            assert!(
                finish_prepared_resident_terminal_with_test_claim(
                    lease, prepared, hosts, fibers, directory, false,
                )
                .is_ok()
            );
        }

        assert!(exited.load(Ordering::Acquire));
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
        assert!(!fixture.hosts.exact_terminal_matches(&pid, generation, key));
        assert!(fixture.directory.directory_generation(&pid).is_none());
        let replacement = fixture.seat_taskless();
        assert!(
            fixture
                .directory
                .directory_generation(&replacement)
                .is_some()
        );
    }

    fn install_shutdown_fault_fixture(
        kernel: &mut ProcessKernel,
        host_panic: Option<&'static str>,
        startup_panic: Option<&'static str>,
        body_panic: bool,
    ) -> (
        DreamPid,
        Arc<dreamvm_process::PidDirectory>,
        Arc<crate::spawn_child::StartupCloseTicket>,
        Arc<AtomicBool>,
        CompositeHostProbe,
    ) {
        kernel
            .residents
            .claim_current_thread()
            .expect("the shutdown fixture starts on its Store home");
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let directory = kernel.state().pid_directory_handle();
        let generation = directory
            .directory_generation(&pid)
            .expect("the shutdown fixture resident is live");
        let exited = Arc::new(AtomicBool::new(false));
        let (host, probe) = composite_host(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Deferred,
            None,
            host_panic,
            Some(Arc::clone(&exited)),
        );
        let prepared = kernel
            .host_attachments
            .prepare_active(host, generation)
            .expect("the shutdown fixture reserves its host attachment");
        let key = kernel.host_attachments.install_prepared_active(prepared);
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the shutdown fixture Store remains coherent")
            .expect("the shutdown fixture resident remains seated");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&exited));
        if body_panic {
            lease.body_mut().install_terminal_body_drop_panic();
        }
        let mut cleanup = crate::spawn_child::ExactChildCleanup::new(
            pid.clone(),
            generation,
            crate::spawn_child::ChildExecutionKind::RustHost(key),
        );
        let ticket = cleanup.completion_ticket();
        if let Some(label) = startup_panic {
            cleanup.install_runtime_drop_panic(label);
        }
        lease.body_mut().startup_cleanup = Some(cleanup);
        lease.finish_parked();
        (pid, directory, ticket, exited, probe)
    }

    #[test]
    fn shutdown_settles_recovery_and_every_resident_before_resuming_first_panic() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(2).expect("the fixture process limit is valid"),
            PendingWorkLimits::new(),
        );
        let (faulted, directory, ticket, faulted_exited, probe) = install_shutdown_fault_fixture(
            &mut kernel,
            Some("shutdown-host"),
            Some("shutdown-startup"),
            true,
        );
        let sibling = kernel.spawn_resident(SpawnOpts::default());
        let sibling_exited = Arc::new(AtomicBool::new(false));
        let mut sibling_lease = kernel
            .residents
            .lease_pid(&sibling)
            .expect("the shutdown sibling Store remains coherent")
            .expect("the shutdown sibling remains seated");
        sibling_lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&sibling_exited));
        sibling_lease.finish_parked();

        let abandoned = kernel
            .residents
            .lease_pid(&faulted)
            .expect("the shutdown fixture can arm one exact lease")
            .expect("the faulted resident remains seated");
        drop(abandoned);

        assert_eq!(
            panic_label(kernel.shutdown_residents_contained()),
            "shutdown-host"
        );
        assert!(faulted_exited.load(Ordering::Acquire));
        assert!(sibling_exited.load(Ordering::Acquire));
        assert!(ticket.is_completed());
        assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
        assert!(directory.directory_generation(&faulted).is_none());
        assert!(directory.directory_generation(&sibling).is_none());

        let first_replacement = kernel
            .try_spawn_resident(SpawnOpts::default())
            .expect("the first shutdown close releases its +P seat");
        let second_replacement = kernel
            .try_spawn_resident(SpawnOpts::default())
            .expect("the second shutdown close releases its +P seat");
        assert!(directory.directory_generation(&first_replacement).is_some());
        assert!(
            directory
                .directory_generation(&second_replacement)
                .is_some()
        );
    }

    #[test]
    fn kernel_drop_during_existing_panic_suppresses_sweep_panics() {
        let mut directory = None;
        let mut pid = None;
        let mut ticket = None;
        let mut exited = None;
        let mut probe = None;
        let original = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
                AtomTable::default(),
                ProcessLimit::new(1).expect("the fixture process limit is valid"),
                PendingWorkLimits::new(),
            );
            let (resident, resident_directory, startup, observed, host_probe) =
                install_shutdown_fault_fixture(
                    &mut kernel,
                    Some("suppressed-host"),
                    Some("suppressed-startup"),
                    true,
                );
            directory = Some(resident_directory);
            pid = Some(resident.clone());
            ticket = Some(startup);
            exited = Some(observed);
            probe = Some(host_probe);
            let _abandoned = kernel
                .residents
                .lease_pid(&resident)
                .expect("the unwind fixture can arm one exact lease")
                .expect("the unwind fixture resident remains seated");
            panic!("original-slot-panic");
        }));

        assert_eq!(panic_label(original), "original-slot-panic");
        let directory = directory.expect("the unwind fixture exports its directory");
        let pid = pid.expect("the unwind fixture exports its resident");
        assert!(directory.directory_generation(&pid).is_none());
        assert!(
            ticket
                .expect("the unwind fixture exports its startup ticket")
                .is_completed()
        );
        assert!(
            exited
                .expect("the unwind fixture exports its status probe")
                .load(Ordering::Acquire)
        );
        let probe = probe.expect("the unwind fixture exports its host probe");
        assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn composite_deferred_terminal_retains_reason_without_repeating_callback() {
        let mut fixture = CompositeTerminalFixture::new(1);
        let pid = fixture.seat_taskless();
        let (host, probe) = composite_host(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Deferred,
            None,
            Some("deferred-host"),
            None,
        );
        fixture.install_host(&pid, host);
        let directory = Arc::clone(&fixture.directory);

        {
            let CompositeTerminalFixture {
                store,
                hosts,
                fibers,
                ..
            } = &mut fixture;
            let mut lease = store
                .lease_pid(&pid)
                .expect("the fixture store remains coherent")
                .expect("the deferred host resident is seated");
            let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
                .expect("the live host terminal prevalidates");
            assert_eq!(
                select_composite_owned_host_exit(
                    &mut prepared,
                    &mut lease,
                    hosts,
                    OwnedTerm::portable_small(77).unwrap(),
                    false
                )
                .expect("the host terminal phase remains exact"),
                ResidentTerminalSelection::Deferred
            );
            assert!(matches!(lease.process().status, ProcessStatus::Exiting(_)));
            assert!(!hosts.contains(&pid));
            assert!(hosts.pids().all(|candidate| candidate != &pid));
            lease.finish_parked();
        }
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);

        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(&pid)
            .expect("the fixture store remains coherent")
            .expect("the deferred host resident remains seated");
        let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
            .expect("the exact deferred tombstone prevalidates");
        let PreparedTerminalAttachment::RustHost(host) = &prepared.attachment else {
            panic!("completion retains the exact host tombstone");
        };
        assert!(host.is_deferred());
        assert!(matches!(lease.process().status, ProcessStatus::Exiting(_)));
        assert!(lease.retire_completed_startup_terminal());
        prepared.startup_selected = true;
        let reason = probe
            .reasons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop()
            .expect("one callback retains its detached reason");
        assert_eq!(
            dreamvm_etf::owned_to_etf(reason).unwrap(),
            erly_etf::Term::SmallInteger(77)
        );
        assert_eq!(
            panic_label(finish_prepared_resident_terminal_with_test_claim(
                lease, prepared, hosts, fibers, &directory, false,
            )),
            "deferred-host"
        );
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
        assert_eq!(
            *probe
                .order
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            vec!["callback", "host"]
        );
        assert!(directory.directory_generation(&pid).is_none());
        let replacement = fixture.seat_taskless();
        assert!(directory.directory_generation(&replacement).is_some());
    }

    #[test]
    fn startup_close_forces_deferred_registered_host_through_composite_completion() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).expect("the fixture process limit is valid"),
            PendingWorkLimits::new(),
        );
        kernel
            .claim_resident_home()
            .expect("the fixture starts on its Store home");
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let directory = kernel.state().pid_directory_handle();
        let generation = directory
            .directory_generation(&pid)
            .expect("the startup host resident is live");
        let exited = Arc::new(AtomicBool::new(false));
        let (host, probe) = composite_host(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Deferred,
            None,
            None,
            None,
        );
        let prepared_host = kernel
            .host_attachments
            .prepare_active(host, generation)
            .expect("the startup fixture reserves its host attachment");
        let key = kernel
            .host_attachments
            .install_prepared_active(prepared_host);
        let kind = crate::spawn_child::ChildExecutionKind::RustHost(key);
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the startup fixture Store remains coherent")
            .expect("the startup host remains resident");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&exited));
        let cleanup = crate::spawn_child::ExactChildCleanup::new(pid.clone(), generation, kind);
        let ticket = cleanup.completion_ticket();
        lease.body_mut().startup_cleanup = Some(cleanup);
        lease.finish_parked();

        let name = kernel
            .atom_table
            .intern("deferred_startup_close")
            .expect("atom capacity");
        kernel
            .register_child_name(name.clone(), pid.clone())
            .expect("the startup host registers its exact name");

        // A request with the same resident identity but a different ticket has
        // no terminal authority. Its own waiter completes while the installed
        // cleanup and resident remain untouched.
        let stale_cleanup =
            crate::spawn_child::ExactChildCleanup::new(pid.clone(), generation, kind);
        let stale_ticket = stale_cleanup.completion_ticket();
        assert!(
            kernel
                .select_startup_close_request(
                    &pid,
                    generation,
                    kind,
                    ExitReason::SystemLimit,
                    &stale_ticket,
                )
                .expect("a stale startup request is rejected without mutation")
                .is_none()
        );
        assert!(stale_ticket.is_completed());
        assert!(!ticket.is_completed());
        assert_eq!(
            kernel.state().whereis_name(&name),
            Some(RegName::Pid(pid.clone()))
        );
        assert!(
            kernel
                .host_attachments
                .exact_terminal_matches(&pid, generation, key)
        );

        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let tag = builder.atom(erly_symbols::Atom::known("init_failed"))?;
            let detail = builder.small(73)?;
            let reason = builder.tuple(&[tag, detail])?;
            builder.select_result(reason)
        })
        .expect("the startup reason plan is valid");
        let (init_reason, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            kernel.state.term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| kernel.atom_table.intern(atom.as_str()),
        )
        .unwrap_or_else(|_| panic!("the startup reason builds in its actual term domain"));
        assert!(!incident);
        let selected = kernel
            .select_owned_startup_close_request(
                &pid,
                generation,
                kind,
                dreamvm_process::SelectedStartupCloseReason::from_owned(init_reason),
                &ticket,
            )
            .expect("the exact startup close prevalidates");
        let selected = match selected {
            ResidentTerminalStart::Prepared(selected) => selected,
            #[cfg(feature = "beam")]
            ResidentTerminalStart::Deferred => {
                assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
                assert!(!ticket.is_completed());
                let due = kernel
                    .pending_owner_exit_retry_deadline()
                    .expect("the selected startup reason retains its indexed owner-exit purpose");
                match kernel.drive_due_pending_owner_exit(due) {
                    Some(PendingSelectedOwnerExitDrive::Prepared(selected)) => selected,
                    _ => panic!("the startup purpose prepares its exact owned terminal fanout"),
                }
            }
            _ => panic!("the exact startup close retains its owned terminal fanout"),
        };

        assert!(!ticket.is_completed());
        assert_eq!(kernel.state().whereis_name(&name), None);
        assert_eq!(directory.directory_generation(&pid), None);
        assert!(
            kernel.host_attachments.is_empty(),
            "preparation retires the host before using taskless close roots"
        );
        assert!(
            !exited.load(Ordering::Acquire),
            "the prepared resident still awaits physical close"
        );
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
        let mut reasons = probe
            .reasons
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(reasons.len(), 1);
        let reason = reasons.pop().expect("one startup callback owns its reason");
        assert_eq!(
            dreamvm_etf::owned_to_etf(reason).unwrap(),
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("init_failed")),
                erly_etf::Term::SmallInteger(73),
            ])
        );
        drop(reasons);

        kernel.finish_prepared_selected_resident_terminal(selected);

        assert!(ticket.is_completed());
        assert_eq!(kernel.state().whereis_name(&name), None);
        assert!(directory.directory_generation(&pid).is_none());
        assert!(kernel.host_attachments.is_empty());
        assert_eq!(kernel.resident_count(), 0);
        assert!(exited.load(Ordering::Acquire));
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);

        let replacement = kernel
            .try_spawn_resident(SpawnOpts::default())
            .expect("the composite startup close returns the sole +P seat");
        assert!(directory.directory_generation(&replacement).is_some());

        // A late request for the retired generation completes only its stale
        // ticket and cannot close the replacement resident.
        let late_cleanup =
            crate::spawn_child::ExactChildCleanup::new(pid.clone(), generation, kind);
        let late_ticket = late_cleanup.completion_ticket();
        assert!(
            kernel
                .select_startup_close_request(
                    &pid,
                    generation,
                    kind,
                    ExitReason::Kill,
                    &late_ticket,
                )
                .expect("the retired generation is a stale close")
                .is_none()
        );
        assert!(late_ticket.is_completed());
        assert!(kernel.resident_pid(&replacement).is_some());
        kernel.exit_process(&replacement, ExitReason::Kill);
    }

    #[test]
    fn composite_halt_closes_multiple_hosts_without_callbacks() {
        let mut fixture = CompositeTerminalFixture::new(3);
        let mut residents = Vec::new();
        for _ in 0..3 {
            let pid = fixture.seat_taskless();
            let (host, probe) = composite_host(
                pid.clone(),
                dreamvm_rust_process::ExitDisposition::Deferred,
                None,
                None,
                None,
            );
            fixture.install_host(&pid, host);
            residents.push((pid, probe));
        }
        let directory = Arc::clone(&fixture.directory);

        for (pid, probe) in &residents {
            let CompositeTerminalFixture {
                store,
                hosts,
                fibers,
                ..
            } = &mut fixture;
            let mut lease = store
                .lease_pid(pid)
                .expect("the fixture store remains coherent")
                .expect("the halted host resident is seated");
            let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
                .expect("the halted host terminal prevalidates");
            assert!(
                lease.retire_completed_startup_terminal()
                    || lease.select_owned_startup_terminal(
                        dreamvm_process::SelectedStartupCloseReason::from_owned(
                            OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
                        ),
                    )
            );
            prepared.startup_selected = true;
            assert!(
                finish_prepared_resident_terminal_with_test_claim(
                    lease, prepared, hosts, fibers, &directory, true,
                )
                .is_ok()
            );
            assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
            assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
            assert!(directory.directory_generation(pid).is_none());
        }
        assert!(fixture.store.resident_pids().unwrap().is_empty());
    }

    fn run_composite_host_fault_case(
        callback_panic: Option<&'static str>,
        host_panic: Option<&'static str>,
        startup_panic: Option<&'static str>,
        body_panic: Option<&'static str>,
    ) -> String {
        let mut fixture = CompositeTerminalFixture::new(1);
        let pid = fixture.seat_taskless();
        let exited = Arc::new(AtomicBool::new(false));
        let (host, _probe) = composite_host(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Immediate,
            callback_panic,
            host_panic,
            Some(Arc::clone(&exited)),
        );
        let key = fixture.install_host(&pid, host);
        let directory = Arc::clone(&fixture.directory);
        let generation = directory
            .directory_generation(&pid)
            .expect("the faulted resident starts live");

        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(&pid)
            .expect("the fixture store remains coherent")
            .expect("the faulted host resident is seated");
        lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&exited));
        if body_panic.is_some() {
            lease.body_mut().install_terminal_body_drop_panic();
        }
        let ticket = startup_panic.map(|label| {
            let mut cleanup = crate::spawn_child::ExactChildCleanup::new(
                pid.clone(),
                generation,
                crate::spawn_child::ChildExecutionKind::RustHost(key),
            );
            let ticket = cleanup.completion_ticket();
            cleanup.install_runtime_drop_panic(label);
            lease.body_mut().startup_cleanup = Some(cleanup);
            ticket
        });
        let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
            .expect("the faulted terminal join still prevalidates");
        assert_eq!(
            select_composite_owned_host_exit(
                &mut prepared,
                &mut lease,
                hosts,
                OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
                false
            )
            .expect("callback panic is retained instead of escaping selection"),
            ResidentTerminalSelection::Continue
        );
        let label = panic_label(finish_prepared_resident_terminal_with_test_claim(
            lease, prepared, hosts, fibers, &directory, false,
        ));
        assert!(exited.load(Ordering::Acquire));
        assert!(directory.directory_generation(&pid).is_none());
        if let Some(ticket) = ticket {
            assert!(
                ticket.is_completed(),
                "a faulted terminal cannot strand its startup waiter"
            );
        }
        let replacement = fixture.seat_taskless();
        assert!(directory.directory_generation(&replacement).is_some());
        label
    }

    #[test]
    fn composite_terminal_faults_resume_the_chronologically_first_panic_last() {
        let cases = [
            (Some("callback"), None, None, None, "callback"),
            (None, None, Some("startup"), None, "startup"),
            (
                None,
                None,
                None,
                Some("body"),
                "injected resident-body destructor panic",
            ),
            (
                Some("callback"),
                Some("host"),
                Some("startup"),
                Some("body"),
                "callback",
            ),
        ];
        for (callback, host, startup, body, expected) in cases {
            assert_eq!(
                run_composite_host_fault_case(callback, host, startup, body),
                expected
            );
        }
    }

    #[test]
    fn composite_kill_forces_a_deferred_host_into_immediate_close() {
        let mut fixture = CompositeTerminalFixture::new(1);
        let pid = fixture.seat_taskless();
        let (host, probe) = composite_host(
            pid.clone(),
            dreamvm_rust_process::ExitDisposition::Deferred,
            None,
            None,
            None,
        );
        fixture.install_host(&pid, host);
        let directory = Arc::clone(&fixture.directory);
        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(&pid)
            .expect("the fixture store remains coherent")
            .expect("the killed host resident is seated");
        let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
            .expect("the killed host terminal prevalidates");
        assert_eq!(
            select_composite_owned_host_exit(
                &mut prepared,
                &mut lease,
                hosts,
                OwnedTerm::portable_atom(erly_symbols::Atom::known("killed")),
                true
            )
            .expect("kill retains the exact host terminal"),
            ResidentTerminalSelection::Continue
        );
        assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 0);
        assert!(
            finish_prepared_resident_terminal_with_test_claim(
                lease, prepared, hosts, fibers, &directory, false,
            )
            .is_ok()
        );
        assert_eq!(probe.exits.load(Ordering::SeqCst), 0);
        assert_eq!(probe.drops.load(Ordering::SeqCst), 1);
    }

    fn faulting_native_fiber(
        exited: Arc<AtomicBool>,
        observed: Arc<AtomicBool>,
        panic: Option<&'static str>,
    ) -> NativeFiber {
        let mut fiber = NativeFiber {
            future: FiberFuture::from_body(
                FiberBuild {
                    label: "terminal-fiber".to_owned(),
                    stack_bytes: DEFAULT_STACK_BYTES,
                    on_init_ack: None,
                    on_pre_ack_fault: None,
                },
                |_fiber| test_fiber_normal_completion!(),
            )
            .expect("the fixture allocates a fiber stack"),
            resume: Resume::Start,
            park: NativeFiberPark::Ready,
            terminal_drop_probe: None,
        };
        fiber.install_terminal_drop_probe(exited, observed, panic);
        fiber
    }

    #[test]
    fn composite_fiber_terminal_stays_on_home_and_precedes_body_destruction() {
        let mut fixture = CompositeTerminalFixture::new(1);
        let pid = fixture.seat_taskless();
        let exited = Arc::new(AtomicBool::new(false));
        let fiber_dropped = Arc::new(AtomicBool::new(false));
        let fiber = faulting_native_fiber(
            Arc::clone(&exited),
            Arc::clone(&fiber_dropped),
            Some("fiber"),
        );
        fixture.install_fiber(&pid, fiber);
        let directory = Arc::clone(&fixture.directory);
        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(&pid)
            .expect("the fixture store remains coherent")
            .expect("the fiber resident is seated");
        lease
            .body_mut()
            .install_terminal_status_drop_probe(Arc::clone(&exited));
        lease.body_mut().install_terminal_body_drop_panic();
        let mut prepared = prepare_resident_terminal(&lease, hosts, fibers)
            .expect("the exact fiber terminal prevalidates");
        assert!(matches!(
            prepared.select_exit_selected(&mut lease, ExitReason::Normal),
            Ok(ExitReason::Normal)
        ));
        assert_eq!(
            panic_label(finish_prepared_resident_terminal_with_test_claim(
                lease, prepared, hosts, fibers, &directory, false,
            )),
            "fiber"
        );
        assert!(fiber_dropped.load(Ordering::Acquire));
        assert!(directory.directory_generation(&pid).is_none());
        let replacement = fixture.seat_taskless();
        assert!(directory.directory_generation(&replacement).is_some());
    }

    #[test]
    fn composite_fiber_preflight_rejects_a_stale_registry_directory_without_mutation() {
        let mut fixture = CompositeTerminalFixture::new(2);
        let pid = fixture.seat_taskless();
        let sibling = fixture.seat_taskless();
        let directory = fixture
            .directory
            .directory_generation(&pid)
            .expect("the fiber resident is live");
        let stale_directory = fixture
            .directory
            .directory_generation(&sibling)
            .expect("the sibling supplies a distinct directory generation");
        assert_ne!(directory, stale_directory);

        let stale = fixture
            .fibers
            .prepare(
                pid.clone(),
                stale_directory,
                stub_native_fiber("stale-directory"),
            )
            .expect("the registry can represent the corrupted stale join");
        let stale_key = stale.key();
        let installed = fixture.fibers.install_private(stale);
        assert_eq!(installed.commit(), stale_key);
        let current_key = FiberAttachmentKey::validated(
            fixture.state.identity_domain(),
            &pid,
            directory,
            stale_key.attachment_generation(),
        )
        .expect("the test cleanup can restore the current directory join");

        let CompositeTerminalFixture {
            store,
            hosts,
            fibers,
            directory: pid_directory,
            ..
        } = &mut fixture;
        let mut lease = store
            .lease_pid(&pid)
            .expect("the fixture store remains coherent")
            .expect("the stale-directory resident is seated");
        lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::Fiber(stale_key),
        ));
        #[cfg(not(feature = "beam"))]
        {
            lease.body_mut().startup_cleanup = Some(crate::spawn_child::ExactChildCleanup::new(
                pid.clone(),
                directory,
                crate::spawn_child::ChildExecutionKind::NativeFiber,
            ));
        }
        let startup_ticket = lease
            .body()
            .startup_cleanup
            .as_ref()
            .map(crate::spawn_child::ExactChildCleanup::completion_ticket);

        assert!(matches!(
            prepare_resident_terminal(&lease, hosts, fibers),
            Err(ResidentTerminalPrepareError::Resident(
                ResidentSeatError::StaleDirectory
            ))
        ));
        assert_eq!(lease.process().pid, pid);
        assert!(matches!(lease.process().status, ProcessStatus::Runnable));
        assert_eq!(lease.address().directory_generation(), directory);
        assert_eq!(
            lease.terminal_attachment_for_test(),
            crate::resident_store::ResidentTerminalAttachment::Fiber(stale_key),
            "preflight cannot repair the resident-side stale token"
        );
        assert_eq!(
            pid_directory.directory_generation(&pid),
            Some(directory),
            "preflight cannot claim the PID directory"
        );
        assert!(
            fibers.exact_terminal_matches(&pid, stale_directory, stale_key),
            "the former key-derived condition would admit the stale join"
        );
        assert!(
            !fibers.exact_terminal_matches(&pid, directory, stale_key),
            "the current lease directory rejects that otherwise exact stale join"
        );
        match (
            startup_ticket.as_ref(),
            lease.body().startup_cleanup.as_ref(),
        ) {
            (Some(before), Some(after)) => {
                assert!(Arc::ptr_eq(before, &after.completion_ticket()));
                assert!(!before.is_completed());
            }
            (None, None) => {}
            _ => panic!("preflight cannot change startup cleanup ownership"),
        }
        // Repair only the deliberately corrupted resident fixture so its lease
        // can return through the ordinary invariant-checked path.
        lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::Fiber(current_key),
        ));
        lease.finish_parked();
        assert!(
            store
                .resident_pids()
                .expect("the rejected store remains coherent")
                .contains(&pid),
            "the rejected terminal leaves the resident published"
        );
    }

    #[test]
    fn composite_preflight_rejects_mismatched_joins_without_claiming_or_detaching() {
        // A missing host attachment is rejected while both lease and directory
        // remain live.
        let mut missing = CompositeTerminalFixture::new(2);
        let missing_pid = missing.seat_taskless();
        let other_pid = missing.seat_taskless();
        let missing_generation = missing
            .directory
            .directory_generation(&missing_pid)
            .expect("the missing-host fixture is live");
        let missing_key = HostAttachmentKey::validated(
            missing.state.identity_domain(),
            &missing_pid,
            missing_generation,
        )
        .expect("the missing-host key is locally shaped");
        let mut missing_lease = missing
            .store
            .lease_pid(&missing_pid)
            .expect("the fixture store remains coherent")
            .expect("the missing-host resident is seated");
        missing_lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::RustHost(missing_key),
        ));
        assert!(matches!(
            prepare_resident_terminal(&missing_lease, &missing.hosts, &missing.fibers),
            Err(ResidentTerminalPrepareError::MissingHostAttachment)
        ));
        let stale_generation = missing
            .directory
            .directory_generation(&other_pid)
            .expect("the sibling fixture supplies a distinct generation");
        assert_ne!(missing_generation, stale_generation);
        let stale_key = HostAttachmentKey::validated(
            missing.state.identity_domain(),
            &missing_pid,
            stale_generation,
        )
        .expect("the stale key retains local PID shape");
        missing_lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::RustHost(stale_key),
        ));
        assert!(matches!(
            prepare_resident_terminal(&missing_lease, &missing.hosts, &missing.fibers),
            Err(ResidentTerminalPrepareError::Resident(
                ResidentSeatError::StaleDirectory
            ))
        ));
        missing_lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::RustHost(missing_key),
        ));
        let cleanup = crate::spawn_child::ExactChildCleanup::new(
            missing_pid.clone(),
            missing_generation,
            crate::spawn_child::ChildExecutionKind::RustHost(stale_key),
        );
        missing_lease.body_mut().startup_cleanup = Some(cleanup);
        assert!(matches!(
            prepare_resident_terminal(&missing_lease, &missing.hosts, &missing.fibers),
            Err(ResidentTerminalPrepareError::StartupCleanupMismatch)
        ));
        assert_eq!(
            missing.directory.directory_generation(&missing_pid),
            Some(missing_generation)
        );
        assert!(matches!(
            missing_lease.process().status,
            ProcessStatus::Runnable
        ));
        missing_lease.finish_parked();

        // An opposite-kind entry cannot coexist with a host resident.
        let mut opposite = CompositeTerminalFixture::new(1);
        let opposite_pid = opposite.seat_taskless();
        let (host, _probe) = composite_host(
            opposite_pid.clone(),
            dreamvm_rust_process::ExitDisposition::Immediate,
            None,
            None,
            None,
        );
        let host_key = opposite.install_host(&opposite_pid, host);
        let generation = opposite
            .directory
            .directory_generation(&opposite_pid)
            .expect("the opposite-kind fixture is live");
        let _ = opposite.fibers.insert(
            opposite_pid.clone(),
            generation,
            stub_native_fiber("opposite"),
        );
        let opposite_fiber_key = opposite
            .fibers
            .exact_key(&opposite_pid)
            .expect("the opposite fiber is installed");
        let opposite_lease = opposite
            .store
            .lease_pid(&opposite_pid)
            .expect("the fixture store remains coherent")
            .expect("the opposite-kind resident is seated");
        assert!(matches!(
            prepare_resident_terminal(&opposite_lease, &opposite.hosts, &opposite.fibers),
            Err(ResidentTerminalPrepareError::UnexpectedFiberAttachment)
        ));
        assert!(
            opposite
                .hosts
                .exact_terminal_matches(&opposite_pid, generation, host_key)
        );
        assert!(opposite.fibers.exact_terminal_matches(
            &opposite_pid,
            generation,
            opposite_fiber_key
        ));
        assert!(matches!(
            opposite_lease.process().status,
            ProcessStatus::Runnable
        ));
        opposite_lease.finish_parked();

        // Replacing a fiber advances its attachment generation. The retained
        // resident key cannot detach the successor.
        let mut successor = CompositeTerminalFixture::new(1);
        let successor_pid = successor.seat_taskless();
        let old_key = successor.install_fiber(&successor_pid, stub_native_fiber("old"));
        let generation = successor
            .directory
            .directory_generation(&successor_pid)
            .expect("the successor fixture is live");
        assert!(
            successor
                .fibers
                .insert(
                    successor_pid.clone(),
                    generation,
                    stub_native_fiber("successor")
                )
                .is_some()
        );
        let successor_key = successor
            .fibers
            .exact_key(&successor_pid)
            .expect("the successor fiber has a fresh key");
        assert_ne!(old_key, successor_key);
        let successor_lease = successor
            .store
            .lease_pid(&successor_pid)
            .expect("the fixture store remains coherent")
            .expect("the stale-key resident is seated");
        assert!(matches!(
            prepare_resident_terminal(&successor_lease, &successor.hosts, &successor.fibers),
            Err(ResidentTerminalPrepareError::MissingFiberAttachment)
        ));
        assert!(
            successor
                .fibers
                .exact_terminal_matches(&successor_pid, generation, successor_key),
            "preflight cannot detach the live successor"
        );
        assert_eq!(
            successor.directory.directory_generation(&successor_pid),
            Some(generation)
        );
        successor_lease.finish_parked();

        // An attachment-free resident rejects any registry payload.
        let mut none = CompositeTerminalFixture::new(1);
        let none_pid = none.seat_taskless();
        let generation = none
            .directory
            .directory_generation(&none_pid)
            .expect("the attachment-free fixture is live");
        let (host, _probe) = composite_host(
            none_pid.clone(),
            dreamvm_rust_process::ExitDisposition::Immediate,
            None,
            None,
            None,
        );
        let prepared_host = none
            .hosts
            .prepare_active(host, generation)
            .expect("the stray host reserves capacity");
        let stray_key = none.hosts.install_prepared_active(prepared_host);
        let none_lease = none
            .store
            .lease_pid(&none_pid)
            .expect("the fixture store remains coherent")
            .expect("the attachment-free resident is seated");
        assert!(matches!(
            prepare_resident_terminal(&none_lease, &none.hosts, &none.fibers),
            Err(ResidentTerminalPrepareError::UnexpectedHostAttachment)
        ));
        assert!(
            none.hosts
                .exact_terminal_matches(&none_pid, generation, stray_key)
        );
        assert_eq!(
            none.directory.directory_generation(&none_pid),
            Some(generation)
        );
        none_lease.finish_parked();
    }

    #[cfg(feature = "beam")]
    fn install_test_beam_execution(
        lease: &mut crate::resident_store::RunLease<'_>,
        state: &dreamvm_process::ProcessState,
    ) {
        let pid = lease.process().pid.clone();
        let module = crate::portable_return_test_module("lease_projection_test");
        let activated = crate::activate_test_module_for_state(state, module);
        let interp = lease.with_exact_resident(|_resident, heap| {
            InterpreterProcess::new_in_term_scope(pid.clone(), heap)
        });
        lease.replace_execution_for_test(crate::resident_store::ResidentExecution::Active(
            crate::resident_store::ActiveExecution::Beam(
                crate::resident_store::BeamTaskOwner::new(crate::Task::new(pid, interp, activated)),
            ),
        ));
    }

    #[cfg(feature = "beam")]
    fn selected_parked_trap_kernel() -> (ProcessKernel, DreamPid) {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the trap fixture Store remains coherent")
            .expect("the trap fixture resident remains seated");
        install_test_beam_execution(&mut lease, &kernel.state);
        lease.process_mut().status = ProcessStatus::TrapWaiting;
        lease.finish_parked();
        (kernel, pid)
    }

    #[cfg(feature = "beam")]
    fn selected_trap_resident_snapshot(
        kernel: &mut ProcessKernel,
        pid: &DreamPid,
    ) -> (ProcessStatus, bool, usize, Option<i64>) {
        let mut lease = kernel
            .residents
            .lease_pid(pid)
            .expect("the trap snapshot Store remains coherent")
            .expect("the trap snapshot resident remains seated");
        let snapshot = lease
            .with_active_beam(|scope| {
                let (task, mut heap_scope, _store, resident) = scope.into_parts();
                let mut x0 = None;
                task.interp.visit_execution_roots_mut(
                    dreamvm_interp::InterpreterExecutionRootLifecycle::Running {
                        x_extent: 1,
                        y_extent: 0,
                    },
                    |role, word| {
                        if role == dreamvm_interp::InterpreterExecutionRootRole::XRegister {
                            x0 = Some(*word);
                        }
                    },
                    |_, _, _, _, _| {},
                    |_, _, _, _| {},
                    |_, _, _, _| {},
                    |_, _, _, _, _| {},
                    |_, _, _, _, _, _| {},
                );
                let x0 = x0.expect("the parked trap retains X0 in its interpreter inventory");
                let value = if heap_scope
                    .is_non_value(x0)
                    .expect("X0 remains in the exact resident owner")
                {
                    None
                } else {
                    heap_scope
                        .with_term_ref(x0, |value| value.as_small())
                        .expect("X0 remains an exact resident value")
                };
                (
                    resident.process().status.clone(),
                    resident.process().pending_trap.is_some(),
                    task.interp.resident_exception_root_count(),
                    value,
                )
            })
            .expect("the trap snapshot names a BEAM resident");
        lease
            .restore_origin()
            .expect("the trap snapshot restores exact resident membership");
        snapshot
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    struct SelectedListDirTestReturn;

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    impl dreamvm_error::PrimFileListDirReturnPlan for SelectedListDirTestReturn {
        fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
            PreparedTermBuildPlan::build(0, |builder, roots| {
                debug_assert!(roots.is_empty());
                let value = builder.small(73)?;
                builder.select_result(value)
            })
        }
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    struct SelectedListDirTestDestination<'a> {
        kernel: &'a mut ProcessKernel,
        pid: &'a DreamPid,
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    impl dreamvm_error::ResumeDestination for SelectedListDirTestDestination<'_> {
        fn install_return_term(
            &mut self,
            plan: PreparedTermBuildPlan,
        ) -> Result<(), dreamvm_error::ResumeFailure> {
            self.kernel.install_parked_trap_return(self.pid, plan)
        }

        fn install_prim_file_list_dir_return(
            &mut self,
            request: dreamvm_error::PrimFileListDirResumeRequest,
        ) -> Result<(), dreamvm_error::PrimFileListDirResumeRejection> {
            self.kernel
                .install_parked_prim_file_list_dir_return(self.pid, request)
        }

        fn install_raise_term(
            &mut self,
            _class: dreamvm_error::Class,
            _plan: PreparedTermBuildPlan,
        ) -> Result<(), dreamvm_error::ResumeFailure> {
            Err(dreamvm_error::ResumeFailure::new(
                dreamvm_error::ResumeFailureKind::Install,
                false,
            ))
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

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[test]
    fn selected_list_dir_refusal_retries_without_warning_or_return_publication() {
        use dreamvm_error::{ResumeContext, ResumeContextTerminal};

        let (mut kernel, pid) = selected_parked_trap_kernel();
        let logger = kernel.spawn_resident(SpawnOpts::default());
        let logger_name = AtomIndex::pack(erly_symbols::Atom::known("logger"), 0, 0);
        kernel
            .with_resident_ops(|residents| residents.register_name(logger_name, logger.clone()))
            .expect("the fixture registers its logger");
        ProcessKernel::test_force_next_prim_file_list_dir_prepublication_refusal();
        assert_eq!(
            ProcessKernel::test_take_prim_file_list_dir_resume_observation(),
            (0, 0)
        );

        let warning = dreamvm_error::FilenameWarning::new(
            pid.clone(),
            b"bad_\xff_name".to_vec().into_boxed_slice(),
        );
        let disposition = {
            let mut destination = SelectedListDirTestDestination {
                kernel: &mut kernel,
                pid: &pid,
            };
            let mut context = ResumeContext::new(&mut destination);
            let disposition = context
                .return_prim_file_list_dir(vec![warning], Box::new(SelectedListDirTestReturn))
                .expect("the first destination attempt retains its request");
            assert_eq!(context.into_terminal(), ResumeContextTerminal::Unattempted);
            disposition
        };
        assert!(disposition.retrying());
        assert_eq!(
            selected_trap_resident_snapshot(&mut kernel, &pid),
            (ProcessStatus::TrapWaiting, false, 0, None)
        );
        assert_eq!(
            kernel
                .with_resident(&logger, |process| process.inbox.message_len())
                .expect("the logger remains live"),
            0
        );
        assert_eq!(
            ProcessKernel::test_take_prim_file_list_dir_resume_observation(),
            (1, 0)
        );

        let recipe = disposition.into_retry().expect("the retry owns its recipe");
        let disposition = {
            let mut destination = SelectedListDirTestDestination {
                kernel: &mut kernel,
                pid: &pid,
            };
            let mut context = ResumeContext::new(&mut destination);
            let disposition = recipe
                .resume(&mut context)
                .expect("the retry reaches one terminal");
            assert_eq!(context.into_terminal(), ResumeContextTerminal::Returned);
            disposition
        };
        assert!(disposition.returned());
        assert_eq!(
            selected_trap_resident_snapshot(&mut kernel, &pid),
            (ProcessStatus::TrapWaiting, false, 0, Some(73))
        );
        assert!(
            kernel.resident_has_staged_ingress(&logger),
            "the accepted warning remains in the logger's original ingress"
        );
        assert!(
            matches!(
                kernel.drain_selected_resident_staging(&logger, None),
                ResidentStagedDrainOutcome::Drained {
                    retirement_incident: false
                }
            ),
            "the original logger consumer installs the warning once"
        );
        assert_eq!(
            kernel
                .with_resident(&logger, |process| process.inbox.message_len())
                .expect("the logger remains live"),
            1
        );
        assert_eq!(
            ProcessKernel::test_take_prim_file_list_dir_resume_observation(),
            (1, 1)
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_trap_return_publishes_before_one_runnable_terminal() {
        let (mut kernel, pid) = selected_parked_trap_kernel();
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = builder.small(73)?;
            builder.select_result(result)
        })
        .expect("the rootless return plan is valid");

        kernel
            .install_parked_trap_return(&pid, plan)
            .expect("the exact trap destination accepts its return");
        assert_eq!(
            selected_trap_resident_snapshot(&mut kernel, &pid),
            (ProcessStatus::TrapWaiting, false, 0, Some(73)),
            "destination publication does not expose a runnable resident"
        );
        assert!(
            kernel.finish_parked_trap_resume(&pid, dreamvm_error::ResumeContextTerminal::Returned)
        );
        assert_eq!(
            selected_trap_resident_snapshot(&mut kernel, &pid).0,
            ProcessStatus::Runnable
        );
        assert!(
            !kernel.finish_parked_trap_resume(&pid, dreamvm_error::ResumeContextTerminal::Returned),
            "a consumed latch cannot queue the resident or advance its body twice"
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_trap_rejection_preserves_the_unpublished_destination() {
        let (mut kernel, pid) = selected_parked_trap_kernel();
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the fixture Store remains coherent")
            .expect("the fixture resident remains live");
        lease.process_mut().status = ProcessStatus::Waiting;
        lease.finish_parked();
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = builder.small(91)?;
            builder.select_result(result)
        })
        .expect("the rejected rootless plan is valid");

        let failure = kernel
            .install_parked_trap_return(&pid, plan)
            .expect_err("a non-trap resident rejects the destination");
        assert_eq!(
            failure.kind(),
            dreamvm_error::ResumeFailureKind::DestinationUnavailable
        );
        assert_eq!(
            selected_trap_resident_snapshot(&mut kernel, &pid),
            (ProcessStatus::Waiting, false, 0, None),
            "prepublication rejection preserves status, roots, and X0"
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_owned_role_raise_joins_complete_inventory_before_publication() {
        let (mut kernel, pid) = selected_parked_trap_kernel();
        let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
            let tag = builder.existing(
                roots
                    .first()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let detail = builder.existing(
                roots
                    .get(1)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let reason = builder.tuple(&[tag, detail])?;
            builder.select_result(reason)
        })
        .expect("the two-role exit reason plan is valid");

        kernel
            .install_parked_trap_owned_fresh_exception(
                &pid,
                dreamvm_error::Class::Exit,
                vec![
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("shutdown")),
                    OwnedTerm::portable_small(73).unwrap(),
                ],
                plan,
            )
            .expect("the exact parked resident accepts the owned-role raise");
        assert_eq!(
            selected_trap_resident_snapshot(&mut kernel, &pid),
            (ProcessStatus::TrapWaiting, false, 1, None),
            "the complete exception publishes while the resident remains parked"
        );
        assert!(
            kernel.finish_parked_trap_resume(&pid, dreamvm_error::ResumeContextTerminal::Raised)
        );
        assert_eq!(
            selected_trap_resident_snapshot(&mut kernel, &pid).0,
            ProcessStatus::Runnable
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_owned_role_raise_rejection_publishes_no_partial_exception() {
        let (mut kernel, pid) = selected_parked_trap_kernel();
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the fixture Store remains coherent")
            .expect("the fixture resident remains live");
        lease.process_mut().status = ProcessStatus::Waiting;
        lease.finish_parked();
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let reason = builder.existing(
                roots
                    .first()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            builder.select_result(reason)
        })
        .expect("the rejected exit reason plan is valid");

        let failure = kernel
            .install_parked_trap_owned_fresh_exception(
                &pid,
                dreamvm_error::Class::Exit,
                vec![OwnedTerm::portable_atom(erly_symbols::Atom::known(
                    "shutdown",
                ))],
                plan,
            )
            .expect_err("a non-trap resident rejects the owned-role raise");
        assert_eq!(
            failure.kind(),
            dreamvm_error::ResumeFailureKind::DestinationUnavailable
        );
        assert_eq!(
            selected_trap_resident_snapshot(&mut kernel, &pid),
            (ProcessStatus::Waiting, false, 0, None),
            "prepublication rejection preserves status, exception roots, and X0"
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_trap_exception_cohorts_retain_one_exact_resident_owner() {
        use dreamvm_error::{
            Class, ExceptionFlags, OwnedException, OwnedExceptionTermLayout, StackTrace,
        };
        use dreamvm_term::OwnedTermCohort;

        let (mut kernel, pid) = selected_parked_trap_kernel();
        let layout = OwnedExceptionTermLayout::default();
        let exception = OwnedException::from_term_cohort(
            Class::Throw,
            ExceptionFlags::new(),
            StackTrace::empty(),
            false,
            layout,
            OwnedTermCohort::new(vec![OwnedTerm::portable_small(29).unwrap()])
                .expect("one owned value forms one cohort"),
        )
        .expect("the owned exception matches its scalar layout");

        kernel
            .install_parked_trap_exception(&pid, exception)
            .expect("the same-VM exception cohort installs atomically");
        assert_eq!(
            selected_trap_resident_snapshot(&mut kernel, &pid),
            (ProcessStatus::TrapWaiting, false, 1, None),
            "the parked interpreter is the sole published exception owner"
        );
        assert!(
            kernel.finish_parked_trap_resume(&pid, dreamvm_error::ResumeContextTerminal::Raised)
        );
        assert_eq!(
            selected_trap_resident_snapshot(&mut kernel, &pid).0,
            ProcessStatus::Runnable
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_failed_trap_receives_one_owner_minted_exception_terminal() {
        let (mut kernel, pid) = selected_parked_trap_kernel();
        assert!(
            kernel.finish_parked_trap_resume(&pid, dreamvm_error::ResumeContextTerminal::Failed)
        );
        let snapshot = selected_trap_resident_snapshot(&mut kernel, &pid);
        assert_eq!(snapshot.0, ProcessStatus::Runnable);
        assert_eq!(snapshot.2, 1);
        assert!(
            !kernel.finish_parked_trap_resume(&pid, dreamvm_error::ResumeContextTerminal::Failed),
            "failure settlement remains body-once"
        );
    }

    #[test]
    fn store_name_monitor_reassignment_demonitors_the_exact_original_ref() {
        let atoms = Arc::new(AtomTable::new(0));
        let mut state = dreamvm_process::ProcessState::new_with_runtime_limits(
            Arc::clone(&atoms),
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            ProcessLimit::new(64).expect("the fixture process limit is valid"),
        );
        let mut store = crate::resident_store::ResidentStore::new(
            state.identity_domain().clone(),
            state.pid_directory_handle(),
            0,
        );
        store
            .claim_current_thread()
            .expect("the fixture starts on its final thread");
        let observer = seat_runtime_resident(&mut state, &mut store);
        let original = seat_runtime_resident(&mut state, &mut store);
        let replacement = seat_runtime_resident(&mut state, &mut store);
        let name = AtomIndex::pack(
            erly_symbols::Atom::known("store_reassigned_monitor_target"),
            0,
            0,
        );
        let node = AtomIndex::pack(state.local_node(), 0, 0);
        let original_ref = state.mint_ref();
        let replacement_ref = state.mint_ref();
        let replacement_self_ref = state.mint_ref();
        let mut context = ResidentCallbackContext {
            state: &mut state,
            residents: ResidentAccess::Unleased(&mut store),
            current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
        };

        context
            .register_name(name.clone(), original.clone())
            .expect("register the original target");
        assert!(context.monitor_by_name(&observer, &name, original_ref.clone()));
        let original_target = dreamvm_process::OutgoingMonitorTarget::Name {
            name: name.clone(),
            node: node.clone(),
            resolved_local_pid: Some(original.clone()),
        };
        context.read_process(&observer, |process| {
            assert_eq!(
                process
                    .and_then(dreamvm_process::Process::rare_opt)
                    .and_then(|rare| rare.monitors_out.get(&original_ref)),
                Some(&original_target),
                "the Store owner publishes the complete creation-time name target"
            );
        });

        assert!(context.unregister_name(&name));
        context
            .register_name(name.clone(), replacement.clone())
            .expect("reassign the name");
        assert!(context.monitor_by_name(&observer, &name, replacement_ref.clone()));
        let replacement_target = dreamvm_process::OutgoingMonitorTarget::Name {
            name: name.clone(),
            node,
            resolved_local_pid: Some(replacement.clone()),
        };
        context.read_process(&observer, |process| {
            assert_eq!(
                process
                    .and_then(dreamvm_process::Process::rare_opt)
                    .and_then(|rare| rare.monitors_out.get(&replacement_ref)),
                Some(&replacement_target),
                "the later ref captures the replacement without rewriting the first"
            );
        });
        assert!(context.monitor_by_name(&replacement, &name, replacement_self_ref.clone()));
        context.read_process(&replacement, |process| {
            assert_eq!(
                process
                    .and_then(dreamvm_process::Process::rare_opt)
                    .and_then(|rare| rare.monitors_out.get(&replacement_self_ref)),
                Some(&replacement_target),
                "the Store self-monitor route publishes the complete name target"
            );
        });

        assert!(ResidentCallbackContext::commit_selected_process_demonitor(
            &mut context,
            &observer,
            Some(&original),
            &original_ref,
            false,
        ));
        context.read_process(&observer, |process| {
            let rare = process
                .and_then(dreamvm_process::Process::rare_opt)
                .expect("the observer retains its second monitor");
            assert!(!rare.monitors_out.contains_key(&original_ref));
            assert_eq!(
                rare.monitors_out.get(&replacement_ref),
                Some(&replacement_target),
                "the Store demonitor follows the exact ref and original pid"
            );
        });
        context.read_process(&original, |process| {
            assert!(
                process
                    .and_then(dreamvm_process::Process::rare_opt)
                    .is_some_and(|rare| !rare.monitors_in.contains_key(&original_ref))
            );
        });
        context.read_process(&replacement, |process| {
            assert!(
                process
                    .and_then(dreamvm_process::Process::rare_opt)
                    .is_some_and(|rare| rare.monitors_in.contains_key(&replacement_ref))
            );
        });
        assert!(
            atoms.is_empty(),
            "the Store owner cannot admit VM-owned node identity"
        );
    }

    /// The production lease-backed callback context answers the same
    /// process-aware operations as the standalone `ProcessTable` reference.
    ///
    /// The same `ResidentOps` calls, run against a real Store lease, must
    /// observe the same current resident, reach a real peer, and leave both
    /// bodies where the Store expects them.
    #[cfg(feature = "beam")]
    #[test]
    fn the_lease_callback_context_answers_process_aware_operations() {
        let atoms = Arc::new(AtomTable::default());
        let mut state = dreamvm_process::ProcessState::new_with_runtime_limits(
            atoms,
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            ProcessLimit::new(64).expect("the fixture process limit is valid"),
        );
        let mut store = crate::resident_store::ResidentStore::new(
            state.identity_domain().clone(),
            state.pid_directory_handle(),
            0,
        );
        store
            .claim_current_thread()
            .expect("the fixture starts on its final thread");
        let current = seat_runtime_resident(&mut state, &mut store);
        let peer = seat_runtime_resident(&mut state, &mut store);
        let current_key =
            dreamvm_process::LocalPidKey::validated(state.identity_domain(), &current)
                .expect("the fixture pid belongs to the state domain");

        let mut lease = store
            .lease_pid(&current)
            .expect("the store observes its own resident")
            .expect("the current resident is seated");
        install_test_beam_execution(&mut lease, &state);
        lease
            .with_active_beam(|scope| {
                let (task, _heap, _roots, residents) = scope.into_parts();
                assert_eq!(task.pid, current);
                task.interp.stack_words = 17;
                let mut context = ResidentCallbackContext {
                    state: &mut state,
                    residents: ResidentAccess::Current(residents),
                    current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                };

                ResidentOps::with_callbacks(
                    &mut context,
                    &ResidentCallbackContext::CALLBACKS,
                    Some(dreamvm_process::CurrentResident::new(
                        &current,
                        &current_key,
                    )),
                    |ops| {
                        assert_eq!(ops.process_limit(), 64);
                        assert!(ops.is_alive(&current));
                        assert!(ops.is_alive(&peer), "a peer is reachable through the lease");
                        assert!(!ops.is_waiting(&peer));
                        assert!(ops.set_group_leader(&current, peer.clone()));
                        assert_eq!(ops.group_leader(&current), Some(peer.clone()));
                        assert_eq!(
                            ops.set_trap_exit(&peer, true),
                            Some(false),
                            "a mutating callback withdraws and restores the exact peer"
                        );
                        assert_eq!(ops.resident_count(), 2);
                        let mut pids = ops.resident_pids();
                        pids.sort();
                        let mut expected = vec![current.clone(), peer.clone()];
                        expected.sort();
                        assert_eq!(pids, expected);
                    },
                );
                assert_eq!(task.pid, current);
                assert_eq!(task.interp.stack_words, 17);
                task.interp.stack_words = 23;
            })
            .expect("the callback fixture installs active BEAM execution");
        assert_eq!(lease.process().pid, current);
        lease.finish_parked();

        let peer_lease = store
            .lease_pid(&peer)
            .expect("the store observes its restored peer")
            .expect("the peer returned to its slot");
        assert!(peer_lease.process().flags.trap_exit);
        peer_lease.finish_parked();
    }

    struct EffectDropProbe(Arc<AtomicUsize>);

    struct RootAdmissionProbe {
        tracker: dreamvm_process::PendingMessageTracker,
        exits: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
        panic_on_exit: bool,
        panic_on_drop: bool,
    }

    impl Drop for RootAdmissionProbe {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
            assert!(!self.panic_on_drop, "injected root-host drop panic");
        }
    }

    impl dreamvm_rust_process::RustProcess for RootAdmissionProbe {
        fn pending_message_tracker(&self) -> Option<dreamvm_process::PendingMessageTracker> {
            Some(self.tracker.clone())
        }

        fn handle_message_owned(
            &mut self,
            _msg: dreamvm_term::OwnedTerm,
        ) -> Vec<dreamvm_term::OwnedTerm> {
            Vec::new()
        }

        fn handle_exit_owned(
            &mut self,
            _reason: dreamvm_term::OwnedTerm,
        ) -> dreamvm_rust_process::ExitDisposition {
            self.exits.fetch_add(1, Ordering::SeqCst);
            assert!(!self.panic_on_exit, "unstarted exit callback must not run");
            dreamvm_rust_process::ExitDisposition::Immediate
        }
    }

    fn root_admission_probe(
        panic_on_exit: bool,
    ) -> (
        RootAdmissionProbe,
        dreamvm_process::PendingMessageTracker,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
    ) {
        let tracker = dreamvm_process::PendingMessageTracker::new();
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        (
            RootAdmissionProbe {
                tracker: tracker.clone(),
                exits: Arc::clone(&exits),
                drops: Arc::clone(&drops),
                panic_on_exit,
                panic_on_drop: false,
            },
            tracker,
            exits,
            drops,
        )
    }

    #[cfg(feature = "beam")]
    fn install_nondefault_static_placement(kernel: &mut ProcessKernel) -> Arc<MigrationOverride> {
        let placement = Arc::new(MigrationOverride::new(
            kernel.state().identity_domain().clone(),
        ));
        let resolver = Arc::clone(&placement);
        let (sender, _receiver) = dreamvm_resources::cross_sched::Channel::<
            dreamvm_resources::cross_sched::CrossSchedSignal,
        >::new();
        kernel.state_mut().install_cross_sched_outbox(
            0,
            vec![sender],
            Box::new(move |pid| resolver.get(pid).unwrap_or(1)),
        );
        placement
    }

    impl Drop for EffectDropProbe {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl ErasedResource for EffectDropProbe {
        fn is_closed(&self) -> bool {
            false
        }

        fn force_close(&self) {}

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn encoded_apply_validates_proper_list_arity_in_original_heap() {
        let mut kernel = claimed_kernel();
        let (probe, _, exits, drops) = root_admission_probe(false);
        let pid = kernel
            .admit_root_rust_host(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "encoded_argument_shape"),
            )
            .unwrap();
        for (arity, source) in [
            (
                2,
                dreamvm_nif::SelectedEncodeSource::from_owned(vec![11_i64]),
            ),
            (
                1,
                dreamvm_nif::SelectedEncodeSource::from_owned(vec![11_i64, 22]),
            ),
            (1, dreamvm_nif::SelectedEncodeSource::from_owned(11_i64)),
            (
                2,
                dreamvm_nif::SelectedEncodeSource::from_owned((11_i64, 22_i64)),
            ),
        ] {
            assert!(matches!(
                kernel.prepare_process_encoded_apply_interp(&pid, arity, source, None),
                Err(ProcessApplyAdmissionFailure::Arguments)
            ));
            assert!(kernel.host_attachments.contains(&pid));
        }
        for bridge in [
            None,
            Some((
                erly_symbols::Atom::known("gen_server"),
                erly_symbols::Atom::known("call"),
            )),
        ] {
            let mut interp = kernel
                .prepare_process_encoded_apply_interp(
                    &pid,
                    2,
                    dreamvm_nif::SelectedEncodeSource::from_owned(vec![11_i64, 22]),
                    bridge.clone(),
                )
                .unwrap();
            let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
            lease.with_exact_resident(|_, mut scope| {
                interp
                    .with_selected_spawn_argument_slots(
                        if bridge.is_some() { 3 } else { 2 },
                        |slots| {
                            if bridge.is_some() {
                                let mut list = slots[2];
                                let mut head = scope.nil();
                                for expected in [11, 22] {
                                    assert_eq!(
                                        scope.project_list_cell_into(&mut list, &mut head).unwrap(),
                                        dreamvm_term::RegionSetResidentListCell::Cons
                                    );
                                    assert_eq!(
                                        scope.owner_lexical_small(head).unwrap(),
                                        Some(expected)
                                    );
                                }
                                assert_eq!(
                                    scope.project_list_cell_into(&mut list, &mut head).unwrap(),
                                    dreamvm_term::RegionSetResidentListCell::Nil
                                );
                            } else {
                                assert_eq!(scope.owner_lexical_small(slots[0]).unwrap(), Some(11));
                                assert_eq!(scope.owner_lexical_small(slots[1]).unwrap(), Some(22));
                            }
                        },
                    )
                    .unwrap();
            });
            lease.finish_parked();
        }
        assert!(
            kernel
                .prepare_process_encoded_apply_interp(
                    &pid,
                    0,
                    dreamvm_nif::SelectedEncodeSource::from_owned(Vec::<i64>::new()),
                    None,
                )
                .is_ok()
        );
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
    }

    #[cfg(feature = "beam")]
    #[test]
    fn prepared_apply_validates_original_heap_list_arity_and_retains_owner() {
        let mut kernel = claimed_kernel();
        let (probe, _, exits, drops) = root_admission_probe(false);
        let pid = kernel
            .admit_root_rust_host(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "prepared_argument_shape"),
            )
            .unwrap();
        for (arity, values, accepted) in [
            (2, vec![11_i64], false),
            (1, vec![11_i64, 22], false),
            (0, vec![], true),
            (2, vec![11_i64, 22], true),
        ] {
            let recipe = dreamvm_nif::SelectedEncodeRecipe::try_from_borrowed_in(
                &values,
                kernel.state.identity_domain(),
            )
            .unwrap_or_else(|_| panic!("valid caller-sealed argument recipe"))
            .into_transfer();
            let result = kernel.prepare_process_prepared_apply_interp(&pid, arity, recipe, None);
            if accepted {
                assert!(result.is_ok());
            } else {
                assert!(matches!(
                    result,
                    Err(ProcessApplyAdmissionFailure::Arguments)
                ));
            }
            assert!(kernel.host_attachments.contains(&pid));
        }
        let recipe = dreamvm_nif::SelectedEncodeRecipe::try_from_borrowed_in(
            &(11_i64, 22_i64),
            kernel.state.identity_domain(),
        )
        .unwrap_or_else(|_| panic!("valid caller-sealed argument recipe"))
        .into_transfer();
        assert!(matches!(
            kernel.prepare_process_prepared_apply_interp(&pid, 2, recipe, None),
            Err(ProcessApplyAdmissionFailure::Arguments)
        ));
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
    }

    #[cfg(feature = "beam")]
    #[test]
    fn encoded_apply_retires_source_and_formed_recipe_independently() {
        struct FormedResource {
            drops: Arc<AtomicUsize>,
            dropped_while_panicking: Arc<std::sync::atomic::AtomicBool>,
        }
        impl Drop for FormedResource {
            fn drop(&mut self) {
                self.dropped_while_panicking
                    .store(std::thread::panicking(), Ordering::SeqCst);
                self.drops.fetch_add(1, Ordering::SeqCst);
            }
        }
        struct Source {
            resource: dreamvm_nif::Resource<FormedResource>,
            drops: Arc<AtomicUsize>,
        }
        impl dreamvm_nif::Encode for Source {
            fn encode_selected<'build>(
                &self,
                context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
            ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection>
            {
                dreamvm_nif::Encode::encode_selected(&self.resource, context)
            }
        }
        impl Drop for Source {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::SeqCst);
                panic!("original encoded source retirement");
            }
        }
        let mut kernel = claimed_kernel();
        let (probe, _, exits, drops) = root_admission_probe(false);
        let pid = kernel
            .admit_root_rust_host(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "encoded_source_retirement"),
            )
            .unwrap();
        let source_drops = Arc::new(AtomicUsize::new(0));
        let resource_drops = Arc::new(AtomicUsize::new(0));
        let dropped_while_panicking = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let source = dreamvm_nif::SelectedEncodeSource::from_owned(Source {
            resource: dreamvm_nif::Resource::new_unregistered(FormedResource {
                drops: Arc::clone(&resource_drops),
                dropped_while_panicking: Arc::clone(&dropped_while_panicking),
            }),
            drops: Arc::clone(&source_drops),
        });
        let incident = match kernel.prepare_process_encoded_apply_interp(&pid, 1, source, None) {
            Err(ProcessApplyAdmissionFailure::Incident(Some(incident))) => incident,
            _ => panic!("the original source retirement is the admission failure"),
        };
        assert_eq!(
            incident.downcast_ref::<&str>(),
            Some(&"original encoded source retirement")
        );
        assert_eq!(source_drops.load(Ordering::SeqCst), 1);
        assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
        assert!(
            !dropped_while_panicking.load(Ordering::SeqCst),
            "formed recipe retires after the source panic is caught"
        );
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert!(
            kernel.host_attachments.contains(&pid),
            "no child is seated before original source retirement"
        );
        let (ack, mut completion) = dreamvm_node_substrate::ProcessApplyAck::channel();
        let selected = match kernel
            .select_process_apply_admission_incident(&pid, ack, Some(incident))
            .unwrap()
        {
            ResidentTerminalStart::Ready(selected) => selected,
            _ => panic!("the original source incident owns one admitted terminal"),
        };
        if let Some(prepared) = kernel
            .prepare_selected_resident_terminal(selected)
            .unwrap_or_else(|_| panic!("the original incident remains admitted"))
        {
            kernel.finish_prepared_selected_resident_terminal(prepared);
        }
        for _ in 0..64 {
            if !kernel.contains_resident(&pid) {
                break;
            }
            let due = kernel.pending_owner_exit_retry_deadline().unwrap();
            match kernel.drive_due_pending_owner_exit(due) {
                Some(PendingSelectedOwnerExitDrive::Prepared(terminal))
                | Some(PendingSelectedOwnerExitDrive::Contained(terminal)) => {
                    kernel.finish_prepared_selected_resident_terminal(terminal);
                }
                Some(PendingSelectedOwnerExitDrive::Reparked) => {}
                _ => panic!("the exact source incident retains its terminal retry"),
            }
        }
        assert!(matches!(
            completion.try_recv().unwrap(),
            Err(dreamvm_node_substrate::ProcessApplyError::Closed)
        ));
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[cfg(feature = "beam")]
    #[test]
    fn pre_seating_apply_incident_settles_original_producer_after_owner_exit() {
        struct DeferredProbe {
            owner: RootAdmissionProbe,
            kills: Arc<AtomicUsize>,
        }
        impl dreamvm_rust_process::RustProcess for DeferredProbe {
            fn handle_message_owned(&mut self, _message: OwnedTerm) -> Vec<OwnedTerm> {
                Vec::new()
            }

            fn handle_kill(&mut self) {
                self.kills.fetch_add(1, Ordering::SeqCst);
            }

            fn handle_exit_owned(
                &mut self,
                reason: OwnedTerm,
            ) -> dreamvm_rust_process::ExitDisposition {
                assert_eq!(
                    reason.as_portable_atom(),
                    Some(&erly_symbols::Atom::known("system_limit"))
                );
                self.owner.exits.fetch_add(1, Ordering::SeqCst);
                dreamvm_rust_process::ExitDisposition::Deferred
            }
        }
        for (refuse_cleanup, actual_incident) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            let mut kernel = claimed_kernel();
            let (probe, _, exits, drops) = root_admission_probe(false);
            let kills = Arc::new(AtomicUsize::new(0));
            let pid = kernel
                .admit_root_rust_host(
                    DeferredProbe {
                        owner: probe,
                        kills: Arc::clone(&kills),
                    },
                    RootRustHostConfig::new(SpawnOpts::default(), "apply_admission_incident"),
                )
                .unwrap();
            let (ack, mut completion) = dreamvm_node_substrate::ProcessApplyAck::channel();
            if refuse_cleanup {
                reject_next_terminal_cleanup_allocation_for_test();
            }
            let incident = actual_incident.then(|| {
                std::panic::catch_unwind(|| panic!("original pre-seating encoder incident"))
                    .unwrap_err()
            });
            match kernel
                .select_process_apply_admission_incident(&pid, ack, incident)
                .unwrap()
            {
                ResidentTerminalStart::Ready(selected) => {
                    assert!(!refuse_cleanup);
                    assert_eq!(exits.load(Ordering::SeqCst), 0);
                    assert!(matches!(
                        completion.try_recv(),
                        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                    ));
                    if let Some(prepared) = kernel
                        .prepare_selected_resident_terminal(selected)
                        .unwrap_or_else(|_| panic!("the original terminal remains admitted"))
                    {
                        kernel.finish_prepared_selected_resident_terminal(prepared);
                    }
                }
                ResidentTerminalStart::Deferred => {
                    assert!(refuse_cleanup);
                    assert_eq!(exits.load(Ordering::SeqCst), 0);
                    assert_eq!(drops.load(Ordering::SeqCst), 0);
                    assert!(matches!(
                        completion.try_recv(),
                        Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                    ));
                }
                _ => panic!("the original host retains its terminal purpose"),
            }
            for _ in 0..64 {
                if exits.load(Ordering::SeqCst) != 0 {
                    break;
                }
                let due = kernel.pending_owner_exit_retry_deadline().unwrap();
                match kernel.drive_due_pending_owner_exit(due) {
                    Some(PendingSelectedOwnerExitDrive::Prepared(terminal))
                    | Some(PendingSelectedOwnerExitDrive::Contained(terminal)) => {
                        kernel.finish_prepared_selected_resident_terminal(terminal);
                    }
                    Some(PendingSelectedOwnerExitDrive::Reparked)
                    | Some(PendingSelectedOwnerExitDrive::Deferred) => {}
                    _ => panic!("original incident remains driveable"),
                }
            }
            assert!(matches!(
                completion.try_recv().unwrap(),
                Err(dreamvm_node_substrate::ProcessApplyError::Closed)
            ));
            assert_eq!(exits.load(Ordering::SeqCst), 1);
            assert_eq!(kills.load(Ordering::SeqCst), 0);
            assert_eq!(
                drops.load(Ordering::SeqCst),
                1,
                "original host attachment retires after its deferred notification"
            );
            assert!(
                kernel.contains_resident(&pid),
                "the original deferred completion fence remains resident"
            );
            match kernel.select_hosted_exit_owned_completion(&pid).unwrap() {
                ResidentTerminalStart::Prepared(terminal) => {
                    kernel.finish_prepared_selected_resident_terminal(terminal);
                }
                _ => panic!("the original deferred cleanup completes without reselection"),
            }
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn parked_rust_terminal_restore_refusal_keeps_original_owner_and_cause() {
        for (uncaught, force_immediate, report_wait, diagnostic_child) in [
            (true, false, false, false),
            (false, false, false, false),
            (true, true, false, false),
            (true, false, true, false),
            (true, false, true, true),
        ] {
            let mut scheduler =
                crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new())
                    .unwrap();
            scheduler.kernel.claim_resident_home().unwrap();
            let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "fairness_spawn_burst",
            ))
            .unwrap();
            let portable =
                dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref())
                    .unwrap();
            let module = scheduler
                .activate_portable_module(Arc::new(portable))
                .unwrap();
            let kernel = &mut scheduler.kernel;
            let (probe, _, exits, drops) = root_admission_probe(false);
            let pid = kernel
                .admit_root_rust_host(
                    probe,
                    RootRustHostConfig::new(SpawnOpts::default(), "apply_terminal_retry"),
                )
                .unwrap();
            assert!(kernel.host_attachments.begin_process_apply(&pid, 1));
            let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
            lease
                .process_mut()
                .prepare_native_process_dictionary()
                .unwrap();
            let interp = lease.with_exact_resident(|_, heap| {
                InterpreterProcess::new_in_term_scope(pid.clone(), heap)
            });
            lease.finish_parked();
            let mut task = crate::Task::new(pid.clone(), interp, module.clone());
            task.try_prepare_terminal_cleanup().unwrap();
            let (ack, mut completion) = dreamvm_node_substrate::ProcessApplyAck::channel();
            kernel.enter_rust_apply(&pid, task, 1, false, ack).unwrap();
            let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known(if force_immediate {
                "killed"
            } else {
                "boom"
            }));
            let (report_ack, report_reply) =
                dreamvm_resources::ResidentIntrospectReplyAck::channel();
            if uncaught {
                kernel
                    .residents
                    .with_beam_task_mut(&pid, |task| {
                        let mut terminal =
                            crate::run_loop::PendingActiveBeamCompletion::port_signal_exit(
                                pid.clone(),
                                reason.clone(),
                            );
                        if report_wait {
                            terminal.retain_unanswered_native_report_for_test(report_reply);
                        }
                        task.process_apply_parent.as_mut().unwrap()[0].result =
                            Some(crate::task::ProcessApplySettlement::Terminal {
                                force_immediate,
                                containment_retirement: None,
                                reason: reason.clone(),
                                completion: terminal,
                                incident: None,
                            });
                    })
                    .unwrap()
                    .unwrap();
            }
            if report_wait {
                kernel
                    .nominate_pending_resident_service(&pid, 0, 0)
                    .unwrap();
                assert!(kernel.resident_has_pending_service(&pid));
            }
            if diagnostic_child {
                // This pins child ancestry custody, independently of the real
                // visible-peer query control. Keep the original reply pending.
                let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
                let interp = lease.with_exact_resident(|_, heap| {
                    InterpreterProcess::new_in_term_scope(pid.clone(), heap)
                });
                lease.finish_parked();
                let mut child = crate::Task::new(pid.clone(), interp, module);
                child.try_prepare_terminal_cleanup().unwrap();
                assert!(
                    kernel
                        .enter_process_apply_child(
                            &pid,
                            child,
                            crate::task::ProcessApplyResume::DiagnosticQuery
                        )
                        .is_ok()
                );
            }
            kernel.host_attachments.reject_next_apply_restore_for_test();
            if uncaught && !force_immediate && !report_wait {
                assert!(!kernel.restore_process_apply_parent(&pid));
            } else {
                assert!(matches!(
                    kernel.select_resident_exit(
                        &pid,
                        if force_immediate {
                            ExitReason::Normal
                        } else {
                            ExitReason::Kill
                        }
                    ),
                    Ok(ResidentTerminalStart::Deferred)
                ));
            }
            assert!(matches!(
                completion.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ));
            assert_eq!(exits.load(Ordering::SeqCst), 0);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            assert!(!kernel.host_attachments.contains(&pid));
            assert_eq!(
                kernel
                    .residents
                    .with_beam_task(&pid, |task| {
                        let parent = task.original_rust_apply_parent().unwrap();
                        assert!(matches!(
                            parent.home,
                            crate::task::ProcessApplyHome::Rust { generation: 1, .. }
                        ));
                        match &parent.result {
                            Some(crate::task::ProcessApplySettlement::Terminal {
                                reason: retained,
                                completion,
                                ..
                            }) => {
                                assert_eq!(retained.as_portable_atom(), reason.as_portable_atom());
                                assert_eq!(completion.native_crash_report.is_some(), report_wait);
                                true
                            }
                            None => false,
                            _ => panic!("the original terminal purpose cannot become a return"),
                        }
                    })
                    .unwrap()
                    .unwrap(),
                uncaught
            );
            if uncaught && !force_immediate && !report_wait {
                assert!(kernel.restore_process_apply_parent(&pid));
            }
            for _ in 0..64 {
                if !kernel.contains_resident(&pid) {
                    break;
                }
                let due = kernel.pending_owner_exit_retry_deadline().unwrap();
                match kernel.drive_due_pending_owner_exit(due) {
                    Some(PendingSelectedOwnerExitDrive::Prepared(terminal))
                    | Some(PendingSelectedOwnerExitDrive::Contained(terminal)) => {
                        kernel.finish_prepared_selected_resident_terminal(terminal);
                    }
                    Some(PendingSelectedOwnerExitDrive::Reparked) => {}
                    _ => panic!("the same terminal remains driveable after refusal"),
                }
            }
            assert!(!kernel.contains_resident(&pid));
            assert!(matches!(
                completion.try_recv().unwrap(),
                Err(dreamvm_node_substrate::ProcessApplyError::Closed)
            ));
            assert_eq!(
                exits.load(Ordering::SeqCst),
                usize::from(uncaught && !force_immediate && !report_wait)
            );
            assert_eq!(drops.load(Ordering::SeqCst), 1);
            // Keep the query producer unresolved through complete physical
            // close. Neither its absence nor restore refusal may hold the
            // original host/capture retirement hostage to diagnostics.
            assert_eq!(kernel.pending_resident_service_len(), 0);
            drop(report_ack);
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn postpublication_parent_retires_trap_after_lease_and_keeps_first_incident() {
        struct TrapDrop {
            active: Arc<AtomicBool>,
            observed_active: Arc<AtomicBool>,
            drops: Arc<AtomicUsize>,
            thread: std::thread::ThreadId,
        }
        impl Drop for TrapDrop {
            fn drop(&mut self) {
                self.observed_active
                    .store(self.active.load(Ordering::SeqCst), Ordering::SeqCst);
                self.drops.fetch_add(1, Ordering::SeqCst);
                assert_eq!(std::thread::current().id(), self.thread);
                panic!("later trap destruction");
            }
        }
        let mut scheduler =
            crate::Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new())
                .unwrap();
        scheduler.kernel.claim_resident_home().unwrap();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "fairness_spawn_burst",
        ))
        .unwrap();
        let portable =
            dreamvm_ir::lower(&beam, scheduler.arc_environment().bifs.bif_table.as_ref()).unwrap();
        let module = scheduler
            .activate_portable_module(Arc::new(portable))
            .unwrap();
        let kernel = &mut scheduler.kernel;
        let (probe, _, exits, drops) = root_admission_probe(false);
        let pid = kernel
            .admit_root_rust_host(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "apply_terminal_retry"),
            )
            .unwrap();
        assert!(kernel.host_attachments.begin_process_apply(&pid, 1));
        let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .process_mut()
            .prepare_native_process_dictionary()
            .unwrap();
        let interp = lease.with_exact_resident(|_, heap| {
            InterpreterProcess::new_in_term_scope(pid.clone(), heap)
        });
        lease.finish_parked();
        let mut task = crate::Task::new(pid.clone(), interp, module);
        task.try_prepare_terminal_cleanup().unwrap();
        let (ack, mut completion) = dreamvm_node_substrate::ProcessApplyAck::channel();
        kernel.enter_rust_apply(&pid, task, 1, false, ack).unwrap();
        let active = Arc::new(AtomicBool::new(false));
        let observed_active = Arc::new(AtomicBool::new(false));
        let trap_drops = Arc::new(AtomicUsize::new(0));
        let trap = TrapDrop {
            active: active.clone(),
            observed_active: observed_active.clone(),
            drops: trap_drops.clone(),
            thread: std::thread::current().id(),
        };
        active.store(true, Ordering::SeqCst);
        kernel
            .drive_next_beam(1, &std::sync::atomic::AtomicU64::new(0), |scope| {
                let (task, mut heap, mut owner) = scope.into_parts();
                let mut containment = owner
                    .prepare_running_process_bif_postpublication_containment()
                    .unwrap();
                containment.terminal.holder_drop_panic =
                    Some(Box::new("first publication incident"));
                owner.process_mut().pending_trap = Some(Box::pin(async move {
                    let _trap = trap;
                    std::future::pending().await
                }));
                let completion = crate::run_loop::PendingActiveBeamCompletion::port_signal_exit(
                    pid.clone(),
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("system_limit")),
                );
                owner.contain_running_process_bif_postpublication(
                    task,
                    &mut heap,
                    containment,
                    completion,
                );
                assert_eq!(trap_drops.load(Ordering::SeqCst), 0);
            })
            .unwrap()
            .unwrap();
        active.store(false, Ordering::SeqCst);
        kernel.host_attachments.reject_next_apply_restore_for_test();
        assert!(!kernel.restore_process_apply_parent(&pid));
        assert_eq!(trap_drops.load(Ordering::SeqCst), 0);
        let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            kernel.restore_process_apply_parent(&pid);
            for _ in 0..64 {
                if !kernel.contains_resident(&pid) {
                    break;
                }
                let due = kernel.pending_owner_exit_retry_deadline().unwrap();
                match kernel.drive_due_pending_owner_exit(due) {
                    Some(PendingSelectedOwnerExitDrive::Prepared(terminal))
                    | Some(PendingSelectedOwnerExitDrive::Contained(terminal)) => {
                        kernel.finish_prepared_selected_resident_terminal(terminal);
                    }
                    Some(PendingSelectedOwnerExitDrive::Reparked) => {}
                    _ => panic!("the original publication terminal remains driveable"),
                }
            }
        }))
        .expect_err("the original first incident survives complete owner retirement");
        assert_eq!(
            incident.downcast_ref::<&str>(),
            Some(&"first publication incident")
        );
        assert_eq!(trap_drops.load(Ordering::SeqCst), 1);
        assert!(!observed_active.load(Ordering::SeqCst));
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(!kernel.contains_resident(&pid));
        assert!(matches!(
            completion.try_recv().unwrap(),
            Err(dreamvm_node_substrate::ProcessApplyError::Closed)
        ));
    }

    #[test]
    fn configured_runtime_limits_exist_before_kernel_publication() {
        let pending_limits = PendingWorkLimits::new()
            .with_pending_messages(dreamvm_process::PendingWorkLimit::new(11).unwrap())
            .with_pending_signals(dreamvm_process::PendingWorkLimit::new(13).unwrap());
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).unwrap(),
            pending_limits,
        );

        assert!(kernel.has_no_residents());
        assert_eq!(kernel.state().max_processes(), 1);
        assert_eq!(kernel.state().pending_work_defaults().get(), pending_limits);
        kernel
            .try_spawn_resident(SpawnOpts::default())
            .expect("the configured first slot is available");
        assert!(kernel.try_spawn_resident(SpawnOpts::default()).is_err());
    }

    #[test]
    fn root_host_capacity_failure_restores_private_process_and_host() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).unwrap(),
            PendingWorkLimits::new(),
        );
        kernel.host_attachments.fail_next_active_prepare();
        let (probe, tracker, exits, drops) = root_admission_probe(true);
        let limits = PendingWorkLimits::new().with_pending_messages(
            dreamvm_process::PendingWorkLimit::new(1).expect("positive limit"),
        );

        assert_eq!(
            kernel.admit_root_rust_host(
                probe,
                RootRustHostConfig::new(
                    SpawnOpts {
                        pending_work_limits: limits,
                        ..SpawnOpts::default()
                    },
                    "capacity_probe",
                ),
            ),
            Err(RootRustHostAdmissionError::AttachmentCapacity)
        );
        assert!(kernel.has_no_residents());
        assert!(kernel.host_attachments.is_empty());
        assert!(!kernel.has_pending_work_limited_residents());
        assert!(tracker.is_empty());
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);

        let (replacement, _, _, _) = root_admission_probe(false);
        assert!(
            kernel
                .admit_root_rust_host(
                    replacement,
                    RootRustHostConfig::new(SpawnOpts::default(), "replacement"),
                )
                .is_ok(),
            "the failed attachment preflight returns the sole +P slot"
        );
        assert!(kernel.try_spawn_resident(SpawnOpts::default()).is_err());
    }

    #[test]
    fn root_host_prepublication_unwind_drops_every_private_claim() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).unwrap(),
            PendingWorkLimits::new(),
        );
        #[cfg(feature = "beam")]
        let placement = install_nondefault_static_placement(&mut kernel);
        let name = kernel
            .atom_table
            .intern("unwind_root")
            .expect("atom capacity");
        let (probe, tracker, exits, drops) = root_admission_probe(true);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = kernel.admit_root_rust_host_with(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "unwind_probe")
                    .registered(name.clone()),
                #[cfg(feature = "beam")]
                Some(&placement),
                #[cfg(not(feature = "beam"))]
                None,
                || panic!("injected root-host preparation unwind"),
            );
        }));

        assert!(result.is_err());
        assert!(kernel.has_no_residents());
        assert!(kernel.host_attachments.is_empty());
        assert!(!kernel.has_pending_work_limited_residents());
        assert_eq!(kernel.state().whereis_name(&name), None);
        assert!(tracker.is_empty());
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        #[cfg(feature = "beam")]
        assert!(
            placement.is_empty(),
            "unwinding after static-home preparation publishes no route"
        );
        assert!(
            kernel
                .admit_root_rust_host(
                    root_admission_probe(false).0,
                    RootRustHostConfig::new(SpawnOpts::default(), "replacement"),
                )
                .is_ok(),
            "the unwind returns the sole +P slot"
        );
    }

    #[test]
    fn root_host_name_collision_aborts_without_running_exit_callback() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(2).unwrap(),
            PendingWorkLimits::new(),
        );
        kernel
            .claim_resident_home()
            .expect("the fixture starts on its final thread");
        let holder = kernel.spawn_resident(SpawnOpts::default());
        let name = kernel
            .atom_table
            .intern("occupied_root")
            .expect("atom capacity");
        kernel
            .with_resident_ops(|residents| residents.register_name(name.clone(), holder.clone()))
            .expect("first holder registers");
        #[cfg(feature = "beam")]
        let placement = install_nondefault_static_placement(&mut kernel);
        let (probe, tracker, exits, drops) = root_admission_probe(true);
        let limits = PendingWorkLimits::new().with_pending_messages(
            dreamvm_process::PendingWorkLimit::new(1).expect("positive limit"),
        );

        assert_eq!(
            kernel.admit_root_rust_host_with(
                probe,
                RootRustHostConfig::new(
                    SpawnOpts {
                        pending_work_limits: limits,
                        ..SpawnOpts::default()
                    },
                    "collision_probe",
                )
                .registered(name.clone()),
                #[cfg(feature = "beam")]
                Some(&placement),
                #[cfg(not(feature = "beam"))]
                None,
                || {},
            ),
            Err(RootRustHostAdmissionError::Name {
                reason: NameRegError::NameAlreadyRegistered,
                existing: Some(RegName::Pid(holder.clone())),
            })
        );
        assert_eq!(kernel.resident_count(), 1);
        assert_eq!(
            kernel.state().whereis_name(&name),
            Some(RegName::Pid(holder))
        );
        assert!(kernel.host_attachments.is_empty());
        assert!(!kernel.has_pending_work_limited_residents());
        assert!(tracker.is_empty());
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        #[cfg(feature = "beam")]
        assert!(
            placement.is_empty(),
            "name rollback removes the candidate's published fixed home"
        );

        assert!(
            kernel
                .admit_root_rust_host_with(
                    root_admission_probe(false).0,
                    RootRustHostConfig::new(SpawnOpts::default(), "replacement"),
                    #[cfg(feature = "beam")]
                    Some(&placement),
                    #[cfg(not(feature = "beam"))]
                    None,
                    || {},
                )
                .is_ok(),
            "collision rollback returns the candidate's +P slot"
        );
        assert!(kernel.try_spawn_resident(SpawnOpts::default()).is_err());
    }

    #[cfg(feature = "beam")]
    #[test]
    fn failed_host_reap_preserves_placement_until_terminal_prevalidation_succeeds() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).unwrap(),
            PendingWorkLimits::new(),
        );
        kernel
            .claim_resident_home()
            .expect("the fixture starts on its final thread");
        let placement = install_nondefault_static_placement(&mut kernel);
        let (probe, _, exits, drops) = root_admission_probe(true);
        let pid = kernel
            .admit_root_rust_host_with_static_placement(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "prevalidation_probe"),
                &placement,
            )
            .expect("root host admission");
        let directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .expect("the resident has one directory generation");
        let key = HostAttachmentKey::validated(kernel.state().identity_domain(), &pid, directory)
            .expect("the admitted host has a local attachment key");
        assert!(
            kernel
                .host_attachments
                .exact_key_matches(&pid, directory, key)
        );
        assert_eq!(placement.get(&pid), Some(0));

        // Break only the Store/attachment kind join. Terminal preparation must
        // reject without changing the resident, exact attachment, placement,
        // callback count, or +P ownership.
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the Store remains coherent")
            .expect("the host remains resident");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::Taskless));
        lease.finish_parked();
        let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            kernel.reap_failed_hosted_service_start_with_placement(&pid, Some(&placement));
        }));
        assert!(rejected.is_err(), "the mismatched terminal fails closed");
        assert!(kernel.resident_pid(&pid).is_some());
        assert!(
            kernel
                .host_attachments
                .exact_key_matches(&pid, directory, key)
        );
        assert_eq!(placement.get(&pid), Some(0));
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);

        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the rejected Store remains coherent")
            .expect("the rejected host remains resident");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        lease.finish_parked();
        kernel.reap_failed_hosted_service_start_with_placement(&pid, Some(&placement));
        assert!(kernel.resident_pid(&pid).is_none());
        assert_eq!(placement.get(&pid), None);
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);

        // A repeated rollback is a no-op and cannot disturb unrelated routing.
        kernel.reap_failed_hosted_service_start_with_placement(&pid, Some(&placement));
        assert!(placement.is_empty());
    }

    #[test]
    fn typed_resident_exit_selection_errors_settle_the_lease_before_retry() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(1).unwrap(),
            PendingWorkLimits::new(),
        );
        kernel
            .claim_resident_home()
            .expect("the fixture starts on its final thread");
        let (probe, _, exits, drops) = root_admission_probe(false);
        let pid = kernel
            .admit_root_rust_host(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "selector_retry_probe"),
            )
            .expect("root host admission");
        let directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .expect("the resident has one directory generation");
        let key = HostAttachmentKey::validated(kernel.state().identity_domain(), &pid, directory)
            .expect("the admitted host has a local attachment key");

        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the Store remains coherent")
            .expect("the host remains resident");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::Taskless));
        lease.finish_parked();
        assert!(matches!(
            kernel.select_resident_exit(&pid, ExitReason::Normal),
            Err(ResidentTerminalPrepareError::UnexpectedHostAttachment)
        ));
        let mut lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("a typed exit error settles Store recovery")
            .expect("a typed exit error preserves the resident");
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        lease.finish_parked();

        let selected = match kernel
            .select_resident_exit(&pid, ExitReason::Normal)
            .expect("the repaired exact join retries")
        {
            ResidentTerminalStart::Ready(selected) => selected,
            ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {
                panic!("the immediate host selects one terminal")
            }

            ResidentTerminalStart::Prepared(_) => {
                panic!("ordinary host selection cannot already be prepared")
            }
        };
        kernel.finish_selected_resident_terminal(selected);
        // Normal exit retains the original sealed owner-exit purpose on BEAM.
        #[cfg(feature = "beam")]
        for _ in 0..64 {
            if !kernel.contains_resident(&pid) {
                break;
            }
            let due = kernel
                .pending_owner_exit_retry_deadline()
                .expect("the original terminal retains its indexed retry");
            match kernel.drive_due_pending_owner_exit(due) {
                Some(PendingSelectedOwnerExitDrive::Prepared(terminal)) => {
                    kernel.finish_prepared_selected_resident_terminal(terminal);
                }
                Some(PendingSelectedOwnerExitDrive::Reparked) => {}
                _ => panic!("the original owner terminal remains driveable"),
            }
        }

        assert!(kernel.resident_pid(&pid).is_none());
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn supervised_host_stop_rejects_non_host_and_settles_the_exact_lease() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        assert!(matches!(
            kernel.select_supervised_host_task_stopped(
                &pid,
                SupervisedHostTaskRole::TerminalProducer,
                SupervisedHostTaskOutcome::Cancelled,
            ),
            Err(ResidentTerminalPrepareError::HostTerminalNotRustHost)
        ));
        let lease = kernel
            .residents
            .lease_pid(&pid)
            .expect("the typed supervised-host rejection settles Store recovery")
            .expect("the rejected taskless resident remains present");
        lease.finish_parked();
    }

    #[test]
    fn root_host_name_collision_cleans_authority_before_panicking_drop() {
        let mut kernel = ProcessKernel::with_atom_table_and_runtime_limits(
            AtomTable::default(),
            ProcessLimit::new(2).unwrap(),
            PendingWorkLimits::new(),
        );
        kernel
            .claim_resident_home()
            .expect("the fixture starts on its final thread");
        let holder = kernel.spawn_resident(SpawnOpts::default());
        let name = kernel
            .atom_table
            .intern("occupied_drop_root")
            .expect("atom capacity");
        kernel
            .with_resident_ops(|residents| residents.register_name(name.clone(), holder.clone()))
            .expect("first holder registers");
        let (mut probe, tracker, exits, drops) = root_admission_probe(true);
        probe.panic_on_drop = true;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            kernel.admit_root_rust_host(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "drop_panic_probe")
                    .registered(name.clone()),
            )
        }));

        assert!(
            matches!(
                result,
                Ok(Err(RootRustHostAdmissionError::Name {
                    reason: NameRegError::NameAlreadyRegistered,
                    existing: Some(RegName::Pid(existing)),
                })) if existing == holder
            ),
            "the resource boundary contains the user destructor panic"
        );
        assert_eq!(kernel.resident_count(), 1);
        assert_eq!(
            kernel.state().whereis_name(&name),
            Some(RegName::Pid(holder))
        );
        assert!(kernel.host_attachments.is_empty());
        assert!(!kernel.has_pending_work_limited_residents());
        assert!(tracker.is_empty());
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(
            kernel
                .admit_root_rust_host(
                    root_admission_probe(false).0,
                    RootRustHostConfig::new(SpawnOpts::default(), "replacement"),
                )
                .is_ok(),
            "a panicking user drop cannot strand the candidate's +P slot"
        );
    }

    #[test]
    fn root_host_first_visibility_has_exact_native_fields_and_attachment() {
        let mut kernel = claimed_kernel();
        let name = kernel
            .atom_table
            .intern("visible_root")
            .expect("atom capacity");
        let (probe, tracker, _, _) = root_admission_probe(false);
        let pid = kernel
            .admit_root_rust_host(
                probe,
                RootRustHostConfig::new(SpawnOpts::default(), "visible_probe")
                    .trap_exit(true)
                    .registered(name.clone()),
            )
            .expect("root admission succeeds");

        assert!(kernel.host_attachments.contains(&pid));
        assert_eq!(
            kernel.state().whereis_name(&name),
            Some(RegName::Pid(pid.clone()))
        );
        kernel
            .with_resident(&pid, |process| {
                assert!(process.flags.message_queue_data_off_heap);
                assert!(process.flags.trap_exit);
                let (module, function, arity) = process
                    .initial_call
                    .as_ref()
                    .expect("native initial call is stamped privately");
                assert_eq!(module.atom().as_str(), "dreamvm_native");
                assert_eq!(function.atom().as_str(), "visible_probe");
                assert_eq!(*arity, 0);
            })
            .expect("published root process");

        let pending = tracker.track(());
        assert_eq!(
            kernel
                .with_resident(&pid, |process| process.pending_message_len())
                .expect("published root process"),
            1,
            "the exact host tracker is installed before first visibility"
        );
        drop(pending);
        assert_eq!(
            kernel
                .with_resident(&pid, |process| process.pending_message_len())
                .expect("published root process"),
            0
        );
    }

    fn deferred_builder_root_count(process: &dreamvm_process::Process) -> usize {
        process.rare_opt().map_or(0, |rare| {
            rare.deferred_message_builders
                .values()
                .map(|builder| builder.term_root_count())
                .sum()
        })
    }

    #[cfg(feature = "beam")]
    #[test]
    fn taskless_collection_requires_absent_native_owners() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let (state, residents, absence) = kernel.split_resident_gc_owner(&pid).unwrap();
        let mut lease = residents.lease_pid(&pid).unwrap().unwrap();
        let stats = lease
            .with_taskless_gc_scope(|process, mut heap_scope, store| {
                let min_heap_size = process.flags.min_heap_size;
                let plan = RootCountPlan::taskless(process);
                let scope = RootScope::split_taskless(
                    process,
                    TasklessResidentRootAuthorities {
                        state: state.gc_root_authorities(),
                        store,
                    },
                    TasklessNativeOwnerAuthority { absence },
                );
                let inventory = RunningRootInventory::new(scope, plan);
                let mut retained_zero_roots = None;
                let commit = heap_scope
                    .collect_with_region_root_inventory_and_max_heap_semantics(
                        state.term_domain_lease(),
                        dreamvm_term::RegionSetCollectionKind::Minor,
                        min_heap_size,
                        0,
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero_roots, refresh) =
                                inventory.into_process_region_collection_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                roots, refresh, None,
                            ))
                        },
                    )
                    .unwrap();
                drop(retained_zero_roots);
                assert!(!commit.retirement_incident);
                commit.stats
            })
            .unwrap();
        lease.finish_parked();
        assert_eq!(stats.total_dropped(), 0);
    }

    #[cfg(feature = "beam")]
    #[test]
    fn message_trace_banks_resume_independent_comparisons_after_collection() {
        use dreamvm_error::{YieldingRootId, YieldingSemanticPurpose};
        use dreamvm_process::selected_message_trace_roots::{
            SelectedMessageTraceKind, SelectedMessageTraceRoots,
        };
        use dreamvm_term::PreparedMapUpdateCandidateSemanticProgress as Progress;

        fn advance(
            bank: &mut SelectedMessageTraceRoots,
            scope: &mut dreamvm_gc::ProcessTermScope<'_>,
            lease: &SchedulerTermLease,
        ) -> bool {
            let left =
                YieldingRootId::from_resident_parts(bank.generation, 0, core::num::NonZeroU64::MIN);
            let right =
                YieldingRootId::from_resident_parts(bank.generation, 1, core::num::NonZeroU64::MIN);
            let terms = dreamvm_process::ProcessTermContext::new(scope);
            let step = terms
                .with_yielding_semantic_pair_loan(|loan| {
                    bank.semantic_pair.advance_resident_comparison(
                        bank.yielding.as_mut().unwrap(),
                        loan,
                        lease,
                        left,
                        right,
                        YieldingSemanticPurpose::ExactEquality,
                        1,
                        |_| true,
                    )
                })
                .unwrap();
            match step.progress {
                Progress::Pending { .. } => false,
                Progress::NeedPairCapacity { .. } => {
                    bank.semantic_pair
                        .semantics
                        .try_reserve_pending_pair_capacity()
                        .unwrap();
                    false
                }
                Progress::NeedBindingCapacity { .. } => {
                    bank.semantic_pair
                        .semantics
                        .try_reserve_pending_binding_capacity()
                        .unwrap();
                    false
                }
                Progress::NeedResidentIdentityCapacity { .. } => {
                    bank.semantic_pair
                        .semantics
                        .try_reserve_pending_resident_identity_capacity()
                        .unwrap();
                    false
                }
                Progress::NeedHybridScheduleCapacity { .. } => {
                    bank.semantic_pair
                        .semantics
                        .try_reserve_pending_hybrid_schedule_capacity()
                        .unwrap();
                    false
                }
                Progress::Ready { equal, .. } => {
                    assert!(equal);
                    true
                }
                other => panic!("the tuple comparison retains its original pair: {other:?}"),
            }
        }

        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let table = dreamvm_bif_erlang::BifTable::new();
        let (state, residents, absence) = kernel.split_resident_gc_owner(&pid).unwrap();
        let mut resident = residents.lease_pid(&pid).unwrap().unwrap();
        let (send, receive, continuations) = resident
            .with_taskless_gc_scope(|process, mut heap_scope, store| {
                let nil = heap_scope.nil();
                let send = process
                    .prepare_selected_message_trace_roots(SelectedMessageTraceKind::Send, 2, nil)
                    .unwrap();
                let receive = process
                    .prepare_selected_message_trace_roots(SelectedMessageTraceKind::Receive, 2, nil)
                    .unwrap();
                let graph = PreparedTermBuildPlan::build(0, |builder, _| {
                    let mut values = Vec::new();
                    for _ in 0..4 {
                        let one = builder.small(1)?;
                        let two = builder.small(2)?;
                        let leaf = builder.tuple(&[one, two])?;
                        let eight = builder.small(8)?;
                        let child = builder.tuple(&[leaf, eight])?;
                        let seven = builder.small(7)?;
                        // Shared substructure is cheap to build and to compare
                        // with memoization, but visits 2^13 pairs without it:
                        // far past the inline bound, so the BIF yields.
                        let mut shared = builder.tuple(&[child, seven])?;
                        for _ in 0..13 {
                            shared = builder.tuple(&[shared, shared])?;
                        }
                        values.push(shared);
                    }
                    let all = builder.tuple(&values)?;
                    builder.select_result(all)
                })
                .unwrap();
                let plan = RootCountPlan::taskless(process);
                let scope = RootScope::split_taskless(
                    process,
                    TasklessResidentRootAuthorities {
                        state: state.gc_root_authorities(),
                        store,
                    },
                    TasklessNativeOwnerAuthority {
                        absence: absence.reborrow(),
                    },
                );
                let inventory = RunningRootInventory::new(scope, plan);
                let mut retained = None;
                let commit = heap_scope
                    .prepare_term_build(
                        state.term_domain_lease(),
                        graph,
                        dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                            0,
                            Box::new([]),
                        )
                        .unwrap(),
                        |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> {
                            unreachable!()
                        },
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero) = inventory.into_process_region_install_parts();
                            retained = Some(zero);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                        },
                    )
                    .unwrap()
                    .build()
                    .unwrap();
                drop(retained);
                let (built, _, _, incident) = commit.into_parts();
                assert!(!incident);
                built.publish_into(
                    &mut process
                        .selected_message_trace_roots_mut(&send)
                        .unwrap()
                        .result,
                );
                let container = process
                    .selected_message_trace_roots_mut(&send)
                    .unwrap()
                    .result;
                for (offset, request) in [(0, &send), (2, &receive)] {
                    let bank = process.selected_message_trace_roots_mut(request).unwrap();
                    for index in 0..2 {
                        assert!(
                            heap_scope
                                .project_tuple_element_into(
                                    container,
                                    offset + index,
                                    &mut bank.arguments[index]
                                )
                                .unwrap()
                        );
                    }
                }
                process
                    .selected_message_trace_roots_mut(&send)
                    .unwrap()
                    .result = nil;
                let mut continuations = Vec::new();
                for request in [&send, &receive] {
                    let bank = process.selected_message_trace_roots_mut(request).unwrap();
                    let mut invoked = false;
                    let mut calls = 100;
                    let invocation =
                        dreamvm_interp::invoke_selected_trace_primitive::<crate::LatencyPolicy>(
                            dreamvm_ets::SelectedTraceCallOpcode::ExactEqual,
                            &bank.arguments,
                            &mut invoked,
                            &mut calls,
                            &mut heap_scope,
                            &table,
                        )
                        .unwrap()
                        .unwrap();
                    let dreamvm_interp::ResidentStatelessBifInvocation::Yielding(start) =
                        invocation
                    else {
                        panic!("canonical equality selects its yielding continuation");
                    };
                    assert!(invoked);
                    continuations.push(bank.prepare_yielding(&mut Some(start), nil).unwrap());
                    let mut live = false;
                    for _ in 0..4096 {
                        assert!(!advance(bank, &mut heap_scope, state.term_domain_lease()));
                        if bank.semantic_pair.semantic_roots.len() >= 2 {
                            live = true;
                            break;
                        }
                    }
                    assert!(
                        live,
                        "each original bank parks with actual descendant roots"
                    );
                }
                (send, receive, continuations)
            })
            .unwrap();

        resident
            .with_taskless_gc_scope(|process, mut heap_scope, store| {
                let before = [&send, &receive].map(|request| {
                    let bank = process.selected_message_trace_roots_mut(request).unwrap();
                    let source = YieldingRootId::from_resident_parts(
                        bank.generation,
                        0,
                        core::num::NonZeroU64::MIN,
                    );
                    dreamvm_term::execution_word_proof()
                        .execution_bits(bank.yielding.as_ref().unwrap().word(source).unwrap())
                });
                let min_heap_size = process.flags.min_heap_size;
                let plan = RootCountPlan::taskless(process);
                let scope = RootScope::split_taskless(
                    process,
                    TasklessResidentRootAuthorities {
                        state: state.gc_root_authorities(),
                        store,
                    },
                    TasklessNativeOwnerAuthority {
                        absence: absence.reborrow(),
                    },
                );
                let inventory = RunningRootInventory::new(scope, plan);
                let mut retained = None;
                let commit = heap_scope
                    .collect_with_region_root_inventory_and_max_heap_semantics(
                        state.term_domain_lease(),
                        dreamvm_term::RegionSetCollectionKind::Full,
                        min_heap_size,
                        0,
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero, refresh) =
                                inventory.into_process_region_collection_parts();
                            retained = Some(zero);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                roots, refresh, None,
                            ))
                        },
                    )
                    .unwrap();
                drop(retained);
                assert!(!commit.retirement_incident);
                for (request, before) in [&send, &receive].into_iter().zip(before) {
                    let bank = process.selected_message_trace_roots_mut(request).unwrap();
                    let source = YieldingRootId::from_resident_parts(
                        bank.generation,
                        0,
                        core::num::NonZeroU64::MIN,
                    );
                    let after = dreamvm_term::execution_word_proof()
                        .execution_bits(bank.yielding.as_ref().unwrap().word(source).unwrap());
                    assert_ne!(
                        before, after,
                        "full collection relocates each live pair source"
                    );
                    let mut finished = false;
                    for _ in 0..4096 {
                        if advance(bank, &mut heap_scope, state.term_domain_lease()) {
                            finished = true;
                            break;
                        }
                    }
                    assert!(
                        finished,
                        "the same bank comparison resumes after full collection"
                    );
                }
                drop(process.finish_selected_message_trace_roots(&send).unwrap());
                assert!(process.selected_message_trace_roots_mut(&send).is_err());
                assert!(process.selected_message_trace_roots_mut(&receive).is_ok());
                drop(
                    process
                        .finish_selected_message_trace_roots(&receive)
                        .unwrap(),
                );
            })
            .unwrap();
        drop(continuations);
        resident.finish_parked();
    }

    #[cfg(feature = "beam")]
    #[test]
    fn taskless_collection_refuses_native_owner_fiber() {
        let mut kernel = claimed_kernel();
        let future = FiberFuture::from_body(
            FiberBuild {
                label: "taskless-gc-owner".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            |_fiber| test_fiber_normal_completion!(),
        )
        .expect("fiber stack allocation");
        let pid = kernel.spawn_fiber(future, SpawnOpts::default());

        assert!(matches!(
            kernel.split_resident_gc_owner(&pid),
            Err(TasklessGcBlock::NativeFiber)
        ));
    }

    #[cfg(feature = "beam")]
    #[test]
    fn taskless_collection_refuses_native_owner_rust_host() {
        struct OpaqueHost;

        impl dreamvm_rust_process::RustProcess for OpaqueHost {
            fn handle_message_owned(
                &mut self,
                _msg: dreamvm_term::OwnedTerm,
            ) -> Vec<dreamvm_term::OwnedTerm> {
                Vec::new()
            }
        }

        let mut kernel = claimed_kernel();
        let pid = kernel
            .admit_root_rust_host(
                OpaqueHost,
                RootRustHostConfig::new(SpawnOpts::default(), "gc_owner_test"),
            )
            .expect("test process capacity");

        assert!(matches!(
            kernel.split_resident_gc_owner(&pid),
            Err(TasklessGcBlock::RustHost)
        ));
    }

    #[cfg(feature = "beam")]
    #[test]
    fn native_host_service_retains_accepted_cold_introspection() {
        struct Host;
        impl dreamvm_rust_process::RustProcess for Host {
            fn handle_message_owned(&mut self, _: OwnedTerm) -> Vec<OwnedTerm> {
                Vec::new()
            }
        }
        let mut kernel = claimed_kernel();
        let pid = kernel
            .admit_root_rust_host(
                Host,
                RootRustHostConfig::new(SpawnOpts::default(), "signal-cohort"),
            )
            .unwrap();
        let initial = kernel.pending_resident_service_due(u64::MAX).unwrap();
        assert_eq!(initial.pid(), &pid);
        kernel.complete_pending_resident_service(&initial).unwrap();
        assert!(!kernel.resident_has_pending_service(&pid));

        // Actual host introspection remains selected after its arrival has
        // moved into the accepted cold request, with no Inbox signal left.
        let requester = kernel.spawn_resident(SpawnOpts::default());
        let (ack, _wait) = dreamvm_resources::ResidentIntrospectReplyAck::channel();
        let reply = kernel
            .state
            .prepare_resident_delivery_route(&requester)
            .unwrap()
            .unwrap()
            .prepare_introspect_reply(ack)
            .unwrap();
        let request = kernel
            .state
            .prepare_resident_delivery_route(&pid)
            .unwrap()
            .unwrap()
            .prepare_introspect_request(
                dreamvm_resources::IntrospectItems::CurrentFunction,
                reply,
                false,
            )
            .unwrap();
        assert!(
            kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, request)
                })
                .unwrap()
        );
        assert!(matches!(
            kernel.drain_selected_resident_staging(&pid, None),
            ResidentStagedDrainOutcome::SignalBoundary { .. }
        ));
        // The staging boundary installs the boxed signal. Its selected
        // system-service pass admits that signal into the cold request.
        assert!(kernel.drain_native_process_signals_with_service(&pid, true, None, None, None));
        assert!(
            !kernel
                .with_resident(&pid, dreamvm_process::Process::has_pending_signals)
                .unwrap()
        );
        assert!(kernel.resident_has_pending_service(&pid));
        assert!(matches!(
            kernel.complete_rust_host_selected_introspect(&pid, None),
            Ok(true)
        ));
        let service = kernel.pending_resident_service_due(u64::MAX).unwrap();
        assert_eq!(service.pid(), &pid);
        kernel.complete_pending_resident_service(&service).unwrap();
        assert!(!kernel.resident_has_pending_service(&pid));
    }

    #[test]
    fn native_kernel_drives_rust_host_through_resident_operations() {
        struct RecordingHost(Arc<AtomicUsize>);

        impl dreamvm_rust_process::RustProcess for RecordingHost {
            fn handle_message_owned(
                &mut self,
                _msg: dreamvm_term::OwnedTerm,
            ) -> Vec<dreamvm_term::OwnedTerm> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Vec::new()
            }
        }

        let mut kernel = claimed_kernel();
        let seen = Arc::new(AtomicUsize::new(0));
        let pid = kernel
            .admit_root_rust_host(
                RecordingHost(Arc::clone(&seen)),
                RootRustHostConfig::new(SpawnOpts::default(), "resident-ops-drive-test"),
            )
            .expect("test process capacity");
        let route = kernel
            .state()
            .prepare_resident_delivery_route(&pid)
            .unwrap()
            .unwrap();
        let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
            OwnedTerm::portable_small(1).unwrap(),
        )
        .into_local_message(
            false,
            dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
        );
        let delivery = route
            .prepare_user_message_recover(message)
            .unwrap_or_else(|_| panic!("the admitted host retains its exact route"));
        assert!(
            kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })
                .unwrap()
        );
        #[cfg(feature = "beam")]
        assert!(matches!(
            kernel.drain_selected_resident_staging(&pid, None),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        #[cfg(not(feature = "beam"))]
        assert!(matches!(
            kernel.drain_native_selected_resident_staging(&pid, ResidentStagedDrainIntent::Service),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        for _ in 0..4 {
            let _ = kernel.drive_hosts();
            if seen.load(Ordering::SeqCst) == 1 {
                break;
            }
        }
        assert_eq!(seen.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn native_host_collection_applies_max_heap_policy_to_drained_owner() {
        struct RecordingHost(Arc<AtomicUsize>);

        impl dreamvm_rust_process::RustProcess for RecordingHost {
            fn handle_message_owned(
                &mut self,
                _msg: dreamvm_term::OwnedTerm,
            ) -> Vec<dreamvm_term::OwnedTerm> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Vec::new()
            }
        }

        for kill in [false, true] {
            let mut kernel = claimed_kernel();
            let seen = Arc::new(AtomicUsize::new(0));
            let pid = kernel
                .admit_root_rust_host(
                    RecordingHost(Arc::clone(&seen)),
                    RootRustHostConfig::new(SpawnOpts::default(), "resident-ops-drive-test"),
                )
                .expect("test process capacity");
            let route = kernel
                .state()
                .prepare_resident_delivery_route(&pid)
                .unwrap()
                .unwrap();
            let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
                OwnedTerm::portable_small(1).unwrap(),
            )
            .into_local_message(
                false,
                dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
            );
            let delivery = route
                .prepare_user_message_recover(message)
                .unwrap_or_else(|_| panic!("the admitted host retains its exact route"));
            assert!(
                kernel
                    .with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                    })
                    .unwrap()
            );
            #[cfg(feature = "beam")]
            assert!(matches!(
                kernel.drain_selected_resident_staging(&pid, None),
                ResidentStagedDrainOutcome::Drained { .. }
            ));
            #[cfg(not(feature = "beam"))]
            assert!(matches!(
                kernel.drain_native_selected_resident_staging(
                    &pid,
                    ResidentStagedDrainIntent::Service
                ),
                ResidentStagedDrainOutcome::Drained { .. }
            ));
            for _ in 0..4 {
                let _ = kernel.drive_hosts();
                if seen.load(Ordering::SeqCst) == 1 {
                    break;
                }
            }
            assert_eq!(seen.load(Ordering::SeqCst), 1);
            // Exercise the collector policy after actual callback consumption.
            // A tiny limit during message detachment would test admission instead.
            {
                let mut lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
                let process = lease.process_mut();
                process.flags.max_heap_size = Some(1);
                process.flags.max_heap_size_kill = kill;
                process.flags.max_heap_size_error_logger = false;
                process.request_gc(dreamvm_process::GcRequest::Major);
                lease.restore_origin().unwrap();
            }
            kernel.collect_drained_rust_host_heaps();
            assert_eq!(
                seen.load(Ordering::SeqCst),
                1,
                "collection and terminal settlement must not replay the callback"
            );
            if kill {
                for _ in 0..4 {
                    let Some(due) = kernel.pending_owner_exit_retry_deadline() else {
                        break;
                    };
                    #[cfg(feature = "beam")]
                    let exit = kernel.drive_due_pending_owner_exit(due);
                    #[cfg(not(feature = "beam"))]
                    let exit = kernel.drive_due_native_owner_exit(due);
                    match exit {
                        Some(PendingSelectedOwnerExitDrive::Prepared(prepared))
                        | Some(PendingSelectedOwnerExitDrive::Contained(prepared)) => {
                            kernel.finish_prepared_selected_resident_terminal(prepared);
                        }
                        Some(PendingSelectedOwnerExitDrive::Reparked) => {
                            let _ = kernel.drive_hosts();
                        }
                        Some(PendingSelectedOwnerExitDrive::Deferred) | None => {}
                    }
                }
                assert_eq!(seen.load(Ordering::SeqCst), 1);
            }
            let observation = kernel.residents.process_heap_observation(&pid).unwrap();
            if kill {
                assert!(
                    observation.is_none(),
                    "max heap kill closes the actual host owner"
                );
                assert!(kernel.host_attachments.active_identity(&pid).is_none());
            } else {
                assert_eq!(
                    observation.unwrap().live_words,
                    0,
                    "a nonkilling limit still completes canonical collection"
                );
                let lease = kernel.residents.lease_pid(&pid).unwrap().unwrap();
                assert!(lease.process().flags.gc_request.is_none());
                lease.restore_origin().unwrap();
            }
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn rust_host_source_detach_charges_retry_and_ready_to_process_and_vm() {
        struct OpaqueHost;
        impl dreamvm_rust_process::RustProcess for OpaqueHost {
            fn handle_message_owned(&mut self, _: OwnedTerm) -> Vec<OwnedTerm> {
                Vec::new()
            }
        }

        let spawn_defaults = Arc::new(SpawnDefaultsStore::new());
        let atom_table = Arc::new(AtomTable::default());
        let state = ProcessState::new_with_runtime_limits(
            Arc::clone(&atom_table),
            Arc::clone(&spawn_defaults),
            Arc::new(PendingWorkDefaultsStore::with_limits(
                PendingWorkLimits::new(),
            )),
            ProcessLimit::default(),
        );
        let mut kernel = ProcessKernel::from_state(atom_table, state, 0);
        kernel
            .claim_resident_home()
            .expect("the test owns its final Home");
        let vm = Arc::new(
            dreamvm_bif_erlang::VmRegistries::with_spawn_defaults_environment_and_identity(
                spawn_defaults,
                Arc::new(dreamvm_resources::env_store::EnvStore::from_host()),
                kernel.state.identity_domain().clone(),
            )
            .expect("qualified original test VM clock"),
        );
        kernel.set_vm_registries(Arc::clone(&vm));
        let pid = kernel
            .admit_root_rust_host(
                OpaqueHost,
                RootRustHostConfig::new(SpawnOpts::default(), "detach-accounting"),
            )
            .expect("test host admission");
        let (directory, key) = kernel.host_attachments.active_identity(&pid).unwrap();
        let preflight = match kernel.prepare_rust_host_selected_send_preflight_for(
            &pid,
            crate::task::PendingResidentSendTarget::Pid(pid.clone()),
            crate::host_attachment::RustHostEffectPurpose::Live,
        ) {
            RustHostResidentSendPreflightOutcome::Ready(preflight) => preflight,
            _ => panic!("the live host accepts its own stable route"),
        };
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            // Canonical staging admits the full conservative comparison work:
            // 32 scalar keys, five merge levels, then adjacent duplicate checks.
            let comparisons = 32 * 5 + 31;
            let semantic_work = comparisons * 32 * 32 + 32 + 32 * 6;
            let pairs = (0..32)
                .map(|key| Ok((builder.small(key)?, builder.small(key + 100)?)))
                .collect::<Result<Vec<_>, RegionSetTermBuildRejection>>()?;
            let map = builder.canonical_map(
                &pairs,
                dreamvm_term::CanonicalMapBuildBudget::new(32, comparisons, semantic_work, 65536),
            )?;
            let key = builder.small(32)?;
            let value = builder.small(999)?;
            let operands = builder.tuple(&[map, key, value])?;
            builder.select_result(operands)
        })
        .unwrap();
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "apply_intercept_dispatch_test",
        ))
        .unwrap();
        let module =
            Arc::new(dreamvm_ir::lower(&repr, &dreamvm_bif_erlang::BifTable::new()).unwrap());
        let mut server = dreamvm_code_server::CodeServer::new(
            kernel.state.identity_domain().clone(),
            Arc::clone(&kernel.atom_table),
        );
        let info = module.loaded_info();
        let mut claim = server
            .reserve_module_activation(module, info, None)
            .unwrap();
        claim
            .prepare_activation(kernel.state.term_domain_lease())
            .unwrap();
        let activated = server
            .complete_activated_direct(claim.into_prepared().unwrap())
            .unwrap();
        let capability = activated.lexical_semantic_capability();
        // Already-owned payloads do not require resident graph traversal.
        // The real resident sequential-trace label supplies the detach work.
        let atoms = Arc::clone(&kernel.atom_table);
        let (state, residents, native_owner) = kernel
            .split_rust_host_gc_owner(
                &pid,
                directory,
                crate::host_attachment::RustHostEffectPurpose::Live,
            )
            .unwrap();
        let mut lease = residents.lease_pid(&pid).unwrap().unwrap();
        lease
            .with_rust_host_gc_scope(key, |process, mut heap_scope, mut store| {
                let mut metadata = process.prepare_selected_seq_trace_default().unwrap();
                metadata.selected_replace_flag(dreamvm_process::SeqTraceFlag::Send, true);
                let root_plan = RootCountPlan::rust_host(process);
                let root_map = root_plan.terminal_term_build_root_map().unwrap();
                let authorities = RustHostResidentRootAuthorities {
                    state: state.gc_root_authorities(),
                    store: store.reborrow(),
                };
                let scope =
                    RootScope::split_rust_host(process, authorities, native_owner.reborrow());
                let inventory = RustHostRootInventory::new(scope, root_plan);
                let mut zero_roots = None;
                let prepared = heap_scope
                    .prepare_term_build(
                        state.term_domain_lease(),
                        plan,
                        root_map,
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                        |admission| {
                            let (roots, retained) = inventory
                                .admit(admission)?
                                .into_process_region_install_parts();
                            zero_roots = Some(retained);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                        },
                    )
                    .unwrap();
                let (operands, _, _, incident) = prepared.build().unwrap().into_parts();
                assert!(!incident);
                drop(zero_roots);
                let mut words = [heap_scope.nil(); 3];
                heap_scope.unpack_built_tuple_into(operands, &mut words).unwrap();

                // Hash the actual keys through the same lexical semantic engine
                // used by the point producer, then promote the 32-pair map.
                let mut hashes = Vec::new();
                for key in 0..=32 {
                    let key_word = heap_scope.small(key).unwrap();
                    let mut workspace = dreamvm_term::PreparedLexicalSemanticWorkspace::new();
                    let mut completed = None;
                    for _ in 0..64 {
                        match heap_scope.start_or_resume_lexical_semantic_hash(
                            &mut workspace,
                            &capability,
                            dreamvm_term::PreparedLexicalSemanticOperandRef::Resident(
                                key_word,
                            ),
                            64,
                        ).unwrap() {
                            dreamvm_term::PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
                            dreamvm_term::PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                                workspace.try_reserve_pending_hash_capacity().unwrap();
                            }
                            dreamvm_term::PreparedLexicalSemanticWorkspaceProgress::Ready {
                                result: dreamvm_term::PreparedLexicalSemanticResult::Hash(hash), ..
                            } => {
                                completed = Some(hash);
                                break;
                            }
                            _ => panic!("an integer key completes an exact semantic hash"),
                        }
                    }
                    hashes.push(completed.expect("a scalar key finishes within its bounded work"));
                }
                let incoming_hash = hashes.pop().unwrap();
                let promotion = dreamvm_term::PreparedMapUpdateFlatPromotion::new(
                    hashes, (0..33).collect(), 32,
                ).unwrap();
                let key = words[1];
                let value = words[2];
                let attempt = heap_scope.try_install_nonmoving_map_update_point(
                    state.term_domain_lease(),
                    1,
                    &mut words[0],
                    key,
                    value,
                    incoming_hash,
                    dreamvm_term::PreparedMapUpdatePointRoute::FlatPromote {
                        insertion: 32, pair_count: 32,
                    },
                    Some(promotion),
                ).unwrap();
                let commit = match attempt {
                    dreamvm_gc::ProcessRegionMapUpdatePointAttempt::Committed(commit) => commit,
                    dreamvm_gc::ProcessRegionMapUpdatePointAttempt::NeedsInventory(pending) => {
                        let root_plan = RootCountPlan::rust_host(process);
                        let authorities = RustHostResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store: store.reborrow(),
                        };
                        let scope = RootScope::split_rust_host(
                            process, authorities, native_owner.reborrow(),
                        );
                        let inventory = RustHostRootInventory::new(scope, root_plan);
                        let (retained, commit) = heap_scope.install_prepared_map_update_point(
                            state.term_domain_lease(), pending, |admission| {
                        for word in words {
                            admission.admit(word).unwrap();
                        }
                        let (mut roots, retained) = inventory.admit(admission).unwrap()
                            .into_process_region_install_parts();
                        let first = roots.len();
                        roots.extend(words.iter_mut());
                        Ok::<_, core::convert::Infallible>((roots, retained, first, first + 1, first + 2))
                            },
                        ).unwrap();
                        drop(retained);
                        commit
                    }
                };
                assert!(commit.changed);
                assert!(!commit.retirement_incident);

                // Publish the promoted value through the ordinary selected
                // result builder before attaching its real process token.
                let root_plan = RootCountPlan::rust_host(process);
                let first = root_plan.capacity();
                let root_map = dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                    first + 3, Box::new([first]),
                ).unwrap();
                let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
                    let root = roots.first().ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let map = builder.existing(root)?;
                    builder.select_result(map)
                }).unwrap();
                let authorities = RustHostResidentRootAuthorities {
                    state: state.gc_root_authorities(), store: store.reborrow(),
                };
                let scope = RootScope::split_rust_host(process, authorities, native_owner.reborrow());
                let inventory = RustHostRootInventory::new(scope, root_plan);
                let mut zero_roots = None;
                let prepared = heap_scope.prepare_term_build(
                    state.term_domain_lease(), plan, root_map,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    |admission| {
                        for word in words {
                            admission.admit(word).unwrap();
                        }
                        let (mut roots, retained) = inventory.admit(admission).unwrap()
                            .into_process_region_install_parts();
                        assert_eq!(roots.len(), first);
                        roots.extend(words.iter_mut());
                        zero_roots = Some(retained);
                        Ok::<_, core::convert::Infallible>(roots)
                    },
                ).unwrap();
                let (label, _, _, incident) = prepared.build().unwrap().into_parts();
                assert!(!incident);
                drop(zero_roots);
                process.commit_selected_seq_trace_token(label, metadata, heap_scope.nil(), false);
            })
            .unwrap();
        lease.finish_parked();
        let source = OwnedTerm::portable_small(73).unwrap();
        let mut pending = crate::host_attachment::PendingSelectedRustHostSend::from_state_for(
            crate::host_attachment::RustHostEffectPurpose::Live,
            crate::host_attachment::PendingSelectedRustHostSendState::Owned {
                preflight,
                source,
                retirement_incident: false,
            },
        );
        let mut charged_retry = false;
        // Each Hybrid map entry advances through bounded detach phases.
        for _ in 0..4096 {
            let before = kernel.with_resident(&pid, |p| p.reductions).unwrap();
            let vm_before = vm.runtime_metrics.reductions_total();
            let outcome =
                kernel.prepare_rust_host_selected_send_source(&pid, directory, key, pending);
            let charged = kernel.with_resident(&pid, |p| p.reductions).unwrap() - before;
            assert_eq!(vm.runtime_metrics.reductions_total() - vm_before, charged);
            match outcome {
                RustHostSendSourceSettlement::Retry(restored)
                | RustHostSendSourceSettlement::PhaseAdvanced(restored) => {
                    charged_retry |= charged > 0;
                    pending = restored;
                }
                RustHostSendSourceSettlement::Ready(prepared) => {
                    assert!(
                        charged_retry,
                        "the resident trace label requires charged detach retries"
                    );
                    drop(prepared);
                    return;
                }
                _ => panic!("the admitted same-VM source remains recoverable"),
            }
        }
        panic!("the bounded source detach did not finish");
    }

    #[cfg(not(feature = "beam"))]
    #[derive(Encode)]
    #[term(tuple)]
    struct MultiPing(u32);

    #[cfg(not(feature = "beam"))]
    #[derive(Decode, Encode)]
    #[term(tuple)]
    struct MultiPong(u32);

    #[cfg(not(feature = "beam"))]
    impl Request for MultiPing {
        type Reply = MultiPong;
    }

    #[test]
    fn existing_eval_handles_observe_complete_live_identity_assignment() {
        let kernel = claimed_kernel();
        let before = kernel.eval_handle();
        let assigned = erly_symbols::NodeName::parse("embedded@host").unwrap();
        let creation = 17;

        assert!(kernel.reply_scope().belongs_to(before.vm_identity_domain()));
        let incarnation = kernel
            .state()
            .identity_domain()
            .begin_distribution_incarnation()
            .unwrap();
        let mut reservation =
            dreamvm_term::NodeIdentityReservation::exact(assigned.clone(), creation).unwrap();
        kernel
            .state()
            .identity_domain()
            .activate_distribution(&incarnation, &mut reservation)
            .unwrap();
        let after = kernel.eval_handle();

        assert!(
            before
                .vm_identity_domain()
                .same_vm(after.vm_identity_domain())
        );
        assert_eq!(before.live_node(), assigned);
        assert_eq!(after.live_node(), assigned);
        assert_eq!(
            after.vm_identity_domain().wire_identity().creation(),
            creation
        );
        assert_eq!(
            before.vm_identity_domain().wire_identity(),
            after.vm_identity_domain().wire_identity(),
            "a handle created before activation observes the same complete snapshot"
        );
        assert_eq!(before.node().as_str(), assigned.as_str());
        assert_eq!(
            before
                .mint_alias()
                .expect("mint live eval alias")
                .node_atom()
                .as_str(),
            assigned.as_str()
        );
    }

    /// EEP-76 priority delivery in the task-less drain: a `[priority]` link's
    /// trapped `{'EXIT', ...}` and a `[priority]` monitor's `{'DOWN', ...}` go
    /// into the priority prefix, ahead of ordinary mailbox traffic.
    ///
    /// A Rust host or fiber runs no bytecode, so nothing drives its signal
    /// queue except this drain. It read neither priority source: not the
    /// receiver's own `priority_links` (which it also never removed alongside
    /// the link, leaving the set a superset of `links`), and not the
    /// alias-exit flag on the signal, which it discarded with `..`. Both
    /// messages therefore landed at the mailbox tail, behind whatever ordinary
    /// traffic was already queued. OTP reads both in
    /// `erts_proc_sig_handle_exit` and delivers to the priority prefix; the
    /// interpreter's own drain has done the same all along.
    #[test]
    fn taskless_drain_delivers_priority_exit_and_down_to_the_prefix() {
        let mut kernel = claimed_kernel();
        let host = kernel.spawn_resident(SpawnOpts::default());
        let peer = kernel.spawn_resident(SpawnOpts::default());
        kernel
            .with_resident_mut(&host, |host| host.flags.trap_exit = true)
            .expect("host");

        // An ordinary message is already queued, so a tail enqueue is visibly
        // wrong: the priority entries must land in front of it.
        let route = kernel
            .state()
            .prepare_resident_delivery_route(&host)
            .unwrap()
            .unwrap();
        let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(
            OwnedTerm::portable_small(1).unwrap(),
        )
        .into_local_message(
            false,
            dreamvm_resources::SelectedMessageFrom::Process(peer.clone()),
        );
        let delivery = route
            .prepare_user_message_recover(message)
            .unwrap_or_else(|_| panic!("the ordinary message enters its exact route"));
        assert!(
            kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })
                .unwrap()
        );
        #[cfg(feature = "beam")]
        assert!(matches!(
            kernel.drain_selected_resident_staging(&host, None),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        #[cfg(not(feature = "beam"))]
        assert!(matches!(
            kernel
                .drain_native_selected_resident_staging(&host, ResidentStagedDrainIntent::Service),
            ResidentStagedDrainOutcome::Drained { .. }
        ));

        // A `[priority]` link and a `[priority]` monitor, both marked on the
        // receiver's own half exactly as `link/2` and `monitor/3` do.
        assert!(kernel.with_resident_ops(|residents| residents.link(&host, &peer)));
        kernel.with_resident_ops(|residents| residents.mark_link_priority(&host, &peer));
        let mref = kernel.services.mint_ref();
        kernel
            .with_resident_ops(|residents| residents.monitor(&host, &peer, mref.clone()))
            .expect("monitor the peer");
        kernel.with_resident_ops(|residents| residents.mark_monitor_priority(&host, &mref));

        let peer_snapshot = kernel
            .with_resident(&peer, |peer| peer.pid.clone())
            .expect("peer");
        let exit = dreamvm_process::ResidentSignalPublicationRecipe::selected_local_exit(
            peer_snapshot.clone(),
            dreamvm_process::SelectedInboundDistExitReasonKind::Abnormal,
            vec![OwnedTerm::portable_small(7).unwrap()],
            None,
            true,
        )
        .unwrap();
        let down = dreamvm_process::ResidentSignalPublicationRecipe::down(
            mref.clone(),
            dreamvm_process::MonitorObject::Pid(peer_snapshot),
            dreamvm_term::OwnedTermCohort::new(vec![OwnedTerm::portable_small(8).unwrap()])
                .unwrap(),
        )
        .unwrap();
        for recipe in [exit, down] {
            let route = kernel
                .state()
                .prepare_resident_delivery_route(&host)
                .unwrap()
                .unwrap();
            let delivery = route
                .prepare_signal_recipe(recipe)
                .unwrap_or_else(|_| panic!("the priority signal enters its exact route"));
            assert!(
                kernel
                    .with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                    })
                    .unwrap()
            );
        }
        #[cfg(feature = "beam")]
        assert!(matches!(
            kernel.drain_selected_resident_staging(&host, None),
            ResidentStagedDrainOutcome::SignalBoundary {
                retirement_incident: false
            }
        ));
        #[cfg(not(feature = "beam"))]
        assert!(matches!(
            kernel
                .drain_native_selected_resident_staging(&host, ResidentStagedDrainIntent::Service),
            ResidentStagedDrainOutcome::Drained { .. }
        ));

        assert!(kernel.drain_native_process_signals(&host));
        for _ in 0..64 {
            #[cfg(feature = "beam")]
            if kernel.resident_has_staged_ingress(&host) {
                assert!(matches!(
                    kernel.drain_selected_resident_staging(&host, None),
                    ResidentStagedDrainOutcome::SignalBoundary {
                        retirement_incident: false
                    } | ResidentStagedDrainOutcome::Drained {
                        retirement_incident: false
                    }
                ));
            }
            if kernel
                .with_resident(&host, |process| {
                    process.inbox.signal_len() == 0
                        && process.resident_signal_fold_request().is_none()
                })
                .unwrap()
                && !kernel.resident_has_staged_ingress(&host)
            {
                break;
            }
            kernel.drain_native_process_signals(&host);
        }
        #[cfg(feature = "beam")]
        assert!(matches!(
            kernel.drain_selected_resident_staging(&host, None),
            ResidentStagedDrainOutcome::Drained {
                retirement_incident: false,
            }
        ));
        assert!(!kernel.resident_has_staged_ingress(&host));
        assert!(
            kernel
                .with_resident(&host, |process| {
                    process.inbox.signal_len() == 0
                        && process.resident_signal_fold_request().is_none()
                })
                .unwrap(),
            "both original priority signal folds settle"
        );

        let take_message = |kernel: &mut ProcessKernel| {
            // A native take retains its original candidate across bounded
            // detach admission. Each retry restores the same resident lease.
            for attempt in 0..64 {
                let key = LocalPidKey::validated(kernel.state.identity_domain(), &host).unwrap();
                let state = &mut kernel.state;
                let mut lease = kernel.residents.lease_pid(&host).unwrap().unwrap();
                let taken = lease.with_exact_resident(|resident, mut heap_scope| {
                    let terms = dreamvm_process::ProcessTermContext::new(&mut heap_scope);
                    let mut context = ResidentCallbackContext {
                        state,
                        residents: ResidentAccess::Current(resident),
                        current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                    };
                    ResidentOps::with_callbacks_with_current_heap(
                        &mut context,
                        &ResidentCallbackContext::CALLBACKS,
                        CurrentResident::new(&host, &key),
                        &terms,
                        |ops| ops.take_native_mailbox_message_owned(&host),
                    )
                });
                lease.finish_parked();
                match taken {
                    Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. })
                        if attempt < 63 => {}
                    result => {
                        return result.unwrap().map(|(message, token)| {
                            drop(token);
                            message
                        });
                    }
                }
            }
            unreachable!("the final bounded take returns its original outcome")
        };
        for (tag, reason_field, reason) in [("EXIT", 2, 7), ("DOWN", 4, 8)] {
            let message = take_message(&mut kernel).expect("priority delivery arrives first");
            let root = dreamvm_term::OwnedTermRolePath::root();
            let roles = message
                .select_same_backing_roles(
                    vec![
                        root.tuple_field(0).unwrap(),
                        root.tuple_field(reason_field).unwrap(),
                    ]
                    .into_boxed_slice(),
                )
                .unwrap()
                .into_roles();
            assert_eq!(
                roles[0].as_portable_atom().map(|atom| atom.as_str()),
                Some(tag)
            );
            assert_eq!(roles[1].as_portable_small(), Some(reason));
        }
        assert_eq!(
            take_message(&mut kernel).unwrap().as_portable_small(),
            Some(1),
            "ordinary traffic follows both priority messages"
        );
        assert!(take_message(&mut kernel).is_none());

        // The marks leave with their relationships, keeping `priority_links` a
        // subset of `links` and `priority_monitors_out` of `monitors_out`.
        kernel
            .with_resident(&host, |host| {
                let rare = host.rare_opt().expect("host has rare state");
                assert!(rare.priority_links.is_empty());
                assert!(!rare.priority_monitors_out.contains(&mref));
            })
            .expect("host");
    }

    /// A link-propagated exit arriving after this process called `unlink` and
    /// while it awaits the ack is ignored and destroyed, not applied.
    ///
    /// OTP's `erts_proc_sig_handle_exit` treats a present-but-`unlinking` link
    /// as no longer active, which is the unlink-before-kill invariant: without
    /// it a `kill` walking back over the severed link kills the unlinker and
    /// cascades onto every other process it is still linked to. The
    /// interpreter's drain has always honoured it; the task-less drain checked
    /// only whether the link was present.
    #[test]
    fn taskless_drain_ignores_a_link_exit_from_a_peer_being_unlinked() {
        let mut kernel = claimed_kernel();
        let host = kernel.spawn_resident(SpawnOpts::default());
        let peer = kernel.spawn_resident(SpawnOpts::default());
        assert!(kernel.with_resident_ops(|residents| residents.link(&host, &peer)));

        let peer_snapshot = kernel
            .with_resident(&peer, |peer| peer.pid.clone())
            .expect("peer");
        kernel
            .with_resident_mut(&host, |host_proc| {
                // `unlink/1` severs the caller's half from its own view
                // immediately and records the in-flight ack.
                host_proc
                    .rare_mut()
                    .links_unlinking
                    .insert(peer_snapshot.clone(), 1);
                host_proc.push_signal(dreamvm_process::Signal::Exit {
                    from: peer_snapshot,
                    origin: dreamvm_process::ResidentSignalExitOrigin::LocalSource,
                    reason: ExitReason::Kill,
                    link_exit: true,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
            })
            .expect("host");

        assert!(kernel.drain_native_process_signals(&host));

        kernel
            .with_resident(&host, |host_proc| {
                assert_eq!(host_proc.inbox.message_len(), 0, "no EXIT message either");
                let rare = host_proc.rare_opt().expect("host has rare state");
                assert!(
                    rare.links_unlinking.is_empty(),
                    "the peer is dead, so the pending unlink ack can never arrive"
                );
                assert!(rare.links.is_empty());
            })
            .expect("the unlinker must survive");
    }

    #[cfg(feature = "beam")]
    #[test]
    fn taskless_signal_drain_builds_deferred_message_in_bounded_turns() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let take_message = |kernel: &mut ProcessKernel| {
            // Detachment retains its exact candidate on the first turn. Drive
            // that same owner without advancing the deferred-message builder.
            for _ in 0..64 {
                match kernel.test_take_mailbox_message(&pid) {
                    Ok(message) => return message,
                    Err(SelectedFileDeviceMailboxTakeFailure::Source(
                        dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
                    )) => {}
                    Err(failure) => panic!("mailbox observation refused: {failure:?}"),
                }
            }
            panic!("the retained mailbox observation did not finish in 64 turns")
        };
        let publish_scalar = |kernel: &mut ProcessKernel, value| {
            let plan = PreparedTermBuildPlan::build(0, move |builder, roots| {
                assert!(roots.is_empty());
                let value = builder.small(value)?;
                builder.select_result(value)
            })
            .unwrap();
            assert!(
                kernel
                    .publish_selected_message_build_plan(&pid, plan, false)
                    .expect("ordinary delivery installs")
                    .is_some()
            );
        };
        publish_scalar(&mut kernel, 1);
        let drops = Arc::new(AtomicUsize::new(0));
        assert!(matches!(
            kernel.install_selected_http_delivery(
                &pid,
                dreamvm_resources::http_delivery::HttpParsed::Error(vec![b'x'; 300]),
                ResourceRef::from_erased(
                    Arc::new(EffectDropProbe(Arc::clone(&drops))),
                    "http_fifo_probe"
                )
                .into(),
                dreamvm_resources::socket_delivery::SocketKind::Tcp,
                true,
            ),
            SelectedSocketDataAdmission::Installed
        ));
        publish_scalar(&mut kernel, 2);
        assert!(matches!(
            kernel.drive_selected_deferred_message(&pid),
            DeferredMessageSliceOutcome::Yielded {
                retirement_incident: false
            }
        ));
        kernel
            .with_resident(&pid, |process| {
                assert!(process.has_deferred_message_builders());
                assert_eq!(process.reductions, 256);
            })
            .expect("live process");
        assert_eq!(
            take_message(&mut kernel).unwrap().as_portable_small(),
            Some(1)
        );
        assert!(
            take_message(&mut kernel).is_none(),
            "later traffic cannot overtake the unfinished placeholder"
        );
        assert!(matches!(
            kernel.drive_selected_deferred_message(&pid),
            DeferredMessageSliceOutcome::Installed {
                retirement_incident: false
            }
        ));
        kernel
            .with_resident(&pid, |process| {
                assert!(!process.has_deferred_message_builders());
                assert_eq!(process.reductions, 300);
            })
            .expect("live process");
        for expected in ["http", "tcp_passive"] {
            let message = take_message(&mut kernel).unwrap();
            let path = dreamvm_term::OwnedTermRolePath::root()
                .tuple_field(0)
                .unwrap();
            let mut roles = message
                .select_same_backing_roles(vec![path].into_boxed_slice())
                .expect("the delivered message retains its tuple tag")
                .into_roles();
            assert_eq!(
                roles
                    .pop()
                    .unwrap()
                    .as_portable_atom()
                    .map(|atom| atom.as_str()),
                Some(expected)
            );
        }
        assert_eq!(
            take_message(&mut kernel).unwrap().as_portable_small(),
            Some(2)
        );
        assert!(take_message(&mut kernel).is_none());
        kernel
            .with_resident(&pid, |process| {
                assert!(!process.has_deferred_message_builders());
                assert_eq!(process.inbox.message_len(), 0);
            })
            .expect("the drained resident remains installed");
        // Mailbox removal leaves resident resource descriptors in the selected
        // heap until collection or physical close retires that heap owner.
        kernel.terminate_process(&pid, ExitReason::Kill);
        for _ in 0..4 {
            if kernel.resident_pid(&pid).is_none() {
                break;
            }
            let due = kernel
                .pending_owner_exit_retry_deadline()
                .expect("the retained resident has an exact pending close");
            match kernel.drive_due_pending_owner_exit(due) {
                Some(PendingSelectedOwnerExitDrive::Prepared(prepared))
                | Some(PendingSelectedOwnerExitDrive::Contained(prepared)) => {
                    kernel.finish_prepared_selected_resident_terminal(prepared);
                }
                Some(PendingSelectedOwnerExitDrive::Reparked) => {
                    let _ = kernel.drive_hosts();
                }
                Some(PendingSelectedOwnerExitDrive::Deferred) => {}
                None => panic!("the due close retains its canonical owner-exit claim"),
            }
        }
        assert!(kernel.resident_pid(&pid).is_none());
        assert_eq!(
            drops.load(Ordering::SeqCst),
            1,
            "physical close retires the final socket resource owner"
        );
        kernel.terminate_process(&pid, ExitReason::Kill);
        assert_eq!(
            drops.load(Ordering::SeqCst),
            1,
            "an already closed resident cannot retire the resource twice"
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn taskless_http_delivery_roots_partial_charlist_in_both_queue_modes() {
        for off_heap in [false, true] {
            let mut kernel = claimed_kernel();
            let pid = kernel.spawn_resident(SpawnOpts {
                message_queue_data_off_heap: Some(off_heap),
                ..SpawnOpts::default()
            });
            let drops = Arc::new(AtomicUsize::new(0));
            let socket = ResourceRef::from_erased(
                Arc::new(EffectDropProbe(Arc::clone(&drops))),
                "http_socket_probe",
            );
            assert!(matches!(
                kernel.install_selected_http_delivery(
                    &pid,
                    dreamvm_resources::http_delivery::HttpParsed::Error(vec![b'x'; 300]),
                    socket.into(),
                    dreamvm_resources::socket_delivery::SocketKind::Tcp,
                    true,
                ),
                SelectedSocketDataAdmission::Installed
            ));
            assert!(matches!(
                kernel.drive_selected_deferred_message(&pid),
                DeferredMessageSliceOutcome::Yielded {
                    retirement_incident: false
                }
            ));
            kernel
                .with_resident(&pid, |process| {
                    assert!(process.has_deferred_message_builders());
                    assert_eq!(deferred_builder_root_count(process), 1);
                    assert_eq!(process.reductions, 256);
                    assert_eq!(process.inbox.message_len(), 0);
                })
                .expect("partial HTTP source retains its receiver");
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            assert!(matches!(
                kernel.drive_selected_deferred_message(&pid),
                DeferredMessageSliceOutcome::Installed {
                    retirement_incident: false
                }
            ));
            kernel
                .with_resident(&pid, |process| {
                    assert!(!process.has_deferred_message_builders());
                    assert_eq!(process.reductions, 300);
                    assert_eq!(process.inbox.message_len(), 2);
                })
                .expect("HTTP and PASSIVE publish together");
            assert!(matches!(
                kernel.drive_selected_deferred_message(&pid),
                DeferredMessageSliceOutcome::Absent
            ));
            kernel
                .shutdown_residents_contained()
                .expect("retire delivered HTTP owners");
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn taskless_http_partial_delivery_shutdown_retires_socket_once() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let drops = Arc::new(AtomicUsize::new(0));
        assert!(matches!(
            kernel.install_selected_http_delivery(
                &pid,
                dreamvm_resources::http_delivery::HttpParsed::Error(vec![b'x'; 300]),
                ResourceRef::from_erased(
                    Arc::new(EffectDropProbe(Arc::clone(&drops))),
                    "http_cancel_socket_probe",
                )
                .into(),
                dreamvm_resources::socket_delivery::SocketKind::Tcp,
                true,
            ),
            SelectedSocketDataAdmission::Installed
        ));
        assert!(matches!(
            kernel.drive_selected_deferred_message(&pid),
            DeferredMessageSliceOutcome::Yielded {
                retirement_incident: false
            }
        ));
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        kernel
            .shutdown_residents_contained()
            .expect("cancel the retained HTTP source");
        assert!(!kernel.contains_resident(&pid));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn native_fiber_multi_call_reports_remote_pid_as_unroutable() {
        let mut kernel = claimed_kernel();
        let remote =
            DreamPid::external(ErlPid::new(erly_symbols::Atom::known("peer@host"), 1, 0, 1));
        let expected = remote.clone();
        let completed = Arc::new(AtomicBool::new(false));
        let completed_in_body = Arc::clone(&completed);
        let future = FiberFuture::from_body(
            FiberBuild {
                label: "native-multi-remote".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                let outcomes = fiber.multi_call(
                    std::slice::from_ref(&expected),
                    MultiPing(7),
                    Timeout::infinity(),
                );
                let (server, result) = outcomes
                    .into_iter()
                    .next()
                    .expect("remote input slot")
                    .into_parts();
                assert_eq!(server, expected);
                assert!(matches!(result, Err(CallError::Unroutable(_))));
                completed_in_body.store(true, Ordering::SeqCst);
                test_fiber_normal_completion!()
            },
        )
        .expect("fiber stack allocation");
        let pid = kernel.spawn_fiber(future, SpawnOpts::default());

        for _ in 0..100 {
            let _ = kernel.run_one();
            if !kernel.resident_is_alive(&pid) {
                assert!(
                    completed.load(Ordering::SeqCst),
                    "the fiber exited before its outcome assertions completed"
                );
                return;
            }
        }
        panic!("native multi-call fiber did not complete");
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn native_child_startup_wait_releases_once_for_the_exact_generation() {
        let mut kernel = claimed_kernel();
        let completed = Arc::new(AtomicBool::new(false));
        let completed_in_body = Arc::clone(&completed);
        let future = FiberFuture::from_body(
            FiberBuild {
                label: "native-child-startup-wait".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                assert!(fiber.park_startup_terminal());
                completed_in_body.store(true, Ordering::SeqCst);
                test_fiber_normal_completion!()
            },
        )
        .expect("fiber stack allocation");
        let pid = kernel.spawn_fiber(future, SpawnOpts::default());
        let generation = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .expect("the native fiber has one directory generation");
        let other = kernel.spawn_resident(SpawnOpts::default());
        let stale_generation = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&other)
            .expect("the sibling has another generation");

        assert!(matches!(kernel.run_one(), RunResult::Progress));
        assert!(matches!(
            kernel.fibers.get_mut(&pid).map(|fiber| &fiber.park),
            Some(NativeFiberPark::StartupWaiting)
        ));
        assert!(!kernel.release_child_startup_wait(&pid, stale_generation));
        assert!(matches!(
            kernel.fibers.get_mut(&pid).map(|fiber| &fiber.park),
            Some(NativeFiberPark::StartupWaiting)
        ));
        assert!(kernel.release_child_startup_wait(&pid, generation));
        assert!(!kernel.release_child_startup_wait(&pid, generation));
        assert!(matches!(kernel.run_one(), RunResult::Progress));
        assert!(completed.load(Ordering::SeqCst));
        assert!(!kernel.resident_is_alive(&pid));
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn native_fiber_reports_signal_delivery_as_unavailable() {
        let mut kernel = claimed_kernel();
        let completed = Arc::new(AtomicBool::new(false));
        let completed_in_body = Arc::clone(&completed);
        let future = FiberFuture::from_body(
            FiberBuild {
                label: "native-signal".to_owned(),
                stack_bytes: DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            move |fiber| {
                assert_eq!(
                    fiber.trap_signal(Sig::Winch),
                    Err(ProcessEffectError::SignalUnsupported)
                );
                completed_in_body.store(true, Ordering::SeqCst);
                test_fiber_normal_completion!()
            },
        )
        .expect("fiber stack allocation");
        let pid = kernel.spawn_fiber(future, SpawnOpts::default());

        for _ in 0..100 {
            let _ = kernel.run_one();
            if !kernel.resident_is_alive(&pid) {
                assert!(completed.load(Ordering::SeqCst));
                return;
            }
        }
        panic!("native signal fiber did not complete");
    }

    #[test]
    fn ownership_graph_survives_exclusive_thread_move() {
        let mut kernel = ProcessKernel::new();
        let pid = kernel.spawn_resident(SpawnOpts::default());

        let (kernel, pid) = std::thread::spawn(move || {
            let mut kernel = kernel;
            kernel
                .claim_resident_home()
                .expect("the destination thread claims the unclaimed graph once");
            let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                let tag = builder.atom(erly_symbols::Atom::known("message"))?;
                let value = builder.small(42)?;
                let tuple = builder.tuple(&[tag, value])?;
                builder.select_result(tuple)
            })
            .unwrap();
            let (message, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                kernel.state().term_domain_lease(),
                plan,
                |atom: erly_symbols::Atom| kernel.atom_table.intern(atom.as_str()),
            )
            .unwrap();
            assert!(!incident);
            let route = kernel
                .state()
                .prepare_resident_delivery_route(&pid)
                .unwrap()
                .unwrap();
            let message = dreamvm_process::ResidentOwnedSendPayload::from_owned_message(message)
                .into_local_message(
                    false,
                    dreamvm_resources::SelectedMessageFrom::Process(pid.clone()),
                );
            let delivery = route
                .prepare_user_message_recover(message)
                .unwrap_or_else(|_| panic!("the moved owner admits its complete tuple"));
            assert!(
                kernel
                    .with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                    })
                    .unwrap()
            );
            #[cfg(feature = "beam")]
            assert!(matches!(
                kernel.drain_selected_resident_staging(&pid, None),
                ResidentStagedDrainOutcome::Drained { .. }
            ));
            #[cfg(not(feature = "beam"))]
            assert!(matches!(
                kernel.drain_native_selected_resident_staging(
                    &pid,
                    ResidentStagedDrainIntent::Service
                ),
                ResidentStagedDrainOutcome::Drained { .. }
            ));
            assert_eq!(
                kernel
                    .with_resident(&pid, |process| process.inbox.message_len())
                    .expect("process moves with the kernel"),
                1,
            );
            kernel
                .shutdown_residents_contained()
                .expect("the claimed owner drains the graph before move-back");
            (kernel, pid)
        })
        .join()
        .expect("kernel thread must not panic");

        assert!(!kernel.contains_resident(&pid));
    }

    #[test]
    fn demonitor_discards_a_down_signal_already_waiting_to_be_folded() {
        let mut kernel = claimed_kernel();
        let observer = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        let monitor_ref = kernel
            .state()
            .identity_domain()
            .mint_ref([1, 0, 0])
            .expect("valid local monitor reference");
        let monitor = kernel
            .with_resident_ops(|residents| {
                residents.monitor(&observer, &target, monitor_ref.clone())
            })
            .expect("both processes are alive");
        let target_pid = kernel
            .resident_pid(&target)
            .expect("target remains resident");

        assert!(kernel.with_resident_owner(|owner| {
            ResidentCallbackContext::commit_selected_process_demonitor(
                owner,
                &observer,
                Some(&target),
                &monitor.0,
                false,
            )
        }));
        let recipe = dreamvm_process::ResidentSignalPublicationRecipe::down(
            monitor_ref,
            MonitorObject::Pid(target_pid),
            dreamvm_term::OwnedTermCohort::new(vec![OwnedTerm::portable_atom(
                erly_symbols::Atom::known("normal"),
            )])
            .unwrap(),
        )
        .unwrap();
        let route = kernel
            .state()
            .prepare_resident_delivery_route(&observer)
            .unwrap()
            .unwrap();
        let delivery = route
            .prepare_signal_recipe(recipe)
            .unwrap_or_else(|_| panic!("the late DOWN retains its exact observer route"));
        assert!(
            kernel
                .with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })
                .unwrap()
        );
        #[cfg(feature = "beam")]
        assert!(matches!(
            kernel.drain_selected_resident_staging(&observer, None),
            ResidentStagedDrainOutcome::SignalBoundary {
                retirement_incident: false
            }
        ));
        #[cfg(not(feature = "beam"))]
        assert!(matches!(
            kernel.drain_native_selected_resident_staging(
                &observer,
                ResidentStagedDrainIntent::Service
            ),
            ResidentStagedDrainOutcome::Drained { .. }
        ));

        assert!(kernel.drain_native_process_signals(&observer));
        #[cfg(feature = "beam")]
        assert!(matches!(
            kernel.drain_selected_resident_staging(&observer, None),
            ResidentStagedDrainOutcome::Drained {
                retirement_incident: false,
            }
        ));
        assert!(!kernel.resident_has_staged_ingress(&observer));
        assert_eq!(
            kernel
                .with_resident(&observer, |observer| observer.inbox.message_len())
                .expect("observer remains alive"),
            0,
            "a cancelled monitor must not deliver a stale DOWN"
        );
        #[cfg(feature = "beam")]
        {
            // A Port DOWN already built into this same inbox must retain the
            // private reference identity used by the real demonitor flush.
            let reference = kernel.services.mint_ref();
            let wrong_reference = kernel.services.mint_ref();
            let port = kernel.state.identity_domain().mint_port(77).unwrap();
            let down = dreamvm_port::PortMonitorDown {
                owner_exit_receipt: None,
                observer: observer.clone(),
                mref: reference.clone(),
                object: dreamvm_port::PortDownObject::Handle(port),
                reason: OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
            };
            let (plan, owned) = dreamvm_port::prepare_selected_port_monitor_down_plan(
                &down,
                &kernel.state.local_node(),
            )
            .unwrap();
            kernel
                .publish_selected_port_monitor_down_plan(&observer, reference.clone(), plan, owned)
                .unwrap()
                .expect("the original Port DOWN publishes once");
            let key = LocalPidKey::validated(kernel.state.identity_domain(), &observer).unwrap();
            let state = &mut kernel.state;
            let mut lease = kernel.residents.lease_pid(&observer).unwrap().unwrap();
            lease.with_exact_resident(|resident, _heap| {
                let mut context = ResidentCallbackContext {
                    state,
                    residents: ResidentAccess::Current(resident),
                    current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
                };
                ResidentOps::with_callbacks(
                    &mut context,
                    &ResidentCallbackContext::CALLBACKS,
                    Some(CurrentResident::new(&observer, &key)),
                    |ops| {
                        assert!(ops.has_exact_current_delivered_monitor_down(&reference));
                        assert!(!ops.remove_exact_current_delivered_monitor_down(&wrong_reference));
                        assert!(ops.remove_exact_current_delivered_monitor_down(&reference));
                        assert!(!ops.remove_exact_current_delivered_monitor_down(&reference));
                    },
                );
            });
            lease.finish_parked();
            assert_eq!(
                kernel.with_resident(&observer, |process| process.inbox.message_len()),
                Some(0)
            );
        }
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn host_name_monitor_demonitors_the_creation_time_target_after_reassignment() {
        let mut kernel = ProcessKernel::with_atom_table(AtomTable::new(0));
        kernel
            .claim_resident_home()
            .expect("the fixture starts on its final thread");
        let observer = kernel.spawn_resident(SpawnOpts::default());
        let original = kernel.spawn_resident(SpawnOpts::default());
        let replacement = kernel.spawn_resident(SpawnOpts::default());
        let observer_pid = kernel.resident_pid(&observer).expect("live observer");
        let original_pid = kernel
            .resident_pid(&original)
            .expect("live original target");
        let replacement_pid = kernel
            .resident_pid(&replacement)
            .expect("live replacement target");
        let name_atom = erly_symbols::Atom::known("host_reassigned_monitor_target");
        let name = AtomIndex::pack(name_atom.clone(), 0, 0);
        let node = AtomIndex::pack(kernel.local_node(), 0, 0);
        let original_ref = kernel.state().mint_ref();
        let replacement_ref = kernel.state().mint_ref();
        kernel
            .with_resident_ops(|residents| {
                residents.register_name(name.clone(), original_pid.clone())
            })
            .expect("register the original target");

        let (original_ack, original_rx) = ProcessEffectAck::channel();
        kernel.apply_host_op(HostOp::Monitor {
            from: observer_pid.clone(),
            target: HostMonitorTarget::Name(name_atom.clone()),
            ref_: original_ref.clone(),
            deferred: false,
            ack: Some(original_ack),
        });
        assert!(matches!(
            original_rx
                .blocking_recv()
                .expect("monitor acknowledgement"),
            Ok(ProcessEffectOutcome::Done)
        ));
        let original_target = dreamvm_process::OutgoingMonitorTarget::Name {
            name: name.clone(),
            node: node.clone(),
            resolved_local_pid: Some(original_pid.clone()),
        };
        kernel
            .with_resident(&observer, |process| {
                assert_eq!(
                    process
                        .rare_opt()
                        .and_then(|rare| rare.monitors_out.get(&original_ref)),
                    Some(&original_target)
                );
            })
            .expect("observer remains live");

        assert!(kernel.with_resident_ops(|residents| residents.unregister_name(&name)));
        kernel
            .with_resident_ops(|residents| {
                residents.register_name(name.clone(), replacement_pid.clone())
            })
            .expect("reassign the name");
        let (replacement_ack, replacement_rx) = ProcessEffectAck::channel();
        kernel.apply_host_op(HostOp::Monitor {
            from: observer_pid.clone(),
            target: HostMonitorTarget::Name(name_atom),
            ref_: replacement_ref.clone(),
            deferred: false,
            ack: Some(replacement_ack),
        });
        assert!(matches!(
            replacement_rx
                .blocking_recv()
                .expect("replacement monitor acknowledgement"),
            Ok(ProcessEffectOutcome::Done)
        ));
        let replacement_target = dreamvm_process::OutgoingMonitorTarget::Name {
            name,
            node,
            resolved_local_pid: Some(replacement_pid),
        };

        let (demonitor_ack, demonitor_rx) = ProcessEffectAck::channel();
        kernel.apply_host_op(HostOp::Demonitor {
            from: observer_pid,
            ref_: original_ref.clone(),
            ack: Some(demonitor_ack),
        });
        assert!(matches!(
            demonitor_rx
                .blocking_recv()
                .expect("demonitor acknowledgement"),
            Ok(ProcessEffectOutcome::Demonitored(true))
        ));
        kernel
            .with_resident(&observer, |process| {
                let rare = process
                    .rare_opt()
                    .expect("the observer retains its replacement monitor");
                assert!(!rare.monitors_out.contains_key(&original_ref));
                assert_eq!(
                    rare.monitors_out.get(&replacement_ref),
                    Some(&replacement_target),
                    "HostOp demonitor follows the original ref, not the live name"
                );
            })
            .expect("observer remains live");
        assert!(
            kernel
                .with_resident(&original, |process| process
                    .rare_opt()
                    .is_some_and(|rare| !rare.monitors_in.contains_key(&original_ref)))
                .expect("original target remains live")
        );
        assert!(
            kernel.state().atom_table().is_empty(),
            "HostOp name monitoring cannot admit VM-owned node identity"
        );
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn deferred_dead_monitor_has_no_down_until_commit() {
        let mut kernel = claimed_kernel();
        let observer = kernel.spawn_resident(SpawnOpts::default());
        let observer_pid = kernel.resident_pid(&observer).expect("live observer");
        let dead_target = kernel
            .state()
            .identity_domain()
            .mint_pid(99, 0)
            .expect("valid absent local pid");
        let monitor_ref = kernel
            .state()
            .identity_domain()
            .mint_ref([3, 0, 0])
            .expect("valid local monitor reference");
        let (ack, ack_rx) = ProcessEffectAck::channel();

        kernel.apply_host_op(HostOp::Monitor {
            from: observer_pid.clone(),
            target: HostMonitorTarget::Pid(dead_target.clone()),
            ref_: monitor_ref.clone(),
            deferred: true,
            ack: Some(ack),
        });
        assert!(matches!(
            ack_rx.blocking_recv().expect("monitor prepare ack"),
            Ok(ProcessEffectOutcome::Done)
        ));
        kernel
            .with_resident(&observer, |observer_process| {
                assert!(observer_process.inbox.message_is_empty());
                assert!(
                    observer_process
                        .rare_opt()
                        .is_none_or(|rare| !rare.monitors_out.contains_key(&monitor_ref)),
                    "preparation does not publish an unreachable monitor"
                );
            })
            .expect("observer remains alive");

        kernel.apply_host_op(HostOp::CommitMonitor {
            from: observer_pid,
            target: HostMonitorTarget::Pid(dead_target),
            ref_: monitor_ref,
        });
        assert_eq!(
            kernel
                .with_resident(&observer, |observer| observer.inbox.message_len())
                .expect("observer remains alive"),
            1,
            "a completed monitor retains BEAM's immediate noproc DOWN"
        );
    }

    #[cfg(not(feature = "beam"))]
    fn take_native_fixture_message(
        kernel: &mut ProcessKernel,
        pid: &DreamPid,
    ) -> Option<OwnedTerm> {
        let key = LocalPidKey::validated(kernel.state.identity_domain(), pid).unwrap();
        let state = &mut kernel.state;
        let mut lease = kernel.residents.lease_pid(pid).unwrap().unwrap();
        let taken = lease.with_exact_resident(|resident, mut heap_scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut heap_scope);
            let mut context = ResidentCallbackContext {
                state,
                residents: ResidentAccess::Current(resident),
                current_disposition: Cell::new(CurrentLeaseDisposition::Restore),
            };
            ResidentOps::with_callbacks_with_current_heap(
                &mut context,
                &ResidentCallbackContext::CALLBACKS,
                CurrentResident::new(pid, &key),
                &terms,
                |ops| ops.take_native_mailbox_message_owned(pid),
            )
        });
        lease.finish_parked();
        taken.unwrap().map(|(message, token)| {
            drop(token);
            message
        })
    }

    #[cfg(not(feature = "beam"))]
    fn assert_native_pending_link_noproc(
        kernel: &mut ProcessKernel,
        source: &DreamPid,
        target: &DreamPid,
    ) {
        let mut lease = kernel.residents.lease_pid(source).unwrap().unwrap();
        lease.with_exact_resident(|mut resident, mut heap| {
            assert!(matches!(resident.process().inbox.signal_iter().next(),
                Some(Signal::Exit { from, link_exit: true, .. }) if from == target));
            let mut reasons = 0;
            resident
                .process_mut()
                .visit_execution_roots_mut(|kind, word| {
                    if kind == dreamvm_process::ProcessExecutionRootKind::InboxSignalExitReason {
                        assert!(
                            heap.with_term_ref(*word, |term| term
                                .as_atom()
                                .unwrap()
                                .is_some_and(|atom| atom.as_str() == "noproc"))
                                .unwrap()
                        );
                        reasons += 1;
                    }
                });
            assert_eq!(reasons, 1);
        });
        lease.finish_parked();
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn stale_resident_effects_are_inert_and_complete_owned_terminals() {
        let mut kernel = claimed_kernel();
        let retired = kernel.spawn_resident(SpawnOpts::default());
        let retired_generation = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&retired)
            .expect("the retired process has one directory generation");
        kernel.terminate_process(&retired, ExitReason::Kill);

        let replacement = kernel.spawn_resident(SpawnOpts::default());
        let replacement_generation = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&replacement)
            .expect("the replacement has one directory generation");
        assert_ne!(retired_generation, replacement_generation);
        let peer = kernel.spawn_resident(SpawnOpts::default());
        let monitor_ref = kernel
            .state()
            .identity_domain()
            .mint_ref([91, 0, 0])
            .expect("valid local monitor reference");
        let (link_ack, link_result) = ProcessEffectAck::channel();
        let (monitor_ack, monitor_result) = ProcessEffectAck::channel();
        let drops = Arc::new(AtomicUsize::new(0));
        let resource = ResourceRef::from_erased(
            Arc::new(EffectDropProbe(Arc::clone(&drops))),
            "stale_resident_effect",
        );
        let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
            let value = builder.resource(resource)?;
            builder.select_result(value)
        })
        .unwrap();
        let (payload, incident) = dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
            kernel.state.term_domain_lease(),
            plan,
            |atom: erly_symbols::Atom| kernel.atom_table.intern(atom.as_str()),
        )
        .unwrap();
        assert!(!incident);
        let sender = kernel.host_op_sender();

        for op in [
            ResidentHostOp::BeginHostedExitSource {
                source: dreamvm_node_substrate::SelectedHostedExitSource::from_owned(
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
                ),
                ack: None,
            },
            ResidentHostOp::SupervisedHostTaskStopped {
                role: SupervisedHostTaskRole::TerminalProducer,
                outcome: SupervisedHostTaskOutcome::Cancelled,
            },
            ResidentHostOp::Link {
                to: peer.clone(),
                deferred: false,
                ack: Some(link_ack),
            },
            ResidentHostOp::Monitor {
                target: HostMonitorTarget::Pid(peer.clone()),
                ref_: monitor_ref.clone(),
                deferred: false,
                ack: Some(monitor_ack),
            },
            ResidentHostOp::SendSource {
                dest: SendDest::LocalPid(peer.clone()),
                source: SelectedHostSendSource::from_typed(payload),
            },
        ] {
            sender
                .send(HostOp::Resident {
                    subject: replacement.clone(),
                    generation: retired_generation,
                    op,
                })
                .expect("the stale envelope reaches owner validation");
        }

        assert!(kernel.drain_host_ops());
        assert!(matches!(
            link_result
                .blocking_recv()
                .expect("link rejection completes"),
            Err(ProcessEffectError::ProcessGone)
        ));
        assert!(matches!(
            monitor_result
                .blocking_recv()
                .expect("monitor rejection completes"),
            Err(ProcessEffectError::ProcessGone)
        ));
        assert!(
            kernel.resident_is_alive(&replacement),
            "a stale lifecycle effect cannot terminate the current resident"
        );
        kernel
            .with_resident(&replacement, |replacement_process| {
                assert!(replacement_process.rare_opt().is_none_or(|rare| {
                    !rare.links.contains(&peer) && !rare.monitors_out.contains_key(&monitor_ref)
                }));
            })
            .expect("the replacement remains resident");
        kernel
            .with_resident(&peer, |peer_process| {
                assert!(
                    peer_process
                        .rare_opt()
                        .is_none_or(|rare| !rare.links.contains(&replacement))
                );
                assert!(peer_process.inbox.message_is_empty());
            })
            .expect("the peer remains live");
        assert_eq!(
            drops.load(Ordering::SeqCst),
            1,
            "rejection drops the queued payload exactly once"
        );
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn deferred_link_validates_without_publishing_and_commits_target_loss_as_noproc() {
        let mut kernel = claimed_kernel();
        let source = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        let source_pid = kernel.resident_pid(&source).expect("live source");
        let target_pid = kernel.resident_pid(&target).expect("live target");
        let (ack, rx) = ProcessEffectAck::channel();

        kernel.apply_host_op(HostOp::Link {
            from: source_pid.clone(),
            to: target_pid.clone(),
            deferred: true,
            ack: Some(ack),
        });
        assert!(matches!(
            rx.blocking_recv().expect("link prepare acknowledgement"),
            Ok(ProcessEffectOutcome::LinkPrepared { commit: true })
        ));
        assert!(
            kernel
                .with_resident(&source, |process| {
                    process
                        .rare_opt()
                        .is_none_or(|rare| !rare.links.contains(&target))
                })
                .unwrap_or(true),
            "prepare must not publish the source half"
        );

        kernel.exit_process_owned(
            &target,
            Some(OwnedTerm::portable_atom(erly_symbols::Atom::known("boom"))),
        );
        kernel.apply_host_op(HostOp::CommitLink {
            from: source_pid,
            to: target_pid,
        });
        assert!(matches!(
            kernel.drain_native_selected_resident_staging(
                &source,
                ResidentStagedDrainIntent::Service
            ),
            ResidentStagedDrainOutcome::Drained { .. }
        ));

        kernel
            .with_resident(&source, |source_process| {
                assert!(
                    source_process
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&target))
                );
            })
            .expect("source remains alive");
        assert_native_pending_link_noproc(&mut kernel, &source, &target);
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn deferred_link_commit_does_not_overtake_an_older_fatal_exit() {
        let mut kernel = claimed_kernel();
        let source = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        let source_pid = kernel.resident_pid(&source).expect("live source");
        let target_pid = kernel.resident_pid(&target).expect("live target");
        let (ack, rx) = ProcessEffectAck::channel();

        kernel.apply_host_op(HostOp::Link {
            from: source_pid.clone(),
            to: target_pid.clone(),
            deferred: true,
            ack: Some(ack),
        });
        assert!(matches!(
            rx.blocking_recv().expect("link prepare acknowledgement"),
            Ok(ProcessEffectOutcome::LinkPrepared { commit: true })
        ));
        kernel.apply_host_op(HostOp::Resident {
            subject: source_pid.clone(),
            generation: kernel
                .state
                .pid_directory_handle()
                .directory_generation(&source_pid)
                .unwrap(),
            op: ResidentHostOp::ExitSource {
                to: target_pid.clone(),
                source: SelectedHostSendSource::from_typed(erly_symbols::Atom::known("boom")),
                ack: None,
            },
        });
        assert!(kernel.drain_host_ops());
        assert!(matches!(
            kernel.drain_native_selected_resident_staging(
                &target,
                ResidentStagedDrainIntent::Service
            ),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert!(
            kernel.contains_resident(&target),
            "target record is still resident"
        );
        assert!(!kernel.resident_is_alive_observed(&target));

        kernel.apply_host_op(HostOp::CommitLink {
            from: source_pid,
            to: target_pid,
        });

        assert!(matches!(
            kernel.drain_native_selected_resident_staging(
                &source,
                ResidentStagedDrainIntent::Service
            ),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert_native_pending_link_noproc(&mut kernel, &source, &target);
        assert!(
            kernel
                .with_resident(&target, |process| {
                    process
                        .rare_opt()
                        .is_none_or(|rare| !rare.links.contains(&source))
                })
                .unwrap_or(true),
            "commit must not install a target half behind the fatal exit"
        );
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn deferred_link_rejects_a_target_dead_at_prepare() {
        let mut kernel = claimed_kernel();
        let source = kernel.spawn_resident(SpawnOpts::default());
        let source_pid = kernel.resident_pid(&source).expect("live source");
        let target = kernel
            .state()
            .identity_domain()
            .mint_pid(99, 0)
            .expect("valid absent local pid");
        let (ack, rx) = ProcessEffectAck::channel();

        kernel.apply_host_op(HostOp::Link {
            from: source_pid,
            to: target,
            deferred: true,
            ack: Some(ack),
        });
        assert!(matches!(
            rx.blocking_recv().expect("link prepare acknowledgement"),
            Err(ProcessEffectError::NoProcess)
        ));
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn deferred_link_rejects_a_pending_fatal_exit_at_prepare() {
        let mut kernel = claimed_kernel();
        let source = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        let source_pid = kernel.resident_pid(&source).expect("live source");
        let target_pid = kernel.resident_pid(&target).expect("live target");

        kernel.apply_host_op(HostOp::Resident {
            subject: source_pid.clone(),
            generation: kernel
                .state
                .pid_directory_handle()
                .directory_generation(&source_pid)
                .unwrap(),
            op: ResidentHostOp::ExitSource {
                to: target_pid.clone(),
                source: SelectedHostSendSource::from_typed(erly_symbols::Atom::known("boom")),
                ack: None,
            },
        });
        assert!(kernel.drain_host_ops());
        assert!(matches!(
            kernel.drain_native_selected_resident_staging(
                &target,
                ResidentStagedDrainIntent::Service
            ),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert!(
            kernel.contains_resident(&target),
            "target record is still resident"
        );
        assert!(!kernel.resident_is_alive_observed(&target));

        let (ack, rx) = ProcessEffectAck::channel();
        kernel.apply_host_op(HostOp::Link {
            from: source_pid,
            to: target_pid,
            deferred: true,
            ack: Some(ack),
        });
        assert!(matches!(
            rx.blocking_recv().expect("link prepare acknowledgement"),
            Err(ProcessEffectError::NoProcess)
        ));
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn fire_and_forget_exit_remains_available_during_source_termination() {
        let mut kernel = claimed_kernel();
        let source = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        let source_pid = kernel.resident_pid(&source).expect("live source");
        let target_pid = kernel.resident_pid(&target).expect("live target");
        let generation = kernel
            .state
            .pid_directory_handle()
            .directory_generation(&source)
            .unwrap();
        let (host, probe) = composite_host(
            source.clone(),
            dreamvm_rust_process::ExitDisposition::Deferred,
            None,
            None,
            None,
        );
        let prepared = kernel
            .host_attachments
            .prepare_active(host, generation)
            .unwrap();
        let key = kernel.host_attachments.install_prepared_active(prepared);
        let mut lease = kernel.residents.lease_pid(&source).unwrap().unwrap();
        lease.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(key)));
        lease.finish_parked();
        kernel.exit_process_owned(
            &source,
            Some(OwnedTerm::portable_atom(erly_symbols::Atom::known(
                "shutdown",
            ))),
        );
        assert!(!kernel.resident_is_alive(&source));
        assert_eq!(
            kernel
                .state
                .pid_directory_handle()
                .directory_generation(&source),
            None
        );
        assert!(
            kernel.hosted_terminal_effect_matches(&source, generation, false),
            "the exact retained host close authorizes its callback effect"
        );
        assert_eq!(probe.exits.load(Ordering::SeqCst), 1);

        kernel.apply_host_op(HostOp::Resident {
            subject: source_pid,
            generation,
            op: ResidentHostOp::ExitSource {
                to: target_pid,
                source: SelectedHostSendSource::from_typed(erly_symbols::Atom::known("cleanup")),
                ack: None,
            },
        });
        assert!(kernel.drain_host_ops());
        for _ in 0..64 {
            if kernel.pending_selected_off_vm_send.is_none() {
                break;
            }
            assert!(
                kernel.drive_selected_off_vm_send(),
                "the retained callback exit advances its publication purpose"
            );
        }
        assert!(
            kernel.pending_selected_off_vm_send.is_none(),
            "the bounded scalar callback exit publishes exactly once"
        );
        assert!(matches!(
            kernel.drain_native_selected_resident_staging(
                &target,
                ResidentStagedDrainIntent::Service
            ),
            ResidentStagedDrainOutcome::Drained { .. }
        ));
        assert!(kernel.drain_native_process_signals(&target));

        assert!(
            !kernel.resident_is_alive_observed(&target),
            "terminate callbacks retain their existing fire-and-forget exit capability"
        );
        let completed = kernel
            .select_hosted_exit_owned_completion(&source)
            .expect("the same retained close authorizes completion");
        let ResidentTerminalStart::Prepared(completed) = completed else {
            panic!("the retained source close prepares its completion");
        };
        kernel.finish_prepared_selected_resident_terminal(completed);
        assert!(
            !kernel.hosted_terminal_effect_matches(&source, generation, true),
            "physical retirement removes the callback authority"
        );
        let (ack, reply) = ProcessEffectAck::channel();
        kernel.accept_selected_host_exit_source(
            source.clone(),
            generation,
            target.clone(),
            SelectedHostSendSource::from_typed(erly_symbols::Atom::known("late_cleanup")),
            Some(ack),
        );
        assert!(matches!(
            reply.blocking_recv().expect("retired source rejection"),
            Err(ProcessEffectError::ProcessGone)
        ));
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn native_signal_limit_uses_typed_overflow_reason() {
        let mut kernel = claimed_kernel();
        kernel.set_max_signal_queue_len(1).unwrap();
        let observer = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        let queued_link_source = kernel.spawn_resident(SpawnOpts::default());
        let monitor_ref = kernel
            .state()
            .identity_domain()
            .mint_ref([2, 0, 0])
            .expect("valid local monitor reference");
        kernel
            .with_resident_ops(|residents| residents.monitor(&observer, &target, monitor_ref))
            .expect("both processes are alive");
        let queued_link_source_pid = kernel
            .resident_pid(&queued_link_source)
            .expect("queued link source remains resident");
        kernel
            .with_resident_mut(&target, |target| {
                target.push_signal(Signal::link(
                    // Keep the backlog producer distinct from the monitor
                    // observer. Exit cleanup resolves this not-yet-established
                    // link with an earlier `noproc` signal to its source; the
                    // observer should receive only the overflow `DOWN` this
                    // test is asserting.
                    queued_link_source_pid,
                ));
            })
            .expect("target remains alive");

        assert!(kernel.enforce_pending_limits());
        assert!(!kernel.resident_is_alive(&target));
        assert!(kernel.drain_native_process_signals(&observer));
        let message =
            take_native_fixture_message(&mut kernel, &observer).expect("monitor receives DOWN");
        let message = dreamvm_etf::owned_to_etf(message).unwrap();
        let erly_etf::Term::Tuple(fields) = &message else {
            panic!("monitor DOWN is a tuple");
        };
        assert_eq!(fields.len(), 5);
        assert_eq!(
            fields[0],
            erly_etf::Term::Atom(erly_symbols::Atom::known("DOWN"))
        );
        assert_eq!(
            fields[4],
            erly_etf::Term::Tuple(vec![
                erly_etf::Term::Atom(erly_symbols::Atom::known("signal_queue_overflow")),
                erly_etf::Term::SmallInteger(1),
            ])
        );
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn unbounded_queue_policy_keeps_native_scan_fast_path_disarmed() {
        let mut kernel = claimed_kernel();
        assert!(kernel.state().pending_work_defaults().get().is_empty());
        assert!(!kernel.has_pending_work_limited_residents());
        assert!(!kernel.enforce_pending_limits());
    }

    #[test]
    fn invalid_legacy_queue_cap_is_typed_and_does_not_mutate_policy() {
        let kernel = claimed_kernel();
        let rejected = dreamvm_process::PendingWorkLimit::MAX + 1;
        let error = kernel.set_max_message_queue_len(rejected).unwrap_err();
        assert_eq!(error.value(), rejected);
        assert_eq!(kernel.max_message_queue_len(), 0);
        assert!(kernel.state().pending_work_defaults().get().is_empty());
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn per_process_limit_is_enforced_under_unbounded_vm_default() {
        let mut kernel = claimed_kernel();
        for _ in 0..100 {
            kernel.spawn_resident(SpawnOpts::default());
        }
        let pid = kernel
            .try_spawn_resident(SpawnOpts {
                pending_work_limits: dreamvm_process::PendingWorkLimits::new()
                    .with_pending_messages(dreamvm_process::PendingWorkLimit::new(1).unwrap()),
                ..SpawnOpts::default()
            })
            .unwrap();
        assert_eq!(
            kernel.pending_work_limited_pids(),
            vec![pid.clone()],
            "unbounded VM defaults inspect only the explicitly limited process"
        );
        kernel.apply_host_op(HostOp::OffVmSendSource {
            from: pid.clone(),
            dest: SendDest::LocalPid(pid.clone()),
            source: SelectedHostSendSource::from_typed(1_i64),
        });
        assert!(kernel.drain_host_ops());
        assert!(kernel.enforce_pending_limits());
        assert!(!kernel.resident_is_alive(&pid));
    }

    #[test]
    fn native_signal_drain_completes_the_unlink_id_handshake() {
        let mut kernel = claimed_kernel();
        let observer = kernel.spawn_resident(SpawnOpts::default());
        let target = kernel.spawn_resident(SpawnOpts::default());
        assert!(kernel.with_resident_ops(|residents| residents.link(&observer, &target)));
        let unlink_id = kernel
            .with_resident(&observer, |observer| observer.next_unlink_id())
            .expect("observer is alive");
        kernel
            .with_resident_mut(&observer, |observer| {
                observer
                    .rare_mut()
                    .links_unlinking
                    .insert(target.clone(), unlink_id);
            })
            .expect("observer is alive");
        let observer_pid = kernel
            .resident_pid(&observer)
            .expect("observer remains resident");
        kernel
            .with_resident_mut(&target, |target| {
                target.push_signal(Signal::Unlink {
                    from: observer_pid,
                    id: unlink_id,
                });
            })
            .expect("target is alive");

        assert!(kernel.drain_native_process_signals(&target));
        assert!(
            !kernel
                .with_resident(&target, |target| {
                    target
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&observer))
                })
                .expect("target is alive"),
            "the target removes its link before acknowledging the unlink"
        );
        // The acknowledgement owns its accepted arrival until the ordinary
        // staging service installs it at the observer's inbox position.
        #[cfg(feature = "beam")]
        let drained = kernel.drain_selected_resident_staging(&observer, None);
        #[cfg(not(feature = "beam"))]
        let drained = kernel
            .drain_native_selected_resident_staging(&observer, ResidentStagedDrainIntent::Service);
        #[cfg(feature = "beam")]
        assert!(matches!(
            drained,
            ResidentStagedDrainOutcome::SignalBoundary {
                retirement_incident: false,
            }
        ));
        #[cfg(not(feature = "beam"))]
        assert!(matches!(
            drained,
            ResidentStagedDrainOutcome::Drained {
                retirement_incident: false,
            }
        ));
        assert!(kernel.drain_native_process_signals(&observer));
        #[cfg(feature = "beam")]
        assert!(matches!(
            kernel.drain_selected_resident_staging(&observer, None),
            ResidentStagedDrainOutcome::Drained {
                retirement_incident: false,
            }
        ));
        assert!(!kernel.resident_has_staged_ingress(&observer));
        kernel
            .with_resident(&observer, |observer| {
                assert!(
                    !observer
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&target))
                );
                assert!(
                    !observer
                        .rare_opt()
                        .is_some_and(|rare| rare.links_unlinking.contains_key(&target))
                );
            })
            .expect("observer is alive");

        // A linked kill queued after unlink began is no longer an active
        // linked exit. The real owner service discards it and cleans up both
        // relationship seats without killing the non-trapping receiver.
        let receiver = kernel.spawn_resident(SpawnOpts::default());
        let peer = kernel.spawn_resident(SpawnOpts::default());
        assert!(kernel.with_resident_ops(|residents| residents.link(&receiver, &peer)));
        kernel
            .with_resident_mut(&receiver, |process| {
                assert!(!process.flags.trap_exit);
                process.rare_mut().links_unlinking.insert(peer.clone(), 1);
                process.push_signal(Signal::Exit {
                    from: peer.clone(),
                    reason: dreamvm_process::ExitReason::Kill,
                    origin: dreamvm_process::ResidentSignalExitOrigin::LocalSource,
                    link_exit: true,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                });
            })
            .expect("the receiver is alive before owner service");
        assert!(kernel.drain_native_process_signals(&receiver));
        kernel
            .with_resident(&receiver, |process| {
                let rare = process
                    .rare_opt()
                    .expect("the link held relationship state");
                assert!(!rare.links.contains(&peer));
                assert!(!rare.links_unlinking.contains_key(&peer));
                assert_eq!(process.inbox.message_len(), 0);
            })
            .expect("a severed-link kill leaves the receiver alive");
    }

    #[test]
    fn native_signal_drain_retains_and_removes_external_monitor_authority_in_order() {
        let mut kernel = claimed_kernel();
        let target = kernel.spawn_resident(SpawnOpts::default());
        let remote_node = erly_symbols::Atom::known("peer@host");
        let watcher = DreamPid::external(ErlPid::new(remote_node.clone(), 42, 0, 7));
        let monitor_ref = DreamRef::external(
            erly_symbols::Ref::new(remote_node, 7, &[91]).expect("valid remote monitor ref"),
        );
        assert!(
            watcher
                .local_parts(kernel.state().identity_domain())
                .is_none(),
            "the remote watcher must not acquire local VM authority"
        );
        assert!(
            monitor_ref
                .local_parts(kernel.state().identity_domain())
                .is_none(),
            "the remote monitor ref must not acquire local VM authority"
        );

        kernel
            .with_resident_mut(&target, |target| {
                target.push_signal(Signal::Monitor {
                    ref_id: monitor_ref.clone(),
                    by: watcher.clone(),
                    registered_name: None,
                });
            })
            .expect("target is alive");
        assert!(kernel.drain_native_process_signals(&target));
        assert_eq!(
            kernel
                .with_resident(&target, |process| {
                    process
                        .rare_opt()
                        .and_then(|rare| rare.monitors_in.get(&monitor_ref))
                        .cloned()
                })
                .flatten(),
            Some(watcher.clone()),
            "the hosted target retains the exact external watcher"
        );

        kernel
            .with_resident_mut(&target, |target| {
                target.push_signal(Signal::Demonitor {
                    ref_id: monitor_ref.clone(),
                });
            })
            .expect("target remains alive");
        assert!(kernel.drain_native_process_signals(&target));
        assert!(
            !kernel
                .with_resident(&target, |process| {
                    process
                        .rare_opt()
                        .is_some_and(|rare| rare.monitors_in.contains_key(&monitor_ref))
                })
                .unwrap_or(false),
            "the later exact demonitor removes the external relationship"
        );
    }

    #[test]
    fn native_signal_drain_applies_external_link_unlink_and_ack_in_order() {
        let mut kernel = claimed_kernel();
        let target = kernel.spawn_resident(SpawnOpts::default());
        let remote = DreamPid::external(ErlPid::new(
            erly_symbols::Atom::known("peer@host"),
            43,
            0,
            8,
        ));
        assert!(
            remote
                .local_parts(kernel.state().identity_domain())
                .is_none(),
            "the remote linker must not acquire local VM authority"
        );

        kernel
            .with_resident_mut(&target, |target| {
                target.push_signal(Signal::link(remote.clone()));
            })
            .expect("target is alive");
        assert!(kernel.drain_native_process_signals(&target));
        assert!(
            kernel
                .with_resident(&target, |process| {
                    process
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&remote))
                })
                .unwrap_or(false),
            "the hosted target retains the exact external linker"
        );

        kernel
            .with_resident_mut(&target, |target| {
                target.push_signal(Signal::Unlink {
                    from: remote.clone(),
                    id: 71,
                });
            })
            .expect("target remains alive");
        assert!(kernel.drain_native_process_signals(&target));
        assert!(
            !kernel
                .with_resident(&target, |process| {
                    process
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&remote))
                })
                .unwrap_or(false),
            "the later external unlink removes the relationship"
        );

        kernel
            .with_resident_mut(&target, |process| {
                let rare = process.rare_mut();
                rare.links.insert(remote.clone());
                rare.links_unlinking.insert(remote.clone(), 72);
                process.push_signal(Signal::UnlinkAck {
                    from: remote.clone(),
                    id: 72,
                });
            })
            .expect("target remains alive");
        assert!(kernel.drain_native_process_signals(&target));
        kernel
            .with_resident(&target, |process| {
                let rare = process
                    .rare_opt()
                    .expect("relationship state remains materialized");
                assert!(!rare.links.contains(&remote));
                assert!(!rare.links_unlinking.contains_key(&remote));
            })
            .expect("target remains alive");
    }

    #[test]
    #[cfg(not(feature = "beam"))]
    fn local_name_on_node_call_resolves_in_the_native_process_kernel() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let resident = kernel
            .with_resident(&pid, |worker| worker.pid.clone())
            .expect("spawned worker must remain resident");
        let name = erly_symbols::Atom::known("worker");
        kernel
            .with_resident_ops(|residents| {
                residents.register_name(AtomIndex::pack(name.clone(), 17, 0), resident.clone())
            })
            .expect("register worker");
        let caller = kernel.spawn_fiber(
            stub_native_fiber("local-name-call").future,
            SpawnOpts::default(),
        );
        let destination = dreamvm_messaging::Dest::NameOnNode(
            name,
            erly_symbols::NodeName::parse(kernel.local_node().as_str()).unwrap(),
        );
        let request = dreamvm_nif::SelectedEncodeRecipe::try_from_owned(1_i64)
            .unwrap_or_else(|_| panic!("the call request encodes its scalar"));
        let park = kernel.start_fiber_gen_call(&caller, destination, request, None);
        assert!(
            matches!(park, NativeFiberPark::GenCallAdmission(ref pending) if pending.server == resident)
        );
    }

    #[test]
    #[cfg(not(feature = "beam"))]
    fn remote_name_on_node_is_unroutable_in_the_native_process_kernel() {
        let mut kernel = claimed_kernel();
        let caller = kernel.spawn_fiber(
            stub_native_fiber("remote-name-call").future,
            SpawnOpts::default(),
        );
        let destination = dreamvm_messaging::Dest::NameOnNode(
            erly_symbols::Atom::known("worker"),
            erly_symbols::NodeName::parse("peer@host").unwrap(),
        );
        let request = dreamvm_nif::SelectedEncodeRecipe::try_from_owned(1_i64)
            .unwrap_or_else(|_| panic!("the call request encodes its scalar"));
        assert!(matches!(
            kernel.start_fiber_gen_call(&caller, destination, request, None),
            NativeFiberPark::Ready
        ));
        assert!(matches!(
            kernel.fibers.get_mut(&caller).unwrap().resume,
            Resume::CallUnroutable
        ));
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn native_process_kernel_rejects_remote_lifecycle_effects() {
        let mut kernel = claimed_kernel();
        let from = kernel.spawn_resident(SpawnOpts::default());
        let from_pid = kernel
            .with_resident(&from, |from| from.pid.clone())
            .expect("live source");
        let remote = DreamPid::external(ErlPid::new(
            erly_symbols::Atom::known("peer@host"),
            42,
            0,
            1,
        ));

        let (monitor_ack, monitor_rx) = ProcessEffectAck::channel();
        let monitor_ref = kernel
            .state()
            .identity_domain()
            .mint_ref([1, 0, 0])
            .expect("valid monitor ref");
        kernel.apply_host_op(HostOp::Monitor {
            from: from_pid.clone(),
            target: HostMonitorTarget::Pid(remote.clone()),
            ref_: monitor_ref,
            deferred: false,
            ack: Some(monitor_ack),
        });
        assert!(matches!(
            monitor_rx.blocking_recv().expect("monitor ack"),
            Err(ProcessEffectError::RemoteUnsupported)
        ));

        let (link_ack, link_rx) = ProcessEffectAck::channel();
        kernel.apply_host_op(HostOp::Link {
            from: from_pid,
            to: remote,
            deferred: false,
            ack: Some(link_ack),
        });
        assert!(matches!(
            link_rx.blocking_recv().expect("link ack"),
            Err(ProcessEffectError::RemoteUnsupported)
        ));
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn ackless_remote_monitor_without_distribution_delivers_noconnection_down() {
        let mut kernel = claimed_kernel();
        let from = kernel.spawn_resident(SpawnOpts::default());
        let from_pid = kernel
            .with_resident(&from, |from| from.pid.clone())
            .expect("live source");
        let remote = DreamPid::external(ErlPid::new(
            erly_symbols::Atom::known("peer@host"),
            42,
            0,
            1,
        ));
        let monitor_ref = kernel
            .state()
            .identity_domain()
            .mint_ref([2, 0, 0])
            .expect("valid monitor ref");

        kernel.apply_host_op(HostOp::Monitor {
            from: from_pid,
            target: HostMonitorTarget::Pid(remote.clone()),
            ref_: monitor_ref.clone(),
            deferred: false,
            ack: None,
        });

        assert!(kernel.drain_native_process_signals(&from));
        let messages: Vec<_> =
            std::iter::from_fn(|| take_native_fixture_message(&mut kernel, &from))
                .map(|message| dreamvm_etf::owned_to_etf(message).unwrap())
                .collect();
        assert_eq!(messages.len(), 1, "push-only monitor must resolve locally");
        let erly_etf::Term::Tuple(elements) = &messages[0] else {
            panic!("DOWN must be a tuple, got {:?}", messages[0]);
        };
        assert_eq!(elements.len(), 5);
        assert!(matches!(&elements[0], erly_etf::Term::Atom(atom) if atom.as_str() == "DOWN"));
        assert_eq!(
            elements[1],
            erly_etf::Term::Reference(monitor_ref.to_erly())
        );
        assert!(matches!(&elements[2], erly_etf::Term::Atom(atom) if atom.as_str() == "process"));
        assert_eq!(elements[3], erly_etf::Term::Pid(remote.to_erly()));
        assert!(
            matches!(&elements[4], erly_etf::Term::Atom(atom) if atom.as_str() == "noconnection")
        );
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn native_liveness_query_preserves_local_and_nonlocal_terminals() {
        let mut kernel = claimed_kernel();
        let live = kernel.spawn_resident(SpawnOpts::default());
        let stale = kernel
            .state()
            .identity_domain()
            .mint_pid(live.id(), live.serial().wrapping_add(1))
            .expect("a stale serial remains a valid local pid identity");
        let remote = DreamPid::external(ErlPid::new(
            erly_symbols::Atom::known("peer@host"),
            42,
            0,
            1,
        ));
        let query_tx = kernel.substrate_query_sender();

        let (live_tx, live_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::IsProcessAlive {
                pid: live.clone(),
                reply: live_tx,
            })
            .expect("query lane remains open");
        let (stale_tx, stale_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::IsProcessAlive {
                pid: stale,
                reply: stale_tx,
            })
            .expect("query lane remains open");
        let (remote_tx, remote_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::IsProcessAlive {
                pid: remote,
                reply: remote_tx,
            })
            .expect("query lane remains open");
        let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
        drop(dropped_rx);
        query_tx
            .send(SubstrateQuery::IsProcessAlive {
                pid: live.clone(),
                reply: dropped_tx,
            })
            .expect("query lane remains open");

        assert!(kernel.drain_queries());
        assert!(live_rx.recv().expect("the live query replies"));
        assert!(!stale_rx.recv().expect("the stale query replies"));
        assert!(
            !remote_rx.recv().expect("the remote query replies"),
            "the native-only kernel cannot claim remote liveness"
        );

        kernel.exit_process(&live, ExitReason::Kill);
        let (dead_tx, dead_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::IsProcessAlive {
                pid: live,
                reply: dead_tx,
            })
            .expect("query lane remains open");
        assert!(kernel.drain_queries());
        assert!(!dead_rx.recv().expect("the dead query replies"));
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn query_authority_rejects_foreign_domain_pid_with_matching_wire_fields() {
        let mut kernel = claimed_kernel();
        let local_key = kernel.spawn_resident(SpawnOpts::default());
        let local_pid = kernel
            .with_resident(&local_key, |process| process.pid.clone())
            .expect("spawned process remains resident");
        let foreign_domain = dreamvm_term::VmIdentityDomain::new();
        let foreign_pid = foreign_domain
            .mint_pid(local_pid.id(), local_pid.serial())
            .expect("matching visible pid fields remain valid in a foreign domain");
        assert!(
            foreign_pid
                .local_parts(kernel.state().identity_domain())
                .is_none(),
            "matching wire fields do not confer this kernel's authority"
        );

        let query_tx = kernel.substrate_query_sender();
        let (canonical_tx, canonical_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::CanonicalLocalPid {
                pid: foreign_pid.clone(),
                reply: canonical_tx,
            })
            .expect("query lane remains open");
        let (alive_tx, alive_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::IsProcessAlive {
                pid: foreign_pid.clone(),
                reply: alive_tx,
            })
            .expect("query lane remains open");
        let (kill_tx, kill_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::KillProcess {
                pid: foreign_pid,
                reply: kill_tx,
            })
            .expect("query lane remains open");

        assert!(kernel.drain_queries());
        assert_eq!(
            canonical_rx.recv().expect("canonical query replies"),
            None,
            "a foreign-domain wrapper cannot be canonicalized as local"
        );
        assert!(
            !alive_rx.recv().expect("liveness query replies"),
            "a foreign-domain wrapper cannot observe the matching local process"
        );
        assert!(
            !kill_rx.recv().expect("kill query replies"),
            "a foreign-domain wrapper cannot kill the matching local process"
        );
        assert!(
            kernel.resident_is_alive(&local_key),
            "the local process survives the rejected foreign-domain query"
        );
    }

    #[cfg(not(feature = "beam"))]
    #[test]
    fn native_process_summary_query_preserves_owned_fields_and_terminal_none() {
        let mut kernel = claimed_kernel();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let name = kernel.atom_table.intern("native_summary").unwrap();
        let module = kernel.atom_table.intern("summary_module").unwrap();
        let function = kernel.atom_table.intern("summary_function").unwrap();
        kernel
            .with_resident_ops(|residents| residents.register_name(name.clone(), pid.clone()))
            .expect("the summary fixture name is available");
        kernel
            .with_rescheduled_resident_mut(&pid, |process| {
                process.status = ProcessStatus::Waiting;
                process.reductions = 41;
                process.initial_call = Some((module.clone(), function.clone(), 2));
                process.flags.trap_exit = true;
            })
            .expect("live summary target");
        let heap_words = kernel
            .residents
            .process_heap_observation(&pid)
            .expect("the summary target belongs to this resident owner")
            .expect("the summary target remains parked")
            .live_words;
        let stale_pid = kernel
            .state()
            .identity_domain()
            .mint_pid(pid.id(), pid.serial().wrapping_add(1))
            .expect("a stale serial remains a valid local pid identity");

        let query_tx = kernel.substrate_query_sender();
        let (summary_tx, summary_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::ProcessSummary {
                pid: pid.clone(),
                reply: summary_tx.into(),
            })
            .expect("query lane remains open");
        let (stale_tx, stale_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::ProcessSummary {
                pid: stale_pid,
                reply: stale_tx.into(),
            })
            .expect("query lane remains open");
        let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();
        drop(dropped_rx);
        query_tx
            .send(SubstrateQuery::ProcessSummary {
                pid: pid.clone(),
                reply: dropped_tx.into(),
            })
            .expect("query lane remains open");

        assert!(kernel.drain_queries());
        let summary = summary_rx
            .recv()
            .expect("the live summary query replies")
            .expect("the exact resident remains live");
        assert_eq!(summary.pid, pid.to_erly());
        assert_eq!(summary.registered_name, Some(name.atom().clone()));
        assert_eq!(summary.status, "waiting");
        assert_eq!(summary.message_queue_len, 0);
        assert_eq!(summary.pending_message_count, 0);
        assert_eq!(summary.pending_signal_count, 0);
        assert_eq!(summary.pending_message_limit, None);
        assert_eq!(summary.pending_signal_limit, None);
        assert_eq!(summary.heap_words, heap_words);
        assert_eq!(summary.reductions, 41);
        assert_eq!(
            summary.initial_call,
            Some((module.atom().clone(), function.atom().clone(), 2))
        );
        assert!(summary.trap_exit);
        assert!(
            stale_rx
                .recv()
                .expect("the stale summary query replies")
                .is_none(),
            "a wire-shaped pid with the wrong serial cannot name the resident"
        );

        kernel.exit_process(&pid, ExitReason::Kill);
        let (absent_tx, absent_rx) = std::sync::mpsc::channel();
        query_tx
            .send(SubstrateQuery::ProcessSummary {
                pid,
                reply: absent_tx.into(),
            })
            .expect("query lane remains open");
        assert!(kernel.drain_queries());
        assert!(
            absent_rx
                .recv()
                .expect("the absent summary query replies")
                .is_none(),
            "a retired exact pid has no summary"
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_receive_timeout_compares_original_ref_and_settles_once() {
        let mut kernel = claimed_kernel();
        let owner = kernel.spawn_resident(SpawnOpts::default());
        kernel.arm_receive_timer(&owner, dreamvm_timer::now_ms() + 1000, 17);
        let timer_ref = kernel
            .with_resident(&owner, |process| process.receive_timer.clone())
            .flatten()
            .unwrap();
        let foreign_ref = kernel.state().timers().reserve_selected_ref();
        assert!(kernel.settle_selected_receive_timeout(&owner, &foreign_ref));
        assert_eq!(
            kernel
                .with_resident(&owner, |process| process.receive_timer.clone())
                .flatten(),
            Some(timer_ref.clone())
        );
        assert!(kernel.settle_selected_receive_timeout(&owner, &timer_ref));
        assert_eq!(kernel.take_receive_timeout_resume_ip(&owner), Some(17));
        assert!(kernel.settle_selected_receive_timeout(&owner, &timer_ref));
        assert_eq!(kernel.take_receive_timeout_resume_ip(&owner), None);
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_fiber_wake_compares_original_ref_and_settles_once() {
        let mut kernel = claimed_kernel();
        let owner = kernel.spawn_resident(SpawnOpts::default());
        let timer_ref = kernel
            .arm_fiber_wake(&owner, dreamvm_timer::now_ms() + 1000)
            .unwrap();
        let stale_ref = kernel.state().timers().reserve_selected_ref();
        assert!(kernel.settle_selected_fiber_wake(&owner, &stale_ref));
        assert_eq!(
            kernel
                .with_resident(&owner, |process| process.fiber_wake_timer().cloned())
                .flatten(),
            Some(timer_ref.clone())
        );
        assert!(kernel.settle_selected_fiber_wake(&owner, &timer_ref));
        assert!(
            kernel
                .with_resident(&owner, |process| process.fiber_wake_timer().is_none())
                .unwrap()
        );
        assert!(kernel.settle_selected_fiber_wake(&owner, &timer_ref));
    }

    #[cfg(feature = "beam")]
    fn drive_selected_native_timer_source(kernel: &mut ProcessKernel) {
        for _ in 0..4 {
            if kernel.pending_selected_off_vm_send.is_none() {
                return;
            }
            assert!(kernel.drive_selected_off_vm_send());
        }
        assert!(
            kernel.pending_selected_off_vm_send.is_none(),
            "the scalar fixture reaches its timer terminal within three bounded transitions"
        );
    }

    /// Real deadlines must not retire unrelated, already published native
    /// message timers. This is a custody/result law, not a scan-count test.
    #[cfg(feature = "beam")]
    #[test]
    fn resident_deadline_expiry_preserves_populated_native_timer_owners() {
        std::thread::Builder::new()
            .name("mixed-resident-native-timers".into())
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                use erly_etf::Term;
                use std::time::{Duration, Instant};

                fn activate(
                    scheduler: &mut crate::Scheduler,
                    name: &str,
                ) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
                    let repr =
                        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
                            .unwrap();
                    let lowered = dreamvm_ir::lower(
                        &repr,
                        scheduler.arc_environment().bifs.bif_table.as_ref(),
                    )
                    .unwrap();
                    scheduler
                        .activate_portable_module(Arc::new(lowered))
                        .unwrap()
                }
                fn spawn(
                    scheduler: &mut crate::Scheduler,
                    module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
                    name: &str,
                    arguments: &[Term],
                ) -> DreamPid {
                    let name = scheduler.atom_table().intern(name).unwrap();
                    let entry = scheduler
                        .prepare_selected_direct_entry(name, arguments)
                        .unwrap();
                    scheduler.spawn_activated_module(
                        Arc::clone(module),
                        entry,
                        SpawnOpts::default(),
                    )
                }
                fn step(scheduler: &mut crate::Scheduler) {
                    assert!(
                        matches!(
                            scheduler.run_one(),
                            crate::RunResult::Waiting(_)
                                | crate::RunResult::Yielded(_)
                                | crate::RunResult::Drained
                                | crate::RunResult::ResidentActionWait(_)
                        ),
                        "setup cannot complete or lose a deadline owner"
                    );
                }
                fn owners(
                    kernel: &ProcessKernel,
                ) -> Vec<(DreamPid, DirectoryGeneration, DreamRef)> {
                    kernel
                        .selected_native_timer_owners
                        .iter()
                        .map(|entry| {
                            (
                                entry.owner.clone(),
                                entry.generation,
                                entry.timer_ref.clone(),
                            )
                        })
                        .collect()
                }

                let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
                let mut bifs = dreamvm_bif_erlang::BifTable::new();
                bifs.extend_process_bif_resolver();
                let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
                let clock = scheduler.enable_virtual_clock();
                clock.freeze();
                let mut scheduler = scheduler.drive_context();
                let waiting = activate(&mut scheduler, "waiting_suspend");
                let awaiting = activate(&mut scheduler, "dreamvm_native_get_state_mailbox");
                let receive = activate(&mut scheduler, "wait_timeout_test");
                let sink = spawn(&mut scheduler, &waiting, "watched", &[]);
                let target = spawn(&mut scheduler, &waiting, "watched", &[]);
                let generation = scheduler
                    .kernel
                    .state()
                    .pid_directory_handle()
                    .directory_generation(&sink)
                    .unwrap();
                let observed_at = dreamvm_timer::now_ms();
                let mut native = Vec::new();
                for index in 0_i64..16 {
                    let timer_ref = scheduler.kernel.state().reserve_selected_timer_ref();
                    scheduler.kernel.accept_selected_native_timer_source(
                        sink.clone(),
                        generation,
                        timer_ref.clone(),
                        SelectedNativeTimerDestination::Pid(sink.clone()),
                        3_600_000,
                        SelectedHostSendSource::from_typed(index),
                        index % 2 != 0,
                        false,
                        None,
                    );
                    for _ in 0..32 {
                        if scheduler.kernel.pending_selected_off_vm_send.is_none() {
                            break;
                        }
                        assert!(scheduler.kernel.drive_selected_off_vm_send());
                    }
                    assert!(scheduler.kernel.pending_selected_off_vm_send.is_none());
                    native.push(timer_ref);
                }
                let retained = owners(&scheduler.kernel);
                assert_eq!(retained.len(), native.len());
                let deadlines: Vec<_> = native
                    .iter()
                    .map(|timer_ref| {
                        scheduler
                            .kernel
                            .state()
                            .timers()
                            .read(timer_ref, observed_at)
                            .unwrap()
                    })
                    .collect();
                let caller = spawn(
                    &mut scheduler,
                    &awaiting,
                    "tail2",
                    &[Term::Pid(target.to_erly()), Term::Integer(60_000)],
                );
                let fiber = crate::fiber::spawn_fiber(
                    &mut scheduler,
                    dreamvm_fiber::FiberFuture::from_body(
                        FiberBuild {
                            label: "mixed-timer-sleeper".into(),
                            stack_bytes: DEFAULT_STACK_BYTES,
                            on_init_ack: None,
                            on_pre_ack_fault: None,
                        },
                        |fiber| {
                            fiber.sleep(Duration::from_secs(60));
                            selected_normal_completion()
                        },
                    )
                    .unwrap(),
                );
                let setup_end = Instant::now() + Duration::from_secs(10);
                let (await_generation, cleanup, fiber_ref) = loop {
                    let admission = scheduler
                        .kernel
                        .with_resident(&caller, |process| {
                            let (generation, phase) = process.selected_mailbox_await_status()?;
                            assert_eq!(phase, dreamvm_process::SelectedMailboxAwaitPhase::Scanning);
                            Some((
                                generation,
                                process
                                    .selected_mailbox_await_cleanup_snapshot(generation)
                                    .unwrap(),
                            ))
                        })
                        .flatten();
                    let wake = scheduler
                        .kernel
                        .with_resident(&fiber, |process| process.fiber_wake_timer().cloned())
                        .flatten();
                    if let (Some((generation, cleanup)), Some(wake)) = (admission, wake) {
                        break (generation, cleanup, wake);
                    }
                    assert!(Instant::now() < setup_end, "genuine await/fiber admission");
                    step(&mut scheduler);
                };
                let await_ref = cleanup.timeout_ref.as_ref().unwrap();
                let receiver = spawn(&mut scheduler, &receive, "block", &[]);
                let receive_ref = loop {
                    if let Some(timer_ref) = scheduler
                        .kernel
                        .with_resident(&receiver, |process| process.receive_timer.clone())
                        .flatten()
                    {
                        break timer_ref;
                    }
                    assert!(
                        Instant::now() < setup_end,
                        "genuine receive deadline admission"
                    );
                    step(&mut scheduler);
                };
                assert_ne!(receive_ref, fiber_ref);
                assert_ne!(&receive_ref, await_ref);
                assert_ne!(&fiber_ref, await_ref);
                for timer_ref in [&receive_ref, &fiber_ref, await_ref] {
                    assert!(!native.contains(timer_ref));
                }
                // Use the existing VM clock and drive scope: the real fiber
                // resume also checks its original sleep deadline against now.
                clock.advance(Duration::from_millis(60_001));
                let fire_at = dreamvm_timer::now_ms();
                for _ in 0..64 {
                    if scheduler.kernel.expire_timers(fire_at) == 0 {
                        break;
                    }
                }
                assert!(!scheduler.kernel.has_pending_selected_timer_delivery());
                assert_eq!(scheduler.kernel.expire_timers(fire_at), 0);
                for timer_ref in [&receive_ref, &fiber_ref, await_ref] {
                    assert!(
                        scheduler
                            .kernel
                            .state()
                            .timers()
                            .read(timer_ref, fire_at)
                            .is_none()
                    );
                }
                assert_eq!(
                    scheduler.kernel.with_resident(&receiver, |process| {
                        process.receive_timer.is_none() && process.receive_timed_out.is_some()
                    }),
                    Some(true)
                );
                assert_eq!(
                    scheduler
                        .kernel
                        .with_resident(&fiber, |process| { process.fiber_wake_timer().is_none() }),
                    Some(true)
                );
                assert_eq!(
                    scheduler.kernel.with_resident(&caller, |process| {
                        process
                            .selected_mailbox_await_scan_snapshot(await_generation)
                            .map(|(_, _, timed_out)| timed_out)
                    }),
                    Some(Some(true))
                );
                assert_eq!(owners(&scheduler.kernel), retained);
                for (timer_ref, deadline) in native.iter().zip(&deadlines) {
                    assert_eq!(
                        scheduler
                            .kernel
                            .state()
                            .timers()
                            .read(timer_ref, observed_at),
                        Some(*deadline)
                    );
                }
                let mut completed: Vec<(DreamPid, Term)> = Vec::new();
                let finish_end = Instant::now() + Duration::from_secs(10);
                while completed.len() != 3 {
                    assert!(
                        Instant::now() < finish_end,
                        "ordinary deadline result settlement"
                    );
                    match scheduler.run_one() {
                        crate::RunResult::Exited(
                            pid,
                            crate::SchedulerExitReason::Normal,
                            value,
                        ) => {
                            assert!([&caller, &receiver, &fiber].contains(&&pid));
                            assert!(completed.iter().all(|(done, _)| done != &pid));
                            completed.push((pid, dreamvm_etf::owned_to_etf(value).unwrap()));
                        }
                        crate::RunResult::Exception(pid, error) => panic!("{pid:?}: {error:?}"),
                        crate::RunResult::Exited(pid, reason, _) => panic!("{pid:?}: {reason:?}"),
                        crate::RunResult::HaltRequested(_)
                        | crate::RunResult::NodeTerminated(_) => panic!("unexpected VM terminal"),
                        _ => {}
                    }
                }
                for (pid, expected) in [
                    (&caller, "$busy"),
                    (&receiver, "timed_out"),
                    (&fiber, "normal"),
                ] {
                    assert_eq!(
                        completed
                            .iter()
                            .find(|(done, _)| done == pid)
                            .map(|(_, value)| value),
                        Some(&Term::Atom(erly_symbols::Atom::known(expected)))
                    );
                    assert!(!scheduler.kernel.contains_resident(pid));
                    let mut retained_body = false;
                    scheduler.kernel.residents.visit_residents(|process| {
                        retained_body |= &process.pid == pid;
                    });
                    assert!(
                        !retained_body,
                        "the completed owner has no retained Store body"
                    );
                    assert!(!scheduler.kernel.state().live_set_handle().contains(pid));
                }
                assert!(
                    scheduler
                        .kernel
                        .state()
                        .resolve_alias(&cleanup.reply_alias)
                        .is_none()
                );
                assert_eq!(
                    scheduler.kernel.with_resident(&target, |process| {
                        process
                            .rare_opt()
                            .is_none_or(|rare| !rare.monitors_in.contains_key(&cleanup.monitor))
                    }),
                    Some(true)
                );
                assert_eq!(owners(&scheduler.kernel), retained);
                scheduler.kernel.access_selected_native_timer(
                    sink.clone(),
                    generation,
                    native[0].clone(),
                    true,
                    None,
                );
                assert!(
                    scheduler
                        .kernel
                        .state()
                        .timers()
                        .read(&native[0], observed_at)
                        .is_none()
                );
                clock.advance(Duration::from_secs(3_600));
                let message_time = dreamvm_timer::now_ms();
                for _ in 0..256 {
                    if scheduler.kernel.expire_timers(message_time) == 0 {
                        break;
                    }
                }
                assert!(!scheduler.kernel.has_pending_selected_timer_delivery());
                assert!(scheduler.kernel.selected_native_timer_owners.is_empty());
                assert_eq!(scheduler.kernel.expire_timers(message_time), 0);
                let delivery_end = Instant::now() + Duration::from_secs(10);
                while scheduler
                    .kernel
                    .with_resident(&sink, |process| process.inbox.message_len())
                    != Some(native.len() - 1)
                {
                    assert!(
                        Instant::now() < delivery_end,
                        "original timer arrivals become visible"
                    );
                    step(&mut scheduler);
                }
                for (index, timer_ref) in native.iter().enumerate().skip(1) {
                    let message = scheduler
                        .kernel
                        .test_take_mailbox_message(&sink)
                        .unwrap()
                        .unwrap();
                    let expected = if index % 2 == 0 {
                        Term::SmallInteger(u8::try_from(index).unwrap())
                    } else {
                        Term::Tuple(vec![
                            Term::Atom(erly_symbols::Atom::known("timeout")),
                            Term::Reference(timer_ref.to_erly()),
                            Term::SmallInteger(u8::try_from(index).unwrap()),
                        ])
                    };
                    assert_eq!(dreamvm_etf::owned_to_etf(message).unwrap(), expected);
                    assert!(
                        scheduler
                            .kernel
                            .state()
                            .timers()
                            .read(timer_ref, message_time)
                            .is_none()
                    );
                }
                assert!(
                    scheduler
                        .kernel
                        .test_take_mailbox_message(&sink)
                        .unwrap()
                        .is_none()
                );
                scheduler
                    .kernel
                    .test_shutdown_residents_contained()
                    .unwrap();
                assert!(!scheduler.kernel.has_beam_tasks());
                assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 0);
                assert_eq!(scheduler.kernel.pending_resident_service_len(), 0);
                assert_eq!(scheduler.kernel.pending_resident_action_len(), 0);
            })
            .unwrap()
            .join()
            .expect("mixed deadline owner law thread");
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_native_timer_deferred_commit_and_cancel_are_one_shot() {
        let mut kernel = claimed_kernel();
        let owner = kernel.spawn_resident(SpawnOpts::default());
        let generation = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&owner)
            .expect("the timer owner has one live generation");
        let timer_ref = kernel.state().reserve_selected_timer_ref();
        let (ack, reply) = ProcessEffectAck::channel();

        kernel.accept_selected_native_timer_source(
            owner.clone(),
            generation,
            timer_ref.clone(),
            SelectedNativeTimerDestination::Pid(owner.clone()),
            60_000,
            SelectedHostSendSource::from_typed(41_i64),
            false,
            true,
            Some(ack),
        );
        drive_selected_native_timer_source(&mut kernel);
        assert!(matches!(
            reply
                .blocking_recv()
                .expect("timer preparation acknowledgement"),
            Ok(ProcessEffectOutcome::Done)
        ));
        assert_eq!(kernel.prepared_selected_native_timers.len(), 1);
        assert!(
            kernel
                .state
                .access_native_timer(&timer_ref, false)
                .is_none()
        );

        kernel.commit_selected_native_timer(owner.clone(), generation, timer_ref.clone());
        assert!(kernel.prepared_selected_native_timers.is_empty());
        kernel.commit_selected_native_timer(owner.clone(), generation, timer_ref.clone());
        drive_selected_native_timer_source(&mut kernel);
        assert_eq!(kernel.selected_native_timer_owners.len(), 1);
        assert!(
            kernel
                .state
                .access_native_timer(&timer_ref, false)
                .is_some()
        );

        kernel.access_selected_native_timer(owner, generation, timer_ref.clone(), true, None);
        assert!(kernel.selected_native_timer_owners.is_empty());
        assert!(
            kernel
                .state
                .access_native_timer(&timer_ref, false)
                .is_none()
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn selected_native_timer_owner_exit_retires_prepared_and_published_payloads() {
        let mut kernel = claimed_kernel();
        let owner = kernel.spawn_resident(SpawnOpts::default());
        let generation = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&owner)
            .expect("the timer owner has one live generation");
        let published_ref = kernel.state().reserve_selected_timer_ref();
        let prepared_ref = kernel.state().reserve_selected_timer_ref();

        kernel.accept_selected_native_timer_source(
            owner.clone(),
            generation,
            published_ref.clone(),
            SelectedNativeTimerDestination::Pid(owner.clone()),
            60_000,
            SelectedHostSendSource::from_typed(42_i64),
            false,
            true,
            None,
        );
        drive_selected_native_timer_source(&mut kernel);
        kernel.commit_selected_native_timer(owner.clone(), generation, published_ref.clone());
        drive_selected_native_timer_source(&mut kernel);

        kernel.accept_selected_native_timer_source(
            owner.clone(),
            generation,
            prepared_ref.clone(),
            SelectedNativeTimerDestination::Pid(owner.clone()),
            60_000,
            SelectedHostSendSource::from_typed(43_i64),
            false,
            true,
            None,
        );
        drive_selected_native_timer_source(&mut kernel);
        assert_eq!(kernel.selected_native_timer_owners.len(), 1);
        assert_eq!(kernel.prepared_selected_native_timers.len(), 1);

        kernel.exit_process(&owner, ExitReason::Kill);
        // Kill settles its exact terminal immediately, including both timer
        // ownership phases; no synthetic retry is needed after physical close.

        assert!(!kernel.contains_resident(&owner));
        assert!(kernel.selected_native_timer_owners.is_empty());
        assert!(kernel.prepared_selected_native_timers.is_empty());
        assert!(
            kernel
                .state
                .access_native_timer(&published_ref, false)
                .is_none()
        );
        assert!(
            kernel
                .state
                .access_native_timer(&prepared_ref, false)
                .is_none()
        );
    }
}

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
