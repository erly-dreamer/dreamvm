//! Property tests.
//!
//! Two shapes. The first feeds arbitrary and near-miss bytes to [`parse`]
//! and [`probe`] and asserts only that neither panics or hangs -- the
//! resilience contract. The second round-trips the hand-written serde
//! adaptors ([`BigInt`], [`Version`]) which are the two places in this crate
//! where a wire value is reshaped rather than mirrored, and so the two
//! places a property test can say something a fixture cannot.

use erly_syntax::gleam_cache::bigint::{BigInt, Sign};
use erly_syntax::gleam_cache::version::{Identifier, Version};
use erly_syntax::gleam_cache::{parse, probe};
use proptest::prelude::*;

use super::gleam_cache_common as common;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn parse_never_panics_on_arbitrary_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..4096)) {
        let _ = parse(&bytes);
    }

    #[test]
    fn probe_never_panics_on_arbitrary_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..256)) {
        let _ = probe(&bytes);
    }

    /// Corrupting a real cache is a far better generator than uniform
    /// random bytes: the framing stays plausible, so the decoder gets
    /// deeper before it fails.
    #[test]
    fn parse_never_panics_on_a_corrupted_cache(
        index in 0usize..4096,
        mask in 1u8..=255,
    ) {
        let mut bytes = common::fixture("gleam_records");
        if index < bytes.len() {
            bytes[index] ^= mask;
        }
        let _ = parse(&bytes);
    }

    /// Truncation at every offset, which is what a partially-written cache
    /// looks like after a killed build.
    #[test]
    fn parse_never_panics_on_a_truncated_cache(cut in 0usize..4096) {
        let bytes = common::fixture("gleam_records");
        let cut = cut.min(bytes.len());
        let _ = parse(&bytes[..cut]);
    }

    #[test]
    fn bigint_decimal_round_trips_through_i64(value in any::<i64>()) {
        let magnitude = value.unsigned_abs();
        let sign = match value.signum() {
            -1 => Sign::Minus,
            0 => Sign::NoSign,
            _ => Sign::Plus,
        };
        #[allow(clippy::cast_possible_truncation)]
        let limbs = vec![magnitude as u32, (magnitude >> 32) as u32];
        let big = BigInt::new(sign, limbs);
        prop_assert_eq!(big.to_string(), value.to_string());
        prop_assert_eq!(big.to_i64(), Some(value));
    }

    #[test]
    fn version_round_trips_through_its_string_form(
        major in any::<u32>(),
        minor in any::<u32>(),
        patch in any::<u32>(),
        numeric in any::<u32>(),
        // Pre-release identifiers are runs joined by single hyphens
        // (hexpm's `identifier()` grammar). The first run is
        // letter-anchored so the identifier always reparses as
        // alphanumeric with its identity intact; tail runs may be
        // canonical numbers (`ab-1`), kept short of any leading-zero or
        // overflow edge the parser treats specially.
        alpha in "[a-zA-Z][a-zA-Z0-9]{0,3}(-([a-zA-Z][a-zA-Z0-9]{0,3}|[1-9][0-9]{0,2})){0,2}",
        // Build metadata is alphanumerics and dots. hexpm's parser errors on
        // a hyphen there, so a `Version` carrying one would render into a
        // string the compiler could not read back.
        build in proptest::option::of("[a-zA-Z0-9][a-zA-Z0-9.]{0,8}"),
    ) {
        let version = Version {
            major,
            minor,
            patch,
            pre: vec![
                Identifier::AlphaNumeric(alpha),
                Identifier::Numeric(numeric),
            ],
            build,
        };
        let rendered = version.to_string();
        let reparsed = Version::parse(&rendered)
            .map_err(|e| TestCaseError::fail(e.to_string()))?;
        prop_assert_eq!(&reparsed, &version);
        prop_assert_eq!(reparsed.to_string(), rendered);
    }
}
