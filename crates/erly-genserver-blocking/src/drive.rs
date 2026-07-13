//! The concrete blocking drive loop for `erly-genserver-blocking`.
//!
//! [`run_drive_loop`] is the concrete blocking convenience driver: it owns
//! the wait (`Mailbox::recv`) against `erly-node-blocking`'s concrete `Node`,
//! converting each `MailboxEvent` into a `SubstrateEvent` and threading it
//! through the substrate-neutral [`dispatch_event`] + [`apply_outcome`] from
//! `erly-genserver-core`. A foreign substrate writes its own loop over those
//! two generic functions; only the waiting differs.
//!
//! [`handle_node_event`] is the symmetric helper for consumers writing their
//! own drive loops: it maps `NodeEvent::PeerConnected` /
//! `NodeEvent::PeerDisconnected` from `Node::poll`'s return value onto
//! `SubstrateEvent::NodeUp` / `NodeDown`, then threads them through
//! `dispatch_event` + `apply_outcome` exactly as mailbox events are. Other
//! `NodeEvent` variants are silently ignored.

use std::time::Duration;

use erly_node_blocking::{Mailbox, MailboxError, Node, NodeEvent, node_down_reason_term};
use erly_node_substrate::SubstrateEvent;
use erly_symbols::Pid;

use erly_genserver_core::{
    ApplyResult, GenServer, Timeout, TimeoutTimer, TimerVerdict, apply_outcome, dispatch_event,
};

/// How long each poll+recv slice runs in the drive loop.
///
/// Both `Node::poll` and `Mailbox::recv` use this budget per iteration so
/// neither I/O nor the mailbox starves the other.
const POLL_SLICE: Duration = Duration::from_millis(10);

/// Drive a gen_server mailbox loop to completion on a concrete `Node`.
///
/// The **blocking convenience driver**: it owns the wait. Each iteration:
///
/// 1. Calls `node.poll(POLL_SLICE)` to drive I/O and dispatch any peer
///    connect/disconnect events through the gen_server callbacks.
/// 2. Calls `mailbox.recv(POLL_SLICE)` for the next inbound message.
///
/// Without the `poll` step, no I/O is driven: remote peer messages never
/// arrive at the mailbox, and `SubstrateEvent::NodeUp` / `NodeDown` dispatch
/// arms are unreachable through this driver.
///
/// Internally it converts each concrete `MailboxEvent` into a
/// [`SubstrateEvent`] and threads it through the substrate-neutral
/// [`dispatch_event`] + [`apply_outcome`]. A foreign substrate (DREAM) writes
/// its own loop over those two generic functions -- producing
/// `SubstrateEvent`s by yielding on its own scheduler rather than blocking on
/// `Mailbox::recv` -- and reuses the gen_server callback model unchanged.
///
/// - `node`: the concrete `Node` used to drive I/O and send gen_call / sys
///   replies. Must be on the same thread as the `Node` owner.
/// - `pid`: the hosted pid from [`spawn_genserver`](crate::spawn_genserver) --
///   the receive-timeout is armed to (and cancelled by) this pid.
/// - `mailbox`: the hosted pid's mailbox.
/// - `state`: the initial state produced by the caller's `G::init`.
/// - `init_timeout`: the timeout from [`GenServer::init_timeout`] (OTP's `{ok,
///   State, Timeout}`), armed before the first mailbox wait.
///
/// # Receive-timeout
///
/// Each inbound mailbox event is threaded through
/// [`TimeoutTimer::intercept`](erly_genserver_core::TimeoutTimer) before
/// dispatch (recognising this server's own timer fire, dropping a stale one, and
/// cancelling a pending timeout on any other message), and the applied outcome's
/// [`ApplyResult::ContinueTimeout`] arms the next one. **`erly-node-blocking`'s
/// `Node` hosts no timer engine**, so any timeout return (init or callback)
/// panics loud at the arm rather than being silently dropped -- the
/// receive-timeout leg is usable only on a timer-hosting substrate (DREAM's
/// wheel), which drives its own loop over the same core primitives.
///
/// Returns when a `Stop` callback variant fires or the mailbox is killed.
pub fn run_drive_loop<G: GenServer>(
    node: &mut Node,
    pid: Pid,
    mailbox: &mut Mailbox,
    mut state: G::State,
    init_timeout: Timeout,
) {
    let mut timer = TimeoutTimer::new();
    if let Timeout::After { after_ms } = init_timeout {
        timer.arm(node, &pid, after_ms);
    }
    loop {
        // Drive I/O first so peer-connect/disconnect events reach the
        // gen_server before the mailbox slice begins. Without this step,
        // NodeEvent::PeerConnected / PeerDisconnected are never surfaced and
        // SubstrateEvent::NodeUp / NodeDown are unreachable via this driver.
        for event in node.poll(POLL_SLICE) {
            match handle_node_event::<G>(node, state, event) {
                ApplyResult::Continue(next) => state = next,
                ApplyResult::ContinueTimeout {
                    state: next,
                    after_ms,
                } => {
                    // A node-event callback returned a timeout. On `Node` (no
                    // wheel) this arm panics loud, same as the mailbox path.
                    timer.arm(node, &pid, after_ms);
                    state = next;
                }
                ApplyResult::Hibernate(next) => {
                    // This Rust bridge already blocks in mailbox.recv and has
                    // no compactable BEAM process heap. Preserve the callback
                    // instruction for foreign drivers while treating it as the
                    // same blocking wait here.
                    state = next;
                }
                ApplyResult::Stop { reason, state } => {
                    G::terminate(reason, state);
                    return;
                }
                ApplyResult::StopWithReply { .. } => {
                    // NodeUp / NodeDown events never yield StopWithReply
                    // (they route to handle_info, which returns CastReply /
                    // InfoReply -- neither can carry a gen_call reply).
                    // This arm is unreachable in practice; treat it as a
                    // plain stop to stay exhaustive and safe.
                    return;
                }
            }
        }

        match mailbox.recv(POLL_SLICE) {
            Err(MailboxError::Killed { reason }) => {
                // OTP's gen_server passes the parent EXIT signal's actual
                // reason verbatim to `terminate` (gen_server.erl:2377-2379:
                // `{'EXIT',Parent,Reason} -> terminate(..., Reason, ...)`).
                // `MailboxError::Killed` carries the real exit reason
                // (`shutdown`, `killed`, or a crash term); forward it rather
                // than synthesising `normal`.
                G::terminate(reason, state);
                return;
            }
            Ok(None) => continue,
            Ok(Some(event)) => {
                // Arbitrate the event against the pending receive-timeout: a
                // stale timer fire is dropped, this server's live fire becomes
                // the synthesised `timeout` info message, and any other message
                // cancels a pending timeout (OTP decode_msg, gen_server.erl:2373-2388).
                let event = match timer.intercept(node, &pid, SubstrateEvent::from(event)) {
                    TimerVerdict::Stale => continue,
                    TimerVerdict::Deliver(event) => *event,
                };
                let outcome = dispatch_event::<G>(event, state);
                match apply_outcome::<G::State, Node>(node, outcome) {
                    ApplyResult::Continue(next) => state = next,
                    ApplyResult::ContinueTimeout {
                        state: next,
                        after_ms,
                    } => {
                        timer.arm(node, &pid, after_ms);
                        state = next;
                    }
                    ApplyResult::Hibernate(next) => {
                        // See the node-event arm above: the concrete Rust
                        // bridge has no additional compaction step.
                        state = next;
                    }
                    ApplyResult::Stop { reason, state } => {
                        G::terminate(reason, state);
                        return;
                    }
                    // OTP gen_server.erl:2511-2516:
                    //   try terminate(Reason, ...) after reply(From, Reply, ...) end
                    // Terminate runs first; the reply fires in the `after`
                    // clause whether or not terminate raises.
                    ApplyResult::StopWithReply {
                        envelope,
                        reply_term,
                        reason,
                        state,
                    } => {
                        G::terminate(reason, state);
                        let _ = node.reply_gen_call(&envelope, reply_term);
                        return;
                    }
                }
            }
        }
    }
}

/// Feed one [`NodeEvent`] (from [`Node::poll`]) through the gen_server
/// callbacks, routing peer lifecycle onto `SubstrateEvent::NodeUp` /
/// `NodeDown`.
///
/// Maps the blocking node's peer-connect/disconnect events -- which arrive in
/// the `Vec<NodeEvent>` returned by [`Node::poll`], NOT the mailbox -- onto
/// the substrate-neutral peer lifecycle that `dispatch_event` drives:
///
/// - [`NodeEvent::PeerConnected`] -> [`SubstrateEvent::NodeUp`]
/// - [`NodeEvent::PeerDisconnected`] -> [`SubstrateEvent::NodeDown`] with the
///   typed [`erly_node_blocking::NodeDownCause`] lowered to its OTP `nodedown_reason` atom term.
/// - All other [`NodeEvent`] variants are silently ignored (`ApplyResult::Continue`).
///
/// Use this from a BYO drive loop alongside the mailbox drain:
///
/// ```ignore
/// for ev in node.poll(timeout) {
///     match handle_node_event::<MyServer>(&mut node, state, ev) {
///         ApplyResult::Continue(next) => state = next,
///         ApplyResult::Stop { reason, state } => { MyServer::terminate(reason, state); break; }
///     }
/// }
/// while let Ok(Some(ev)) = mailbox.recv(timeout) {
///     // ... dispatch mailbox events ...
/// }
/// ```
///
/// The `node` reference is needed by [`apply_outcome`] to send gen_call / sys
/// replies triggered by the gen_server callback.
pub fn handle_node_event<G: GenServer>(
    node: &mut Node,
    state: G::State,
    event: NodeEvent,
) -> ApplyResult<G::State> {
    let substrate_event = match event {
        NodeEvent::PeerConnected { node: peer, .. } => SubstrateEvent::NodeUp(peer),
        NodeEvent::PeerDisconnected { node: peer, reason } => SubstrateEvent::NodeDown {
            node: peer,
            reason: node_down_reason_term(&reason),
        },
        _ => return ApplyResult::Continue(state),
    };
    let outcome = dispatch_event::<G>(substrate_event, state);
    apply_outcome::<G::State, Node>(node, outcome)
}
