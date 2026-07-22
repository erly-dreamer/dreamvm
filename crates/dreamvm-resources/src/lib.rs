//! Native resource lifecycles and VM-owned coordination primitives.
//!
//! # What this crate is
//!
//! [`Resource<T>`](Resource) lets Rust values enter the BEAM term universe as
//! opaque, reference-counted handles. The crate also provides sans-I/O queues,
//! registries, counters, and policy stores shared by higher runtime layers.
//!
//! # Design
//!
//! BEAM resources are opaque handles allocated by native code and carried by
//! terms. [`Resource<T>`](Resource) keeps the typed value in a system-allocated
//! `Arc`; [`ResourceRef`] is the type-erased handle stored by `dreamvm-term`.
//! Explicit close drops the value immediately, while natural collection drops
//! it when the last typed or erased handle disappears.
//!
//! Explicit close releases scarce handles without waiting for GC. Remaining
//! typed and erased clones observe a closed tombstone; typed access through
//! [`Resource::with_value`] returns [`ResourceError::AlreadyClosed`].
//!
//! Linked compatibility resources use a separate, workspace-internal
//! [`NativeResourceArc`] allocation. It provides stable borrowed access and
//! destroys its value only after the final typed or erased owner; it never
//! inherits `Resource<T>`'s explicit-close or tombstone behavior.
//!
//! [`NifResource`] adds registered, host-process-wide per-type live counts.
//! [`Resource::new`] is the ordinary constructor for a registered resource.
//! [`OnOwnerDown`] is a separate opt-in lifecycle callback fired by the
//! scheduler through [`ResourceOwner`]. The capability binds a pid to its VM
//! registry and holds that registry weakly, so tracking never pins a resource
//! against collection or retains its VM. Closing a resource or dropping its
//! last handle removes the owner registration immediately.
//!
//! # Sans-IO
//!
//! No direct I/O. Producers and consumers above this layer use its typed stores
//! and queues. The workspace-internal native-trap seam may launch
//! caller-supplied work on an entered Tokio runtime, while drivers,
//! operation-specific results, and process heaps remain in their owning crates.
//! `blocking_pool` bounds Tokio admission per VM and owns the bounded standard
//! fallback used when no Tokio runtime exists. Cross-thread term payloads must
//! stay detached until they reach the owning scheduler.
//!
//! # Scope doc
//!
//! `docs/crates/dreamvm-resources.md`.

pub mod alias_trace;
pub mod async_bif;
pub mod blocking_pool;
pub mod build_info;
pub mod cacerts_cache;
pub mod cancel;
pub mod connect_queue;
pub mod cross_sched;
pub mod decoupled_inbox;
pub mod dist_inbox;
pub mod env_store;
mod erased;
mod error;
#[cfg(feature = "fault-inject")]
pub mod fault_inject;
pub mod http_delivery;
pub mod io_accounting;
#[doc(hidden)]
pub mod loaded_resource_call;
pub mod native_message_inbox;
pub mod native_panic;
#[doc(hidden)]
pub mod native_registration;
#[doc(hidden)]
pub mod native_resource;
#[doc(hidden)]
pub mod native_trap;
mod nif_resource;
pub mod os_monitor;
pub mod os_signal_inbox;
#[doc(hidden)]
pub mod process_exit;
mod resource;
mod resource_ref;
pub mod resource_registry;
pub mod runtime_metrics;
pub mod socket_delivery;
pub mod vm_services;
pub mod vm_settings;

pub use build_info::{ApplicationBuildInfo, BuildInfo, NativeCrate, build_info, set_build_info};
pub use cancel::{CancelOnDrop, CancelToken};
pub use cross_sched::{
    Channel, CrossSchedSignal, CrossSchedSystemTask, IntrospectItems, IntrospectReply, Receiver,
    Sender, StagedToken,
};
pub use dist_inbox::{
    DistEvent, DistInbox, DistInboxNodeDownCause, DistInboxReceiver, DistInboxRouter,
    DistInboxSender, DistMonitorObject, DistMonitorRecipient,
};
pub use error::ResourceError;
/// Rustler loaded-resource call compatibility plumbing.
///
/// DREAM-native code should pass [`Resource<T>`], [`ResourceRef`], or
/// [`ResourceOwner`] explicitly instead of consulting ambient call state.
#[doc(hidden)]
pub use loaded_resource_call::{
    LoadedResourceCallCapability, current_loaded_resource_call, current_loaded_resource_generation,
    with_loaded_resource_call,
};
pub use native_message_inbox::{NativeMessageInbox, PidMessage};
pub use native_panic::{
    CaughtDispatch, MAX_PANIC_MSG_BYTES, in_caught_dispatch, rust_panic_reason,
    truncate_panic_message,
};
/// Rustler module-load and resource-registration compatibility plumbing.
///
/// DREAM-native code should construct [`Resource<T>`] and [`ResourceRef`];
/// native type registration and introspection use [`NifResource`] and
/// [`ResourceTypeInfo`].
#[doc(hidden)]
pub use native_registration::{
    MAX_NATIVE_RESOURCE_TYPES_PER_GENERATION, NativeLoadTimeslice, NativeResourceDeclaration,
    NativeResourceDomain, NativeResourceOpenError, NativeResourceOpenMode,
    NativeResourceRegistration, NativeResourceRegistrationError, NativeResourceSet,
    NativeResourceTransaction, NativeResourceTypeLease,
};
/// Rustler `ResourceArc` compatibility handles.
///
/// DREAM-native code should use [`Resource<T>`] and [`ResourceRef`], whose
/// lifecycle is the canonical DREAM resource contract.
#[doc(hidden)]
pub use native_resource::{ErasedNativeResource, NativeResourceArc, NativeResourceTypeMismatch};
#[doc(hidden)]
pub use nif_resource::load_count;
pub use nif_resource::{
    NifResource, OnOwnerDown, ResourceTypeInfo, resource_info_all, resource_info_one,
};
pub use resource::{Resource, ResourceState};
pub use resource_registry::{ResourceOwner, ResourceOwnerError, ResourceOwnerRegistry};

// Re-exported so `#[resource]`-generated code (and hand-written NIF resource
// impls) can submit `ResourceTypeInfo` registrations through a single
// `dreamvm-resources` dependency without naming the `inventory` crate directly.
#[doc(hidden)]
pub use inventory;
// `dreamvm-term` owns the canonical in-VM handle. Re-export it here alongside
// `Resource<T>` so native-resource consumers need only this crate's API.
pub use resource_ref::ResourceRef;

#[cfg(test)]
mod tests;
