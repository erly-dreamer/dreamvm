//! [`NetKernelHost`]: classifies inbound `net_kernel` query events.

use rizer_node_blocking::{NetKernelQueryKind, NodeEvent};
use rizer_symbols::NodeName;

/// A typed `net_kernel` query event surfaced by [`NetKernelHost`].
///
/// Each variant corresponds to one shape of inbound `net_kernel` query that
/// arrived from a peer and was handled by the node with
/// `NetKernelStrategy::Participate`. The host re-surfaces the event in typed
/// form so consumers can log, audit, or react without re-parsing the raw
/// `NodeEvent`.
///
/// # OTP references
///
/// - `nodename` query: `net_kernel.erl:1242-1243` (`handle_call(nodename, ...)`)
/// - `get_status` / `nodes` query: `net_kernel.erl:1222-1243`
/// - `monitor_nodes`: `net_kernel.erl:1293-1315`
/// - `allowed`: `net_kernel.erl:1222-1223`
#[derive(Debug)]
pub enum NetKernelEvent {
    /// A `{nodes, ...}` gen_call arrived from `from` (e.g. via `nodes(connected)`).
    ///
    /// The node replied with the current peer list.
    Nodes {
        /// The querying peer.
        from: NodeName,
    },
    /// A `{get_status}` gen_call arrived from `from` (e.g. via `net_kernel:get_state/0`).
    ///
    /// The node replied with `started`.
    GetStatus {
        /// The querying peer.
        from: NodeName,
    },
    /// A `monitor_nodes` subscription request arrived from `from`.
    ///
    /// The node does not maintain per-connection `monitor_nodes` state at v0.1;
    /// this event surfaces the request for consumer observation only.
    ///
    /// Reference: `net_kernel.erl:1293-1315`.
    MonitorNodes {
        /// The querying peer.
        from: NodeName,
        /// Whether to enable (`true`) or disable (`false`) monitoring.
        enabled: bool,
    },
    /// An unrecognised `net_kernel` message shape arrived from `from`.
    Other {
        /// The querying peer.
        from: NodeName,
    },
}

/// Classifies [`NodeEvent::NetKernelQuery`] events into typed [`NetKernelEvent`]
/// values.
///
/// `NetKernelHost` is a stateless classifier. The node (configured with
/// [`rizer_node_blocking::NetKernelStrategy::Participate`]) handles the actual
/// wire replies. This crate gives consumers a typed view of each query so
/// they can log, audit, or react without re-parsing raw `NodeEvent` enums.
///
/// # Drive loop integration
///
/// ```ignore
/// let host = NetKernelHost::new();
/// loop {
///     let events = node.poll(timeout);
///     for nk_event in host.handle_node_events(&events) {
///         // react to each typed net_kernel event
///     }
/// }
/// ```
///
/// # OTP version compatibility
///
/// The `net_kernel` gen_server protocol is stable across OTP 24-29. The
/// specific wire shapes this crate classifies are unchanged across that range.
///
/// Layer 8 per `crates/xtask/src/main.rs::layer_map`.
pub struct NetKernelHost;

impl NetKernelHost {
    /// Create a new `NetKernelHost`.
    ///
    /// No node interaction occurs at construction time. The host is stateless.
    pub fn new() -> Self {
        NetKernelHost
    }

    /// Classify all [`NodeEvent::NetKernelQuery`] events in `events`, returning
    /// a `Vec<NetKernelEvent>` with one entry per net_kernel query.
    ///
    /// Non-net_kernel events are silently skipped.
    pub fn handle_node_events(&self, events: &[NodeEvent]) -> Vec<NetKernelEvent> {
        events
            .iter()
            .filter_map(|ev| {
                if let NodeEvent::NetKernelQuery { from, query } = ev {
                    Some(classify(from.clone(), query))
                } else {
                    None
                }
            })
            .collect()
    }
}

impl Default for NetKernelHost {
    fn default() -> Self {
        Self::new()
    }
}

fn classify(from: NodeName, query: &NetKernelQueryKind) -> NetKernelEvent {
    match query {
        NetKernelQueryKind::Nodes => NetKernelEvent::Nodes { from },
        NetKernelQueryKind::GetStatus => NetKernelEvent::GetStatus { from },
        NetKernelQueryKind::MonitorNodes { enabled, .. } => NetKernelEvent::MonitorNodes {
            from,
            enabled: *enabled,
        },
        NetKernelQueryKind::Other(_) => NetKernelEvent::Other { from },
    }
}
