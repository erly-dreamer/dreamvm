//! Parser for `=binary:HexAddr` section bodies.
//!
//! Body shape is a single line: `<hex_size>:<base64_bytes>`. Sections
//! are walked lazily via [`crate::CrashDump::parse_binary`] and
//! [`crate::CrashDump::iter_binaries`]; this module contains the
//! shared decode helper.

use base64::Engine;

use crate::types::BinaryData;

/// Decode one binary section body. Returns `None` when the body is
/// malformed (missing colon, non-hex size, base64 decode failure).
pub(crate) fn decode_binary_body(body: &str, address: u64) -> Option<BinaryData> {
    let first_line = body.lines().next()?.trim_end_matches('\r');
    let colon_pos = first_line.find(':')?;
    let size = u64::from_str_radix(&first_line[..colon_pos], 16).ok()?;
    let b64_data = &first_line[colon_pos + 1..];
    let data = base64::engine::general_purpose::STANDARD
        .decode(b64_data)
        .ok()?;
    Some(BinaryData {
        address,
        size,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_base64_body() {
        let body = "44:L2hvbWUvZGV2dXNlci8=\n";
        let data = decode_binary_body(body, 0x55EAA4C901C0).unwrap();
        assert_eq!(data.address, 0x55EAA4C901C0);
        assert_eq!(data.size, 0x44);
        assert_eq!(data.data, b"/home/devuser/".to_vec());
    }
}
