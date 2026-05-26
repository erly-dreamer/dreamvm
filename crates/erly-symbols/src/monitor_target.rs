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
    /// A direct process identifier.
    Pid(Pid),
    /// A registered process name.
    Name(Atom),
}
