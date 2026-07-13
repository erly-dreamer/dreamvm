//! Requests DREAM's additive BEAM capability in the same Cargo graph.

/// Build the full configuration, proving feature unification adds capability.
pub fn config() -> dreamvm_native::embed::DreamConfig {
    dreamvm_native::embed::DreamConfig::new()
}
