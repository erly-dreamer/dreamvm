//! Per-peer async drive task.
//!
//! [`PeerTask`] owns the [`erly_erldist_tokio::DistConnection`] for one peer
//! and drives it in a tokio task. Inbound events are routed into `NodeCore`
//! (under the mutex) while outbound messages arrive via an unbounded MPSC
//! channel whose sender is held by `NodeCore::peer_senders`.
//!
//! Task lifecycle:
//! 1. Caller performs the async handshake, obtains a `DistConnection`,
//!    registers the peer in `NodeCore`, and spawns a `PeerTask`.
//! 2. The task loops: `tokio::select!` between the outbound command channel
//!    and `adapter.poll()`. On `Closed` or error it deregisters the peer.

use std::sync::{Arc, Weak};

use erly_erldist::{AsyncAdapter, DistEvent, DistMessage};
use erly_symbols::NodeName;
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
    peer_token: u64,
    mut adapter: A,
    mut cmd_rx: mpsc::UnboundedReceiver<DistMessage>,
    core: Weak<Mutex<NodeCore>>,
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
                        deregister_peer(
                            &core,
                            &peer_name,
                            peer_token,
                            NodeDownReason::Closed,
                        )
                        .await;
                        return;
                    }
                    Some(msg) => {
                        if !is_current_peer(&core, &peer_name, peer_token).await {
                            return;
                        }
                        if let Err(e) = adapter.send(msg).await {
                            let reason = NodeDownReason::Error(Arc::new(e));
                            deregister_peer(&core, &peer_name, peer_token, reason).await;
                            return;
                        }
                    }
                }
            }

            // Poll for inbound events.
            result = adapter.poll() => {
                match result {
                    Err(e) => {
                        let reason = NodeDownReason::Error(Arc::new(e));
                        deregister_peer(&core, &peer_name, peer_token, reason).await;
                        return;
                    }
                    Ok(events) => {
                        if should_stop(&events) {
                            let reason = extract_close_reason(&events);
                            deregister_peer(&core, &peer_name, peer_token, reason).await;
                            return;
                        }
                        // Route inbound events into NodeCore.
                        let Some(core) = core.upgrade() else {
                            return;
                        };
                        let mut core = core.lock().await;
                        if !core.is_peer_current(&peer_name, peer_token) {
                            return;
                        }
                        route_events(&peer_name, events, &mut core);
                    }
                }
            }
        }
    }
}

async fn is_current_peer(
    core: &Weak<Mutex<NodeCore>>,
    peer_name: &NodeName,
    peer_token: u64,
) -> bool {
    let Some(core) = core.upgrade() else {
        return false;
    };
    let core = core.lock().await;
    core.is_peer_current(peer_name, peer_token)
}

async fn deregister_peer(
    core: &Weak<Mutex<NodeCore>>,
    peer_name: &NodeName,
    peer_token: u64,
    reason: NodeDownReason,
) {
    let Some(core) = core.upgrade() else {
        return;
    };
    let mut core = core.lock().await;
    core.deregister_peer(peer_name, peer_token, reason);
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
/// Only `Send` / `RegSend` messages destined to local pids or names are
/// delivered to mailboxes. All other events (tick, SpawnRequest, links,
/// monitors) are acknowledged or silently ignored pending their specific
/// support.
fn route_events(peer_name: &NodeName, events: Vec<DistEvent>, core: &mut NodeCore) {
    for event in events {
        match event {
            DistEvent::Message(msg) => {
                route_message(peer_name, *msg, core);
            }
            // Tick: keepalive, no action needed.
            DistEvent::Tick => {}
            // BadFrame: deregistration happens in the caller (should_stop path)
            // for Closed; BadFrame without Closed is unexpected but not fatal.
            DistEvent::BadFrame { .. } => {}
            // Closed handled above via should_stop / deregister_peer.
            DistEvent::Closed { .. } => {}
        }
    }
}

fn route_message(peer_name: &NodeName, msg: DistMessage, core: &mut NodeCore) {
    use erly_erldist::DistMessage;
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
        msg @ DistMessage::SpawnRequest { .. } => {
            core.dispatch_spawn_request(peer_name, msg);
        }
        // All other message types (Link, Unlink, MonitorP, etc.) are deferred
        // until their registries / reply paths are implemented.
        _ => {}
    }
}
