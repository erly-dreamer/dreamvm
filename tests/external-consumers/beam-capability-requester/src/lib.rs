//! Requests DREAM's additive BEAM capability in the same Cargo graph.

use std::time::Duration;

use dreamvm::process::ProcessDest;
use dreamvm::sandbox::{
    EtfTerm, IsolateBootError, IsolateConfig, IsolateEvalError, IsolateFuelBudget, IsolateId,
    IsolateOutcome, VmIsolate, VmIsolateShutdownOutcome,
};

/// Build the full configuration, proving feature unification adds capability.
pub fn config() -> dreamvm::embed::VmConfig {
    dreamvm::embed::VmConfig::new()
        .atom_limit(dreamvm::embed::AtomLimit::new(65_536).expect("valid SDK atom limit"))
}

/// Type-check the public `dreamvm::sandbox` and `ProcessDest` surfaces from an external crate.
pub fn sandbox_and_dest_types_are_nameable(
    id: IsolateId,
    dest: impl Into<ProcessDest>,
) -> Result<(IsolateId, VmIsolateShutdownOutcome), IsolateBootError> {
    let _dest: ProcessDest = dest.into();
    let _ = None::<(
        EtfTerm,
        IsolateOutcome<i64>,
        IsolateEvalError,
        IsolateFuelBudget,
    )>;
    let vm = VmIsolate::new(IsolateConfig::new(id))?;
    let got_id = vm.isolate_id();
    let shutdown = vm.stop_with_timeout(Duration::from_secs(1));
    Ok((got_id, shutdown))
}
