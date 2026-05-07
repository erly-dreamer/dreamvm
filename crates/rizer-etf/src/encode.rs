//! ETF encoding: [`Term`] -> bytes.
//!
//! Two entry points per the scope doc: [`encode_with_prefix`]
//! prepends the leading 131 version byte; [`encode_term`] appends a
//! term with no prefix to a caller-owned buffer (used by chained
//! encoders and the distribution layer).
//!
//! The encoder always emits canonical OTP-26+ shapes
//! (`NEW_PID_EXT`, `V4_PORT_EXT`, `NEWER_REFERENCE_EXT`,
//! `ATOM_UTF8_EXT` / `SMALL_ATOM_UTF8_EXT`).

use crate::Term;

/// Encode a term with the leading 131 version byte. The standalone
/// form `binary_to_term/1` accepts.
pub fn encode_with_prefix(_term: &Term) -> Vec<u8> {
    todo!("phase 2, item 4")
}

/// Append a term's encoded bytes to `out` with no version-byte
/// prefix. Used by the distribution layer and for chained payload
/// emission.
pub fn encode_term(_term: &Term, _out: &mut Vec<u8>) {
    todo!("phase 2, item 4")
}
