//! Parser for `=binary:HexAddr` section bodies.
//!
//! Body shape is a single line: `<hex_size>:<base64_bytes>`. Sections
//! are walked lazily via [`crate::CrashDump::parse_binary`] and
//! [`crate::CrashDump::iter_binaries`]; this module contains the
//! shared decode helper.

use base64::Engine;

use crate::types::BinaryData;

/// Version 0.5 switched binary payloads from hex to Base64.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum BinaryEncoding {
    Hex,
    #[default]
    Base64,
}

impl BinaryEncoding {
    /// Decode a declared-size payload prefix and return its unconsumed suffix.
    pub(crate) fn decode(self, input: &str) -> Option<(Vec<u8>, &str)> {
        let (size, payload) = input.split_once(':')?;
        let size = usize::from_str_radix(size, 16).ok()?;
        let width = match self {
            Self::Hex => size.checked_mul(2)?,
            Self::Base64 => base64::encoded_len(size, true)?,
        };
        let (encoded, rest) = payload.split_at_checked(width)?;
        let data: Vec<u8> = match self {
            Self::Hex => encoded
                .as_bytes()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&[hi, lo]| {
                    let hi = char::from(hi).to_digit(16)?;
                    let lo = char::from(lo).to_digit(16)?;
                    Some(((hi << 4) | lo) as u8)
                })
                .collect::<Option<_>>()?,
            Self::Base64 => base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .ok()?,
        };
        (data.len() == size).then_some((data, rest))
    }
}

/// Decode one binary section body. Returns `None` when the body is
/// malformed or the payload does not match its declared size.
pub(crate) fn decode_binary_body(
    body: &str,
    address: u64,
    encoding: BinaryEncoding,
) -> Option<BinaryData> {
    let (data, rest) = encoding.decode(body.lines().next()?)?;
    rest.trim_end().is_empty().then_some(BinaryData {
        address,
        size: data.len() as u64,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_base64_body() {
        let body = "E:QkVBTSBiaW5hcnkgMDE=\n";
        let data = decode_binary_body(body, 0x55EAA4C901C0, BinaryEncoding::Base64).unwrap();
        assert_eq!(data.address, 0x55EAA4C901C0);
        assert_eq!(data.size, 0xE);
        assert_eq!(data.data, b"BEAM binary 01");
    }
}
