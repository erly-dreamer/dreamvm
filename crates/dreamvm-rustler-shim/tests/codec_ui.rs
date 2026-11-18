//! Compile-time proofs for Rustler's exact codec trait boundaries.

mod trybuild_support;

#[test]
fn codec_traits_keep_upstream_sized_and_owned_binary_boundaries() {
    let tests = trybuild_support::new_test_cases();
    tests.pass("tests/ui/codec/public_topology.rs");
    tests.pass("tests/ui/codec/value_traits.rs");
    tests.pass("tests/ui/codec/new_binary_paths.rs");
    tests.compile_fail("tests/ui/codec/owned_binary_is_not_encoder.rs");
    tests.compile_fail("tests/ui/codec/boxed_dyn_encoder_is_not_encoder.rs");
    tests.compile_fail("tests/ui/codec/new_binary_is_not_codec.rs");
    tests.compile_fail("tests/ui/codec/atom_is_not_copy.rs");
    tests.compile_fail("tests/ui/codec/term_is_not_atom_comparable.rs");
    tests.compile_fail("tests/ui/codec/raw_erl_type_is_declined.rs");
    tests.compile_fail("tests/ui/codec/local_pid_is_not_copy.rs");
    #[cfg(feature = "big_integer")]
    tests.pass("tests/ui/codec/bigint_feature_paths.rs");
    #[cfg(not(feature = "big_integer"))]
    tests.compile_fail("tests/ui/codec/bigint_feature_paths.rs");
}
