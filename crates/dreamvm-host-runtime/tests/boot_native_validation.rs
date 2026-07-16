//! The public embedded boot boundary rejects a dangling typed import.

#![cfg(feature = "beam")]

use dreamvm_host_runtime::{BeamBootStage, BootError, Vm, VmConfig};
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
    match Vm::start_blocking(VmConfig::new()) {
        Err(BootError::Beam(source)) if source.stage() == BeamBootStage::MissingNativeImports => {
            let targets = source
                .missing_native_imports()
                .expect("missing-import stage retains its targets");
            assert_eq!(targets.len(), 1);
            let target = &targets.as_slice()[0];
            assert_eq!(target.module.as_str(), "dreamvm_boot_driver");
            assert_eq!(target.function.as_str(), "absent");
            assert_eq!(target.arity, 0);
            assert_eq!(target.to_string(), "dreamvm_boot_driver:absent/0");
            assert_eq!(
                targets.to_string(),
                "dreamvm_boot_driver:absent/0",
                "the human-readable error stays concise"
            );
        }
        Err(other) => panic!("expected missing-import boot error, got {other}"),
        Ok(_) => panic!("embedded boot accepted a missing import target"),
    }
}
