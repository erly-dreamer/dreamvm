//! Parser for `=timer:Pid` sections.
//!
//! Emitted per-process by the emulator for each pending BIF timer
//! (`erlang:send_after`, `erlang:start_timer`).

use erly_symbols::Atom;

use super::parse_num_or_warn;
use super::pid_port::parse_pid;
use crate::index::SectionRef;
use crate::types::{ParseWarning, TimerEntry, WarningTag};

/// Parse all `=timer:Pid` sections in source order.
///
/// A `Time left` value that does not parse as a `u64` records a
/// [`ParseWarning`] and falls back to 0.
pub fn parse_timers(
    sections: &[SectionRef<'_>],
    source: &[u8],
    local_node: &Atom,
    warnings: &mut Vec<ParseWarning>,
) -> Vec<TimerEntry> {
    let mut result = Vec::with_capacity(sections.len());
    for section in sections {
        debug_assert_eq!(section.tag, "timer");
        let Some(pid_str) = section.id else {
            continue;
        };
        let Some(pid) = parse_pid(pid_str.trim(), local_node) else {
            continue;
        };

        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");

        result.push(parse_timer_body(pid, body, warnings));
    }
    result
}

fn parse_timer_body(
    pid: erly_symbols::Pid,
    body: &str,
    warnings: &mut Vec<ParseWarning>,
) -> TimerEntry {
    let mut message: Option<String> = None;
    let mut time_left: u64 = 0;

    for (line_idx, line) in body.lines().enumerate() {
        let line_idx = line_idx as u32;
        let line = line.trim_end_matches('\r');
        if line.starts_with('=') || line.is_empty() {
            break;
        }
        let Some(colon_pos) = line.find(": ") else {
            continue;
        };
        let key = &line[..colon_pos];
        let val = line[colon_pos + 2..].trim_end();

        match key {
            "Message" => message = Some(val.to_string()),
            "Time left" => {
                time_left = parse_num_or_warn(val, WarningTag::Timer, line_idx, key, warnings);
            }
            _ => {}
        }
    }

    TimerEntry {
        owner: pid,
        message: message.unwrap_or_default(),
        time_left,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn local_node() -> Atom {
        Atom::from_str("nonode@nohost").unwrap()
    }

    #[test]
    fn parse_simple_atom_message() {
        let body = "Message: refresh_timeout\nTime left: 3599844\n";
        let pid = parse_pid("<0.56.0>", &local_node()).unwrap();
        let mut warnings = Vec::new();
        let entry = parse_timer_body(pid, body, &mut warnings);
        assert_eq!(entry.owner.id(), 56);
        assert_eq!(entry.message, "refresh_timeout");
        assert_eq!(entry.time_left, 3599844);
    }

    #[test]
    fn parse_tuple_message() {
        let body = "Message: {timeout,#Ref<0.1.2.3>,#Ref<0.4.5.6>}\nTime left: 875\n";
        let pid = parse_pid("<0.71.0>", &local_node()).unwrap();
        let mut warnings = Vec::new();
        let entry = parse_timer_body(pid, body, &mut warnings);
        assert!(entry.message.starts_with("{timeout,"));
        assert_eq!(entry.time_left, 875);
    }
}
