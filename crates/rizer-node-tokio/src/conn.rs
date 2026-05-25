//! Per-peer async drive task.
//!
//! [`PeerTask`] owns the [`rizer_erldist_tokio::DistConnection`] for one peer
//! and drives it in a tokio task. Inbound events are routed into `NodeCore`
//! (under the mutex) while outbound messages arrive via an unbounded MPSC
//! channel whose sender is held by `NodeCore::peer_senders`.
//!
//! Task lifecycle:
//! 1. Caller (Node::connect_to) performs the async handshake, obtains a
//!    `DistConnection`, registers the peer in `NodeCore`, and spawns a
//!    `PeerTask`.
//! 2. The task loops: `tokio::select!` between the outbound command channel
//!    and `adapter.poll()`. On `Closed` or error it deregisters the peer.

use std::sync::Arc;

use rizer_erldist::{AsyncAdapter, DistEvent, DistMessage};
use rizer_symbols::NodeName;
use tokio::sync::{Mutex, mpsc};

use crate::core::NodeCore;
use crate::events::NodeDownReason;
use crate::mailbox::MailboxEvent;

/// Error type for peer connections.
#[derive(Debug)]
pub struct PeerConnError(pub String);

impl std::fmt::Display for PeerConnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "peer connection error: {}", self.0)
    }
}

impl std::error::Error for PeerConnError {}

/// Run the per-peer drive loop.
///
/// `adapter` is the async dist connection. `cmd_rx` receives outbound messages
/// from `NodeCore::peer_senders`. On exit (peer closed or error) the peer is
/// deregistered from `core`.
pub(crate) async fn run_peer_task<A>(
    peer_name: NodeName,
    mut adapter: A,
    mut cmd_rx: mpsc::UnboundedReceiver<DistMessage>,
    core: Arc<Mutex<NodeCore>>,
) where
    A: AsyncAdapter + Send + 'static,
{
    loop {
        tokio::select! {
            biased;

            // Drain outbound messages from NodeCore.
            cmd = cmd_rx.recv() => {
                match cmd {
                    None => {
                        // Sender dropped: node is shutting down. Close cleanly.
                        let mut core = core.lock().await;
                        core.deregister_peer(&peer_name, NodeDownReason::Closed);
                        return;
                    }
                    Some(msg) => {
                        if let Err(e) = adapter.send(msg).await {
                            let reason = NodeDownReason::Error(Arc::new(PeerConnError(e.to_string())));
                            let mut core = core.lock().await;
                            core.deregister_peer(&peer_name, reason);
                            return;
                        }
                    }
                }
            }

            // Poll for inbound events.
            result = adapter.poll() => {
                match result {
                    Err(e) => {
                        let reason = NodeDownReason::Error(Arc::new(PeerConnError(e.to_string())));
                        let mut core = core.lock().await;
                        core.deregister_peer(&peer_name, reason);
                        return;
                    }
                    Ok(events) => {
                        if should_stop(&events) {
                            let reason = extract_close_reason(&events);
                            let mut core = core.lock().await;
                            core.deregister_peer(&peer_name, reason);
                            return;
                        }
                        // Route inbound events into NodeCore.
                        let mut core = core.lock().await;
                        route_events(&peer_name, events, &mut core);
                    }
                }
            }
        }
    }
}

/// Whether the event batch contains a `Closed` event.
fn should_stop(events: &[DistEvent]) -> bool {
    events.iter().any(|e| matches!(e, DistEvent::Closed { .. }))
}

fn extract_close_reason(events: &[DistEvent]) -> NodeDownReason {
    for e in events {
        if let DistEvent::Closed { reason } = e {
            return NodeDownReason::from(*reason);
        }
    }
    NodeDownReason::Closed
}

/// Route a batch of inbound dist events into `NodeCore`.
///
/// At v0.1 (Mode A, initiator-only): only `Send` / `AliasSend` messages
/// destined to local pids are delivered to mailboxes. All other events
/// (tick, SpawnRequest, links, monitors) are acknowledged or silently ignored
/// pending Mode B/C support.
fn route_events(peer_name: &NodeName, events: Vec<DistEvent>, core: &mut NodeCore) {
    for event in events {
        match event {
            DistEvent::Message(msg) => {
                route_message(peer_name, *msg, core);
            }
            // Tick: keepalive, no action needed.
            DistEvent::Tick => {}
            // UnsupportedOp: log nothing, ignore for now.
            DistEvent::UnsupportedOp { .. } => {}
            // BadFrame: deregistration happens in the caller (should_stop path)
            // for Closed; BadFrame without Closed is unexpected but not fatal.
            DistEvent::BadFrame { .. } => {}
            // Closed handled above via should_stop / deregister_peer.
            DistEvent::Closed { .. } => {}
        }
    }
}

fn route_message(peer_name: &NodeName, msg: DistMessage, core: &mut NodeCore) {
    use rizer_erldist::DistMessage;
    match msg {
        DistMessage::Send { to, message, .. } => {
            core.deliver_local(&to, MailboxEvent::Message(message));
        }
        DistMessage::RegSend {
            to_name, message, ..
        } => {
            if let Some(pid) = core.named_processes.whereis(&to_name) {
                core.deliver_local(&pid, MailboxEvent::Message(message));
            }
        }
        DistMessage::AliasSend { message, alias, .. } => {
            // Alias-addressed messages: at v0.1 we do not have an alias
            // registry; drop and note the peer for traceability.
            let _ = (peer_name, message, alias);
        }
        // All other message types (SpawnRequest, Link, Unlink, MonitorP, etc.)
        // are out of scope for Mode A. They would require inbound connections.
        _ => {}
    }
}
