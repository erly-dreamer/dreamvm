//! Pid and port parsing helpers shared by the process, port, and ETS parsers.
//!
//! Crash dumps render pids as `<node_id.id.serial>` (three numbers in angle
//! brackets) and ports as `#Port<node_id.id>` (two numbers). The node_id in
//! both cases is always 0 for the local node. Creation is not emitted in
//! the textual format; OTP's `crashdump_viewer` uses creation=0 internally
//! for crashdump-local identifiers. We substitute creation=1 as a sentinel
//! instead, so crashdump-origin identifiers stay distinguishable from live
//! local-encoding identifiers that carry creation=0.
//!
//! The `node` atom for local pids/ports is set to the supplied local node
//! atom (from the dump header's distribution section, or "nonode@nohost"
//! when distribution was not active).

use std::collections::HashMap;

use erly_symbols::{Atom, MonitorTarget, Pid, Port};

use super::atoms::{parse_display_atom, parse_display_atom_prefix};
use crate::types::{LinkMonitor, LinkMonitorTarget, RefKey};

/// Crashdump-internal creation sentinel.
const CRASHDUMP_CREATION: u32 = 1;

/// Parse a local `<0.id.serial>` into a `Pid`.
///
/// Returns `None` if `raw` does not match the expected shape, allowing
/// callers to fall back gracefully on garbled or empty values.
pub fn parse_pid(raw: &str, local_node: &Atom) -> Option<Pid> {
    let (channel, id, serial) = pid_parts(raw)?;
    (channel == 0).then(|| Pid::new(local_node.clone(), id, serial, CRASHDUMP_CREATION))
}

fn pid_parts(raw: &str) -> Option<(u32, u32, u32)> {
    let inner = raw.strip_prefix('<')?.strip_suffix('>')?;
    let mut parts = inner.splitn(3, '.');
    Some((
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ))
}

fn channel_node<'a>(
    channel: u32,
    local_node: &'a Atom,
    peers: &'a HashMap<u32, Atom>,
) -> Option<&'a Atom> {
    if channel == 0 {
        Some(local_node)
    } else {
        peers.get(&channel)
    }
}

pub(crate) fn parse_pid_with_peers(
    raw: &str,
    local_node: &Atom,
    peers: &HashMap<u32, Atom>,
) -> Option<Pid> {
    let (channel, id, serial) = pid_parts(raw)?;
    Some(Pid::new(
        channel_node(channel, local_node, peers)?.clone(),
        id,
        serial,
        CRASHDUMP_CREATION,
    ))
}

/// Parse a local `#Port<0.id>` into a `Port`.
pub fn parse_port(raw: &str, local_node: &Atom) -> Option<Port> {
    let id = raw
        .strip_prefix("#Port<0.")?
        .strip_suffix('>')?
        .parse()
        .ok()?;
    Some(Port::new(local_node.clone(), id, CRASHDUMP_CREATION))
}

/// Scan adjacent or whitespace-separated pid tokens in a port row.
pub(crate) fn parse_pid_list(raw: &str, local_node: &Atom, peers: &HashMap<u32, Atom>) -> Vec<Pid> {
    raw.split_inclusive('>')
        .filter_map(|token| parse_pid_with_peers(token.trim(), local_node, peers))
        .collect()
}

/// The eager link list retains resolvable pids and outgoing monitor targets.
/// Source-backed monitor reads also retain references and unresolved targets.
pub(crate) fn parse_link_list(
    raw: &str,
    local_node: &Atom,
    peers: &HashMap<u32, Atom>,
) -> (Vec<Pid>, Vec<MonitorTarget>) {
    let mut links = Vec::new();
    let mut monitors = Vec::new();
    for entry in link_entries(raw) {
        if let Some(pid) = parse_pid_with_peers(entry, local_node, peers) {
            links.push(pid);
        } else if let Some((target, _)) = outgoing_monitor(entry) {
            if let Some((name, _)) = named_target(target) {
                monitors.push(MonitorTarget::Name(name));
            } else if let Some(pid) = parse_pid_with_peers(target, local_node, peers) {
                monitors.push(MonitorTarget::Pid(pid));
            }
        }
    }
    (links, monitors)
}

/// Parse outgoing monitors, retaining the displayed references and channels.
pub(crate) fn parse_link_monitors(
    raw: &str,
    local_node: &Atom,
    sections: &crate::index::SectionIndex<'_>,
) -> Vec<LinkMonitor> {
    let peers = super::distribution::peer_channels(sections);
    link_entries(raw)
        .filter_map(outgoing_monitor)
        .filter_map(|(target, reference)| {
            let target = if let Some((name, node)) = named_target(target) {
                LinkMonitorTarget::Name { name, node }
            } else {
                let (channel, id, serial) = pid_parts(target)?;
                match channel_node(channel, local_node, &peers) {
                    Some(node) => LinkMonitorTarget::Pid(Pid::new(
                        node.clone(),
                        id,
                        serial,
                        CRASHDUMP_CREATION,
                    )),
                    None => LinkMonitorTarget::Unresolved {
                        channel,
                        id,
                        serial,
                    },
                }
            };
            Some(LinkMonitor {
                target,
                reference: reference.to_owned(),
                key: RefKey::from_text(reference, local_node),
            })
        })
        .collect()
}

fn outgoing_monitor(entry: &str) -> Option<(&str, &str)> {
    let (target, reference) = entry
        .strip_prefix("{to,")?
        .strip_suffix('}')?
        .rsplit_once(',')?;
    let reference = reference.trim();
    (reference.starts_with("#Ref<") && reference.ends_with('>'))
        .then_some((target.trim(), reference))
}

fn named_target(target: &str) -> Option<(Atom, Atom)> {
    let target = target.strip_prefix('{')?.strip_suffix('}')?;
    let (name, rest) = parse_display_atom_prefix(target.trim_start(), &[','])?;
    let node = rest.trim_start().strip_prefix(',')?.trim();
    if node.is_empty() {
        return None;
    }
    Some((name, parse_display_atom(node).ok()?))
}

/// Split a link-list inner string on ", " boundaries, but only when the
/// comma is at bracket depth 0.  This prevents splitting inside tuple
/// elements like `{to,<0.1.0>,#Ref<0.0.0.1>}`.
fn link_entries(raw: &str) -> impl Iterator<Item = &str> {
    let raw = raw.trim();
    let inner = raw
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw);
    LinkEntries { remaining: inner }.map(str::trim)
}

struct LinkEntries<'a> {
    remaining: &'a str,
}

impl<'a> Iterator for LinkEntries<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining.is_empty() {
            return None;
        }

        let bytes = self.remaining.as_bytes();
        let mut depth: i32 = 0;
        let mut quoted = false;
        let mut escaped = false;
        for (index, byte) in bytes.iter().copied().enumerate() {
            if quoted {
                if escaped {
                    escaped = false;
                } else {
                    escaped = byte == b'\\';
                    quoted = byte != b'\'';
                }
                continue;
            }
            match byte {
                b'\'' => quoted = true,
                b'{' | b'<' | b'[' => depth += 1,
                b'}' | b'>' | b']' => depth -= 1,
                b',' if depth == 0 && bytes.get(index + 1) == Some(&b' ') => {
                    let entry = &self.remaining[..index];
                    self.remaining = &self.remaining[index + 2..];
                    return Some(entry);
                }
                _ => {}
            }
        }

        let entry = self.remaining;
        self.remaining = "";
        Some(entry)
    }
}

/// Parse the module:function/arity_or_args portion of a "Spawned as:" line.
///
/// Returns `(module_atom, function_atom, rest_slice)` on success.
pub fn parse_spawned_as(value: &str) -> Option<(Atom, Atom, &str)> {
    let (module, rest) = parse_display_atom_prefix(value, &[':'])?;
    let rest = rest.strip_prefix(':')?;
    if rest.starts_with(char::is_whitespace) {
        return None;
    }
    let (function, args) = parse_display_atom_prefix(rest, &['/', '('])?;
    if !args.is_empty() && !args.starts_with(['/', '(']) {
        return None;
    }
    Some((module, function, args))
}

/// Parse an MFA string into a `MfaArgs` value.
pub fn parse_mfa<'a>(value: &'a str) -> Option<crate::types::MfaArgs<'a>> {
    use crate::types::{MfaArgs, MfaArgsKind};

    let (module, function, args_str) = parse_spawned_as(value)?;
    let args = if let Some(arity_str) = args_str.strip_prefix('/') {
        if let Ok(arity) = arity_str.trim_end().parse::<u8>() {
            MfaArgsKind::Arity(arity)
        } else {
            MfaArgsKind::Source(args_str)
        }
    } else {
        MfaArgsKind::Source(args_str)
    };

    Some(MfaArgs {
        module,
        function,
        args,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn local_node() -> Atom {
        Atom::from_str("nonode@nohost").unwrap()
    }

    #[test]
    fn parse_link_list_pid_only() {
        let node = local_node();
        let (links, monitors) = parse_link_list("[<0.1.0>, <0.2.0>]", &node, &HashMap::new());
        assert_eq!(links.len(), 2);
        assert!(monitors.is_empty());
    }

    #[test]
    fn parse_link_list_monitor_by_pid() {
        let node = local_node();
        let (links, monitors) =
            parse_link_list("[{to,<0.42.0>,#Ref<0.0.0.123>}]", &node, &HashMap::new());
        assert!(links.is_empty());
        assert_eq!(monitors.len(), 1);
        match &monitors[0] {
            MonitorTarget::Pid(pid) => {
                assert_eq!(pid.id(), 42);
            }
            other => panic!("expected Pid monitor, got {:?}", other),
        }
    }

    #[test]
    fn parse_link_list_monitor_by_name() {
        // OTP break.c:220 emits `{to,{Name,Node},Ref}` for named-process
        // monitors (ERTS_ML_FLG_NAME set). The old `{to_atom,...}` shape
        // is fabricated and never appears in real crash dumps.
        let node = local_node();
        let (links, monitors) = parse_link_list(
            "[{to,{my_server,nonode@nohost},#Ref<0.0.0.1>}]",
            &node,
            &HashMap::new(),
        );
        assert!(links.is_empty());
        assert_eq!(monitors.len(), 1);
        match &monitors[0] {
            MonitorTarget::Name(atom) => assert_eq!(atom.as_str(), "my_server"),
            other => panic!("expected Name monitor, got {:?}", other),
        }
    }

    #[test]
    fn parse_link_list_monitor_by_name_remote_node() {
        // Named-process monitor targeting a process on a remote node.
        // OTP emits `{to,{Name,RemoteNode},Ref}` with mdep->dist->nodename.
        let node = local_node();
        let (links, monitors) = parse_link_list(
            "[{to,{my_server,remotenode@host},#Ref<0.0.0.5>}]",
            &node,
            &HashMap::new(),
        );
        assert!(links.is_empty());
        assert_eq!(monitors.len(), 1);
        match &monitors[0] {
            MonitorTarget::Name(atom) => assert_eq!(atom.as_str(), "my_server"),
            other => panic!("expected Name monitor, got {:?}", other),
        }
    }

    #[test]
    fn parse_link_list_from_entries_dropped() {
        let node = local_node();
        // {from,...} entries represent "monitored by" -- we drop them here.
        let (links, monitors) =
            parse_link_list("[{from,<0.99.0>,#Ref<0.0.0.7>}]", &node, &HashMap::new());
        assert!(links.is_empty());
        assert!(monitors.is_empty());
    }

    #[test]
    fn parse_link_list_mixed() {
        let node = local_node();
        let (links, monitors) = parse_link_list(
            "[<0.1.0>, {to,<0.2.0>,#Ref<0.0.0.1>}, {from,<0.3.0>,#Ref<0.0.0.2>}]",
            &node,
            &HashMap::new(),
        );
        assert_eq!(links.len(), 1);
        assert_eq!(monitors.len(), 1);
    }
}
