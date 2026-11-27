//! Compiled layout-hash contracts for enums with explicit discriminants.
//!
//! Each module mirrors the hasher steps the derive emits, feeding the
//! compiler-evaluated discriminant values directly, so the derived
//! `LAYOUT_HASH` can only match when the evaluated value (not the authored
//! spelling) reached the hash at its full declared width.

#![allow(unexpected_cfgs)]

use dreamvm_nif::{NifResource, resource};

mod wide_repr {
    use super::*;
    pub const TAG_LOW: u128 = 1;
    pub const TAG_HIGH: u128 = (1u128 << 64) + 1;

    #[resource]
    #[repr(u128)]
    #[allow(dead_code)]
    pub enum Early {
        A = TAG_LOW,
        B = 9,
    }

    #[resource]
    #[repr(u128)]
    #[allow(dead_code)]
    pub enum Late {
        A = TAG_HIGH,
        B = 9,
    }

    fn expected(name: &str, disc_a: u128) -> u64 {
        use dreamvm_nif::__private::resources::LayoutHasher;
        LayoutHasher::new(&format!("{}::{}", module_path!(), name))
            .u64(core::mem::size_of::<Early>() as u64)
            .u64(core::mem::align_of::<Early>() as u64)
            .str("A")
            .u64(0)
            .bytes(&disc_a.to_le_bytes())
            .str("B")
            .u64(1)
            .bytes(&9u128.to_le_bytes())
            .opt_str(None)
            .finish()
    }

    #[test]
    fn wide_repr_discriminants_are_hashed_at_full_width() {
        assert_eq!(
            <Early as NifResource>::LAYOUT_HASH,
            expected("Early", TAG_LOW),
            "the emitted hash mirrors the evaluated TAG_LOW initializer"
        );
        // A `u64`-truncating implementation would collapse this to the low
        // word and match the truncated expectation instead.
        assert_ne!(
            <Early as NifResource>::LAYOUT_HASH,
            expected("Early", TAG_HIGH),
        );
        assert_eq!(
            <Late as NifResource>::LAYOUT_HASH,
            expected("Late", TAG_HIGH),
            "the emitted hash mirrors the evaluated TAG_HIGH initializer at 128 bits"
        );
    }
}

mod payload_and_drop {
    use super::*;

    #[resource]
    #[repr(u8)]
    #[allow(dead_code)]
    pub enum State {
        A(u8) = 1,
        B = 3,
    }

    #[resource]
    #[repr(u8)]
    #[allow(dead_code)]
    pub enum Guarded {
        Off = 10,
        On = 20,
    }

    impl Drop for Guarded {
        fn drop(&mut self) {}
    }

    fn expected_state(disc_a: u8) -> u64 {
        use dreamvm_nif::__private::resources::LayoutHasher;
        LayoutHasher::new(&format!("{}::{}", module_path!(), "State"))
            .u64(core::mem::size_of::<State>() as u64)
            .u64(core::mem::align_of::<State>() as u64)
            .str("A")
            .u64(0)
            .bytes(&disc_a.to_le_bytes())
            .field("0", "u8", 0)
            .str("B")
            .u64(1)
            .bytes(&3u8.to_le_bytes())
            .opt_str(None)
            .finish()
    }

    fn expected_guarded() -> u64 {
        use dreamvm_nif::__private::resources::LayoutHasher;
        LayoutHasher::new(&format!("{}::{}", module_path!(), "Guarded"))
            .u64(core::mem::size_of::<Guarded>() as u64)
            .u64(core::mem::align_of::<Guarded>() as u64)
            .str("Off")
            .u64(0)
            .bytes(&10u8.to_le_bytes())
            .str("On")
            .u64(1)
            .bytes(&20u8.to_le_bytes())
            .opt_str(None)
            .finish()
    }

    #[test]
    fn payload_and_drop_enums_evaluate_their_discriminants() {
        assert_eq!(
            <State as NifResource>::LAYOUT_HASH,
            expected_state(1),
            "a payload variant's explicit discriminant evaluates without a cast"
        );
        assert_eq!(
            <Guarded as NifResource>::LAYOUT_HASH,
            expected_guarded(),
            "a Drop enum's discriminants evaluate without a cast"
        );
    }
}

mod unannotated {
    use super::*;

    // Unannotated enums evaluate discriminant initializers as `isize`.
    pub const TAG: isize = 7;

    #[resource]
    #[allow(dead_code)]
    pub enum Probed {
        A = TAG,
        B = 9,
    }

    fn expected(disc_a: isize) -> u64 {
        use dreamvm_nif::__private::resources::LayoutHasher;
        LayoutHasher::new(&format!("{}::{}", module_path!(), "Probed"))
            .u64(core::mem::size_of::<Probed>() as u64)
            .u64(core::mem::align_of::<Probed>() as u64)
            .str("A")
            .u64(0)
            .bytes(&disc_a.to_le_bytes())
            .str("B")
            .u64(1)
            .bytes(&9isize.to_le_bytes())
            .opt_str(None)
            .finish()
    }

    #[test]
    fn unannotated_enums_track_discriminants_as_isize() {
        assert_eq!(
            <Probed as NifResource>::LAYOUT_HASH,
            expected(TAG),
            "an unannotated enum evaluates `const TAG: isize` in isize width"
        );
    }
}

mod qualified_primitives {
    use super::*;

    // A local alias named like a primitive must not capture the emitted
    // representation type.
    #[allow(non_camel_case_types, dead_code)]
    type u8 = u16;

    #[resource]
    #[repr(u8)]
    #[allow(dead_code)]
    pub enum Shadowed {
        A = 1,
        B = 2,
    }

    // The mirror uses the real primitive explicitly, so the comparison only
    // passes when the emitted representation type escaped the alias too.
    fn expected(disc_a: ::core::primitive::u8) -> u64 {
        use dreamvm_nif::__private::resources::LayoutHasher;
        LayoutHasher::new(&format!("{}::{}", module_path!(), "Shadowed"))
            .u64(core::mem::size_of::<Shadowed>() as u64)
            .u64(core::mem::align_of::<Shadowed>() as u64)
            .str("A")
            .u64(0)
            .bytes(&disc_a.to_le_bytes())
            .str("B")
            .u64(1)
            .bytes(&2u8.to_le_bytes())
            .opt_str(None)
            .finish()
    }

    #[test]
    fn repr_types_are_qualified_against_local_aliases() {
        assert_eq!(
            <Shadowed as NifResource>::LAYOUT_HASH,
            expected(1),
            "the emitted representation type is `::core::primitive::u8`, not the local alias"
        );
    }
}

mod boolean_guards {
    use super::*;

    #[resource]
    #[allow(dead_code)]
    pub enum BoolGated {
        // `true` guard: the nested cfg applies, so the variant is disabled
        // while `switch` is off (edition-2024 boolean predicates).
        #[cfg_attr(true, cfg(feature = "switch"))]
        GhostOff,
        // `false` guard: the nested cfg never applies, so the variant stays.
        #[cfg_attr(false, cfg(feature = "switch"))]
        Kept,
        // Nested recursion: `any(not(true), any(not(false), ..))` is true.
        #[cfg_attr(true, cfg_attr(false, cfg(feature = "switch")))]
        NestedKept,
    }

    fn expected() -> u64 {
        use dreamvm_nif::__private::resources::LayoutHasher;
        LayoutHasher::new(&format!("{}::{}", module_path!(), "BoolGated"))
            .u64(core::mem::size_of::<BoolGated>() as u64)
            .u64(core::mem::align_of::<BoolGated>() as u64)
            .str("Kept")
            .u64(1)
            .bytes(&0isize.to_le_bytes())
            .str("NestedKept")
            .u64(2)
            .bytes(&1isize.to_le_bytes())
            .opt_str(None)
            .finish()
    }

    #[test]
    fn boolean_gated_variants_hash_the_present_ones() {
        assert_eq!(
            <BoolGated as NifResource>::LAYOUT_HASH,
            expected(),
            "the true-guarded variant is absent, the false- and nested-guarded variants hash at implicit discriminants 0 and 1"
        );
    }
}

mod gated_variants {
    use super::*;

    #[resource]
    #[allow(dead_code)]
    pub enum Skipped {
        #[cfg(any())]
        Ghost,
        Present,
    }

    fn expected() -> u64 {
        use dreamvm_nif::__private::resources::LayoutHasher;
        LayoutHasher::new(&format!("{}::{}", module_path!(), "Skipped"))
            .u64(core::mem::size_of::<Skipped>() as u64)
            .u64(core::mem::align_of::<Skipped>() as u64)
            // `Ghost` is cfg-disabled, so it contributes nothing and the
            // implicit discriminant of `Present` stays at zero (its
            // declaration index is still 1). Unannotated enums track
            // discriminants in `isize`.
            .str("Present")
            .u64(1)
            .bytes(&0isize.to_le_bytes())
            .opt_str(None)
            .finish()
    }

    #[test]
    fn cfg_disabled_variants_leave_the_hash_untouched() {
        assert_eq!(
            <Skipped as NifResource>::LAYOUT_HASH,
            expected(),
            "a cfg-disabled variant contributes neither a name nor a discriminant step"
        );
    }
}
