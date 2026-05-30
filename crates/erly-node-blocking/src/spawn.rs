//! Inbound spawn-request handling (ADR 0034 follow-on, event model).
//!
//! The value types (`SpawnMfa`, `SpawnOpts`, `SpawnRequest`, `SpawnResponse`)
//! live in `erly-node-substrate` so the seam can model the inbound
//! `SPAWN_REQUEST` sub-protocol substrate-neutrally; they are re-exported here
//! for existing consumer import paths.
//!
//! The node surfaces every inbound `SPAWN_REQUEST` as a
//! [`NodeEvent::SpawnRequest`](crate::NodeEvent::SpawnRequest) (bridged to
//! `SubstrateEvent::SpawnRequest`), stashing a [`SpawnRequestHandle`] keyed by
//! the request ref. The consumer replies -- accept or refuse -- via
//! [`Node::reply_spawn_request`](crate::Node::reply_spawn_request) (with
//! `&mut Node`, from the drive loop) or, cross-thread, via
//! [`NodeReplyHandle::reply_spawn_request`] (queued, drained on the next poll).
//! Both reply by ref; the node owns the stashed reply context. There is no
//! synchronous `SpawnHandler` callback -- the host decides accept / refuse /
//! dispatch in its own event loop.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use erly_symbols::{NodeName, Pid, Ref};

pub use erly_node_substrate::{SpawnMfa, SpawnOpts, SpawnRequest, SpawnResponse};

/// The node-internal reply context for a deferred `SPAWN_REQUEST`, stashed by
/// the node (keyed by the request ref) when it surfaces a
/// [`NodeEvent::SpawnRequest`](crate::NodeEvent::SpawnRequest). It carries the
/// fields `send_spawn_reply` needs to dispatch the `SPAWN_REPLY` to the
/// requesting peer.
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
}

/// A pending deferred reply queued by [`NodeReplyHandle::reply_spawn_request`],
/// drained on the next `Node::poll`. Keyed by the request ref: the node looks
/// up the stashed [`SpawnRequestHandle`] when it drains this.
pub(crate) enum DeferredReply {
    Spawn {
        request_ref: Ref,
        response: SpawnResponse,
    },
}

/// Clonable, `Send + Sync` side-handle for enqueuing deferred replies from
/// worker threads without holding `&mut Node`. Obtain via `Node::reply_handle`
/// (ADR 0023).
#[derive(Clone)]
pub struct NodeReplyHandle {
    pub(crate) queue: Arc<Mutex<VecDeque<DeferredReply>>>,
}

impl NodeReplyHandle {
    pub(crate) fn new() -> Self {
        Self {
            queue: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// Enqueue a deferred `SPAWN_REPLY` for the request identified by
    /// `request_ref`, to be dispatched on the next `Node::poll`.
    ///
    /// The cross-thread reply path: a worker thread that decided a spawn's fate
    /// (accept with a pid, or refuse) enqueues it here without `&mut Node`. The
    /// drive-loop alternative is [`Node::reply_spawn_request`](crate::Node::reply_spawn_request),
    /// which dispatches immediately. Both reply by ref against the node's stashed
    /// reply context; replying to an unknown ref is a no-op at drain time.
    pub fn reply_spawn_request(&self, request_ref: Ref, response: SpawnResponse) {
        let mut q = self.queue.lock().expect("reply queue lock poisoned");
        q.push_back(DeferredReply::Spawn {
            request_ref,
            response,
        });
    }
}
