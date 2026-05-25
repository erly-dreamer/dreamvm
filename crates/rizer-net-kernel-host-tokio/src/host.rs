//! [`NetKernelHost`]: async `net_kernel` query host stub.
//!
//! At v0.1 `rizer-node-tokio` is Mode A only; inbound net_kernel queries
//! (which arrive only on inbound connections, Mode B/C) are not yet reachable.
//! This struct is the forward-compatible stub; its active surface grows when
//! Mode B/C lands.

use rizer_node_tokio::Node;

/// Async `net_kernel` query host for `rizer-node-tokio`.
///
/// At v0.1 this type is a stub. The active classification surface is deferred
/// until `rizer-node-tokio` gains Mode B/C inbound-connection support.
///
/// # Deferred surface
///
/// Once Mode B/C lands, `NetKernelHost` will expose:
/// - `handle_node_events(&[NodeEvent]) -> Vec<NetKernelEvent>` -- async
///   counterpart of `rizer-net-kernel-host-blocking::NetKernelHost`.
///
/// Trigger: Mode B/C inbound connection support in `rizer-node-tokio`.
pub struct NetKernelHost;

impl NetKernelHost {
    /// Create a new `NetKernelHost`.
    ///
    /// At v0.1 this type holds no state and performs no node interaction.
    pub fn new(_node: &Node) -> Self {
        NetKernelHost
    }
}
