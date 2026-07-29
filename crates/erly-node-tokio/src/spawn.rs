//! Inbound spawn-request handling.
//!
//! The value types (`SpawnMfa`, `SpawnOpts`, `SpawnRequest`, `SpawnResponse`)
//! live in `erly-node-substrate` so the seam can model the inbound
//! `SPAWN_REQUEST` sub-protocol substrate-neutrally; they are re-exported here
//! for existing caller import paths.
//!
//! The node surfaces every inbound `SPAWN_REQUEST` as a
//! [`NodeEvent::SpawnRequest`](crate::NodeEvent::SpawnRequest) (bridged to
//! `SubstrateEvent::SpawnRequest`), stashing a [`SpawnRequestHandle`] keyed by
//! the request ref. The caller replies (accept or refuse) via
//! [`crate::Node::reply_spawn_request`] from the drive loop. The node owns the
//! stashed reply context; there is no synchronous `SpawnHandler` callback and
//! no `Send + Sync` reply handle. A host has `&mut` via the substrate guard in
//! its drive loop, and a worker thread that computes a reply hands it back to
//! the owning thread rather than replying through a node handle.

use std::time::Instant;

use erly_symbols::{NodeName, Pid, Ref};

pub use erly_node_substrate::{SpawnMfa, SpawnOpts, SpawnRequest, SpawnResponse};

/// The node-internal reply context for a deferred `SPAWN_REQUEST`, stashed by
/// the node (keyed by the request ref) when it surfaces a
/// [`NodeEvent::SpawnRequest`](crate::NodeEvent::SpawnRequest). It carries the
/// fields `send_spawn_reply` needs to dispatch the `SPAWN_REPLY` to the
/// requesting peer.
#[derive(Clone)]
pub(crate) struct SpawnRequestHandle {
    /// The peer node to dispatch the SPAWN_REPLY to.
    pub(crate) peer: NodeName,
    /// The correlation reference from the original SPAWN_REQUEST.
    pub(crate) request_id: Ref,
    /// The pid on the requesting side to deliver the reply to.
    pub(crate) to: Pid,
    /// Whether the original SPAWN_REQUEST requested a link between the
    /// spawned process and the requester (erl_process.c:13099-13103).
    pub(crate) link: bool,
    /// Whether the original SPAWN_REQUEST requested a monitor from the
    /// requester on the spawned process (erl_process.c:13099-13103).
    pub(crate) monitor: bool,
    /// Monotonic instant at which this request was stashed. Used by the
    /// `spawn_defer_timeout` sweep to refuse entries that have aged past the
    /// configured deadline without a caller reply.
    pub(crate) stashed_at: Instant,
}
