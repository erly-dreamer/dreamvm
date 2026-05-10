//! Parsers for `=proc_heap:Pid` and `=literals` sections.
//!
//! Both sections use the same format: one heap entry per line, each as
//! `<hex_addr>:<payload>`. The parsers preserve addresses so consumers
//! can build a global address-to-entry map for `HeapPointer`
//! resolution.

use rizer_symbols::Atom;

use super::pid_port::parse_pid;
use super::term::parse_heap_entry;
use crate::index::SectionRef;
use crate::types::{HeapEntry, LiteralArea, ProcessHeap};

/// Parse all `=proc_heap:Pid` sections in source order.
///
/// Sections that lack a numeric pid id are skipped silently.
pub fn parse_proc_heaps(
    sections: &[SectionRef<'_>],
    source: &[u8],
    local_node: &Atom,
) -> Vec<ProcessHeap> {
    let mut result = Vec::new();
    for section in sections.iter().filter(|s| s.tag == "proc_heap") {
        let Some(pid_str) = section.id else {
            continue;
        };
        let Some(pid) = parse_pid(pid_str.trim(), local_node) else {
            continue;
        };

        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");

        let entries = parse_heap_entries(body);
        result.push(ProcessHeap { pid, entries });
    }
    result
}

/// Parse the `=literals` section, when present.
///
/// Returns `None` when the dump does not contain a `=literals` section.
pub fn parse_literals(sections: &[SectionRef<'_>], source: &[u8]) -> Option<LiteralArea> {
    let section = sections.iter().find(|s| s.tag == "literals")?;
    let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
    let body = std::str::from_utf8(body_bytes).unwrap_or("");

    let entries = parse_heap_entries(body);
    Some(LiteralArea { entries })
}

fn parse_heap_entries(body: &str) -> Vec<(u64, HeapEntry)> {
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
        let entries = parse_heap_entries(body);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, 0x7F98C2A213D0);
        assert_eq!(entries[1].0, 0x7F98C2A19098);
    }

    #[test]
    fn empty_body_yields_zero_entries() {
        assert!(parse_heap_entries("").is_empty());
    }

    #[test]
    fn next_section_marker_terminates() {
        let body = "AAAA:t0:\n=proc_dictionary:<0.1.0>\nignored\n";
        let entries = parse_heap_entries(body);
        assert_eq!(entries.len(), 1);
    }
}
