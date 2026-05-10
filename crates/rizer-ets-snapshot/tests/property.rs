//! Property tests for `rizer_ets_snapshot::parse`.
//!
//! Goal: confirm `parse` does not panic on arbitrary byte input.
//! Either an `Ok(EtsSnapshot)` or a typed `EtsSnapshotError` is acceptable.
//! A panic is not.

use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// `parse` never panics on arbitrary byte input.
    #[test]
    fn parse_never_panics_on_arbitrary_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..=4096)) {
        let _ = rizer_ets_snapshot::parse(&bytes);
    }

    /// `parse` never panics on completely empty input.
    #[test]
    fn parse_never_panics_on_empty(_dummy in 0u8..1) {
        let _ = rizer_ets_snapshot::parse(&[]);
    }

    /// `parse` never panics on inputs that start with the valid disk_log
    /// file header magic but have arbitrary content after it.
    #[test]
    fn parse_never_panics_on_valid_header_arbitrary_body(
        body in proptest::collection::vec(any::<u8>(), 0..=1024)
    ) {
        let mut bytes = vec![0x01, 0x02, 0x03, 0x04, 0x63, 0x58, 0x4d, 0x0b];
        bytes.extend_from_slice(&body);
        let _ = rizer_ets_snapshot::parse(&bytes);
    }
}
