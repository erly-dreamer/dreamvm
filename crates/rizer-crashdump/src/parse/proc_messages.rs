//! Parser for `=proc_messages:Pid` sections.
//!
//! Each line in the body decodes as one inline term (a message in the
//! mailbox). OTP emits the message verbatim, possibly as a `HeapPointer`
//! when the message lives on the process heap.

use rizer_symbols::Atom;

use super::pid_port::parse_pid;
use super::term::parse_inline_term;
use crate::index::SectionRef;
use crate::types::{ProcessMessages, TermValue};

/// Parse all `=proc_messages:Pid` sections in source order.
pub fn parse_proc_messages(
    sections: &[SectionRef<'_>],
    source: &[u8],
    local_node: &Atom,
) -> Vec<ProcessMessages> {
    let mut result = Vec::new();
    for section in sections.iter().filter(|s| s.tag == "proc_messages") {
        let Some(pid_str) = section.id else {
            continue;
        };
        let Some(pid) = parse_pid(pid_str.trim(), local_node) else {
            continue;
        };

        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");

        let messages = parse_message_lines(body);
        result.push(ProcessMessages { pid, messages });
    }
    result
}

fn parse_message_lines(body: &str) -> Vec<TermValue> {
    let mut messages = Vec::new();
    for line in body.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with('=') || line.is_empty() {
            break;
        }
        if let Some((msg, _)) = parse_inline_term(line) {
            messages.push(msg);
        }
    }
    messages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_heap_pointer_messages() {
        let body = "H7FCD17BBD4A8\nH7FCD17BBD4C0\n";
        let msgs = parse_message_lines(body);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0], TermValue::HeapPointer(0x7FCD17BBD4A8));
    }
}
