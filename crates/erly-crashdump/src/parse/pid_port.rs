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

use std::str::FromStr;

use erly_symbols::{Atom, MonitorTarget, Pid, Port};

/// Crashdump-internal creation sentinel.
const CRASHDUMP_CREATION: u32 = 1;

/// Parse `<node_id.id.serial>` into a `Pid`.
///
/// Returns `None` if `raw` does not match the expected shape, allowing
/// callers to fall back gracefully on garbled or empty values.
pub fn parse_pid(raw: &str, local_node: &Atom) -> Option<Pid> {
    let inner = raw.strip_prefix('<')?.strip_suffix('>')?;
    let mut parts = inner.splitn(3, '.');
    let _node_id: u32 = parts.next()?.parse().ok()?;
    let id: u32 = parts.next()?.parse().ok()?;
    let serial: u32 = parts.next()?.parse().ok()?;
    Some(Pid::new(local_node.clone(), id, serial, CRASHDUMP_CREATION))
}

/// Parse `#Port<node_id.id>` into a `Port`.
///
/// Returns `None` if `raw` does not match the expected shape.
pub fn parse_port(raw: &str, local_node: &Atom) -> Option<Port> {
    let inner = raw.strip_prefix("#Port<")?.strip_suffix('>')?;
    let mut parts = inner.splitn(2, '.');
    let _node_id: u64 = parts.next()?.parse().ok()?;
    let id: u64 = parts.next()?.parse().ok()?;
    Some(Port::new(local_node.clone(), id, CRASHDUMP_CREATION))
}

/// Parse a space-separated pid list (used by port `Links:` lines).
///
/// Each token must match the `<node.id.serial>` shape; malformed entries are
/// skipped.
pub fn parse_pid_list_space_separated(raw: &str, local_node: &Atom) -> Vec<Pid> {
    raw.split_ascii_whitespace()
        .filter_map(|token| parse_pid(token, local_node))
        .collect()
}

/// Parse the `Link list` field from a `=proc` section body.
///
/// OTP encodes links and monitors in the same field. Per
/// `crashdump_viewer.erl:get_link_list/1`:
///
/// - `<0.42.0>` -- plain link to a pid
/// - `#Port<0.5>` -- link to a port (skipped; ports track their own links)
/// - `{to,<pid>,#Ref<...>}` -- this process monitors `pid`
/// - `{to,{name,node},#Ref<...>}` -- this process monitors a registered
///   name; pid is unavailable from the dump alone (OTP break.c:220)
/// - `{from,<pid>,#Ref<...>}` -- `pid` monitors this process (mon_by)
///
/// Returns `(links, monitors)`. `{from,...}` entries are silently dropped;
/// they describe the inverse direction and are captured on the monitoring
/// process's own entry.
pub fn parse_link_list(raw: &str, local_node: &Atom) -> (Vec<Pid>, Vec<MonitorTarget>) {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);

    let mut links: Vec<Pid> = Vec::new();
    let mut monitors: Vec<MonitorTarget> = Vec::new();

    if inner.is_empty() {
        return (links, monitors);
    }

    // OTP separates entries with ", " inside the brackets. We split on that
    // delimiter; entries containing nested commas (tuple elements) are handled
    // by the prefix-matching below rather than by splitting on all commas.
    for entry in split_link_entries(inner) {
        let entry = entry.trim();
        if entry.starts_with("<") {
            // Plain pid link.
            if let Some(pid) = parse_pid(entry, local_node) {
                links.push(pid);
            }
        } else if let Some(rest) = entry.strip_prefix("{to,") {
            if rest.starts_with('{') {
                // `{to,{Name,Node},#Ref<...>}` -- monitor by registered name.
                // OTP break.c:220: ERTS_ML_FLG_NAME set; emits the nested
                // `{Name,Node}` tuple rather than a pid.
                // Strip the leading `{`, then take up to the first comma.
                if let Some(inner) = rest.strip_prefix('{') {
                    let name_end = inner.find(',').unwrap_or(inner.len());
                    let name_str = &inner[..name_end];
                    if let Ok(atom) = Atom::from_str(name_str) {
                        monitors.push(MonitorTarget::Name(atom));
                    }
                }
            } else {
                // `{to,<pid>,#Ref<...>}` -- monitor by pid.
                // Take everything up to the first comma after the pid.
                let pid_end = rest.find(',').unwrap_or(rest.len());
                let pid_str = &rest[..pid_end];
                if let Some(pid) = parse_pid(pid_str, local_node) {
                    monitors.push(MonitorTarget::Pid(pid));
                }
            }
        }
        // `{from,...}` entries and port links are intentionally ignored.
    }

    (links, monitors)
}

/// Parse outgoing monitors without assigning remote pids to the local node.
pub(crate) fn parse_link_monitors(
    raw: &str,
    local_node: &Atom,
    sections: &crate::index::SectionIndex<'_>,
) -> Vec<crate::types::LinkMonitor> {
    use crate::types::{LinkMonitor, LinkMonitorTarget, RefKey};
    let raw = raw.trim();
    let inner = raw
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw);
    let mut monitors = Vec::new();
    for entry in split_link_entries(inner) {
        let Some(rest) = entry
            .trim()
            .strip_prefix("{to,")
            .and_then(|s| s.strip_suffix('}'))
        else {
            continue;
        };
        let Some((target, reference)) = rest.rsplit_once(',') else {
            continue;
        };
        if !reference.starts_with("#Ref<") || !reference.ends_with('>') {
            continue;
        }
        let target = if let Some(named) = target.strip_prefix('{').and_then(|s| s.strip_suffix('}'))
        {
            let Some((name, node)) = named.split_once(',') else {
                continue;
            };
            let (Some(name), Some(node)) = (parse_monitor_atom(name), parse_monitor_atom(node))
            else {
                continue;
            };
            LinkMonitorTarget::Name { name, node }
        } else {
            let Some(pid) = target.strip_prefix('<').and_then(|s| s.strip_suffix('>')) else {
                continue;
            };
            let mut parts = pid.splitn(3, '.');
            let (Some(channel), Some(id), Some(serial)) = (
                parts.next().and_then(|s| s.parse::<u32>().ok()),
                parts.next().and_then(|s| s.parse::<u32>().ok()),
                parts.next().and_then(|s| s.parse::<u32>().ok()),
            ) else {
                continue;
            };
            let node = if channel == 0 {
                Some(local_node.clone())
            } else {
                ["visible_node", "hidden_node", "not_connected"]
                    .iter()
                    .flat_map(|tag| sections.sections_by_tag(tag))
                    .find(|s| s.id.and_then(|id| id.parse::<u32>().ok()) == Some(channel))
                    .and_then(|s| std::str::from_utf8(sections.body_at(s)).ok())
                    .and_then(super::distribution::peer_name_text)
                    .and_then(parse_monitor_atom)
            };
            match node {
                Some(node) => {
                    LinkMonitorTarget::Pid(Pid::new(node, id, serial, CRASHDUMP_CREATION))
                }
                None => LinkMonitorTarget::Unresolved {
                    channel,
                    id,
                    serial,
                },
            }
        };
        monitors.push(LinkMonitor {
            target,
            reference: reference.to_owned(),
            key: RefKey::from_text(reference, local_node),
        });
    }
    monitors
}

fn parse_monitor_atom(raw: &str) -> Option<Atom> {
    if raw.trim().is_empty() {
        return None;
    }
    if raw.starts_with('\'') {
        let (name, rest) = erly_symbols::parse_atom_name(raw)?;
        if !rest.is_empty() {
            return None;
        }
        Atom::from_str(&name).ok()
    } else {
        Atom::from_str(raw).ok()
    }
}

/// Split a link-list inner string on ", " boundaries, but only when the
/// comma is at bracket depth 0.  This prevents splitting inside tuple
/// elements like `{to,<0.1.0>,#Ref<0.0.0.1>}`.
fn split_link_entries(s: &str) -> LinkEntries<'_> {
    LinkEntries { remaining: s }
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
        for (index, byte) in bytes.iter().copied().enumerate() {
            match byte {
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
    let colon_pos = value.find(':')?;
    let module_str = &value[..colon_pos];
    let rest = &value[colon_pos + 1..];

    let module = Atom::from_str(module_str).ok()?;

    let func_end = rest.find(['/', '(']).unwrap_or(rest.len());
    let func_str = &rest[..func_end];
    let function = Atom::from_str(func_str).ok()?;

    let args_str = &rest[func_end..];
    Some((module, function, args_str))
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
        let (links, monitors) = parse_link_list("[<0.1.0>, <0.2.0>]", &node);
        assert_eq!(links.len(), 2);
        assert!(monitors.is_empty());
    }

    #[test]
    fn parse_link_list_monitor_by_pid() {
        let node = local_node();
        let (links, monitors) = parse_link_list("[{to,<0.42.0>,#Ref<0.0.0.123>}]", &node);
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
        let (links, monitors) =
            parse_link_list("[{to,{my_server,nonode@nohost},#Ref<0.0.0.1>}]", &node);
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
        let (links, monitors) =
            parse_link_list("[{to,{my_server,remotenode@host},#Ref<0.0.0.5>}]", &node);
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
        let (links, monitors) = parse_link_list("[{from,<0.99.0>,#Ref<0.0.0.7>}]", &node);
        assert!(links.is_empty());
        assert!(monitors.is_empty());
    }

    #[test]
    fn parse_link_list_mixed() {
        let node = local_node();
        let (links, monitors) = parse_link_list(
            "[<0.1.0>, {to,<0.2.0>,#Ref<0.0.0.1>}, {from,<0.3.0>,#Ref<0.0.0.2>}]",
            &node,
        );
        assert_eq!(links.len(), 1);
        assert_eq!(monitors.len(), 1);
    }
}
