//! ETF decoding: bytes -> [`Term`].
//!
//! Two entry points per the scope doc: [`decode_with_prefix`]
//! validates the leading 131 version byte; [`decode_term`] decodes
//! one term with no prefix and returns the unread tail (used by the
//! distribution layer).

use crate::Term;
use crate::error::DecodeError;

/// Decode a single ETF term, validating the leading 131 version
/// byte. The standalone form produced by `term_to_binary/1`.
pub fn decode_with_prefix(_bytes: &[u8]) -> Result<Term, DecodeError> {
    todo!("phase 2, item 3")
}

/// Decode a single ETF term with no version-byte prefix. Returns the
/// decoded term and the unread suffix. Used by the distribution
/// layer when the version byte is implied by the distribution
/// header.
pub fn decode_term(_bytes: &[u8]) -> Result<(Term, &[u8]), DecodeError> {
    todo!("phase 2, item 3")
}
