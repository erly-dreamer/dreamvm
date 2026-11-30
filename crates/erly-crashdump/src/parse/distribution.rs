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
/// ranges are valid into it. Per-section parse failures (a missing or empty
/// node name, one that `NodeName::parse` rejects, a `=visible_node` body
/// missing its `Name:` line) are skipped and recorded as [`ParseWarning`]s.
/// The first valid `=node` section names the local node.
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
            // OTP writes one `=node:Name`; the first valid one names the local node.
            "node" if summary.local_node.is_none() => {
                summary.local_node = match section.id {
                    Some(id) => parse_node_name(id, WarningTag::Node, warnings),
                    None => {
                        warnings.push(ParseWarning {
                            tag: WarningTag::Node,
                            line: 0,
                            detail: "=node section has no node name".to_string(),
                        });
                        None
                    }
                };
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
    let Some(id) = section.id else {
        warnings.push(ParseWarning {
            tag,
            line: 0,
            detail: format!("={} section has no channel or node id", section.tag),
        });
        return None;
    };

    if id.parse::<u64>().is_ok() {
        // OTP format: channel integer as ID; read Name: from body.
        let body_bytes = &source[section.body_offset..section.body_offset + section.body_len];
        let body = std::str::from_utf8(body_bytes).expect("sub-slice of validated source");
        let Some(name) = peer_name_text(body) else {
            warnings.push(ParseWarning {
                tag,
                line: 0,
                detail: format!("channel {id} section has no Name: line"),
            });
            return None;
        };
        return parse_node_name(name, tag, warnings);
    }

    // Older / synthetic fixture format: ID is the node name.
    parse_node_name(id, tag, warnings)
}

fn parse_node_name(
    raw: &str,
    tag: WarningTag,
    warnings: &mut Vec<ParseWarning>,
) -> Option<NodeName> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(
        source: &str,
        sections: &[(&'static str, Option<&'static str>, &str)],
    ) -> (DistributionSummary, Vec<ParseWarning>) {
        let refs: Vec<SectionRef<'_>> = sections
            .iter()
            .map(|&(tag, id, body)| {
                let body_offset = source.find(body).expect("body in source");
                SectionRef {
                    tag,
                    id,
                    body_offset,
                    body_len: body.len(),
                }
            })
            .collect();
        let mut warnings = Vec::new();
        let summary = parse_distribution_with_source(&refs, source.as_bytes(), &mut warnings);
        (summary, warnings)
    }

    /// A channel section missing its `Name:` line, or with an empty one, is
    /// reported instead of silently dropped.
    #[test]
    fn channel_section_without_a_name_is_a_warning() {
        let source = "Controller: <0.1.0>\nName: \nController: <0.2.0>\nName: b@host\n";
        let (summary, warnings) = summary(
            source,
            &[
                ("visible_node", Some("1"), "Controller: <0.1.0>\n"),
                ("hidden_node", Some("2"), "Name: \n"),
                ("not_connected", Some("3"), "Name: b@host\n"),
            ],
        );
        assert!(summary.visible_nodes.is_empty());
        assert!(summary.hidden_nodes.is_empty());
        assert_eq!(summary.not_connected_nodes.len(), 1);
        let tags: Vec<_> = warnings.iter().map(|w| w.tag).collect();
        assert_eq!(tags, [WarningTag::VisibleNode, WarningTag::HiddenNode]);
    }

    /// The first valid `=node` names the local node.
    #[test]
    fn first_valid_node_section_names_the_local_node() {
        let (summary, warnings) = summary(
            "x",
            &[
                ("node", Some("no_at_sign"), ""),
                ("node", Some("a@host"), ""),
                ("node", Some("b@host"), ""),
            ],
        );
        assert_eq!(
            summary.local_node.map(|n| n.to_string()).as_deref(),
            Some("a@host")
        );
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }
}
