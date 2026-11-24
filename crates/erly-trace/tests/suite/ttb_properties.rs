//! Property tests: arbitrary bytes never panic for
//! `parse_metadata`. The directory walker is exercised via
//! unit tests.

use erly_etf::Term;
use erly_trace::ttb::parse_metadata;
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn parse_metadata_never_panics(bytes in any::<Vec<u8>>()) {
        let _ = parse_metadata(&bytes);
    }

    /// The long-form escape path must never panic regardless of payload
    /// size. Constructs a syntactically valid long-form frame with an
    /// arbitrary binary payload and verifies that parse_metadata
    /// either succeeds or returns a typed error -- never panics.
    #[test]
    fn parse_metadata_long_form_never_panics(payload in any::<Vec<u8>>()) {
        let inner = Term::Tuple(vec![
            Term::Atom("k".parse().unwrap()),
            Term::Binary(payload),
        ]);
        let etf = erly_etf::encode_with_prefix(&inner);
        let n = etf.len();
        let size_marker = Term::Tuple(vec![
            Term::Atom("$size".parse().unwrap()),
            Term::Integer(n as i32),
        ]);
        let sb = erly_etf::encode_with_prefix(&size_marker);
        if sb.len() > 255 {
            // Skip: sb_len must fit in u8. This cannot happen for
            // realistic payload sizes but proptest may synthesise extremes.
            return Ok(());
        }
        let mut frame = Vec::with_capacity(1 + sb.len() + etf.len());
        frame.push(sb.len() as u8);
        frame.extend_from_slice(&sb);
        frame.extend_from_slice(&etf);
        let _ = parse_metadata(&frame);
    }
}
