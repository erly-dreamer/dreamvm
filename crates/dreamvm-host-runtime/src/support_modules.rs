//! BEAM support modules that every embedded VM running BEAM code loads.
//!
//! Each entry is a committed `.beam` built from `sources/` by
//! `cargo xtask gen-fixtures`. The CLI boots OTP's real `init` and loads only
//! the modules it needs itself.

/// `dreamvm:spawn_native/2,3` (`sources/dreamvm.erl`).
pub const DREAMVM_MODULE_BEAM: &[u8] = include_bytes!("../fixtures/dreamvm.beam");

/// The embedded `init` surrogate (`sources/dreamvm_host_init.erl`).
#[cfg(feature = "beam")]
pub(crate) const DREAMVM_HOST_INIT_BEAM: &[u8] =
    include_bytes!("../fixtures/dreamvm_host_init.beam");

/// Support modules loaded into each embedded VM, after the core host modules.
#[cfg(feature = "beam")]
pub(crate) const SUPPORT_MODULES: &[&[u8]] = &[DREAMVM_MODULE_BEAM, DREAMVM_HOST_INIT_BEAM];
