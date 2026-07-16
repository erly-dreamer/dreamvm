//! Requests DREAM's additive BEAM capability in the same Cargo graph.

/// Build the full configuration, proving feature unification adds capability.
pub fn config() -> dreamvm_native::embed::VmConfig {
    dreamvm_native::embed::VmConfig::new().atom_limit(
        dreamvm_native::embed::AtomLimit::new(65_536).expect("valid SDK atom limit"),
    )
}
