//! Property tests: arbitrary bytes never panic for any of the
//! three parser entry points. Segment iteration runs under a
//! `take` cap so adversarial inputs stay bounded in test time;
//! the properties assert panic-freedom, not iterator exhaustion.

use erly_storage::disk_log::{parse_index, parse_segment, parse_size};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        ..ProptestConfig::default()
    })]

    #[test]
    fn parse_segment_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..2048)) {
        if let Ok(seg) = parse_segment(&bytes) {
            // Cap iteration to keep adversarial inputs from spinning;
            // the bad-byte scanner advances 1 byte per iteration so
            // this is bounded by `bytes.len()` already, plus a safety cap.
            let _ = seg.entries().take(10_000).count();
        }
    }

    #[test]
    fn parse_index_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        let _ = parse_index(&bytes);
    }

    #[test]
    fn parse_size_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..32)) {
        let _ = parse_size(&bytes);
    }

    /// Headers + random tail: hits the entry-iteration path.
    #[test]
    fn segment_with_random_tail_never_panics(
        tail in proptest::collection::vec(any::<u8>(), 0..2048),
    ) {
        let mut bytes: Vec<u8> = vec![1, 2, 3, 4, 99, 88, 77, 11];
        bytes.extend(tail);
        if let Ok(seg) = parse_segment(&bytes) {
            let _ = seg.entries().take(10_000).count();
        }
    }
}
