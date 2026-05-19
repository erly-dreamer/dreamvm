//! Parser for `=port:Id` sections.

use rizer_symbols::Atom;

use super::pid_port::{parse_pid, parse_pid_list_space_separated, parse_port};
use crate::types::{ParseWarning, PortEntry, PortState, PortSummary, WarningTag};

/// Build a `PortSummary` from the section list.
///
/// A `=port:Id` section whose id is not a valid port is skipped (and
/// recorded as a [`ParseWarning`]). Per-field malformed values inside
/// the body fall back to defaults.
pub fn parse_ports<'a>(
    sections: &[crate::index::SectionRef],
    source: &'a [u8],
    local_node: &Atom,
    warnings: &mut Vec<ParseWarning>,
) -> PortSummary<'a> {
    let mut ports: Vec<PortEntry<'a>> = Vec::new();

    for section in sections.iter().filter(|s| s.tag == "port") {
        let Some(port_str) = section.id else {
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

        ports.push(parse_port_body(port, body, local_node));
    }

    PortSummary { ports }
}

fn parse_port_body<'a>(
    port: rizer_symbols::Port,
    body: &'a str,
    local_node: &Atom,
) -> PortEntry<'a> {
    let mut state = PortState::Other(String::new());
    let mut connected_pid: Option<rizer_symbols::Pid> = None;
    let mut driver: &'a str = "";
    let mut links: Vec<rizer_symbols::Pid> = Vec::new();

    // Walk raw lines to keep borrowed slices tied to `body`'s lifetime.
    let mut remaining = body;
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
            continue;
        };
        let key = &line[..colon_pos];
        let val = &line[colon_pos + 2..];

        match key {
            "State" => {
                state = parse_port_state(val.trim_end());
            }
            "Connected" => {
                connected_pid = parse_pid(val.trim_end(), local_node);
            }
            "Links" => {
                // Per crashdump_viewer.erl:get_portinfo/2, the Links field
                // carries a space-separated list of pids.
                links = parse_pid_list_space_separated(val.trim_end(), local_node);
            }
            _ => {
                // Capture driver name from "Port controls <desc>:" pattern.
                if key.starts_with("Port controls ") {
                    driver = val.trim_end();
                }
            }
        }
    }

    PortEntry {
        port,
        state,
        connected_pid,
        driver,
        links,
    }
}

fn parse_port_state(s: &str) -> PortState {
    match s.trim() {
        "CONNECTED" | "Connected" => PortState::Connected,
        "CLOSING" | "Closing" => PortState::Closing,
        other => PortState::Other(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use crate::PortState;
    use crate::from_bytes;

    fn port_dump_with_links() -> Vec<u8> {
        b"=erl_crash_dump:0.5\n\
          Mon Jan  1 00:00:00 2025\n\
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
        assert_eq!(port.state, PortState::Connected);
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
                     Mon Jan  1 00:00:00 2025\n\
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
}
