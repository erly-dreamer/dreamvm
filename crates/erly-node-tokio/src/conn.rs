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
/// `Send` / `RegSend` messages and pid-/name-targeted `AltactSigSend`
/// signals destined to local pids or names are delivered to mailboxes. All
/// other events (tick, SpawnRequest, links, monitors) are acknowledged or
/// silently ignored pending their specific support.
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
    use erly_erldist::{AltactTarget, DistMessage};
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
            // Alias-addressed messages: node-tokio has no alias registry
            // (see docs/crates/erly-node-tokio.md Deferred); drop and note
            // the peer for traceability.
            let _ = (peer_name, message, alias);
        }
        // Inbound DOP_ALTACT_SIG_SEND (op 37, OTP 28+). When DFLAG_ALTACT_SIG
        // is negotiated (the modern default), an OTP-28+ peer delivers
        // alias-targeted signals and some exits via op 37 instead of op 33
        // (AliasSend) / op 8 (Exit2). Reference: dist.c:2579 (decode),
        // dist.c:2649-2683 (target/exit dispatch).
        DistMessage::AltactSigSend {
            from,
            to,
            is_exit,
            payload,
            ..
        } => match (is_exit, to) {
            // Pid target, message: deliver as a regular message (Send path).
            (false, AltactTarget::Pid(pid)) => {
                core.deliver_local(&pid, MailboxEvent::Message(payload));
            }
            // Registered-name target, message: whereis then deliver (RegSend
            // path). OTP resolves the name via erts_whereis_name_to_id and
            // drops if unregistered (dist.c:2654-2666).
            (false, AltactTarget::Name(name)) => {
                if let Some(pid) = core.named_processes.whereis(&name) {
                    core.deliver_local(&pid, MailboxEvent::Message(payload));
                }
            }
            // Pid target, exit: deliver the payload as an exit signal,
            // carrying the wire `from` (dist.c:2676 -> dist_exit).
            (true, AltactTarget::Pid(pid)) => {
                core.deliver_inbound_exit(&pid, from, payload);
            }
            // Registered-name target, exit: whereis then deliver the exit.
            (true, AltactTarget::Name(name)) => {
                if let Some(pid) = core.named_processes.whereis(&name) {
                    core.deliver_inbound_exit(&pid, from, payload);
                }
            }
            // Alias target (message or exit): the same deferred gap as
            // AliasSend (op 33). node-tokio has no alias registry / RPC-reply
            // correlation, so alias-targeted delivery is dropped here. See
            // docs/crates/erly-node-tokio.md Deferred. The catch-all also
            // covers future #[non_exhaustive] AltactTarget variants.
            _ => {}
        },
        msg @ DistMessage::SpawnRequest { .. } => {
            core.dispatch_spawn_request(peer_name, msg);
        }
        // All other message types (Link, Unlink, MonitorP, etc.) are deferred
        // until their registries / reply paths are implemented.
        _ => {}
    }
}
