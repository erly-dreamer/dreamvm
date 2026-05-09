//! Property tests: arbitrary bytes never panic for
//! `parse_metadata`. The directory walker is exercised via
//! unit tests.

use proptest::prelude::*;
use rizer_ttb::parse_metadata;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn parse_metadata_never_panics(bytes in any::<Vec<u8>>()) {
        let _ = parse_metadata(&bytes);
    }
}
