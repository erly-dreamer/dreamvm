//! Wrap Rust values as opaque handles that BEAM heaps carry by reference, plus
//! sans-I/O coordination and policy stores shared across DREAM runtime layers.
//!
//! [`Resource<T>`] ([`CoreResource<T>`]) is the typed, reference-counted handle
//! around any `Send + Sync + 'static` value. Construction owns the value in a
//! local shared allocation; encoding it into a shared table publishes the
//! `HDR_COLD_HANDLE` slot (`dreamvm_core_heap::cold_resources`) that BEAM
//! terms name. Explicit close drops the wrapped value immediately; natural
//! collection drops it when the last typed handle and heap slot disappear.
//!
//! Most application authors depend on the `dreamvm` crate (`dreamvm::resources`)
//! rather than using this crate directly.
//!
//! # Example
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
//! let len = cursor.with_value(|c| c.bytes.len()).expect("resource is live");
//! assert_eq!(len, 3);
//!
//! cursor.close();
//! ```

pub mod async_bif;
pub mod blocking_pool;
pub mod build_info;
pub mod cancel;
pub mod core_resource;
pub mod env_store;
mod error;
pub mod io_accounting;
pub mod native_panic;
#[doc(hidden)]
pub mod native_registration;
mod nif_resource;
pub mod os_monitor;
#[cfg(feature = "signal")]
pub mod os_signal;
#[doc(hidden)]
pub mod process_exit;
pub mod sendfile_source;
pub mod vm_services;
pub mod vm_settings;

pub use build_info::{ApplicationBuildInfo, BuildInfo, NativeCrate, build_info, set_build_info};
pub use cancel::{CancelOnDrop, CancelToken};
pub use core_resource::*;
pub use core_resource::{
    CoreOnOwnerDown as OnOwnerDown, CoreResourceOwner as ResourceOwner,
    CoreResourceOwnerRegistry as ResourceOwnerRegistry,
};
#[doc(hidden)]
pub use dreamvm_core_heap::cold_resources::{
    ColdResourceLookupError, LayoutHasher, LiveDevResourceSlot, ResourceLayoutMeta,
};
pub use error::{ResourceError, ResourceOwnerError};
pub use native_panic::{
    CaughtDispatch, MAX_PANIC_MSG_BYTES, RustPanicMessage, RustPanicMessageSnapshotError,
    in_caught_dispatch, truncate_panic_message,
};
#[doc(hidden)]
pub use native_registration::{
    NativeModuleInitDeclaration, NativeNifScheduleDeclaration, NativeResourceDeclaration,
    NativeResourceRegistration, NativeResourceRegistrationError,
};
#[doc(hidden)]
pub use nif_resource::{
    DevInnerReborrowFn, DevResourceLayoutInfo, DevServiceLayoutInfo, LoadedDevCrateInfo,
    dev_dynamic_beam_imports_snapshot, dev_loaded_crates_snapshot,
    dev_resource_layout_for_rust_type, dev_resource_layouts_snapshot, load_count,
    lookup_dev_inner_reborrower, record_dev_crate_beam_imports, record_dev_crate_info,
    register_dev_inner_reborrower, register_dev_resource_layout,
    register_dev_resource_layout_shaped,
};
pub use nif_resource::{
    NifResource, ResourceLeakedInfo, ResourceReloadAction, ResourceTypeInfo, ServiceReloadAction,
    resource_detailed_info_all, resource_detailed_info_one, resource_info_all, resource_info_one,
};
pub use sendfile_source::{
    IMMUTABLE_SENDFILE_HANDLE_MAGIC, SendfileSource, SendfileSourceLookup,
    decode_immutable_sendfile_handle, encode_immutable_sendfile_handle,
};

/// Typed, reference-counted resource handle; the short name for [`CoreResource<T>`].
pub type Resource<T> = CoreResource<T>;

/// Non-owning weak locator for a [`Resource<T>`] allocation.
#[doc(hidden)]
pub type WeakResource<T> = WeakCoreResource<T>;

#[doc(hidden)]
pub use erly_symbols::Pid as ErlyPid;
#[doc(hidden)]
pub use inventory;

#[cfg(test)]
mod tests;
