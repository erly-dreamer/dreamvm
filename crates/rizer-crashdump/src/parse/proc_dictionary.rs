//! Parser for `=proc_dictionary:Pid` sections.
//!
//! Each line is one entry, decoded as an inline term. The dump does not
//! pair entries explicitly into `(key, value)` -- consumers that need the
//! pairing follow heap pointers or treat consecutive entries as a stream.

use rizer_symbols::Atom;

use super::pid_port::parse_pid;
use super::term::parse_inline_term;
use crate::index::SectionRef;
use crate::types::{ProcessDictionary, TermValue};

/// Parse all `=proc_dictionary:Pid` sections in source order.
pub fn parse_proc_dictionaries(
    sections: &[SectionRef<'_>],
    source: &[u8],
    local_node: &Atom,
) -> Vec<ProcessDictionary> {
    let mut result = Vec::new();
    for section in sections.iter().filter(|s| s.tag == "proc_dictionary") {
        let Some(pid_str) = section.id else {
            continue;
        };
        let Some(pid) = parse_pid(pid_str.trim(), local_node) else {
            continue;
        };

        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");

        let entries = parse_dict_entries(body);
        result.push(ProcessDictionary { pid, entries });
    }
    result
}

fn parse_dict_entries(body: &str) -> Vec<TermValue> {
    let mut entries = Vec::new();
    for line in body.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with('=') || line.is_empty() {
            break;
        }
        if let Some((term, _)) = parse_inline_term(line) {
            entries.push(term);
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_three_heap_pointers() {
        let body = "H7F98C2A12A68\nH7F98C2A12A80\nH7F98C2A12A98\n";
        let entries = parse_dict_entries(body);
        assert_eq!(entries.len(), 3);
    }
}
