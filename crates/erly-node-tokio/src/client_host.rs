//! Node-owned async adapter for capability clients.

use std::fmt;
use std::sync::Arc;

use erly_dist::{AsyncAdapter, DFlags, DistEvent, DistMessage, EnqueueError, NodeDownReason};
use erly_symbols::{NodeName, Pid};
use tokio::sync::{Mutex, mpsc};

use crate::conn::PeerConnError;
use crate::core::NodeCore;

/// An async adapter bound to one peer connection and one Node-owned pid.
///
/// Constructed by [`crate::Node::start_rpc`] and the
/// `Node::start_<family>_tokio` methods. Outbound messages share the peer
/// task's ordered connection queue. Inbound replies arrive on a private route
/// keyed by this adapter's real local pid, with alias replies correlated by
/// the embedded [`erly_dist::rpc::Rpc`] state machine.
///
/// Dropping the adapter unregisters its pid route and tears down its mailbox
/// as a normally exiting process. A peer disconnect delivers one typed
/// [`DistEvent::Closed`] to every adapter bound to that peer before their
/// routes and mailboxes are removed.
pub struct NodeClientAdapter {
    core: Arc<Mutex<NodeCore>>,
    peer: NodeName,
    self_pid: Pid,
    tx: mpsc::Sender<DistMessage>,
    rx: mpsc::UnboundedReceiver<DistEvent>,
    negotiated_flags: DFlags,
    closed_emitted: bool,
}

impl NodeClientAdapter {
    pub(crate) fn new(
        core: Arc<Mutex<NodeCore>>,
        peer: NodeName,
        self_pid: Pid,
        tx: mpsc::Sender<DistMessage>,
        rx: mpsc::UnboundedReceiver<DistEvent>,
        negotiated_flags: DFlags,
    ) -> Self {
        Self {
            core,
            peer,
            self_pid,
            tx,
            rx,
            negotiated_flags,
            closed_emitted: false,
        }
    }

    /// The Node-allocated local pid used by this client.
    pub fn self_pid(&self) -> &Pid {
        &self.self_pid
    }

    /// The connected peer this adapter targets.
    pub fn peer(&self) -> &NodeName {
        &self.peer
    }
}

impl AsyncAdapter for NodeClientAdapter {
    type Error = PeerConnError;

    async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
        self.tx.send(msg).await.map_err(|_| PeerConnError::Closed)
    }

    /// Hands the message to the peer route without awaiting channel capacity.
    ///
    /// The route is a bounded message channel rather than a byte buffer, so a
    /// full channel is this adapter's backpressure signal and maps to
    /// [`EnqueueError::BufferFull`]; a closed channel is fatal, as it is for
    /// [`AsyncAdapter::send`].
    fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>> {
        let pending_bytes = self.tx.max_capacity() - self.tx.capacity();
        match self.tx.try_send(msg) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(msg)) => Err(EnqueueError::BufferFull {
                msg: Box::new(msg),
                pending_bytes,
            }),
            Err(mpsc::error::TrySendError::Closed(_)) => {
                Err(EnqueueError::Fatal(PeerConnError::Closed))
            }
        }
    }

    /// Always `Ok(0)`: the peer task owns the socket, so there is no local
    /// byte buffer for this adapter to push. A message accepted by
    /// [`AsyncAdapter::enqueue`] is already on its way.
    fn try_flush(&mut self) -> Result<usize, Self::Error> {
        Ok(0)
    }

    /// Messages queued on the peer route, not bytes: this adapter hands whole
    /// [`DistMessage`]s to the peer task and never sees their encoding.
    fn pending_write_bytes(&self) -> usize {
        self.tx.max_capacity() - self.tx.capacity()
    }

    async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error> {
        if self.closed_emitted {
            return Err(PeerConnError::Closed);
        }
        let Some(first) = self.rx.recv().await else {
            self.closed_emitted = true;
            return Ok(vec![DistEvent::Closed {
                reason: NodeDownReason::ConnectionClosed,
            }]);
        };
        if matches!(first, DistEvent::Closed { .. }) {
            self.closed_emitted = true;
        }
        let mut events = vec![first];
        while let Ok(event) = self.rx.try_recv() {
            if matches!(event, DistEvent::Closed { .. }) {
                self.closed_emitted = true;
            }
            events.push(event);
        }
        Ok(events)
    }

    fn negotiated_flags(&self) -> DFlags {
        self.negotiated_flags
    }
}

impl Drop for NodeClientAdapter {
    fn drop(&mut self) {
        if let Ok(mut core) = self.core.try_lock() {
            core.unregister_client_route(&self.self_pid);
            return;
        }
        let core = Arc::clone(&self.core);
        let self_pid = self.self_pid.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                core.lock().await.unregister_client_route(&self_pid);
            });
        } else {
            core.blocking_lock().unregister_client_route(&self_pid);
        }
    }
}

impl fmt::Debug for NodeClientAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeClientAdapter")
            .field("peer", &self.peer)
            .field("self_pid", &self.self_pid)
            .finish_non_exhaustive()
    }
}
