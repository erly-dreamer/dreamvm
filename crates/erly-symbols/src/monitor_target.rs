//! Canonical monitor-target identity type.

use crate::{Atom, Pid};

/// The canonical target of a monitor operation: either a direct process
/// identifier or a registered name.
///
/// Used by both wire-protocol consumers (`erly-erldist`: `MONITOR_P`,
/// `DEMONITOR_P`, `MONITOR_P_EXIT` control messages) and static-dump
/// consumers (`erly-crashdump`: `Link list` field monitor entries).
///
/// `erly-cluster`'s `MonitorInfo` extends this shape with a node identity
/// (`Name { name, node }`) for the live-introspection case where a registered
/// name can be resolved to a specific node. That extension is a legitimate
/// divergence from this base type; it lives in `erly-cluster`, not here.
///
/// `erly-process-info` similarly extends this shape with `Port` and
/// node-resolution variants for process-info inspection. That extension is
/// likewise a legitimate divergence; it lives in `erly-process-info`, not here.
///
/// Per ADR 0004: identity types live once in `erly-symbols`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MonitorTarget {
    /// A direct process identifier. The pid carries its own node, so this
    /// expresses both local and remote pid monitors.
    Pid(Pid),
    /// A registered process name **on the local node**. This variant carries
    /// no node, so it cannot express `erlang:monitor(process, {Name, Node})`
    /// against a peer -- a remote registered name. Remote-named monitoring
    /// carries the node separately (an explicit `(name, node)` pair, e.g. the
    /// nodes' off-`NodeSubstrate` `monitor_named` dist path, or `erly-cluster`'s
    /// node-resolved `Name { name, node }` extension), because it is a
    /// distribution-layer operation, not a substrate-seam one. On the
    /// `NodeSubstrate` seam, `MonitorTarget::Name` is therefore always a local
    /// named monitor.
    Name(Atom),
}
