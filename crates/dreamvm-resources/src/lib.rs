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
//! The explicit-close pattern prevents resource leaks in long-lived processes
//! that hold open handles (sockets, file descriptors, DB connections) without
//! waiting for GC. After an explicit close, any remaining `Resource<T>` or
//! `ResourceRef` clones observe a "closed" tombstone; operations return
//! `ResourceError::AlreadyClosed`.
//!
//! [`NifResource`] adds registered per-type live counts. [`OnOwnerDown`] is a
//! separate opt-in lifecycle callback fired by the scheduler through
//! [`ResourceOwnerRegistry`]. The registry holds weak handles so tracking an
//! owner never pins a resource against collection.
//!
//! # Sans-IO
//!
//! No async runtime and no I/O. Producers and consumers above this layer use
//! its typed stores and queues; Tokio tasks, drivers, wake policy, and process
//! heaps remain in their owning crates. Cross-thread term payloads must use a
//! detached representation until they reach the owning scheduler.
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
pub mod inet_async_inbox;
pub mod io_accounting;
pub mod native_panic;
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
    DistInboxSender, DistMonitorObject,
};
pub use error::ResourceError;
pub use inet_async_inbox::{InetAsyncCompletion, InetAsyncInbox};
pub use native_panic::{
    CaughtDispatch, MAX_PANIC_MSG_BYTES, in_caught_dispatch, rust_panic_reason,
    truncate_panic_message,
};
#[doc(hidden)]
pub use nif_resource::load_count;
pub use nif_resource::{
    NifResource, OnOwnerDown, ResourceTypeInfo, resource_info_all, resource_info_one,
};
pub use resource::{Resource, ResourceState};
pub use resource_registry::{OwnerDownHook, ResourceOwnerRegistry};

// Re-exported so `#[resource]`-generated code (and hand-written NIF resource
// impls) can submit `ResourceTypeInfo` registrations through a single
// `dreamvm-resources` dependency without naming the `inventory` crate directly.
#[doc(hidden)]
pub use inventory;
// ResourceRef lives in dreamvm-term since v0.4 P1; re-exported here for
// backwards-compat of any code that imports it from dreamvm-resources.
pub use resource_ref::ResourceRef;

#[cfg(test)]
mod tests;
