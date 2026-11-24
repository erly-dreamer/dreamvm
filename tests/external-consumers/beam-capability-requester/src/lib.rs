//! Requests DREAM's additive BEAM capability in the same Cargo graph.

/// Build the full configuration, proving feature unification adds capability.
pub fn config() -> dreamvm::embed::VmConfig {
    dreamvm::embed::VmConfig::new()
        .atom_limit(dreamvm::embed::AtomLimit::new(65_536).expect("valid SDK atom limit"))
}
