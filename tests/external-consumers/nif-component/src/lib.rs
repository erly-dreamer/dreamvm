//! Compile proof for authors who depend directly on `dreamvm-nif`.

use codec::{Decode, Encode, NifResource, resource};

/// Message encoded and decoded through the renamed component dependency.
#[derive(Debug, Decode, Encode)]
pub struct Message {
    /// Monotonic sequence carried across the codec boundary.
    pub sequence: u64,
}

/// Resource whose registration resolves through the component facade.
#[resource(name = "direct_nif_cache")]
pub struct Cache;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_registration_uses_the_component_facade() {
        assert_eq!(Cache::RESOURCE_NAME, "direct_nif_cache");
    }
}
