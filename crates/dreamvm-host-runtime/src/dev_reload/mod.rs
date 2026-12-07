#![deny(unsafe_code)]

//! Development-only hot-reload boundary (`ADR 0066`):
//! - a file preflight reads each built leaf and verifies its `64 B`
//!   `.dreamvm_abi_stamp` ([`AbiStamp`]) byte-for-byte **before** `dlopen`
//!   maps it, and the pinned loader re-verifies the stamp through the mapped
//!   `__DREAMVM_ABI_STAMP` symbol before `__dreamvm_dev_register` runs,
//! - `#[repr(C)]` [`DreamDevHostVtable`] bridging host allocation (`OriginAlloc` / `jemalloc`) and
//!   generational registration across `RTLD_NODELETE` `cdylib`s (unloading dynamic libraries is permanently forbidden),
//! - `layout_hash: u64` + `dylib_gen: u32` survival vs quarantine/migration decisions,
//! - `RustlerPrecompiled` binary detection with copy-pasteable `:force_build` remediation, and
//! - Safe `SCM_RIGHTS` / `LISTEN_FDS` TCP listener handoff across outer host rebuilds.

pub mod abi;
#[cfg(feature = "dev-reload-builder")]
pub mod builder;
#[cfg(all(
    unix,
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
mod dlopen_ffi;
/// Safe `LISTEN_FDS` and Unix-domain `SCM_RIGHTS` listener descriptor handoff.
pub mod listener_handoff {
    pub use crate::dev_handoff::*;
}
#[cfg(all(
    unix,
    feature = "beam-core",
    feature = "dev-reload",
    any(debug_assertions, feature = "force-dev-reload")
))]
mod liveview;
pub mod precompiled;
#[cfg(all(
    unix,
    feature = "beam-core",
    any(feature = "dev-reload", feature = "dev-reload-leaf"),
    any(debug_assertions, feature = "force-dev-reload")
))]
pub(crate) mod reentrant_bridge;
#[cfg(all(
    unix,
    feature = "beam-core",
    any(feature = "dev-reload", feature = "dev-reload-leaf"),
    any(debug_assertions, feature = "force-dev-reload")
))]
mod reentrant_ffi;
pub mod registry;

pub use abi::{
    ABI_FEATURES, ABI_STAMP_FORMAT_VERSION, ABI_STAMP_MAGIC, ABI_STAMP_SYMBOL, AbiStamp,
    AbiStampMismatch, DEV_HOST_VTABLE_VERSION, DEV_REGISTER_SYMBOL, DevHostProxyAlloc,
    DevRegisterEntryFn, DevStaticStr, DreamDevHostVtable, PinnedDlopenError,
    RUSTLER_DOMAIN_LAYOUT_REVISION, blake3_single_chunk, borrow_verified_dev_resource,
    core_word_abi_digest, submit_native_children,
};
#[cfg(feature = "dev-reload-builder")]
pub use builder::{
    CargoWorkspace, DevCompileDiagnostic, DiscoveredLeafCrate, SdkDependencies,
    build_dev_leaf_cdylib, cargo_workspace, discover_leaf_rust_crates, foreign_sdk_path_message,
    in_checkout, missing_rlib_crate_type, parse_leaf_manifest, sdk_checkout, sdk_dependencies,
};
pub use listener_handoff::{
    ENV_HANDOFF_SOCK, ENV_LISTEN_MAP, ENV_REGISTER_SOCK, mark_ready, take_or_bind_listener,
};
#[cfg(unix)]
pub use listener_handoff::{recv_listener_scm_rights, send_listener_scm_rights};
pub use precompiled::{
    ForeignNifClassification, PrecompiledNifDiagnostic, classify_nif_artifact,
    infer_package_from_nif_path,
};
#[cfg(all(
    unix,
    feature = "beam-core",
    any(feature = "dev-reload", feature = "dev-reload-leaf"),
    any(debug_assertions, feature = "force-dev-reload")
))]
#[doc(hidden)]
pub use reentrant_bridge::{
    DevScopedArgDecoder, DevScopedAsyncEntry, ScopedTurnArgs, make_scoped_async_reg,
};
pub use registry::{
    DevCrateReloadReport, DevReloadError, DevReloadRegistry, LoadedDevCrateInfo,
    ResourceReloadAction, ServiceReloadAction,
};
