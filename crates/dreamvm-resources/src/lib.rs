//! Wrap Rust values as opaque handles that BEAM terms carry by reference, plus
//! the queues, registries, and policy stores DREAM's runtime layers share.
//!
//! [`Resource<T>`] is the typed, reference-counted handle around any
//! `Send + Sync + 'static` value. [`ResourceRef`] (defined in `dreamvm-term` and
//! re-exported here) is the type-erased handle a BEAM term actually stores.
//! Explicit close drops the wrapped value immediately; natural collection drops
//! it when the last typed or erased handle disappears.
//!
//! Most application authors do not use this crate directly. The resource and
//! owner-tracking types are consumed by the embedding facade (`dreamvm-native`)
//! and by BIF, scheduler, and distribution crates. This crate is for runtime
//! integrations that also own the scheduler drive loop and process runtime.
//! The remaining modules are sans-I/O coordination state shared by those
//! layers.
//!
//! # Example
//!
//! A registered resource participates in the host-process-wide
//! `dreamvm:resource_info` live counts. `#[resource]` (in `dreamvm-nif-derive`)
//! generates the trait impl and the type registration; the shape below is what
//! it expands to.
//!
//! ```no_run
//! use std::sync::atomic::AtomicUsize;
//!
//! use dreamvm_resources::{NifResource, Resource};
//!
//! struct Cursor { bytes: Vec<u8> }
//!
//! static CURSOR_COUNT: AtomicUsize = AtomicUsize::new(0);
//!
//! impl NifResource for Cursor {
//!     const RESOURCE_NAME: &'static str = "cursor";
//!     fn live_count() -> &'static AtomicUsize { &CURSOR_COUNT }
//! }
//!
//! let cursor = Resource::new(Cursor { bytes: vec![0, 1, 2] });
//! assert!(!cursor.is_closed());
//!
//! // Borrow the wrapped value under the resource's internal lock.
//! let len = cursor.with_value(|c| c.bytes.len()).expect("resource is live");
//! assert_eq!(len, 3);
//!
//! // Produce the type-erased handle a BEAM term carries.
//! let _handle = cursor.as_resource_ref();
//!
//! // Release the wrapped value now instead of waiting for GC. Surviving
//! // handles observe ResourceError::AlreadyClosed.
//! cursor.close();
//! ```
//!
//! # Background: what a BEAM resource is
//!
//! In OTP, an Erlang NIF resource is an opaque allocation owned by native code
//! that BEAM code holds by reference inside a term. The process-heap garbage
//! collector traces the reference but not the allocation's contents; when the
//! last term referring to it is collected, the native destructor runs. DREAM
//! follows the same boundary: [`Resource<T>`] keeps the typed value in a
//! reference-counted allocation on the system heap, and [`ResourceRef`] is what
//! a process-heap term owns. This keeps resource lifetime independent of moving
//! process arenas while still letting BEAM collection determine the natural
//! lifetime of a handle.
//!
//! # Main entry points
//!
//! - [`Resource<T>`]: typed, cloneable handle with explicit close and borrowed
//!   access.
//! - [`ResourceRef`]: type-erased handle stored in a BEAM term.
//! - [`NifResource`] and [`OnOwnerDown`]: traits a resource type opts into for
//!   live counting and owner-exit cleanup.
//! - [`ResourceOwner`]: VM-scoped process identity captured for owner-tracked
//!   resources.
//! - [`ResourceError`]: typed failures for closed, mismatched, or poisoned
//!   access.
//!
//! The remaining modules ([`blocking_pool`], [`dist_inbox`], [`cross_sched`],
//! [`socket_delivery`], [`runtime_metrics`], [`vm_settings`], and siblings) are
//! sans-I/O stores and queues whose producers and consumers live in different
//! higher-level crates.
//!
//! # Related crates
//!
//! [`ResourceRef`] and the erased resource contract live in `dreamvm-term`; this
//! crate implements and re-exports them. The `#[resource]` derive lives in
//! `dreamvm-nif-derive`. The embedding facade in `dreamvm-native` is what most
//! applications depend on instead of this crate directly.
//!
//! # Runtime stance and limitations
//!
//! Sans-I/O: no sockets, files, scheduling, or `.await`. The crate holds
//! `Mutex`, `Arc`, atomics, and bounded channels only. A workspace-internal
//! native-trap seam may launch a caller-supplied future or blocking closure on
//! an entered Tokio runtime, and [`blocking_pool`] bounds that admission per VM
//! with a bounded standard-worker fallback when no runtime is entered; all
//! drivers, operation-specific results, and process heaps stay in their owning
//! crates.
//!
//! Feature flags:
//!
//! - `fault-inject`: test-only race-window hooks, off by default.
//! - `test-observability`: stopped-VM migration-override and source-activity
//!   operation counters, off by default.
//!
//! Both compile away from production hot paths when disabled.

pub mod async_bif;
pub mod blocking_pool;
pub mod build_info;
pub mod cancel;
pub mod connect_queue;
pub mod core_resource;
pub mod cross_sched;
pub mod dist_inbox;
pub mod env_store;
mod error;
#[cfg(feature = "fault-inject")]
pub mod fault_inject;
#[doc(hidden)]
pub mod group_leader;
pub mod http_delivery;
pub mod inet_control;
pub mod io_accounting;
#[doc(hidden)]
pub mod loaded_resource_call;
mod native_domain;
pub mod native_message_inbox;
pub mod native_panic;
#[doc(hidden)]
pub mod native_registration;
#[doc(hidden)]
pub mod native_resource;
#[doc(hidden)]
pub mod native_trap;
#[doc(hidden)]
pub mod net_kernel_lifecycle;
pub mod net_ticktime;
mod nif_resource;
pub mod os_monitor;
pub mod os_signal_inbox;
#[cfg(not(loom))]
#[cfg_attr(not(test), allow(dead_code))]
mod owner_grant;
#[cfg(loom)]
#[doc(hidden)]
pub mod owner_grant;
#[doc(hidden)]
pub mod owner_grant_runtime;
#[doc(hidden)]
pub mod pg_service;
#[doc(hidden)]
pub mod prim_buffer;
#[doc(hidden)]
pub mod process_exit;
mod reply_cell;
mod resource;
pub mod resource_registry;
pub mod runtime_metrics;
pub mod scheduler_doorbell;
pub mod sendfile_duplication;
#[doc(hidden)]
pub mod seq_trace;
pub mod socket_delivery;
#[doc(hidden)]
pub mod trace_lifecycle;
pub mod vm_services;
pub mod vm_settings;

#[doc(hidden)]
pub use seq_trace::{
    OwnedSeqTraceToken, ResidentSeqTraceMetadata, SelectedEtfSeqTraceToken, SeqTraceFlag,
    SeqTraceGenerationStamp, SeqTraceResetGeneration, SeqTraceSender, SeqTraceToken,
};

pub use build_info::{ApplicationBuildInfo, BuildInfo, NativeCrate, build_info, set_build_info};
pub use cancel::{CancelOnDrop, CancelToken};
pub use cross_sched::{
    Channel, CrossSchedMonitorObject, CrossSchedSignal, CrossSchedulerActivity, IntrospectItems,
    Receiver, Sender, StagedToken,
};
#[doc(hidden)]
pub use cross_sched::{
    CrossSchedPortMonitorDown, CrossSchedPortMonitorObject, DebuggerInspection, InetAsyncResult,
    OwnedMessageBuildRecipe, OwnedMessageEnvelope, OwnedMessagePayload, ProcessLivenessAck,
    ProcessLivenessReplyFence, ProcessLivenessWait, ProcessSuspensionAck,
    ProcessSuspensionReplyFence, ProcessSuspensionResult, ProcessSuspensionWait,
    ResidentIntrospectReplyAck, ResidentIntrospectReplyFence, ResidentIntrospectReplyWait,
    ResidentIntrospectResult, SelectedEtfExitEnvelope, SelectedEtfExitReason, SelectedMessageFrom,
    SelectedTimerAccessAck, SelectedTimerAccessCompletion, SelectedTimerAccessWait,
    SelectedTimerArmAck, SelectedTimerArmResult, SelectedTimerArmWait, SelectedTimerPauseAck,
    SelectedTimerPausePoll, SelectedTimerPauseWait, SocketRegistryAction, SocketSelectEvent,
};
#[doc(hidden)]
pub use cross_sched::{OwnedBatchDrain, OwnedBatchQueue, PreparedOwnedBatch, PreparedSendCommit};
pub use dist_inbox::{
    DistEvent, DistInbox, DistInboxNodeDownCause, DistInboxReceiver, DistInboxSender,
    DistMonitorObject, DistMonitorRecipient,
};
#[doc(hidden)]
pub use dist_inbox::{
    SelectedInboundDistSpawnOptions, SelectedInboundDistSpawnPriority,
    SelectedInboundDistSpawnRejection, SelectedInboundDistSpawnRequest,
    SelectedInboundDistSpawnTrace,
};
pub use error::ResourceError;
/// Rustler loaded-resource call compatibility plumbing.
///
/// DREAM-native code should pass [`Resource<T>`], [`ResourceRef`], or
/// [`ResourceOwner`] explicitly instead of consulting ambient call state.
#[doc(hidden)]
pub use loaded_resource_call::{
    LoadedResourceCallCapability, current_loaded_resource_call, with_loaded_resource_call,
};
pub use native_message_inbox::{NativeMessageInbox, PidMessage};
pub use native_panic::{
    CaughtDispatch, MAX_PANIC_MSG_BYTES, RustPanicMessage, RustPanicMessageSnapshotError,
    in_caught_dispatch, truncate_panic_message,
};
/// Rustler module-load and resource-registration compatibility plumbing.
///
/// DREAM-native code should construct [`Resource<T>`] and [`ResourceRef`];
/// native type registration and introspection use [`NifResource`] and
/// [`ResourceTypeInfo`].
#[doc(hidden)]
pub use native_registration::{
    MAX_NATIVE_RESOURCE_TYPES_PER_GENERATION, MAX_PENDING_NATIVE_RESOURCE_FINALIZERS,
    NativeLoadTimeslice, NativeNifCallCallback, NativeResourceDeclaration,
    NativeResourceDestructor, NativeResourceDomain, NativeResourceDown, NativeResourceMonitor,
    NativeResourceOpenError, NativeResourceProcessLiveness, NativeResourceRegistration,
    NativeResourceRegistrationError, NativeResourceSchedulerLease, NativeResourceSet,
    NativeResourceTransaction, NativeResourceTypeLease,
};
/// Rustler `ResourceArc` compatibility handles.
///
/// DREAM-native code should use [`Resource<T>`] and [`ResourceRef`], whose
/// lifecycle is the canonical DREAM resource contract.
#[doc(hidden)]
pub use native_resource::{
    ErasedNativeResource, NativeResourceAllocationError, NativeResourceArc,
    NativeResourceBinaryError, NativeResourceTypeMismatch,
};
#[doc(hidden)]
pub use nif_resource::load_count;
pub use nif_resource::{
    NifResource, OnOwnerDown, ResourceTypeInfo, resource_info_all, resource_info_one,
};
#[doc(hidden)]
pub use resource::WeakResource;
pub use resource::{Resource, ResourceState};
pub use resource_registry::{ResourceOwner, ResourceOwnerError, ResourceOwnerRegistry};
pub use scheduler_doorbell::SchedulerDoorbell;

// Re-exported so `#[resource]`-generated code (and hand-written NIF resource
// impls) can submit `ResourceTypeInfo` registrations through a single
// `dreamvm-resources` dependency without naming the `inventory` crate directly.
#[doc(hidden)]
pub use inventory;
// `dreamvm-term` owns the canonical in-VM handle. Re-export it here alongside
// `Resource<T>` so native-resource consumers need only this crate's API.
pub use dreamvm_term::ResourceRef;

#[cfg(test)]
mod tests;

#[doc(hidden)]
pub use cross_sched::{
    ResidentTraceInfoFailure, ResidentTraceInfoSnapshot, ResidentTraceInfoTracer,
};

/// Concrete port-operation activity sources drained only by their canonical table.
#[doc(hidden)]
pub mod port_profile;

/// Read-only access to the canonical committed port index.
#[doc(hidden)]
pub mod port_membership;
