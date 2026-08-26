//! Native callbacks required to start and stop OTP's `os_mon` application.
//!
//! The public `cpu_sup`, `memsup`, and `disksup` APIs remain ordinary BEAM
//! functions. They call the registered native workers through `os_mon:call/3`.
//! Only the application callbacks which substitute DREAM's workers for OTP's
//! private port-backed workers are registered as BIFs here.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::nif::{bif_os_mon_init_1_shim, bif_os_mon_stop_1_shim};

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dreamvm_error::BifFn;

/// One native callback registration consumed by the aggregate BIF table.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct BifEntry {
    /// BEAM module.
    pub module: &'static str,
    /// Function name.
    pub function: &'static str,
    /// Function arity.
    pub arity: u32,
    /// Reductions charged by the interpreter.
    pub cost: u32,
    /// Generated BIF shim.
    pub func: BifFn,
}

/// The two application callbacks DREAM replaces natively.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "os_mon",
        function: "init",
        arity: 1,
        cost: 1,
        func: bif_os_mon_init_1_shim,
    },
    BifEntry {
        module: "os_mon",
        function: "stop",
        arity: 1,
        cost: 1,
        func: bif_os_mon_stop_1_shim,
    },
];

/// Modules whose application callbacks need interpreter setup before dispatch.
pub const OS_MON_MODULES: &[&str] = &["os_mon"];

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;

    #[test]
    fn only_application_callbacks_are_native_bifs() {
        let mfas: Vec<_> = BIF_REGISTRY
            .iter()
            .map(|entry| (entry.module, entry.function, entry.arity))
            .collect();
        assert_eq!(mfas, [("os_mon", "init", 1), ("os_mon", "stop", 1)]);
    }
}
