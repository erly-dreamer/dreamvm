//! Selected node-topology delivery values.

use dreamvm_nif::OwnedTerm;

/// The visibility class reported for one monitored node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeType {
    /// A normally connected node.
    Visible,
    /// A hidden node or C-node.
    Hidden,
}

/// Why a monitored node went down.
#[derive(Debug, Clone)]
pub enum NodeDownReason {
    /// An explicit disconnect.
    Disconnect,
    /// A missed net-tick heartbeat.
    NetTickTimeout,
    /// Sending a net tick failed.
    SendNetTickFailed,
    /// The distribution connection closed.
    ConnectionClosed,
    /// An unrecognized exact reason.
    Foreign(OwnedTerm),
}

/// Decoded topology information carried by node events.
#[derive(Debug, Clone, Default)]
pub struct NodeInfo {
    /// Distribution connection identity, when reported.
    pub connection_id: Option<u64>,
    /// Node visibility, when reported.
    pub node_type: Option<NodeType>,
    /// Node-down reason, when reported.
    pub reason: Option<NodeDownReason>,
}
