//! `NodePeerHandle`: the [`Adapter`] a Node-hosted client drives.
//!
//! Returned (alongside an [`Rpc`](erly_dist::rpc::Rpc), pid, and mailbox) by
//! [`Node::start_rpc`](crate::Node::start_rpc) and the
//! `Node::start_<family>_blocking` constructors. It implements [`Adapter`]
//! over a shared handle to the Node's internals (`Rc<RefCell<NodeCore>>`), so
//! the existing blocking drive loop (`erly_dist::blocking::rpc::drive`) and the
//! Node-hosted `-blocking` clients can drive it unchanged.
//!
//! Its `poll` does the split-routing the design hinges on: the client's RPC
//! replies are returned to the drive loop; every other inbound event is
//! dispatched into the Node's normal routing (mailboxes, links, monitors,
//! handlers) so the Node never loses its own traffic while a client RPC
//! drives.
//!
//! Node-hosted clients are `!Send` (the Node is single-threaded by design;
//! cross-thread use is the actor pattern: message the Node's thread, do not
//! lock it). Dropping the handle releases the Node-allocated pid.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use erly_dist::{Adapter, AdapterWaker, DFlags, DistEvent, DistMessage};
use erly_symbols::{NodeName, Pid};

use crate::conn::PeerConnError;
use crate::node::NodeCore;

// ---------------------------------------------------------------------------
// NodePeerHandleWaker
// ---------------------------------------------------------------------------

/// No-op waker for [`NodePeerHandle`].
///
/// `NodePeerHandle::poll` drives the Node's internal state machine and does
/// not block in kernel space (it routes through `NodeCore`'s event queue and
/// socket, which the Node's own thread drives). There is no wakeup descriptor
/// to signal from another thread; waking is a no-op.
///
/// The `Adapter::waker()` bound still requires `Send + Sync + Clone + 'static`,
/// all of which a zero-size no-op struct satisfies trivially.
#[derive(Clone)]
pub struct NodePeerHandleWaker;

impl AdapterWaker for NodePeerHandleWaker {
    fn wake(&self) {
        // No-op: NodePeerHandle::poll is driven by the Node's own thread
        // and does not block at the OS level.
    }
}

/// An [`Adapter`] bound to one peer connection owned by a hosting `Node`.
///
/// See the module docs for the split-routing rationale.
pub struct NodePeerHandle {
    core: Rc<RefCell<NodeCore>>,
    peer: NodeName,
    self_pid: Pid,
    negotiated_flags: DFlags,
}

impl NodePeerHandle {
    /// Build a handle sharing `core`, targeting `peer`, on behalf of the
    /// client bound to `self_pid`. Constructed only by the
    /// `Node::start_<family>_blocking` constructors.
    pub(crate) fn new(
        core: Rc<RefCell<NodeCore>>,
        peer: NodeName,
        self_pid: Pid,
        negotiated_flags: DFlags,
    ) -> Self {
        Self {
            core,
            peer,
            self_pid,
            negotiated_flags,
        }
    }

    /// The Node-allocated local pid this client uses as its identity.
    pub fn self_pid(&self) -> &Pid {
        &self.self_pid
    }

    /// The peer node this handle targets.
    pub fn peer(&self) -> &NodeName {
        &self.peer
    }
}

impl Adapter for NodePeerHandle {
    type Error = PeerConnError;
    type Waker = NodePeerHandleWaker;

    fn waker(&self) -> NodePeerHandleWaker {
        NodePeerHandleWaker
    }

    fn negotiated_flags(&self) -> DFlags {
        self.negotiated_flags
    }

    fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
        self.core.borrow_mut().send_to_peer(&self.peer, msg)
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, Self::Error> {
        // The split + disconnect handling live in `NodeCore`; errors surface
        // as a synthetic `Closed` event (-> `Rpc` `Status::Unknown` ->
        // NodeDown), so this never returns `Err`.
        Ok(self
            .core
            .borrow_mut()
            .poll_peer_for_client(&self.peer, &self.self_pid, timeout))
    }
}

impl Drop for NodePeerHandle {
    fn drop(&mut self) {
        self.core.borrow_mut().unregister_client_pid(&self.self_pid);
    }
}

impl fmt::Debug for NodePeerHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodePeerHandle")
            .field("peer", &self.peer)
            .field("self_pid", &self.self_pid)
            .finish_non_exhaustive()
    }
}
