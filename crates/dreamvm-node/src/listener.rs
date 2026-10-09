//! Runtime ownership for one inbound distribution handshake task.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use dreamvm_alloc::AccountingContext;
use dreamvm_distribution::PeerConnection;
use erly_symbols::NodeName;
use tokio::task::{JoinError, JoinHandle};

use crate::node::InboundAcceptorSource;
use crate::{DreamNode, InboundAcceptor, NodeCoordError};

type AcceptResult = Result<(NodeName, PeerConnection), NodeCoordError>;
type AcceptJoin = Result<(InboundAcceptor, AcceptResult), JoinError>;

/// Poll and retire one original future under its admitting VM context.
///
/// The boxed future remains pinned while a cancellation destructor runs under
/// the same owner. No allocation scope survives a pending poll.
pub(crate) struct AccountedNodeFuture<F> {
    future: Option<Pin<Box<F>>>,
    context: Option<AccountingContext>,
}

impl<F> AccountedNodeFuture<F> {
    pub(crate) fn new(future: F, context: Option<AccountingContext>) -> Self {
        let future = match context.as_ref() {
            Some(context) => context.with_scope(|| Box::pin(future)),
            None => Box::pin(future),
        };
        Self {
            future: Some(future),
            context,
        }
    }
}

impl<F: Future> Future for AccountedNodeFuture<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let _scope = this.context.as_ref().map(AccountingContext::enter);
        this.future
            .as_mut()
            .expect("original distribution future remains until retirement")
            .as_mut()
            .poll(cx)
    }
}

impl<F> Drop for AccountedNodeFuture<F> {
    fn drop(&mut self) {
        let _scope = self.context.as_ref().map(AccountingContext::enter);
        drop(self.future.take());
    }
}

/// The result of settling a completed inbound handshake task.
#[derive(Debug)]
pub enum InboundListenerEvent {
    /// A peer completed the distribution handshake and entered the node's pool.
    Accepted(NodeName),
    /// The peer or node operation failed without stopping the listener.
    Rejected(NodeCoordError),
    /// The task panicked or was cancelled outside [`InboundListenerTask`].
    TaskFailed(JoinError),
    /// The node stopped listening while the handshake task was in flight.
    Stopped,
}

/// Owns the off-scheduler task that accepts inbound distribution peers.
///
/// A distribution handshake can include several network round trips and a TLS
/// handshake. Running it inline with scheduler work can stall the VM or tempt a
/// caller to cancel it on a short polling deadline. This driver keeps at most
/// one handshake on a Tokio task, restores the listener after completion, and
/// folds successful peers into the node's connection pool.
///
/// Call [`start`](Self::start) after the node begins listening. A runtime can
/// await [`wait_ready`](Self::wait_ready) alongside its other wake sources,
/// then call [`settle_ready`](Self::settle_ready) outside that selection. On
/// graceful shutdown, [`shutdown`](Self::shutdown) cancels and joins a pending
/// accept instead of waiting for a peer that may never arrive.
///
/// Dropping this value aborts an active task so listener ownership cannot leak
/// into a detached Tokio task. Use [`shutdown`](Self::shutdown) when the caller
/// must wait until the listening socket and EPMD registration are released.
pub struct InboundListenerTask {
    task: Option<JoinHandle<(InboundAcceptor, AcceptResult)>>,
    completed: Option<AcceptJoin>,
    source: Option<InboundAcceptorSource>,
    context: Option<AccountingContext>,
}

impl InboundListenerTask {
    /// Create an idle listener-task driver.
    pub const fn new() -> Self {
        Self {
            task: None,
            completed: None,
            source: None,
            context: None,
        }
    }

    /// Start one inbound handshake when the node has an attached listener.
    ///
    /// Returns `true` when a task was started. Returns `false` while another
    /// handshake awaits completion or settlement, or when the node is not
    /// listening.
    ///
    /// # Panics
    ///
    /// Panics when a listener is available but the caller is not running inside
    /// a Tokio runtime.
    pub fn start(&mut self, node: &mut DreamNode) -> bool {
        if self.task.is_some() || self.completed.is_some() {
            return false;
        }
        let context = node.allocation_context().cloned();
        let _scope = context.as_ref().map(AccountingContext::enter);
        let Some(acceptor) = node.detach_acceptor() else {
            return false;
        };
        self.source = Some(acceptor.source());
        self.context = context.clone();
        self.task = Some(tokio::spawn(AccountedNodeFuture::new(
            acceptor.accept(),
            context,
        )));
        true
    }

    /// Whether an inbound handshake task is active.
    pub fn is_running(&self) -> bool {
        self.task.is_some()
    }

    /// Whether a task result can be collected without blocking.
    pub fn is_ready(&self) -> bool {
        self.completed.is_some() || self.task.as_ref().is_some_and(JoinHandle::is_finished)
    }

    /// Wait until the active task finishes and retain its result for settlement.
    ///
    /// Returns `false` immediately when no task is active. Call
    /// [`settle_ready`](Self::settle_ready) afterward to restore the listener
    /// and register any accepted peer.
    ///
    /// # Cancellation
    ///
    /// This wait is cancellation-safe. Until the join completes, the handle
    /// remains owned by this driver.
    pub async fn wait_ready(&mut self) -> bool {
        let context = self.context.clone();
        AccountedNodeFuture::new(self.wait_ready_inner(), context).await
    }

    async fn wait_ready_inner(&mut self) -> bool {
        if self.completed.is_some() {
            return true;
        }
        let Some(task) = self.task.as_mut() else {
            return false;
        };
        let joined = task.await;
        self.task = None;
        self.completed = Some(joined);
        true
    }

    /// Restore a completed acceptor and fold its peer into the node.
    ///
    /// Returns `None` when no result is ready and the node is still listening.
    /// Handshake and registration errors are ordinary rejected peer events;
    /// the listener is restored first so later peers can connect.
    /// Settling against a coordinator other than the one passed to
    /// [`start`](Self::start) returns
    /// `Rejected(NodeCoordError::ForeignInboundAcceptor)` without changing
    /// either node or releasing the source admission fence. The caller may
    /// then settle the same completed task against its source.
    /// If the node stopped listening while the task was active, this operation
    /// aborts and joins the task, drops its acceptor, and returns
    /// [`InboundListenerEvent::Stopped`].
    ///
    /// # Cancellation
    ///
    /// Once a completed listener is restored, settlement must run to
    /// completion. Cancelling while peer registration flushes its host events
    /// can leave the peer in the pool without completing that flush. Runtime
    /// loops should call this outside `select!`, as shown in the type contract.
    pub async fn settle_ready(&mut self, node: &mut DreamNode) -> Option<InboundListenerEvent> {
        let context = self.context.clone();
        AccountedNodeFuture::new(self.settle_ready_inner(node), context).await
    }

    async fn settle_ready_inner(&mut self, node: &mut DreamNode) -> Option<InboundListenerEvent> {
        if self
            .source
            .as_ref()
            .is_some_and(|source| !node.owns_acceptor_source(source))
        {
            return Some(InboundListenerEvent::Rejected(
                NodeCoordError::ForeignInboundAcceptor,
            ));
        }

        if !node.should_restore_listener() && (self.task.is_some() || self.completed.is_some()) {
            self.cancel_active().await;
            return Some(InboundListenerEvent::Stopped);
        }

        let joined = self.completed.take()?;
        let (acceptor, result) = match joined {
            Ok(output) => output,
            Err(error) => {
                self.source = None;
                return Some(InboundListenerEvent::TaskFailed(error));
            }
        };
        if let Err(error) = node.reattach_acceptor(acceptor) {
            let (reason, acceptor) = error.into_parts();
            self.completed = Some(Ok((acceptor, result)));
            return Some(InboundListenerEvent::Rejected(reason));
        }
        self.source = None;

        let (peer, connection) = match result {
            Ok(accepted) => accepted,
            Err(error) => return Some(InboundListenerEvent::Rejected(error)),
        };
        match node.register_inbound_peer(peer.clone(), connection).await {
            Ok(()) => Some(InboundListenerEvent::Accepted(peer)),
            Err(error) => Some(InboundListenerEvent::Rejected(error)),
        }
    }

    /// Stop accepting new peers and wait for the active task to release its socket.
    ///
    /// Existing peer connections remain live. The node retains its registered
    /// identity so they can continue sending during a graceful scheduler drain.
    /// Call [`DreamNode::stop_listening`] after that drain to clear the identity.
    ///
    /// # Cancellation
    ///
    /// Once polled, this method aborts the active handshake before its first
    /// await. Cancelling the shutdown future can stop the join wait, but cannot
    /// leave the accept task running.
    pub async fn shutdown(&mut self, node: &mut DreamNode) {
        let context = self.context.clone();
        AccountedNodeFuture::new(self.shutdown_inner(node), context).await;
    }

    async fn shutdown_inner(&mut self, node: &mut DreamNode) {
        node.close_dist_listener();
        self.cancel_active().await;
    }

    async fn cancel_active(&mut self) {
        self.completed = None;
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
        self.source = None;
    }

    /// Abort an active handshake without waiting for task teardown.
    ///
    /// This is for hard-exit paths that deliberately skip graceful drain. Use
    /// [`shutdown`](Self::shutdown) for normal lifecycle cleanup.
    pub fn abort(&mut self) {
        let _scope = self.context.as_ref().map(AccountingContext::enter);
        self.completed = None;
        if let Some(task) = self.task.as_ref() {
            task.abort();
        }
    }
}

impl Default for InboundListenerTask {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for InboundListenerTask {
    fn drop(&mut self) {
        self.abort();
        let _scope = self.context.as_ref().map(AccountingContext::enter);
        drop(self.task.take());
    }
}
