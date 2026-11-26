//! Parser for distribution-related sections:
//! `=node`, `=visible_node`, `=hidden_node`, `=not_connected`,
//! `=no_distribution`.
//!
//! Per `erts/emulator/beam/dist.c:info_dist_entry`, OTP emits distribution
//! sections as `=visible_node:<channel_int>` where the section ID is the
//! integer distribution channel number, not the node name. The node name
//! appears on a `Name:` line in the section body.
//!
//! The `=node` section uses the node name as its ID directly.

use std::collections::HashMap;

use erly_symbols::{Atom, NodeName};

use super::atoms::parse_display_atom;
use crate::index::{SectionIndex, SectionRef};
use crate::types::{DistributionSummary, ParseWarning, WarningTag};

/// Build a `DistributionSummary` from the section list.
///
/// `source` must be the same byte slice that was indexed so that section body
/// ranges are valid into it. Per-section parse failures (a node name that
/// `NodeName::parse` rejects, a `=visible_node` body missing its `Name:`
/// line) are skipped and recorded as [`ParseWarning`]s.
pub fn parse_distribution_with_source(
    sections: &[SectionRef],
    source: &[u8],
    warnings: &mut Vec<ParseWarning>,
) -> DistributionSummary {
    let mut summary = DistributionSummary::default();

    for section in sections {
        match section.tag {
            "no_distribution" => {
                summary.no_distribution = true;
            }
            "node" => {
                if let Some(id) = section.id
                    && let Some(name) = parse_node_name(id, WarningTag::Node, warnings)
                {
                    summary.local_node = Some(name);
                }
            }
            "visible_node" => {
                if let Some(name) =
                    extract_peer_name(section, source, WarningTag::VisibleNode, warnings)
                {
                    summary.visible_nodes.push(name);
                }
            }
            "hidden_node" => {
                if let Some(name) =
                    extract_peer_name(section, source, WarningTag::HiddenNode, warnings)
                {
                    summary.hidden_nodes.push(name);
                }
            }
            "not_connected" => {
                if let Some(name) =
                    extract_peer_name(section, source, WarningTag::NotConnected, warnings)
                {
                    summary.not_connected_nodes.push(name);
                }
            }
            _ => {}
        }
    }

    summary
}

/// Extract a peer node name from a `=visible_node`, `=hidden_node`, or
/// `=not_connected` section.
///
/// OTP emits `=<tag>:<channel_int>` with the node name on the `Name:` line
/// in the section body (per `dist.c:info_dist_entry`). If the section ID is
/// a plain integer, the name is read from the body. Otherwise (older or
/// synthetic fixture format) the ID itself is used as the node name.
fn extract_peer_name(
    section: &SectionRef,
    source: &[u8],
    tag: WarningTag,
    warnings: &mut Vec<ParseWarning>,
) -> Option<NodeName> {
    let id = section.id?;

    if id.parse::<u64>().is_ok() {
        // OTP format: channel integer as ID; read Name: from body.
        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).expect("sub-slice of validated source");
        return peer_name_text(body).and_then(|name| parse_node_name(name, tag, warnings));
    }

    // Older / synthetic fixture format: ID is the node name.
    parse_node_name(id, tag, warnings)
}

fn parse_node_name(
    raw: &str,
    tag: WarningTag,
    warnings: &mut Vec<ParseWarning>,
) -> Option<NodeName> {
    if raw.is_empty() {
        return None;
    }
    match parse_display_atom(raw)
        .and_then(|atom| NodeName::parse(atom.as_str()).map_err(|e| e.to_string()))
    {
        Ok(name) => Some(name),
        Err(e) => {
            warnings.push(ParseWarning {
                tag,
                line: 0,
                detail: format!("invalid node name {:?}: {e}", raw),
            });
            None
        }
    }
}

pub(crate) fn peer_channels(sections: &SectionIndex<'_>) -> HashMap<u32, Atom> {
    ["visible_node", "hidden_node", "not_connected"]
        .into_iter()
        .flat_map(|tag| sections.sections_by_tag(tag))
        .filter_map(|section| {
            let channel = section.id?.parse().ok()?;
            let name = peer_name_text(std::str::from_utf8(sections.body_at(section)).ok()?)?;
            let atom = parse_display_atom(name).ok()?;
            (!atom.as_str().is_empty()).then_some((channel, atom))
        })
        .collect()
}

/// Read the node name stored in a numeric-channel distribution section.
pub(crate) fn peer_name_text(body: &str) -> Option<&str> {
    body.lines().find_map(|line| {
        line.trim_end_matches('\r')
            .strip_prefix("Name: ")
            .map(str::trim)
    })
}
