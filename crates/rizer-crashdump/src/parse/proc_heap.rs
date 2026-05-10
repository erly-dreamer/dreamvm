//! Parser for the `=literals` section.
//!
//! Process heaps (`=proc_heap:Pid`) are parsed lazily via methods on
//! [`crate::CrashDump`]; the literal area is read once via
//! [`parse_literals`] and cached on `CrashDump::literals`.

use crate::index::SectionRef;
use crate::parse::term::parse_heap_entry;
use crate::types::{HeapEntry, LiteralArea};

/// Parse the `=literals` section, when present.
pub fn parse_literals(sections: &[SectionRef<'_>], source: &[u8]) -> Option<LiteralArea> {
    let section = sections.iter().find(|s| s.tag == "literals")?;
    let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
    let body = std::str::from_utf8(body_bytes).unwrap_or("");

    let entries = decode_heap_entries(body);
    Some(LiteralArea { entries })
}

fn decode_heap_entries(body: &str) -> Vec<(u64, HeapEntry)> {
    let mut entries = Vec::new();
    for line in body.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with('=') || line.is_empty() {
            break;
        }
        if let Some((addr, entry)) = parse_heap_entry(line) {
            entries.push((addr, entry));
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_two_heap_entries() {
        let body = "7F98C2A213D0:t3:A5:state,H7F98C2A19038,N\n\
                    7F98C2A19098:t2:H7F98C2A19160,H7F98C2A19170\n";
        let entries = decode_heap_entries(body);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, 0x7F98C2A213D0);
    }

    #[test]
    fn next_section_marker_terminates() {
        let body = "AAAA:t0:\n=proc_dictionary:<0.1.0>\nignored\n";
        let entries = decode_heap_entries(body);
        assert_eq!(entries.len(), 1);
    }
}
