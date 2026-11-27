//! Requests DREAM's additive BEAM capability in the same Cargo graph.

use dreamvm::process::ProcessDest;
use dreamvm::sandbox::{
    BoundedRunError, EntryBudget, ExecOutcome, IsolateBootError, IsolateOutcome, VmIsolate,
    VmIsolateBuilder, VmIsolateConfig, VmIsolateShutdownOutcome,
};

/// Build the full configuration, proving feature unification adds capability.
pub fn config() -> dreamvm::embed::VmConfig {
    dreamvm::embed::VmConfig::new()
        .atom_limit(dreamvm::embed::AtomLimit::new(65_536).expect("valid SDK atom limit"))
}

/// Type-check the public `dreamvm::sandbox` and `ProcessDest` surfaces from an external crate.
pub fn sandbox_and_dest_types_are_nameable(
    builder: VmIsolateBuilder,
    dest: impl Into<ProcessDest>,
) -> Result<(VmIsolateConfig, VmIsolateShutdownOutcome), IsolateBootError> {
    let _dest: ProcessDest = dest.into();
    let _ = None::<(ExecOutcome, IsolateOutcome, BoundedRunError, EntryBudget)>;
    let vm: VmIsolate = builder.build()?;
    let cfg = vm.config().clone();
    let shutdown = vm.stop();
    Ok((cfg, shutdown))
}
