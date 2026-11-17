//! BEAM process lifecycle and process-to-process coordination.
//!
//! This crate owns each process's lifecycle record, heap, unified inbox,
//! flags, links, monitors, timers, and native park state. [`ProcessState`]
//! supplies the resident-independent authority production schedulers compose
//! with their resident Store. [`ProcessTable`] is the standalone reference
//! composition of those process semantics.
//!
//! Most application authors do not use this crate directly. The application
//! API called `Node` is provided by `dreamvm-native` and is obtained from
//! `Vm::node()`. `dreamvm-process` is for runtime integrations that also own
//! the scheduler drive loop and the interpreter; the stock `dreamvm`
//! executable is currently that integration.
//!
//! # Example
//!
//! A process table is the standalone process-layer reference owner.
//! Constructing one performs no I/O. Reserve and publish a process explicitly
//! when the execution owner is ready; send, link, monitor, and exit then run
//! as synchronous operations over the table's resident records.
//!
//! ```no_run
//! use std::sync::Arc;
//!
//! use dreamvm_atom_table::AtomTable;
//! use dreamvm_process::{ProcessTable, SpawnOpts};
//!
//! let atoms = Arc::new(AtomTable::default());
//! let mut table = ProcessTable::new(atoms);
//!
//! // Reservation is private and fallible. Publication is allocation-free and
//! // makes the complete standalone lifecycle record visible.
//! let child = table.reserve_direct_process(SpawnOpts::default())?;
//! let child_pid = child.publish(&mut table);
//! assert!(table.contains(&child_pid));
//! # Ok::<(), dreamvm_process::SpawnLimitError>(())
//! ```
//!
//! # Background
//!
//! A BEAM process is a lightweight, isolated task with its own heap and a
//! mailbox. Processes coordinate purely by sending messages and by forming
//! links and monitors that propagate exit conditions. `dreamvm-process`
//! holds the data that makes that work, the lifecycle record and the
//! arrival-ordered [`Inbox`], but it does not execute bytecode and does not
//! own run queues. The interpreter (`dreamvm-interp`) owns registers,
//! instruction pointers, and call stacks; the scheduler (`dreamvm-sched`)
//! composes that execution state with the lifecycle record here and decides
//! when a process runs. Keeping execution above this layer also lets the
//! native-process runtime reuse the same process ownership model.
//!
//! Each [`Process`] carries a single arrival-ordered [`Inbox`] holding
//! messages and typed signals (`Exit`, `Down`, `Monitor`, `Link`, `Unlink`)
//! in one queue. Signals are drained before the message scan and a converted
//! signal-message folds in at its arrival slot, not the tail, so signals and
//! messages interleave in arrival order, matching OTP's single outer queue.
//! Signal conversion rules and drain decision tables live in the
//! `signal_queue` module.
//!
//! # Main entry points
//!
//! - [`ProcessState`]: resident-independent names, aliases, timers, placement,
//!   and cross-owner process coordination.
//! - [`ProcessTable`]: the standalone reference backend for complete process
//!   lifecycle operations.
//! - [`Process`]: the per-process lifecycle record (heap, inbox, flags,
//!   links, monitors, status).
//! - [`Inbox`]: the arrival-ordered message and signal queue.
//! - [`PidGenerator`]: thread-safe local pid allocation with node creation.
//! - [`Signal`]: the typed process-signal enum and drain decisions.
//! - [`NameRegistry`] / [`AliasRegistry`] / [`LiveSet`]: the node-wide
//!   shared registries installed across sibling tables.
//!
//! # Related crates
//!
//! Identity types (`Pid`, `Ref`, `Port`, `Atom`) are canonical in
//! `erly-symbols`; `dreamvm-term` supplies the packed in-VM representation,
//! and this crate wraps them rather than defining parallel identity types.
//! Execution lives in `dreamvm-interp`; scheduling and async drivers in
//! `dreamvm-sched`; the embedding facade in `dreamvm-native`.
//!
//! # Runtime stance and limitations
//!
//! This crate is sans-I/O and has no Tokio dependency. Synchronization is
//! limited to the shared registries, atomics, and staged-delivery structures
//! needed by sibling scheduler owners. Async runtimes, transport drivers, run
//! queues, and interpreter execution stay above this layer.
//!
//! Feature flags:
//!
//! - `fault-inject` enables test hooks for forcing narrow race windows. It is
//!   not a production behavior switch.
//! - `test-observability` enables maintainer-only stopped-table message-path and
//!   physical-authority counters. It is off by default and adds no feature-off
//!   hot-path work.

#![forbid(unsafe_code)]

pub mod alias_registry;
#[cfg(feature = "test-observability")]
pub mod authority_observation;
#[doc(hidden)]
pub mod clock_monitor;
mod dist_signal;
mod dist_spawn_cleanup_limit;
mod identity_index;
pub mod inbox;
pub mod inbox_directory;
mod literal_release;
pub mod live_set;
#[cfg(feature = "test-observability")]
pub mod message_observation;

/// Record one BEAM selective-receive candidate peek when observation is on.
///
/// This hidden macro lets the interpreter share the process crate's feature
/// decision. Its feature-off expansion is empty, so ordinary builds do not
/// retain a counter call or evaluate either argument.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
#[macro_export]
macro_rules! observe_selective_receive_scan {
    (optional $ctx:expr, $found:expr) => {
        if let Some(ctx) = $ctx {
            ctx.resident_ops.record_selective_receive_scan($found)
        }
    };
    ($table:expr, $found:expr) => {
        $table.record_selective_receive_scan($found)
    };
}

#[cfg(not(feature = "test-observability"))]
#[doc(hidden)]
#[macro_export]
macro_rules! observe_selective_receive_scan {
    (optional $ctx:expr, $found:expr) => {};
    ($table:expr, $found:expr) => {};
}

pub mod name_registry;
mod pending;
mod pending_work_limits;
#[doc(hidden)]
pub use dreamvm_resources::{
    OwnedSeqTraceToken, ResidentSeqTraceMetadata, SeqTraceFlag, SeqTraceGenerationStamp,
    SeqTraceResetGeneration, SeqTraceSender,
};
mod pid_directory;
mod pid_gen;
mod pid_route;
mod process;
pub mod process_bif;
mod process_limit;
mod process_services;
mod resident_ops;
mod resident_owner;
#[doc(hidden)]
pub mod selected_message_trace_roots;
mod selected_trace_change;
pub mod signal_queue;
mod signals;
#[doc(hidden)]
pub mod yielding_roots;
#[doc(hidden)]
pub use selected_trace_change::{
    SelectedTraceAssociationProbe, SelectedTraceChangeAck, SelectedTraceChangeContinuation,
    SelectedTraceChangeProbe, SelectedTraceChangeRequest, SelectedTraceChangeWait,
};
mod table;

pub use alias_registry::{AliasRegistry, AliasTarget, CompletionSender, SharedAliasRegistry};

#[doc(hidden)]
pub use alias_registry::{
    SelectedChannelAliasReservation, SelectedEvalCompletion, SelectedProcessAliasReservation,
    SelectedProcessAliasReservationRejection, reserve_selected_channel_alias,
    reserve_selected_process_alias, reserve_selected_process_alias_options,
};
pub use dist_spawn_cleanup_limit::{
    DistributedSpawnCleanupLimit, DistributedSpawnCleanupLimitError,
};
// Re-exported: `KernelMask` is already part of the public API via the
// `ProcessFlags::kernel_mask` field; naming the PG/NODES/SIGNALS bits (e.g. from
// the scheduler's fiber effect arms) should not require a `dreamvm-bif-traits`
// edge on every consumer.
pub use dreamvm_bif_traits::KernelMask;

#[doc(hidden)]
pub use inbox::{
    ArrivalIngress, ArrivalOwnerClaim, ArrivalOwnerTransferFence, ArrivalWakeClaim,
    ArrivalWakeNotice, GuardedResidentRootlessStagedPublication, GuardedResidentStagedDrain,
    GuardedResidentStagedFront, GuardedResidentStagedPublication, OwnerLocalArrivalCommit,
    PreparedArrivalOwnerAction, PreparedOwnerLocalArrivalBatch, PreparedOwnerLocalArrivalStorage,
    PreparedOwnerLocalArrivalStorageError, ResidentRootlessStagedFrontPreparation,
    ResidentStagedFrontPreparation, RoutedArrivalOwnerClaim,
};
pub use inbox::{Inbox, StagedEntry, StagedSignal};
#[doc(hidden)]
pub use inbox::{InboxFragmentRootAuthority, InboxRootKind};
#[doc(hidden)]
pub use inbox::{
    InboxLiteralMessageCarrier, InboxMessageConversionCandidate, InboxMessageDataMode,
};

#[doc(hidden)]
pub use inbox::{
    InboxMessageInsertionReservation, InboxMessageInsertionReservationRejection,
    InboxMessageTokenPurpose, PreparedOwnerLocalAliasSignal, PreparedOwnerLocalDirectMessage,
};

#[doc(hidden)]
pub use inbox::{
    PreparedResidentInboxPublication, PreparedResidentPortExitReason,
    PreparedResidentSignalPublication, PreparedSchedulerResidentInboxPostcommitPublication,
    PrevalidatedResidentBuiltTermPublication, PrevalidatedResidentCallTracePublication,
    PrevalidatedResidentExitTracePublication, PrevalidatedResidentInboxPublication,
    PrevalidatedResidentSendTracePublication, PrevalidatedResidentSeqTraceReceivePublication,
    PrevalidatedResidentSeqTraceSendPublication, PrevalidatedResidentSignalPublication,
    ResidentCallTraceParts, ResidentCallTraceRecipe, ResidentCallTraceRecipeFailure,
    ResidentExitTraceParts, ResidentExitTraceRecipe, ResidentExitTraceRecipeFailure,
    ResidentInboxPublicationCreditRejection, ResidentInboxPublicationInstallFailure,
    ResidentInboxPublicationPreparationError, ResidentInboxPublicationReservationRejection,
    ResidentOwnedSendPayload, ResidentReceiveCandidate, ResidentReceiveCandidateRejection,
    ResidentSendTraceOperation, ResidentSendTraceParts, ResidentSendTraceRecipe,
    ResidentSendTraceRecipeFailure, ResidentSendTraceTarget, ResidentSeqTraceReceiveParts,
    ResidentSeqTraceReceiveRecipe, ResidentSeqTraceReceiveRecipeFailure, ResidentSeqTraceSendParts,
    ResidentSeqTraceSendReceiver, ResidentSeqTraceSendRecipe, ResidentSeqTraceSendRecipeFailure,
    ResidentSignalPublicationPreparationError, ResidentSignalPublicationRecipe,
    ResidentSignalRecipeRejection, ResidentStagedMessage, ResidentStagedSignal,
    ResidentSystemTaskReplyParts, ResidentSystemTaskReplyRecipe,
    ResidentSystemTaskReplyRecipeFailure, SchedulerResidentInboxPostcommitPublication,
    SelectedInboundDistExitReasonKind,
};

#[doc(hidden)]
pub use inbox::{
    PrevalidatedResidentStagedPublication, ResidentInboxPublicationRetry,
    ResidentRootlessStagedPublicationPreparationFailure,
    ResidentStagedPublicationPreparationFailure,
};
#[doc(hidden)]
pub use inbox_directory::InboxDirectory;
#[doc(hidden)]
pub use literal_release::{
    LiteralReleaseCompletion, LiteralReleaseCompletionReceipt, LiteralReleaseTarget,
    RuntimeLiteralPublisherGuard, RuntimeLiteralReleaseAttempt, RuntimeLiteralReleaseFanout,
    RuntimeLiteralReleaseKind, RuntimeLiteralReleaseQueue, RuntimeLiteralReleaseReservation,
};
#[doc(hidden)]
pub use live_set::RouteEpoch;
pub use live_set::{CapturedPidTarget, LiveSet, SharedLiveSet};
#[doc(hidden)]
pub use live_set::{DirectoryGeneration, PreparedResidentSendCopyAcceptance};
pub use name_registry::{NameRegistry, SharedNameRegistry};
#[doc(hidden)]
pub use pending::{PendingMessage, PendingMessageTracker};
pub use pending_work_limits::{
    PendingWorkDefaultsStore, PendingWorkKind, PendingWorkLimit, PendingWorkLimitError,
    PendingWorkLimits,
};
#[doc(hidden)]
pub use pid_directory::{
    ExactRouteKey, FreshPidReservation, PendingSpawnActivation, PidActivationError, PidDirectory,
    PidLifecycleReserveFailure, PidMigration, PidMigrationError, PidReserveError,
    PidRouteUpdateError, PreparedPidMigrationActivation, PreparedPidMigrationRestoration,
    PreparedRuntimeInitialRoute, ResidentCloseClaim, ResidentGenerationClaim, ResolvedPidRoute,
    ResolvedPidRouteSourcePhase, ResolvedPidRouteState,
};
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub use pid_directory::{PidLifecycleObservation, PidMigrationObservation};
pub use pid_gen::{PidAllocationError, PidGenerator};
#[doc(hidden)]
pub use pid_route::{PidRouteRelation, RoutedPidSignal, RoutedPidSignalError};

#[doc(hidden)]
pub use process::{
    MessageQueueDataConversionScanState, MessageQueueDataConversionStep,
    MessageQueueDataConversionWork, PendingInternalSystemCodeCheck, PendingInternalSystemTask,
    PendingMessageQueueDataConversion, PendingPersistentLiteralRelease,
    PersistentLiteralReleaseDependency, PersistentLiteralReleaseNativePhase,
    PersistentLiteralReleaseScanState, PreparedInternalSystemCodeChecks,
    PreparedMessageQueueDataConversion,
};

#[doc(hidden)]
pub use inbox::{
    InboxMessageConversionPrepareError, PreparedInboxMessageQueueDataConversion,
    PreparedInboxMessageQueueDataConversionCommit,
};

#[doc(hidden)]
pub use process::{
    PreparedPortMonitorOrigin, PreparedSelectedSuspendHold, PreparedSelectedSuspendOrigin,
    RecipientBifTimerCohort, ResidentBifTimer, SelectedSuspendRejection,
};

pub use process::{
    AliasMonitorMode, CodePin, DebugFuture, ExitStatusReason, FiberCallTarget, FiberDeliver,
    FiberPark, GcInfoSnapshot, GcRequest, MonitorNodesOpts, NodeTypeOpt, OutgoingMonitorTarget,
    PendingIntrospect, PendingPurgeCompletion, PendingPurgePurpose, PendingPurgeScan,
    PendingSystemCodeCheck, PendingSystemGc, PortMonitorOut, Process, ProcessFlags,
    ProcessPriority, ProcessStatus, PurgeReturnShape, ResidentMessageAdmission, SpawnDefaults,
    SpawnDefaultsStore, SpawnIntent, SpawnOpts, TrapFuture,
};

#[doc(hidden)]
pub use process::{IntrospectReplyCell, IoReplyCell};

#[doc(hidden)]
pub use process::{
    DeferredMessageEntry, DeferredMonitorFlushRetirement, PendingSystemTaskIdMaterialization,
    PendingSystemTaskPreparationRejection, PendingSystemTaskRequestId,
    PreparedDeferredMonitorFlush, ProcessAdmission, ProcessExecutionRootCounts,
    ProcessExecutionRootKind, ProcessOwnerRollbackStorage, ProcessOwnerTransfer,
    ProcessOwnerTransferStorage, ProcessSelectedExecutionRootCensus, ResidentSignalFoldAdmission,
    ResidentSignalFoldMessagePlan, ResidentSignalFoldReason, ResidentSignalFoldRequest,
    ResidentSignalFoldSnapshot, ResidentSignalFoldSource, SavedCallEvent,
    SelectedMailboxAwaitAdmission, SelectedMailboxAwaitAdmissionFailure,
    SelectedMailboxAwaitAdmissionFailureReason, SelectedMailboxAwaitAdmissionInverse,
    SelectedMailboxAwaitAdmissionTransfer, SelectedMailboxAwaitCleanup,
    SelectedMailboxAwaitCleanupSnapshot, SelectedMailboxAwaitPhase,
    SelectedMailboxAwaitResumeEvent, SelectedProcessInfoFields, SelectedProcessInfoLink,
    SelectedProcessInfoSnapshot, SelectedProcessInfoStatus,
};
#[doc(hidden)]
pub use process::{ProcessHeapObservation, ProcessRareState};
#[doc(hidden)]
pub use process::{SignalInvocationCharge, SignalInvocationLimit};

#[doc(hidden)]
pub use process::{
    FastSpawnArg, FastSpawnArgs, PortableZeroEnvFun, PreparedResidentSeqTraceSend, ResidentIoReply,
    SelectedPendingReceiveTrace, SelectedPendingSystemTask, SelectedProcessInfoSeqTraceSnapshot,
    SelectedTasklessIntrospectSourcePartition, SpawnIntentArgs,
};

pub use process_bif::{
    ProcessBifContext, ProcessBifIndex, ProcessBifLiveness, ProcessBifRegistration,
    SelectedDistSpawnAdmission, SelectedDistSpawnOwnedRoles, SelectedDistSpawnPublication,
    SelectedDistSpawnReady, SelectedDistSpawnTicket, SelectedDistSpawnTicketOutcome,
    SelectedDistSpawnTicketProducer, SelectedIntrospectRequest, SelectedLoaderFileSource,
    SelectedLocalSpawnAliasMode, SelectedLocalSpawnLink, SelectedLocalSpawnMonitor,
    SelectedLocalSpawnReply, SelectedLocalSpawnRequest, SelectedNativeSpawnRequest,
    SelectedProcessApply, SelectedProcessApplyContinuation, SelectedProcessBifEffect,
    SelectedProcessBifFn, SelectedProcessFlag, SelectedProcessInfoTarget,
    SelectedProcessSuspensionOperation, SelectedSpawnTagPath, SelectedTraceDeliveredRequest,
    SelectedTraceDeliveredTarget,
};

/// Emit one selected process-BIF item when the resident boundary is active.
#[doc(hidden)]
#[macro_export]
macro_rules! __dreamvm_selected_process_bif {
    ($($item:tt)*) => { $($item)* };
}

#[doc(hidden)]
pub use inbox::{RetiredSelectedIntrospectRequest, SelectedIntrospectSourceRetirement};
pub use process_limit::{ProcessLimit, ProcessLimitError};
pub use process_services::ProcessServices;

#[doc(hidden)]
pub use resident_ops::ProcessTermContext;
#[doc(hidden)]
pub use resident_ops::{
    FittingOwnerLocalEffect, FittingOwnerLocalEffectResult, FittingOwnerLocalEffects,
    FittingOwnerLocalSendTarget, FittingProcessBifTerminal, FittingTimerTerminal,
};

#[doc(hidden)]
pub use resident_ops::ResidentWritableAppendFailure;

#[doc(hidden)]
pub use resident_ops::LoopRecResidentStep;

#[doc(hidden)]
pub use resident_ops::SelectedSignalAdmission;

pub use resident_ops::{
    AtomTable as ResidentAtomTableCallback, CurrentResident,
    ExportLookupCallback as ResidentExportLookupCallback,
    IdentityDomain as ResidentIdentityDomainCallback, NativeResidentSnapshot,
    ResidentCallbackBackend, ResidentCallbacks, ResidentExecutionSnapshot, ResidentExitWatch,
    ResidentInboxFetchKind, ResidentInboxFetchStep, ResidentInstructionAction, ResidentOps,
    ResidentSemanticCallbacks, ResidentSlotRequests,
    TraceCodeBarrierCallback as ResidentTraceCodeBarrierCallback,
    VisitProcess as ResidentVisitProcess, VisitProcessMut as ResidentVisitProcessMut,
};

#[doc(hidden)]
pub use resident_ops::{
    PreparedResidentFiberReceiveRemoval, PreparedResidentFiberReceiveRemovalTransfer,
    PreparedResidentReceiveRemoval, PreparedResidentReceiveRemovalInverse,
    PreparedResidentReceiveRemovalTransfer, ResidentDetachStep, ResidentFiberReceiveMatchKind,
    ResidentFiberReceivePreparation, ResidentFiberReceivePreparationFailure,
    ResidentFiberReceiveSelection, ResidentMailboxAwaitPreparation,
    ResidentMailboxAwaitPreparationFailure, ResidentMailboxAwaitProjectionFailure,
    ResidentMailboxAwaitReceiveTracePreparationFailure, ResidentNativeSendPaidSources,
    ResidentOwnedSendSourcePreparationFailure, ResidentReceiveRemovalPreparationFailure,
    ResidentSendAuthoredTargetSource, ResidentSendSeqTraceEffect, ResidentSendSourceDetachProgress,
    ResidentSendSourceDetachRequest, ResidentSendSourceDetachSession,
    ResidentSendSourceDetachSessionOwnerRestoreStorage,
    ResidentSendSourceDetachSessionOwnerTransferStorage, ResidentSendSourceDetachSessionTransfer,
    ResidentSendSourceDetachStep, ResidentSendSourcePreparationFailure,
    ResidentSendSourceRetirement, ResidentSendSources,
};

#[doc(hidden)]
pub use resident_ops::{
    PreparedResidentInetControlForward, PreparedResidentInetControlForwardTransfer,
    ResidentInetControlMailboxPreparation, ResidentInetControlMailboxPreparationFailure,
    ResidentNativeMailboxDetachRequest, ResidentNativeMailboxDetachSession,
    ResidentNativeMailboxDetachSessionForward, ResidentNativeMailboxDetachSessionInverse,
    ResidentNativeMailboxDetachSessionTransfer,
};

#[doc(hidden)]
pub use resident_ops::{ResidentHibernate3ArgumentFailure, ResidentHibernate3ArgumentShape};

#[doc(hidden)]
pub use resident_ops::{
    ResidentNativeMailboxTakeFailure, ResidentNativeMailboxTakeOutcome,
    ResidentNativeMailboxTermScope, ResidentNativeMessageKind, ResidentNativeOwnedMatch,
    ResidentNativeSysMetadata,
};
#[doc(hidden)]
pub use resident_owner::ResidentOwner;
pub use signal_queue::{MonitorObject, Signal, SystemTaskKind};

#[doc(hidden)]
pub use signal_queue::{ResidentSignalExitOrigin, ResidentSignalRoot};

pub use signals::{ExitReason, MonitorRef, SignalDispatch};

#[doc(hidden)]
pub use dist_signal::{DistOutboxClaim, DistSignal, DistSignalSeq, Stamped};
/// The two complete removal walks, written once against [`ResidentOwner`].
///
/// Both physical owners of a scheduler's residents run these exact bodies, so
/// the semantics of an exit cannot drift between them. They are exported for
/// the scheduler that owns residents in a slot arena; a `ProcessTable` reaches
/// the same bodies through its own inherent methods. Each body returns a
/// move-only [`ResidentRetirement`] for the physical owner to consume through
/// its concrete table row or run lease.
///
/// Calling either one directly bypasses the resource-owner revocation the
/// scheduler performs before a process is removed. `check-process-exit-callers`
/// is what keeps that sequencing honest.
#[doc(hidden)]
pub use table::remove_process_halted;
pub use table::{
    BadSpawnOpt, DistExitTarget, DistMonitorTarget, DistSendTarget, DistSpawnAbandonRetirement,
    DistSpawnCleanupRegistry, DistSpawnCleanupState, DistSpawnLinkOutcome, DistSpawnOptions,
    DistSpawnReplyAction, DistSpawnReplyInput, DistSpawnReplyOutcome, DistSpawnReplyResult,
    DistSpawnReplyState, LocalPidKey, NameRegError, NameRegistrationFailure, OffVmRemoteAction,
    OffVmRemoteChannelTarget, PendingDistDemonitor, PendingDistExit, PendingDistLink,
    PendingDistLinkExit, PendingDistMonitor, PendingDistNameMonitorBind,
    PendingDistRelationshipNoproc, PendingDistSpawnLink, PendingDistSpawnMonitor,
    PendingDistSpawnReply, PendingDistSpawnRequest, PendingDistUnlink,
    PendingOffVmRemoteChannelDemonitor, PendingOffVmRemoteChannelMonitor, ProcessSnapshot,
    ProcessState, ProcessTable, RegName, SpawnLimitError,
};
#[doc(hidden)]
pub use table::{
    OutboundDistributionRootAuthority, ProcessStateDetachedRootAuthority,
    ProcessStateRootAuthorities, ProcessTableDetachedRootAuthority, ProcessTableRootAuthorities,
    ReservedProcess, ResidentRetirement, ResidentStateClose, RuntimeAdmissionMismatch,
    RuntimePidPublication, RuntimeResidentCandidate, RuntimeResidentPhase,
};

#[doc(hidden)]
pub use table::{
    DeferredTimeOffsetDelivery, PendingDistGroupLeader, PendingOwnedDistSend,
    PreparedDirectPidDeliveryRoute, PreparedDistNameMonitorBindFailure,
    PreparedDistRelationshipNoproc, PreparedLiteralReleaseRoute, PreparedMailboxModeWake,
    PreparedOwnedDistExitAdmission, PreparedOwnedDistSendAdmission,
    PreparedResidentCallTraceFailure, PreparedResidentDeliveryCommit,
    PreparedResidentDeliveryRoute, PreparedResidentExitTraceFailure,
    PreparedResidentLinkDeliveryCommit, PreparedResidentPortExit, PreparedResidentPortExitCommit,
    PreparedResidentPortExitDelivery, PreparedResidentPostleaseReconcile,
    PreparedResidentSendTraceFailure, PreparedResidentSeqTraceReceiveFailure,
    PreparedResidentSeqTraceSendFailure, PreparedResidentSignalDelivery,
    PreparedResidentSystemTaskReplyFailure, PreparedSelectedChannelMonitorDown,
    PreparedSelectedDistDemonitorAdmission, PreparedSelectedDistLinkAdmission,
    PreparedSelectedDistMonitorAdmission, PreparedSelectedDistSpawnLateReply,
    PreparedSelectedDistSpawnReply, PreparedSelectedDistUnlinkAdmission, PreparedSelectedOwnerExit,
    PreparedTimeOffsetDelivery, ResidentPostleaseReconcileCause, SameOwnerMessageArrivalCommitLoan,
    SelectedDistSpawnReplyAdmission, SelectedExitTraceRequest, SelectedFiberEvalFreshRootAuthority,
    SelectedFiberResolverFreshRootAuthority, SelectedInboundAliasExitTarget,
    SelectedMonitoredChannelAliasAdmissionFailure, SelectedOwnerExitDetachRequest,
    SelectedOwnerExitDetachedTerms, SelectedOwnerExitPrepareError,
    SelectedOwnerExitReasonReplacementFailure, SelectedOwnerExitRoutePrepareError,
    SelectedOwnerExitSupplementalRoles, SelectedPreparedExitTrace,
    SelectedRustHostAttachmentReason, SelectedRustHostCallbackReason, SelectedStartupCloseReason,
    commit_prepared_resident_delivery_recover, commit_prepared_resident_link_delivery_with,
    commit_prepared_resident_literal_release_with, commit_prepared_resident_message_delivery_with,
    commit_prepared_resident_port_exit, commit_prepared_resident_signal_delivery,
    commit_prepared_rootless_signal_delivery_with, commit_prepared_selected_owner_exit_lifecycle,
    commit_selected_owner_exit, commit_selected_resident_alias_delivery,
    commit_selected_resident_message_delivery_with, complete_mailbox_mode_wake,
    contain_prepared_selected_owner_exit, enqueue_prepared_time_offset_delivery,
    prepare_selected_owner_exit, prepare_time_offset_delivery, settle_retired_staged_relationships,
};

#[doc(hidden)]
pub use signal_queue::ProcessBooleanQuery;

mod scheduler_bindings;
pub use scheduler_bindings::{
    PreparedSchedulerBinding, SchedulerBindingFailure, SchedulerBindings,
};

#[doc(hidden)]
pub use inbox::RetiredSelectedSystemTaskRequest;

/// Run the owning standalone process-alias fixed-work workload.
///
/// This maintainer entry requires normal libraries without test observers.
///
/// # Panics
///
/// Panics on invalid workload inputs or a violated lifecycle/result contract.
#[cfg(feature = "alias-owner-bench")]
#[doc(hidden)]
pub fn alias_owner_benchmark() {
    #[cfg(any(test, feature = "test-observability"))]
    panic!("alias_owner timing requires ordinary libraries without test observers");
    #[cfg(not(any(test, feature = "test-observability")))]
    table::alias_owner_perf::run();
}

#[doc(hidden)]
pub use table::PreparedResidentTimerPause;

#[doc(hidden)]
pub use table::rearm_recipient_timers;
