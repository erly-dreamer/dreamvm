use codec::{Decode, Encode, NifResource, resource};

#[derive(Debug, Decode, Encode)]
pub struct Message {
    pub sequence: u64,
}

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
