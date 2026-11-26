//! Parser for the `=literals` section.
//!
//! Process heaps (`=proc_heap:Pid`) are parsed lazily via methods on
//! [`crate::CrashDump`]. [`parse_literals`] decodes the indexed source on
//! every call and returns freshly owned `(area, warnings)` values; nothing
//! is cached here. [`crate::CrashDump::load_all_terms`] is what publishes a
//! decoded area on `CrashDump::literals` (present even when every row
//! failed to decode, alongside the aggregated warning copies).

use super::{binary::BinaryEncoding, term::parse_heap_entry_with};
use crate::index::SectionRef;
use crate::types::{HeapEntry, LiteralArea, ParseWarning, WarningTag};

/// Parse the `=literals` section, when present.
///
/// Returns `Some((area, warnings))` when the section is present.
/// `warnings` records lines that could not be parsed as heap entries.
/// Returns `None` when no `=literals` section is present.
pub fn parse_literals(
    sections: &[SectionRef<'_>],
    source: &[u8],
    encoding: BinaryEncoding,
) -> Option<(LiteralArea, Vec<ParseWarning>)> {
    let section = sections.iter().find(|s| s.tag == "literals")?;
    let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
    let body = std::str::from_utf8(body_bytes).unwrap_or("");

    let (entries, warnings) = decode_heap_entries(body, encoding);
    Some((LiteralArea { entries }, warnings))
}

fn decode_heap_entries(
    body: &str,
    encoding: BinaryEncoding,
) -> (Vec<(u64, HeapEntry)>, Vec<ParseWarning>) {
    let mut entries = Vec::new();
    let mut warnings = Vec::new();
    for (line_idx, line) in body.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.starts_with('=') || line.is_empty() {
            break;
        }
        if let Some((addr, entry)) = parse_heap_entry_with(line, encoding) {
            entries.push((addr, entry));
        } else {
            warnings.push(ParseWarning {
                tag: WarningTag::Literals,
                line: line_idx as u32,
                detail: format!("unparseable literals entry: {line}"),
            });
        }
    }
    (entries, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_two_heap_entries() {
        let body = "7F98C2A213D0:t3:A5:state,H7F98C2A19038,N\n\
                    7F98C2A19098:t2:H7F98C2A19160,H7F98C2A19170\n";
        let (entries, warnings) = decode_heap_entries(body, BinaryEncoding::Base64);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, 0x7F98C2A213D0);
        assert!(warnings.is_empty());
    }

    #[test]
    fn next_section_marker_terminates() {
        let body = "AAAA:t0:\n=proc_dictionary:<0.1.0>\nignored\n";
        let (entries, _) = decode_heap_entries(body, BinaryEncoding::Base64);
        assert_eq!(entries.len(), 1);
    }
}
