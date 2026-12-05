//! Parser for `=timer:Id` sections.
//!
//! Emitted by the emulator for each pending BIF timer
//! (`erlang:send_after`, `erlang:start_timer`). The section tag carries
//! the recipient: a pid, or the registered name for a timer started
//! with a name receiver (`erts/emulator/beam/erl_hl_timer.c`).

use erly_symbols::Atom;

use super::atoms::parse_display_atom;
use super::parse_num_or_warn;
use super::pid_port::parse_pid;
use crate::index::SectionRef;
use crate::types::{ParseWarning, TimerEntry, TimerRecipient, WarningTag};

/// Parse all `=timer:Id` sections in source order.
///
/// A `Time left` value that does not parse as a `u64` records a
/// [`ParseWarning`] and falls back to 0; a body without a `Time left`
/// line at all records the same substitution as a warning, since a
/// complete timer body always carries the field.
/// Sections whose id is neither a pid nor an atom name are skipped.
pub fn parse_timers(
    sections: &[SectionRef<'_>],
    source: &[u8],
    local_node: &Atom,
    warnings: &mut Vec<ParseWarning>,
) -> Vec<TimerEntry> {
    let mut result = Vec::with_capacity(sections.len());
    for section in sections {
        debug_assert_eq!(section.tag, "timer");
        let Some(id) = section.id else {
            continue;
        };
        let id = id.trim();
        let recipient = if let Some(pid) = parse_pid(id, local_node) {
            TimerRecipient::Pid(pid)
        } else if !id.starts_with('<')
            && let Ok(name) = parse_display_atom(id)
        {
            // A registered-name recipient prints as an atom name; an
            // angle-bracketed id that failed pid parsing is malformed,
            // not a name.
            TimerRecipient::RegisteredName(name)
        } else {
            continue;
        };

        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).unwrap_or("");

        result.push(parse_timer_body(recipient, body, warnings));
    }
    result
}

fn parse_timer_body(
    recipient: TimerRecipient,
    body: &str,
    warnings: &mut Vec<ParseWarning>,
) -> TimerEntry {
    let mut message: Option<String> = None;
    let mut time_left: Option<u64> = None;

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
                time_left = Some(parse_num_or_warn(
                    val,
                    WarningTag::Timer,
                    line_idx,
                    key,
                    warnings,
                ));
            }
            _ => {}
        }
    }

    TimerEntry {
        recipient,
        message: message.unwrap_or_default(),
        time_left: time_left.unwrap_or_else(|| {
            warnings.push(ParseWarning {
                tag: WarningTag::Timer,
                line: 0,
                detail: "timer body has no 'Time left' field; substituting 0".to_string(),
            });
            0
        }),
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
        let entry = parse_timer_body(TimerRecipient::Pid(pid), body, &mut warnings);
        assert_eq!(warnings, &[]);
        let TimerRecipient::Pid(owner) = &entry.recipient else {
            panic!("expected a pid recipient");
        };
        assert_eq!(owner.id(), 56);
        assert_eq!(entry.message, "refresh_timeout");
        assert_eq!(entry.time_left, 3599844);
    }

    #[test]
    fn parse_tuple_message() {
        let body = "Message: {timeout,#Ref<0.1.2.3>,#Ref<0.4.5.6>}\nTime left: 875\n";
        let pid = parse_pid("<0.71.0>", &local_node()).unwrap();
        let mut warnings = Vec::new();
        let entry = parse_timer_body(TimerRecipient::Pid(pid), body, &mut warnings);
        assert!(entry.message.starts_with("{timeout,"));
        assert_eq!(entry.time_left, 875);
    }

    #[test]
    fn parse_registered_name_recipient() {
        // OTP prints the registered name in the section tag when the
        // timer was started with a name receiver.
        let body = "Message: tick\nTime left: 42\n";
        let name = parse_display_atom("timer_keeper").unwrap();
        let mut warnings = Vec::new();
        let entry = parse_timer_body(TimerRecipient::RegisteredName(name), body, &mut warnings);
        assert_eq!(
            entry.recipient,
            TimerRecipient::RegisteredName(Atom::from_str("timer_keeper").unwrap())
        );
        assert_eq!(entry.time_left, 42);
        assert_eq!(warnings, &[]);
    }

    #[test]
    fn missing_time_left_is_a_warning_not_a_produced_zero() {
        let body = "Message: refresh_timeout\n";
        let pid = parse_pid("<0.56.0>", &local_node()).unwrap();
        let mut warnings = Vec::new();
        let entry = parse_timer_body(TimerRecipient::Pid(pid), body, &mut warnings);
        assert_eq!(entry.time_left, 0);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].detail.contains("'Time left'"));
    }

    #[test]
    fn section_ids_that_are_neither_pid_nor_atom_are_skipped() {
        let local = local_node();
        let source = b"=timer:<garbage\nMessage: x\nTime left: 1\n";
        let text = std::str::from_utf8(source).unwrap();
        let (index, _, _) = crate::index::build_index(source, text);
        let warnings = &mut Vec::new();
        let timers = parse_timers(index.sections_by_tag("timer"), source, &local, warnings);
        assert!(timers.is_empty());
        assert!(warnings.is_empty());
    }

    #[test]
    fn registered_name_sections_are_kept() {
        let local = local_node();
        // print_atom_name quotes a registered name that is not a bare
        // lowercase atom (erl_printf_term.c), so a timer started for
        // 'my timer' arrives with a quoted section tag.
        let source = b"=timer:timer_keeper\n\
                       Message: tick\n\
                       Time left: 42\n\
                       =timer:'my timer'\n\
                       Message: tock\n\
                       Time left: 5\n";
        let text = std::str::from_utf8(source).unwrap();
        let (index, _, _) = crate::index::build_index(source, text);
        let warnings = &mut Vec::new();
        let timers = parse_timers(index.sections_by_tag("timer"), source, &local, warnings);
        assert_eq!(timers.len(), 2);
        assert_eq!(
            timers[0].recipient,
            TimerRecipient::RegisteredName(Atom::from_str("timer_keeper").unwrap())
        );
        assert_eq!(
            timers[1].recipient,
            TimerRecipient::RegisteredName(Atom::from_str("my timer").unwrap())
        );
        assert_eq!(timers[1].time_left, 5);
        assert!(warnings.is_empty());
    }

    #[test]
    fn quoted_registered_name_recipient_round_trips_through_from_bytes() {
        // Full reader path: a minimal dump whose named timer carries a
        // quoted registered atom (`=timer:'my timer'`, the shape OTP's
        // crashdump writer emits for a name that needs quoting).
        let dump = b"=erl_crash_dump:0.5\n\
                     Wed Jan  1 00:00:00 2025\n\
                     Slogan: test\n\
                     System version: Erlang/OTP 28\n\
                     Atoms: 1\n\
                     Calling Thread: scheduler:1\n\
                     =timer:'my timer'\n\
                     Message: tick\n\
                     Time left: 7\n\
                     =end\n";
        let cd = crate::from_bytes(dump).expect("dump with a quoted named timer parses");
        assert_eq!(cd.timers.len(), 1);
        assert_eq!(
            cd.timers[0].recipient,
            TimerRecipient::RegisteredName(Atom::from_str("my timer").unwrap())
        );
        assert_eq!(cd.timers[0].message, "tick");
        assert_eq!(cd.timers[0].time_left, 7);
    }
}
