//! Parser for `=port:Id` sections.

use std::collections::HashMap;

use erly_symbols::Atom;

use super::atoms::parse_display_atom;
use super::parse_optional_num_or_warn;
use super::pid_port::{parse_pid_list, parse_pid_with_peers, parse_port};
use crate::types::{ParseWarning, PortEntry, PortFlag, PortState, PortSummary, WarningTag};

/// Build a `PortSummary` from the section list.
///
/// A `=port:Id` section whose id is missing or not a valid port is skipped
/// (and recorded as a [`ParseWarning`]). Per-field malformed values inside
/// the body fall back to defaults.
pub fn parse_ports<'a>(
    sections: &[crate::index::SectionRef],
    source: &'a [u8],
    local_node: &Atom,
    peers: &HashMap<u32, Atom>,
    warnings: &mut Vec<ParseWarning>,
) -> PortSummary<'a> {
    let mut ports: Vec<PortEntry<'a>> = Vec::with_capacity(sections.len());

    for section in sections {
        debug_assert_eq!(section.tag, "port");
        let Some(port_str) = section.id else {
            warnings.push(ParseWarning {
                tag: WarningTag::Port,
                line: 0,
                detail: "=port section has no port id".to_owned(),
            });
            continue;
        };

        let port = match parse_port(port_str, local_node) {
            Some(p) => p,
            None => {
                warnings.push(ParseWarning {
                    tag: WarningTag::Port,
                    line: 0,
                    detail: format!("section id {:?} is not a valid port", port_str),
                });
                continue;
            }
        };

        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).expect("sub-slice of validated source");

        ports.push(parse_port_body(port, body, local_node, peers, warnings));
    }

    PortSummary { ports }
}

fn parse_port_body<'a>(
    port: erly_symbols::Port,
    body: &'a str,
    local_node: &Atom,
    peers: &HashMap<u32, Atom>,
    warnings: &mut Vec<ParseWarning>,
) -> PortEntry<'a> {
    let mut state = PortState::default();
    let mut connected_pid: Option<erly_symbols::Pid> = None;
    let mut driver: &'a str = "";
    let mut links: Vec<erly_symbols::Pid> = Vec::new();
    let mut task_flags: Option<&'a str> = None;
    let mut slot: Option<u64> = None;
    let mut monitors: Vec<erly_symbols::Pid> = Vec::new();
    let mut suspended: Vec<erly_symbols::Pid> = Vec::new();
    let mut registered_name: Option<erly_symbols::Atom> = None;
    let mut input_bytes: Option<u64> = None;
    let mut output_bytes: Option<u64> = None;
    let mut queue_bytes: Option<u64> = None;
    let mut port_data: Option<&'a str> = None;

    // Walk raw lines to keep borrowed slices tied to `body`'s lifetime.
    let mut remaining = body;
    let mut line_idx: u32 = 0;
    while !remaining.is_empty() {
        let (line, rest) = match remaining.find('\n') {
            Some(pos) => (&remaining[..pos], &remaining[pos + 1..]),
            None => (remaining, ""),
        };
        remaining = rest;

        let line = line.trim_end_matches('\r');
        if line.starts_with('=') {
            break;
        }
        let Some(colon_pos) = line.find(": ") else {
            line_idx += 1;
            continue;
        };
        let key = &line[..colon_pos];
        let val = &line[colon_pos + 2..];

        match key {
            "State" => {
                state = parse_port_state(val.trim_end());
            }
            "Connected" => {
                connected_pid = parse_pid_with_peers(val.trim_end(), local_node, peers);
            }
            "Links" => links = parse_pid_list(val, local_node, peers),
            "Task Flags" => {
                task_flags = Some(val.trim_end());
            }
            "Slot" => {
                slot = parse_optional_num_or_warn(
                    val.trim_end(),
                    WarningTag::Port,
                    line_idx,
                    key,
                    warnings,
                );
            }
            "Monitors" => {
                monitors = if val.trim_start().starts_with('(') {
                    val.split_inclusive(')')
                        .filter_map(|pair| {
                            let (target, reference) = pair
                                .trim()
                                .strip_prefix('(')?
                                .strip_suffix(')')?
                                .split_once(',')?;
                            let reference = reference.trim();
                            if !reference.starts_with("#Ref<") || !reference.ends_with('>') {
                                return None;
                            }
                            parse_pid_with_peers(target.trim(), local_node, peers)
                        })
                        .collect()
                } else {
                    parse_pid_list(val, local_node, peers)
                };
            }
            "Suspended" => suspended = parse_pid_list(val, local_node, peers),
            "Registered as" => {
                registered_name = parse_display_atom(val.trim_end()).ok();
            }
            "Input" => {
                input_bytes = parse_optional_num_or_warn(
                    val.trim_end(),
                    WarningTag::Port,
                    line_idx,
                    key,
                    warnings,
                );
            }
            "Output" => {
                output_bytes = parse_optional_num_or_warn(
                    val.trim_end(),
                    WarningTag::Port,
                    line_idx,
                    key,
                    warnings,
                );
            }
            "Queue" => {
                queue_bytes = parse_optional_num_or_warn(
                    val.trim_end(),
                    WarningTag::Port,
                    line_idx,
                    key,
                    warnings,
                );
            }
            "Port Data" => {
                port_data = Some(val.trim_end());
            }
            _ => {
                // OTP's fd driver uses a dedicated control label.
                if key.starts_with("Port controls ")
                    || key == "Port is UNIX fd not opened by emulator"
                {
                    driver = val.trim_end();
                }
            }
        }
        line_idx += 1;
    }

    PortEntry {
        port,
        state,
        connected_pid,
        driver,
        links,
        task_flags,
        slot,
        monitors,
        suspended,
        registered_name,
        input_bytes,
        output_bytes,
        queue_bytes,
        port_data,
    }
}

/// Parse the `State:` line of a `=port` section into a [`PortState`].
///
/// OTP's `dump_port_state` (`erts/emulator/beam/io.c:5046-5088`) emits flag
/// names in UPPER_CASE delimited by `|`. The no-flags sentinel is `0x0`.
/// Unrecognised tokens (new OTP flags, raw hex) are preserved in `raw`.
fn parse_port_state(s: &str) -> PortState {
    use std::collections::BTreeSet;
    let s = s.trim();
    let mut flags: BTreeSet<PortFlag> = BTreeSet::new();
    let mut all_known = true;

    for token in s.split('|') {
        let token = token.trim();
        match token {
            "CONNECTED" => {
                flags.insert(PortFlag::Connected);
            }
            "EXITING" => {
                flags.insert(PortFlag::Exiting);
            }
            "DISTR" => {
                flags.insert(PortFlag::Distribution);
            }
            "BINARY_IO" => {
                flags.insert(PortFlag::BinaryIo);
            }
            "SOFT_EOF" => {
                flags.insert(PortFlag::SoftEof);
            }
            "CLOSING" => {
                flags.insert(PortFlag::Closing);
            }
            "SEND_CLOSED" => {
                flags.insert(PortFlag::SendClosed);
            }
            "LINEBUF_IO" => {
                flags.insert(PortFlag::LinebufIo);
            }
            "FREE" => {
                flags.insert(PortFlag::Free);
            }
            "INITIALIZING" => {
                flags.insert(PortFlag::Initializing);
            }
            "PORT_LOCK" => {
                flags.insert(PortFlag::PortSpecificLock);
            }
            "INVALID" => {
                flags.insert(PortFlag::Invalid);
            }
            "HALT" => {
                flags.insert(PortFlag::Halt);
            }
            _ => {
                all_known = false;
            }
        }
    }

    let raw = if all_known { None } else { Some(s.to_string()) };

    PortState { flags, raw }
}

#[cfg(test)]
mod tests {
    use crate::{PortFlag, PortState, WarningTag, from_bytes};

    fn port_dump_with_links() -> Vec<u8> {
        b"=erl_crash_dump:0.5\n\
          Wed Jan  1 00:00:00 2025\n\
          Slogan: test\n\
          System version: Erlang/OTP 28\n\
          Atoms: 2\n\
          Calling Thread: scheduler:1\n\
          =no_distribution\n\
          =port:#Port<0.1>\n\
          State: CONNECTED\n\
          Connected: <0.0.0>\n\
          Links: <0.10.0> <0.11.0>\n\
          Port controls forker process: forker\n\
          =atoms\n\
          nonode@nohost\n\
          erlang\n\
          =end\n"
            .to_vec()
    }

    #[test]
    fn port_links_parsed() {
        let dump = port_dump_with_links();
        let cd = from_bytes(&dump).expect("port dump with links should parse");
        assert_eq!(cd.ports.ports.len(), 1);
        let port = &cd.ports.ports[0];
        assert!(
            port.state.flags.contains(&PortFlag::Connected),
            "expected Connected flag, got {:?}",
            port.state
        );
        assert_eq!(
            port.links.len(),
            2,
            "expected 2 linked pids, got {:?}",
            port.links
        );
        assert_eq!(port.links[0].id(), 10);
        assert_eq!(port.links[1].id(), 11);
    }

    #[test]
    fn port_no_links_empty() {
        let dump = b"=erl_crash_dump:0.5\n\
                     Wed Jan  1 00:00:00 2025\n\
                     Slogan: test\n\
                     System version: Erlang/OTP 28\n\
                     Atoms: 2\n\
                     Calling Thread: scheduler:1\n\
                     =no_distribution\n\
                     =port:#Port<0.2>\n\
                     State: CONNECTED\n\
                     =atoms\n\
                     nonode@nohost\n\
                     erlang\n\
                     =end\n";
        let cd = from_bytes(dump).expect("port dump should parse");
        assert_eq!(cd.ports.ports[0].links.len(), 0);
    }

    #[test]
    fn malformed_port_counter_warns_and_stays_absent() {
        // `Input: nope` and `Queue: nope` are malformed: one Port warning
        // each with the body line index, and the fields stay None. The
        // omitted `Output:` line is silent absence. The valid `Slot:`
        // value still parses.
        let dump = b"=erl_crash_dump:0.5\n\
                     Wed Jan  1 00:00:00 2025\n\
                     Slogan: test\n\
                     System version: Erlang/OTP 28\n\
                     Atoms: 2\n\
                     Calling Thread: scheduler:1\n\
                     =port:#Port<0.1>\n\
                     State: CONNECTED\n\
                     Slot: 3\n\
                     Input: nope\n\
                     Queue: nope\n\
                     =atoms\n\
                     nonode@nohost\n\
                     erlang\n\
                     =end\n";
        let cd = from_bytes(dump).expect("port dump should parse");
        let port = &cd.ports.ports[0];
        assert_eq!(port.slot, Some(3));
        assert_eq!(port.input_bytes, None);
        assert_eq!(port.output_bytes, None);
        assert_eq!(port.queue_bytes, None);
        let warnings = cd.parse_warnings();
        assert_eq!(warnings.len(), 2, "Input and Queue each warn once");
        assert_eq!(warnings[0].tag, WarningTag::Port);
        assert_eq!(warnings[0].line, 2, "Input is body line index 2");
        assert_eq!(warnings[1].tag, WarningTag::Port);
        assert_eq!(warnings[1].line, 3, "Queue is body line index 3");
    }

    // --- parse_port_state unit tests ---

    fn make_port_state(state_line: &str) -> PortState {
        super::parse_port_state(state_line)
    }

    #[test]
    fn port_state_connected_single_flag() {
        let s = make_port_state("CONNECTED");
        assert_eq!(s.flags, [PortFlag::Connected].into_iter().collect());
        assert_eq!(s.raw, None);
    }

    #[test]
    fn port_state_connected_and_binary_io() {
        let s = make_port_state("CONNECTED|BINARY_IO");
        assert!(s.flags.contains(&PortFlag::Connected));
        assert!(s.flags.contains(&PortFlag::BinaryIo));
        assert_eq!(s.flags.len(), 2);
        assert_eq!(s.raw, None);
    }

    #[test]
    fn port_state_exiting_single_flag() {
        let s = make_port_state("EXITING");
        assert_eq!(s.flags, [PortFlag::Exiting].into_iter().collect());
        assert_eq!(s.raw, None);
    }

    #[test]
    fn port_state_no_flags_sentinel() {
        let s = make_port_state("0x0");
        assert!(s.flags.is_empty());
        assert_eq!(s.raw, Some("0x0".to_string()));
    }

    #[test]
    fn port_state_unknown_bit_preserves_original() {
        let s = make_port_state("CONNECTED|0x40000000");
        // Known flags still populated.
        assert!(s.flags.contains(&PortFlag::Connected));
        // Original verbatim input is preserved.
        assert_eq!(s.raw, Some("CONNECTED|0x40000000".to_string()));
    }
}
