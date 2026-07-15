//! `dreamvm-resources` -- `Resource<T>` wrappers, explicit-close BIF pattern,
//! and Drop coordination with GC.
//!
//! # What this crate is
//!
//! The resource-handle subsystem for DREAM. Owns `Resource<T>`, the typed
//! wrapper that allows Rust values to be handed into the BEAM term universe as
//! opaque handles, and the explicit-close pattern that lets Erlang code release
//! a resource before GC collects it.
//!
//! # Design
//!
//! BEAM supports "resources" (OTP's `enif_make_resource`) as opaque handles
//! that NIF / BIF code can allocate, pass as terms, and release. DREAM's v0.2
//! `Resource<T>` provides the same contract: a Rust value wrapped in a
//! reference-counted handle, representable as a `ResourceRef` (type-erased
//! handle for `Term` storage), with an explicit-close path that drops the
//! value immediately and a Drop path that the GC triggers when the last
//! `ResourceRef` is collected.
//!
//! The explicit-close pattern prevents resource leaks in long-lived processes
//! that hold open handles (sockets, file descriptors, DB connections) without
//! waiting for GC. After an explicit close, any remaining `Resource<T>` or
//! `ResourceRef` clones observe a "closed" tombstone; operations return
//! `ResourceError::AlreadyClosed`.
//!
//! # Allocator choice
//!
//! v0.2 uses Option B (system allocator). `Resource<T>` wraps an
//! `Arc<ResourceInner<T>>`; the inner value lives on the system heap, not the
//! process heap arena. GC does not trace into it; Drop runs when the Arc
//! refcount reaches zero (either via explicit close or when the last
//! `ResourceRef` is collected). This is the recommended default per the
//! gc-strategy design doc; Option C (hybrid) is the v0.4+ upgrade path if
//! the observability gap in per-process memory metrics becomes a priority.
//!
//! # Sans-IO
//!
//! No async, no I/O. `Resource<T>` uses `Arc` and `Mutex` from `std`. Per
//! ADR 0002, layer-5 crates are foundation tier and must stay sans-IO.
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
    Channel, CrossSchedSignal, IntrospectItems, IntrospectReply, Receiver, Sender, StagedToken,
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
