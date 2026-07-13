//! Requests only DREAM's native process capability.

/// Build a native-only configuration through the public facade.
pub fn config() -> dreamvm_native::embed::DreamConfig {
    dreamvm_native::embed::DreamConfig::new()
}
