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
//! - `unsafe-arena` forwards opt-in arena implementations used by the GC,
//!   mailbox, and error layers. It is off by default and does not change
//!   public semantics. Without it, the crate forbids unsafe Rust.
//! - `fault-inject` enables test hooks for forcing narrow race windows. It is
//!   not a production behavior switch.
//! - `test-observability` enables maintainer-only stopped-table message-path and
//!   physical-authority counters. It is off by default and adds no feature-off
//!   hot-path work.

#![cfg_attr(not(feature = "unsafe-arena"), forbid(unsafe_code))]

pub mod alias_registry;
#[cfg(feature = "test-observability")]
pub mod authority_observation;
mod dist_spawn_cleanup_limit;
pub mod inbox;
pub mod inbox_directory;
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

/// Record one successful BEAM selective-receive removal when observation is on.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
#[macro_export]
macro_rules! observe_selective_receive_removal {
    ($table:expr, $removed:expr) => {
        if $removed {
            $table.record_selective_receive_removal()
        }
    };
}

#[cfg(not(feature = "test-observability"))]
#[doc(hidden)]
#[macro_export]
macro_rules! observe_selective_receive_removal {
    ($table:expr, $removed:expr) => {};
}
pub mod name_registry;
mod pending;
mod pending_work_limits;
mod pid_directory;
mod pid_gen;
mod pid_route;
mod process;
pub mod process_bif;
mod process_limit;
mod process_services;
mod resident_ops;
mod resident_owner;
pub mod signal_queue;
mod signals;
mod table;

pub use alias_registry::{AliasRegistry, AliasTarget, CompletionSender, SharedAliasRegistry};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use alias_registry::{
    SelectedChannelAliasReservation, SelectedEvalCompletion, SelectedProcessAliasReservation,
    SelectedProcessAliasReservationRejection, reserve_selected_channel_alias,
    reserve_selected_process_alias,
};
pub use dist_spawn_cleanup_limit::{
    DistributedSpawnCleanupLimit, DistributedSpawnCleanupLimitError,
};
// Re-exported: `KernelMask` is already part of the public API via the
// `ProcessFlags::kernel_mask` field; naming the PG/NODES/SIGNALS bits (e.g. from
// the scheduler's fiber effect arms) should not require a `dreamvm-bif-traits`
// edge on every consumer.
pub use dreamvm_bif_traits::KernelMask;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use inbox::InboxEntry;
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
pub use inbox::InboxProducer;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use inbox::StagedMsgToken;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use inbox::TakeMatching;
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use inbox::{
    ArrivalIngress, ArrivalOwnerClaim, ArrivalWakeClaim, ArrivalWakeNotice,
    GuardedResidentRootlessStagedPublication, GuardedResidentStagedDrain,
    GuardedResidentStagedFront, GuardedResidentStagedPublication, OwnerLocalArrivalCommit,
    PreparedArrivalOwnerAction, PreparedOwnerLocalArrivalBatch,
    ResidentRootlessStagedFrontPreparation, ResidentStagedFrontPreparation,
    RoutedArrivalOwnerClaim,
};
pub use inbox::{Inbox, StagedEntry, StagedSignal};
#[doc(hidden)]
pub use inbox::{InboxFragmentRootAuthority, InboxRootKind};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use inbox::{
    InboxMessageInsertionReservation, InboxMessageInsertionReservationRejection,
    InboxMessageTokenPurpose, InboxSeqTraceTokenMetadata,
};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use inbox::{
    OwnedSeqTraceToken, PreparedResidentInboxPublication, PreparedResidentPortExitReason,
    PreparedResidentSignalPublication, PreparedSchedulerResidentInboxPostcommitPublication,
    PrevalidatedResidentCallTracePublication, PrevalidatedResidentInboxPublication,
    PrevalidatedResidentSendTracePublication, PrevalidatedResidentSeqTraceReceivePublication,
    PrevalidatedResidentSeqTraceSendPublication, PrevalidatedResidentSignalPublication,
    ResidentCallTraceRecipe, ResidentCallTraceRecipeFailure, ResidentExceptionFromTraceRecipe,
    ResidentExitTraceRecipe, ResidentExitTraceRecipeFailure,
    ResidentInboxPublicationCreditRejection, ResidentInboxPublicationInstallFailure,
    ResidentInboxPublicationPreparationError, ResidentInboxPublicationReservationRejection,
    ResidentOwnedSendPayload, ResidentReceiveCandidate, ResidentReceiveCandidateRejection,
    ResidentSendTraceOperation, ResidentSendTraceRecipe, ResidentSendTraceRecipeFailure,
    ResidentSendTraceTarget, ResidentSeqTraceReceiveRecipe, ResidentSeqTraceReceiveRecipeFailure,
    ResidentSeqTraceSendReceiver, ResidentSeqTraceSendRecipe, ResidentSeqTraceSendRecipeFailure,
    ResidentSignalPublicationPreparationError, ResidentSignalPublicationRecipe,
    ResidentSignalRecipeRejection, ResidentStagedMessage, ResidentStagedSignal,
    ResidentSystemTaskReplyRecipe, ResidentSystemTaskReplyRecipeFailure,
    SchedulerResidentInboxPostcommitPublication, SelectedInboundDistExitReasonKind,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use inbox::{PrepareExitError, PreparedExitSignals};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use inbox::{
    PrevalidatedResidentStagedPublication, ResidentInboxPublicationRetry,
    ResidentRootlessStagedPublicationPreparationFailure,
    ResidentStagedPublicationPreparationFailure,
};
#[doc(hidden)]
pub use inbox_directory::InboxDirectory;
#[doc(hidden)]
pub use live_set::DirectoryGeneration;
#[doc(hidden)]
pub use live_set::RouteEpoch;
pub use live_set::{LiveSet, SharedLiveSet};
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
    PidMigrationError, PidReserveError, PidRouteUpdateError, PreparedRuntimeInitialRoute,
    ResidentCloseClaim, ResolvedPidRoute, ResolvedPidRouteSourcePhase, ResolvedPidRouteState,
};
#[cfg(feature = "test-observability")]
#[doc(hidden)]
pub use pid_directory::{PidLifecycleObservation, PidMigrationObservation};
pub use pid_gen::{PidAllocationError, PidGenerator};
#[doc(hidden)]
pub use pid_route::{PidRouteRelation, RoutedPidSignal, RoutedPidSignalError};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use process::PendingInternalSystemCodeCheck;
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use process::PreparedPortMonitorOrigin;
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
pub use process::PreparedSpawnParent;
pub use process::{
    AliasMonitorMode, CodePin, DebugFuture, ExitStatusReason, FiberCallTarget, FiberDeliver,
    FiberPark, GcInfoSnapshot, GcRequest, MonitorNodesOpts, NodeTypeOpt, OutgoingMonitorTarget,
    PendingApplyFun, PendingIntrospect, PendingPurgeCompletion, PendingPurgePurpose,
    PendingPurgeScan, PendingSystemCodeCheck, PendingSystemGc, PortMonitorOut, Process,
    ProcessFlags, ProcessPriority, ProcessStatus, PurgeReturnShape, ResidentMessageAdmission,
    SpawnDefaults, SpawnDefaultsStore, SpawnIntent, SpawnOpts, TrapFuture,
    clear_scheduler_bindings, record_scheduler_binding, scheduler_bind_type_atom_name,
    scheduler_bind_type_is_set, scheduler_bindings, set_scheduler_bind_type, set_time_warp_mode,
    set_trace_control_word, time_warp_mode_atom_name, trace_control_word,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
pub use process::{
    DetachedProcessRootAuthority, OpaqueCaptureMigrationRequiresCompileProof,
    OpaqueProcessRootAuthority, ProcessGcRootParts,
};
#[doc(hidden)]
pub use process::{IntrospectReplyCell, IoReplyCell};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use process::{MailboxAwaitResolution, MailboxAwaitState, MsgToken, SeqTraceToken};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use process::{
    ProcessAdmission, ProcessExecutionRootCounts, ProcessExecutionRootKind,
    ProcessSelectedExecutionRootCensus, ResidentSignalFoldAdmission, ResidentSignalFoldMessagePlan,
    ResidentSignalFoldReason, ResidentSignalFoldRequest, ResidentSignalFoldSnapshot,
    SelectedMailboxAwaitAdmission, SelectedMailboxAwaitAdmissionFailure,
    SelectedMailboxAwaitAdmissionFailureReason, SelectedMailboxAwaitCleanup,
    SelectedMailboxAwaitCleanupSnapshot, SelectedMailboxAwaitPhase,
    SelectedMailboxAwaitResumeEvent, SelectedProcessInfoSnapshot, SelectedProcessInfoStatus,
};
#[doc(hidden)]
pub use process::{ProcessHeapObservation, ProcessRareState};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use process::{
    ResidentIoReply, SelectedPendingSystemTask, SelectedProcessInfoSeqTraceSnapshot,
    SelectedTasklessIntrospectSourcePartition,
};
#[cfg(feature = "term-heap-kernel-migration")]
pub use process_bif::{
    ProcessBifContext, ProcessBifIndex, ProcessBifLiveness, SelectedDistSpawnAdmission,
    SelectedDistSpawnOwnedRoles, SelectedDistSpawnPublication, SelectedDistSpawnReady,
    SelectedDistSpawnTicket, SelectedDistSpawnTicketOutcome, SelectedDistSpawnTicketProducer,
    SelectedIntrospectRequest, SelectedProcessBifEffect, SelectedProcessBifFn,
    SelectedProcessBifRegistration, SelectedProcessFlag, SelectedTraceDeliveredRequest,
    SelectedTraceDeliveredTarget, SelectedLocalSpawnAliasMode, SelectedLocalSpawnLink,
    SelectedLocalSpawnMonitor, SelectedLocalSpawnRequest, SelectedSpawnTagPath,
};
pub use process_bif::{ProcessBifFn, ProcessBifRegistration};

/// Emit one selected process-BIF item when the resident boundary is active.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[macro_export]
macro_rules! __dreamvm_selected_process_bif {
    ($($item:tt)*) => { $($item)* };
}

/// Discard selected process-BIF items outside the resident boundary.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __dreamvm_selected_process_bif {
    ($($item:tt)*) => {};
}

#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use inbox::RetiredSelectedSystemTaskRequest;
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use inbox::{RetiredSelectedIntrospectRequest, SelectedIntrospectSourceRetirement};
pub use process_limit::{ProcessLimit, ProcessLimitError};
pub use process_services::ProcessServices;
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use resident_ops::ProcessTermContext;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use resident_ops::ResidentInfoSnapshot;
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use resident_ops::ResidentWritableAppendFailure;
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use resident_ops::SelectedInternalSystemTaskAdmission;
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use resident_ops::SelectedIntrospectSignalAdmission;
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use resident_ops::{AliasReceiveSnapshot, ResidentExitSignalOutcome};
pub use resident_ops::{
    AtomTable as ResidentAtomTableCallback, CurrentResident,
    ExportLookupCallback as ResidentExportLookupCallback,
    IdentityDomain as ResidentIdentityDomainCallback, NativeResidentSnapshot, PreparedReceiveTrace,
    ResidentCallbackBackend, ResidentCallbacks, ResidentExecutionSnapshot, ResidentExitWatch,
    ResidentOps, ResidentSemanticCallbacks, SeqTraceFlag,
    TraceCodeBarrierCallback as ResidentTraceCodeBarrierCallback,
    TraceMatchSpecValidatorCallback as ResidentTraceMatchSpecValidatorCallback,
    VisitProcess as ResidentVisitProcess, VisitProcessByKey as ResidentVisitProcessByKey,
    VisitProcessByKeyMut as ResidentVisitProcessByKeyMut,
    VisitProcessMut as ResidentVisitProcessMut,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
pub use resident_ops::{
    NativeSpawnAuthority, NativeSpawnerCallback as ResidentNativeSpawnerCallback,
};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use resident_ops::{
    PreparedResidentFiberReceiveRemoval, PreparedResidentReceiveRemoval,
    ResidentFiberReceiveMatchKind, ResidentFiberReceivePreparation,
    ResidentFiberReceivePreparationFailure, ResidentFiberReceiveSelection,
    ResidentMailboxAwaitPreparation, ResidentMailboxAwaitPreparationFailure,
    ResidentMailboxAwaitProjectionFailure, ResidentMailboxAwaitReceiveTracePreparationFailure,
    ResidentOwnedSendSourcePreparationFailure, ResidentReceiveRemovalPreparationFailure,
    ResidentSendAuthoredTargetSource, ResidentSendSeqTraceEffect, ResidentSendSourceDetachProgress,
    ResidentSendSourceDetachRequest, ResidentSendSourceDetachSession,
    ResidentSendSourcePreparationFailure, ResidentSendSources,
};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use resident_ops::{
    PreparedResidentInetControlForward, ResidentInetControlMailboxPreparation,
    ResidentInetControlMailboxPreparationFailure, ResidentNativeMailboxDetachRequest,
    ResidentNativeMailboxDetachSession,
};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use resident_ops::{ResidentHibernate3ArgumentFailure, ResidentHibernate3ArgumentShape};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use resident_ops::{ResidentNativeMailboxTakeFailure, ResidentNativeMailboxTermScope};
#[doc(hidden)]
pub use resident_owner::ResidentOwner;
pub use signal_queue::{MonitorObject, Signal, SystemTaskKind};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use signal_queue::{ResidentSignalExitOrigin, ResidentSignalRoot};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use signals::{ExitDelivery, ExitEnvelope};
pub use signals::{ExitReason, MonitorRef, SignalDispatch};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use table::PendingDistSend;
/// Rustler `enif_send` prepare/trace/commit compatibility token.
///
/// DREAM-native code should use [`ProcessTable::deliver_send`] for BEAM send
/// semantics or the public native-process messaging APIs.
#[doc(hidden)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use table::PreparedNifSend;
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
pub use table::exit_process;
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
    BadSpawnOpt, DistExitTarget, DistMonitorTarget, DistSendTarget, DistSpawnCleanupRegistry,
    DistSpawnCleanupState, DistSpawnLinkOutcome, DistSpawnOptions, DistSpawnOutcome,
    DistSpawnReplyAction, DistSpawnReplyInput, DistSpawnReplyOutcome, DistSpawnReplyResult,
    DistSpawnReplyState, FastSend, LocalPidKey, NameRegError, NameRegistrationFailure,
    OffVmRemoteAction, OffVmRemoteChannelTarget, PendingDistDemonitor, PendingDistExit,
    PendingDistLink, PendingDistLinkExit, PendingDistLinkExitDrain, PendingDistMonitor,
    PendingDistNameMonitorBind, PendingDistRelationshipNoproc, PendingDistSpawnLink,
    PendingDistSpawnMonitor, PendingDistSpawnReply, PendingDistSpawnRequest, PendingDistUnlink,
    PendingOffVmRemoteChannelDemonitor, PendingOffVmRemoteChannelMonitor, ProcessSnapshot,
    ProcessState, ProcessTable, RegName, SendError, SpawnLimitError,
};
#[doc(hidden)]
pub use table::{
    OutboundDistributionRootAuthority, ProcessStateDetachedRootAuthority,
    ProcessStateRootAuthorities, ProcessTableDetachedRootAuthority, ProcessTableRootAuthorities,
    ReservedProcess, ResidentRetirement, ResidentStateClose, RuntimeAdmissionMismatch,
    RuntimePidPublication, RuntimeResidentCandidate, RuntimeResidentPhase,
};
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use table::{
    PendingOwnedDistSend, PreparedDistNameMonitorBindFailure, PreparedDistRelationshipNoproc,
    PreparedOwnedDistExitAdmission, PreparedOwnedDistSendAdmission,
    PreparedResidentCallTraceFailure, PreparedResidentDeliveryRoute,
    PreparedResidentExitTraceFailure, PreparedResidentPortExit, PreparedResidentPortExitCommit,
    PreparedResidentPortExitDelivery, PreparedResidentPostleaseReconcile,
    PreparedResidentSendTraceFailure, PreparedResidentSeqTraceReceiveFailure,
    PreparedResidentSeqTraceSendFailure, PreparedResidentSignalDelivery,
    PreparedResidentSystemTaskReplyFailure, PreparedSelectedChannelMonitorDown,
    PreparedSelectedDistDemonitorAdmission, PreparedSelectedDistLinkAdmission,
    PreparedSelectedDistMonitorAdmission, PreparedSelectedDistSpawnLateReply,
    PreparedSelectedDistSpawnReply, PreparedSelectedDistUnlinkAdmission, PreparedSelectedOwnerExit,
    ResidentPostleaseReconcileCause, SelectedDistSpawnReplyAdmission, SelectedExitTraceRequest,
    SelectedFiberEvalFreshRootAuthority, SelectedFiberResolverFreshRootAuthority,
    SelectedInboundAliasExitTarget, SelectedMonitoredChannelAliasAdmissionFailure,
    SelectedOwnerExitDetachRequest, SelectedOwnerExitDetachedTerms, SelectedOwnerExitPrepareError,
    SelectedOwnerExitReasonReplacementFailure, SelectedOwnerExitSupplementalRoles,
    SelectedRustHostAttachmentReason, SelectedRustHostCallbackReason, SelectedStartupCloseReason,
    commit_prepared_resident_port_exit, commit_prepared_resident_signal_delivery,
    commit_prepared_selected_owner_exit_lifecycle, commit_selected_owner_exit,
    contain_prepared_selected_owner_exit, prepare_selected_owner_exit,
};
