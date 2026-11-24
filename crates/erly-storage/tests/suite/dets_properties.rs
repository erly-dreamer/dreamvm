//! Property tests for `erly-dets`.
//!
//! The bar is panic-freedom: arbitrary bytes in, either an `Err`
//! out or a `DetsFile` whose `objects()` iterator terminates with
//! a bounded sequence of `Result` items, none of which panic. This
//! is the trust-model invariant for a format crate.

use erly_storage::dets::{parse, parse_permissive};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        ..ProptestConfig::default()
    })]

    /// Strict `parse` over arbitrary bytes never panics; either
    /// returns `Err` or a `DetsFile` whose iterator terminates
    /// without panic. The 4096-byte cap is large enough to span the
    /// 312-byte header plus the 1024-byte segment-array pointer
    /// region, so some inputs reach segment-table lookups (rather
    /// than tripping `HeaderTruncated` immediately).
    #[test]
    fn parse_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..4096)) {
        // Cap iteration to a generous upper bound to keep the
        // test fast; any well-formed parse will terminate sooner.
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

    /// A 312-byte slice that begins with the magic cookie at the
    /// right offset still terminates iteration without panic. This
    /// covers the path where the header looks plausible and the
    /// iterator follows pointers; pointer bounds-checks must hold.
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
