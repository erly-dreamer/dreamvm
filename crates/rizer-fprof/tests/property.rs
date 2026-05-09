//! Property tests for `rizer_fprof::parse`.
//!
//! Goal: confirm `parse` does not panic on arbitrary bytes.
//! Errors are recoverable (typed `FprofError`) or partial
//! decode + `FprofEvent::Unknown` for unrecognised term shapes;
//! either is acceptable. A panic is not.

use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(500))]

    /// `parse` never panics on arbitrary bytes.
    #[test]
    fn parse_never_panics_on_arbitrary_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..256)) {
        let _ = rizer_fprof::parse(&bytes);
    }

    /// `parse` never panics on arbitrary frame-shaped bytes
    /// (op + size + body), focused on the framing layer the
    /// crate composes from rizer-trace-events.
    #[test]
    fn parse_never_panics_on_frame_shaped_bytes(
        op in any::<u8>(),
        size in 0u32..512,
        body in proptest::collection::vec(any::<u8>(), 0..512),
    ) {
        let mut bytes = Vec::with_capacity(5 + body.len());
        bytes.push(op);
        bytes.extend_from_slice(&size.to_be_bytes());
        bytes.extend_from_slice(&body);
        let _ = rizer_fprof::parse(&bytes);
    }
}
