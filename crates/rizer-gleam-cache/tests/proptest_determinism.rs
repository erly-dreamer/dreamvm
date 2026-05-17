//! Determinism property tests.
//!
//! For each real fixture: `parse(bytes) == parse(bytes)`.
//! This asserts that two parses of the same input produce structurally-equal
//! results, pinning against any incidental order drift (BTreeMap ordering
//! is deterministic by key; Vec ordering is preserved from the cache
//! file's declaration order).
//!
//! Also uses proptest to assert parse is deterministic across random valid
//! input byte variations (most will be framing errors, but none should
//! produce non-deterministic results -- i.e. if parse succeeds, it always
//! produces the same output for the same input).

use rizer_gleam_cache::{GleamCacheError, parse};

fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("could not read fixture {name}: {e}"))
}

macro_rules! determinism_test {
    ($test_name:ident, $fixture_name:literal) => {
        #[test]
        fn $test_name() {
            let bytes = fixture($fixture_name);
            let first = parse(&bytes).expect(concat!($fixture_name, " must parse (first)"));
            let second = parse(&bytes).expect(concat!($fixture_name, " must parse (second)"));
            assert_eq!(
                first, second,
                concat!(
                    $fixture_name,
                    ": two parses of the same bytes must be equal"
                )
            );
        }
    };
}

determinism_test!(option_is_deterministic, "gleam_stdlib_option.cache");
determinism_test!(result_is_deterministic, "gleam_stdlib_result.cache");
determinism_test!(external_is_deterministic, "gleam_external.cache");
determinism_test!(internal_is_deterministic, "gleam_internal.cache");
determinism_test!(records_is_deterministic, "gleam_records.cache");

// ---------------------------------------------------------------------------
// proptest: parse(x) == parse(x) for any random bytes that happen to parse.
// ---------------------------------------------------------------------------

use proptest::prelude::*;

fn error_variant_tag(e: &GleamCacheError) -> &'static str {
    match e {
        GleamCacheError::Framing { .. } => "Framing",
        GleamCacheError::UnsupportedVersion { .. } => "UnsupportedVersion",
        GleamCacheError::InvalidUtf8 { .. } => "InvalidUtf8",
        GleamCacheError::InvalidUnion { .. } => "InvalidUnion",
    }
}

proptest! {
    /// For any byte sequence: if `parse(bytes)` succeeds, parsing the same
    /// bytes again must produce the same value. Errors must also be
    /// deterministic: both calls must return the same error variant for the
    /// same input, not just any error.
    ///
    /// Most random byte sequences will produce `Framing` errors. The test
    /// is meaningful for the small fraction that happen to decode as valid
    /// Cap'n Proto (e.g. all-zero segments, which decode to a Module with
    /// all-empty fields and requiredVersion=0.0.0).
    #[test]
    fn parse_is_deterministic_for_any_input(bytes in proptest::collection::vec(any::<u8>(), 0..256)) {
        let r1 = parse(&bytes);
        let r2 = parse(&bytes);
        match (r1, r2) {
            (Ok(m1), Ok(m2)) => prop_assert_eq!(m1, m2, "two successful parses must be equal"),
            (Err(e1), Err(e2)) => prop_assert_eq!(
                error_variant_tag(&e1),
                error_variant_tag(&e2),
                "determinism: same input produced different error variants"
            ),
            (Ok(_), Err(e)) => prop_assert!(false, "first succeeded but second errored: {:?}", e),
            (Err(e), Ok(_)) => prop_assert!(false, "first errored but second succeeded: {:?}", e),
        }
    }
}
