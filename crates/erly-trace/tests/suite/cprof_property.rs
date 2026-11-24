//! Property tests for `erly_trace::cprof::parse_bytes`.
//!
//! Goal: confirm `parse_bytes` does not panic on arbitrary byte input.
//! Either an `Ok(CprofAnalysis)` or a typed `CprofError` is acceptable.
//! A panic is not.

use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// `parse_bytes` never panics on arbitrary byte input.
    #[test]
    fn parse_bytes_never_panics(bytes in proptest::collection::vec(any::<u8>(), 0..1024)) {
        let _ = erly_trace::cprof::parse_bytes(&bytes);
    }

    /// `parse_bytes` never panics on bytes that start with the ETF version
    /// prefix byte (131), exercising the decode path more deeply.
    #[test]
    fn parse_bytes_never_panics_with_etf_prefix(
        rest in proptest::collection::vec(any::<u8>(), 0..1023)
    ) {
        let mut bytes = vec![131u8];
        bytes.extend_from_slice(&rest);
        let _ = erly_trace::cprof::parse_bytes(&bytes);
    }
}
