//! Property tests for `erly_storage::dets`.
//!
//! The bar is panic-freedom over bounded samples: arbitrary bytes in,
//! either an `Err` out or a `DetsFile` whose `objects()` iterator is
//! consumed up to a generous `take()` cap with no panic along the way.
//! The cap bounds each sample; complete-iteration behaviour over real
//! files is covered by the committed fixtures and the oracle test.

use erly_storage::dets::{parse, parse_permissive};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        ..ProptestConfig::default()
    })]

    /// Strict `parse` over arbitrary bytes never panics; either
    /// returns `Err` or a `DetsFile` whose iterator is sampled
    /// without panic. The 4096-byte cap is large enough to span the
    /// 312-byte header plus the 1024-byte segment-array pointer
    /// region, so some inputs reach segment-table lookups (rather
    /// than tripping `HeaderTruncated` immediately).
    #[test]
    fn parse_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..4096)) {
        // Sampling bound only: consume at most the first 10_000 items
        // of the iterator to keep the test fast. Nothing here requires
        // a generated sample to be admitted as a DETS file; successful
        // admission is exercised by the committed fixtures.
        if let Ok(file) = parse(&bytes) {
            let _ = file.objects().take(10_000).count();
        }
    }

    /// Permissive `parse_permissive` over arbitrary bytes likewise
    /// never panics.
    #[test]
    fn parse_permissive_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..4096)) {
        if let Ok(file) = parse_permissive(&bytes) {
            let _ = file.objects().take(10_000).count();
        }
    }

    /// A 312-byte slice that begins with the magic cookie and other
    /// plausible header fields still parses and iterates without
    /// panic. This is a header-admission witness: the generated
    /// headers leave m = next = 0, so the iterator's slot bound is
    /// empty and no pointer traversal runs here. Pointer traversal
    /// under real hash geometry is covered by the committed fixtures
    /// (`dets_lookup.rs`, `dets_oracle.rs`).
    #[test]
    fn cookie_plus_random_tail_never_panics(
        tail in proptest::collection::vec(any::<u8>(), 0..2048),
    ) {
        let mut bytes = vec![0u8; 312];
        bytes[4..8].copy_from_slice(&0x00ab_cdefu32.to_be_bytes()); // cookie
        bytes[8..12].copy_from_slice(&1u32.to_be_bytes());          // closed_properly
        bytes[12..16].copy_from_slice(&1u32.to_be_bytes());         // type=set
        bytes[16..20].copy_from_slice(&9u32.to_be_bytes());         // version
        bytes[28..32].copy_from_slice(&1u32.to_be_bytes());         // keypos=1
        bytes[48..52].copy_from_slice(&1u32.to_be_bytes());         // hash_method=phash2
        bytes.extend(tail);
        if let Ok(file) = parse_permissive(&bytes) {
            let _ = file.objects().take(10_000).count();
        }
    }
}
