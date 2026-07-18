//! Smoke test: the shim's `#[nif]` lowers to a `#[bif]` and `init!` binds the
//! module, using a Rustler-shaped source at this test crate's root.
//!
//! This exercises the macro lowering and the derived BIF metadata. The facade
//! path rewrite (`::rustler::__private::*`) is only taken when an *external*
//! crate depends on `rustler`; this crate's own test resolves `rustler` as
//! itself, so `#[bif]` emits absolute `::dreamvm_*` paths (hence the
//! dev-dependencies). The full external-crate path is proven end-to-end by the
//! ported-nif differential.

// A Rustler crate binds its BEAM module once at the crate root.
rustler::init!("Elixir.Shim.Smoke");

// A borrowed binary argument (Rustler's `Binary<'a>`) with an unmodified body.
#[rustler::nif]
fn checksum(binary: rustler::Binary<'_>) -> u64 {
    binary.iter().fold(0_u64, |sum, byte| {
        sum.wrapping_mul(33).wrapping_add(u64::from(*byte))
    })
}

// A `name` override and std passthrough argument/return types.
#[rustler::nif(name = "scale_up")]
fn scale(values: Vec<i64>, factor: i64) -> Vec<i64> {
    values
        .into_iter()
        .map(|v| v.saturating_mul(factor))
        .collect()
}

#[test]
fn init_binds_the_module_at_crate_root() {
    assert_eq!(__DREAM_RUSTLER_MODULE, "Elixir.Shim.Smoke");
}

#[test]
fn nif_lowers_to_bif_with_derived_metadata() {
    // `#[nif]` derived the BEAM module (from the crate-root const), the name
    // (from the fn ident, unless overridden), and the arity (from the
    // signature) -- the same metadata a spelled-out `#[bif]` would generate.
    assert_eq!(CHECKSUM_MODULE, "Elixir.Shim.Smoke");
    assert_eq!(CHECKSUM_NAME, "checksum");
    assert_eq!(CHECKSUM_ARITY, 1);

    assert_eq!(SCALE_MODULE, "Elixir.Shim.Smoke");
    assert_eq!(SCALE_NAME, "scale_up"); // `name` override honored
    assert_eq!(SCALE_ARITY, 2);
}
