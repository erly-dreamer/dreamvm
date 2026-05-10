//! Parser for `=binary:HexAddr` sections.
//!
//! Body shape is a single line: `<hex_size>:<base64_bytes>`.

use base64::Engine;

use crate::index::SectionRef;
use crate::types::BinaryData;

/// Parse all `=binary:HexAddr` sections in source order.
///
/// Sections that lack a hex address id, or whose body cannot be base64
/// decoded, are skipped silently.
pub fn parse_binaries(sections: &[SectionRef<'_>], source: &[u8]) -> Vec<BinaryData> {
    let mut result = Vec::new();
    for section in sections.iter().filter(|s| s.tag == "binary") {
        let Some(addr_str) = section.id else {
            continue;
        };
        let Ok(address) = u64::from_str_radix(addr_str.trim(), 16) else {
            continue;
        };

        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");

        if let Some(data) = parse_binary_body(body, address) {
            result.push(data);
        }
    }
    result
}

fn parse_binary_body(body: &str, address: u64) -> Option<BinaryData> {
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
        let data = parse_binary_body(body, 0x55EAA4C901C0).unwrap();
        assert_eq!(data.address, 0x55EAA4C901C0);
        assert_eq!(data.size, 0x44);
        assert_eq!(data.data, b"/home/devuser/".to_vec());
    }
}
