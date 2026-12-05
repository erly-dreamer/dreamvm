//! Property tests for `erly_storage::ets::parse`.
//!
//! Goal: confirm `parse` does not panic on arbitrary byte input.
//! Either an `Ok(EtsSnapshot)` or a typed `EtsSnapshotError` is acceptable.
//! A panic is not.

use erly_storage::ets::EtsSnapshotError;
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// `parse` never panics on arbitrary byte input.
    #[test]
    fn parse_never_panics_on_arbitrary_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..=4096)) {
        let _ = erly_storage::ets::parse(&bytes);
    }

    /// The outer disk_log *file* header is valid but the ETS table
    /// header and everything after it are arbitrary bytes: `parse` must
    /// stay panic-free through the framing, object, and trailer walk.
    /// (The ETS table header itself is not fixed here; valid-table
    /// behaviour is pinned by the unit and oracle suites.)
    #[test]
    fn parse_never_panics_on_valid_file_header_arbitrary_body(
        body in proptest::collection::vec(any::<u8>(), 0..=1024)
    ) {
        let mut bytes = vec![0x01, 0x02, 0x03, 0x04, 0x63, 0x58, 0x4d, 0x0b];
        bytes.extend_from_slice(&body);
        let _ = erly_storage::ets::parse(&bytes);
    }
}

/// Fixed empty input: not a disk_log segment, so `parse` must return
/// the typed disk-log error rather than panicking.
#[test]
fn parse_empty_input_reports_typed_disk_log_error() {
    let err = erly_storage::ets::parse(&[]).expect_err("empty input cannot parse");
    assert!(
        matches!(err, EtsSnapshotError::DiskLog(_)),
        "expected DiskLog error, got: {err:?}"
    );
}
