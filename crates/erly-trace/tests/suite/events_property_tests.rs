//! Sampled property tests for the event readers. The invariant under
//! test is totality: `frames`, `events`, and `parse_event` must never
//! panic, and every failure must surface as `Err(TraceError)`. The
//! generators sample bounded inputs, so each run is evidence for the
//! sampled cases, not exhaustive proof of the invariant; the fixture
//! and unit tests pin the accepted shapes on constructed inputs.

use erly_etf::decode_with_prefix;
use erly_trace::events::{Frame, events, frames, parse_event};
use proptest::prelude::*;

proptest! {
    /// `frames` is total: any byte sequence either yields valid frames or
    /// returns `Err(TraceError)`. It must never panic.
    /// Clipped to 64 KB to keep test time bounded.
    #[test]
    fn frames_never_panics(data in prop::collection::vec(any::<u8>(), 0..=65536)) {
        for _frame in frames(&data) {
            // ignore Ok or Err -- just ensure no panic
        }
    }

    /// `events` is total: any byte sequence either yields typed events or
    /// returns `Err(TraceError)`. It must never panic.
    #[test]
    fn events_never_panics(data in prop::collection::vec(any::<u8>(), 0..=65536)) {
        for _ev in events(&data) {
            // ignore Ok or Err -- just ensure no panic
        }
    }

    /// Frame-iterator invariant: the sum of (5 + payload_size) for all
    /// Term frames plus (5) for all Drop frames must equal the input length
    /// when the iterator runs to completion without error.
    #[test]
    fn frame_sizes_sum_to_input_length(data in prop::collection::vec(any::<u8>(), 0..=4096)) {
        let mut total = 0usize;
        let mut clean = true;
        for frame_result in frames(&data) {
            match frame_result {
                Ok(Frame::Term { payload }) => {
                    total += 5 + payload.len();
                }
                Ok(Frame::Drop { .. }) => {
                    total += 5;
                }
                Err(_) => {
                    clean = false;
                    break;
                }
            }
        }
        if clean {
            prop_assert_eq!(total, data.len());
        }
    }

    /// `parse_event` on any ETF-decodable term never panics.
    /// Samples arbitrary bytes; when they happen to decode as ETF, the
    /// decoded term runs through `parse_event`. This is sampled
    /// no-panic coverage only: it does not require successful typed
    /// projection, and accepted structured terms are pinned by the
    /// fixture and unit tests.
    #[test]
    fn parse_event_never_panics(
        data in prop::collection::vec(any::<u8>(), 0..=256)
    ) {
        if let Ok(term) = decode_with_prefix(&data) {
            let _result = parse_event(term);
            // just ensure no panic
        }
    }
}
