//! Layer-5 bridge exposing `dreamvm-core-bif` (`BifCtx`, `BifVal`, `BifRet`,
//! `CoreBifEnv`, `CoreBifFn`, `CoreBifRegistration`, and `compat_v1_shim`) to all
//! downstream BIF crates alongside lookup helpers over the linked `BifRegistration`
//! inventory.

use crate::selected::BifRegistration;
use dreamvm_core_bif::{CoreBifEntry, CoreBifRegistration};

/// Iterate every stateless v1 [`BifRegistration`] linked into the current binary.
pub fn iter_v1_stateless_bifs() -> impl Iterator<Item = &'static BifRegistration> {
    inventory::iter::<BifRegistration>.into_iter()
}

/// Look up a stateless v1 [`BifRegistration`] by `(module, function, arity)`.
#[must_use]
pub fn find_v1_stateless_bif(
    module: &str,
    function: &str,
    arity: u32,
) -> Option<&'static BifRegistration> {
    iter_v1_stateless_bifs()
        .find(|reg| reg.module == module && reg.function == function && reg.arity == arity)
}

/// Iterate every v2 / compat-v1 [`CoreBifRegistration`] linked into the current binary.
pub fn iter_v2_core_bifs() -> impl Iterator<Item = &'static CoreBifRegistration> {
    inventory::iter::<CoreBifRegistration>.into_iter()
}

/// Look up a v2 / compat-v1 [`CoreBifRegistration`] by `(module, function, arity)`.
#[must_use]
pub fn find_v2_core_bif(
    module: &str,
    function: &str,
    arity: u32,
) -> Option<&'static CoreBifRegistration> {
    iter_v2_core_bifs()
        .find(|reg| reg.module == module && reg.function == function && reg.arity == arity)
}

/// Convert a [`CoreBifRegistration`] into a static [`CoreBifEntry`] when `arity <= u8::MAX`.
#[must_use]
pub const fn to_core_bif_entry(reg: &CoreBifRegistration) -> Option<CoreBifEntry> {
    if reg.arity <= u8::MAX as u32 {
        Some(CoreBifEntry {
            module: reg.module,
            name: reg.function,
            arity: reg.arity as u8,
            func: reg.func,
        })
    } else {
        None
    }
}
