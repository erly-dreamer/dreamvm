//! The public embedded boot boundary rejects a dangling typed import.

#![cfg(feature = "beam")]

use dreamvm_host_runtime::{BootError, Dream, DreamConfig};
use dreamvm_nif::beam_module;

// Every Scheduler preloads this module, whose only public entry is `run/1`.
// Naming a different export makes the registration an unambiguous boot error,
// rather than a lazy-load deferral.
#[beam_module("dreamvm_boot_driver")]
mod imports {
    #[import]
    fn absent() -> i64;
}

#[test]
fn embedded_boot_rejects_an_import_missing_from_a_loaded_module() {
    match Dream::start_blocking(DreamConfig::new()) {
        Err(BootError::MissingNativeImports { targets }) => {
            assert_eq!(targets, "dreamvm_boot_driver:absent/0");
        }
        Err(other) => panic!("expected missing-import boot error, got {other}"),
        Ok(_) => panic!("embedded boot accepted a missing import target"),
    }
}
