//! Native `maps:*` BIF registrations on `dreamvm-core-bif`.
//!
//! Registers `maps:update/3`, `maps:take/2`, and `maps:from_keys/2` through
//! `CoreBifRegistration`. Core point and snapshot operations execute directly
//! in `dreamvm-core-bif` and `dreamvm-core-exec`, while higher-order iterators
//! run from OTP's loaded `maps.beam` module.

#[doc(hidden)]
pub mod core_bifs;

#[doc(hidden)]
pub use core_bifs::*;

#[cfg(test)]
mod tests {
    use dreamvm_core_bif::registry::CoreBifRegistration;

    #[test]
    fn core_maps_bifs_register_in_inventory() {
        assert_eq!(super::core_bif_link_anchor(), 3);
        let registered: Vec<(&str, u32)> = inventory::iter::<CoreBifRegistration>()
            .filter(|r| r.module == "maps" && r.native_impl == "dreamvm-bif-maps")
            .map(|r| (r.function, r.arity))
            .collect();
        for expected in [("update", 3), ("take", 2), ("from_keys", 2)] {
            assert!(
                registered.contains(&expected),
                "missing maps BIF registration {expected:?} in {registered:?}"
            );
        }
    }
}
