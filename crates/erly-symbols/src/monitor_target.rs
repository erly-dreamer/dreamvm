//! Canonical monitor-target identity type.

use crate::{Atom, Pid};

/// The canonical target of a monitor operation: either a direct process
/// identifier or a registered name.
///
/// Used by both wire-protocol callers (`erly-dist`: `MONITOR_P`,
/// `DEMONITOR_P`, `MONITOR_P_EXIT` control messages) and static-dump
/// callers (`erly-crashdump`: `Link list` field monitor entries).
///
/// Callers that need more context extend this shape at their own layer
/// rather than widen this foundation type: `erly-inspect`'s process-info
/// decoding carries `Port` and node-resolved name variants, and
/// `dreamvm-cluster`'s `CoreMonitorTarget` registered-name variant
/// stores only the name atom, with its caller resolving and passing the
/// peer node separately. Those extensions are legitimate divergences;
/// they live above this type, not here.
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
    /// node's off-`NodeSubstrate` `monitor_named` dist path, or the caller
    /// layer's node-resolved target extension), because it is a
    /// distribution-layer operation, not a substrate-seam one. On the
    /// `NodeSubstrate` seam, `MonitorTarget::Name` is therefore always a local
    /// named monitor.
    Name(Atom),
}
