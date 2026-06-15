//! The async host task: owns the erly [`Node`] + [`PgHost`] and runs the
//! event loop that services commands and harvests notifications.
//!
//! # Why the host needs its own erly `Node`
//!
//! [`PgHost`] is built on `erly_node_tokio::Node`: it monitors member pids via
//! `Node::monitor` (auto-removing a pid from its groups when it exits), it
//! delivers `{Ref, join|leave, Group, Pids}` notifications via `Node::send`,
//! and it sends the cross-node discover / local_data / update protocol over
//! `Node`. The DREAM coordinator (`dreamvm-node`, layer 9) wraps
//! `dreamvm-distribution` for the *wire* transport, but the host's pg-scope
//! membership bookkeeping needs a `Node` of its own. That `Node` is created
//! Mode-A (`Node::new`: no listener, no EPMD) under the *DREAM node's identity*
//! so the local DREAM pids the BIFs hand in pass `PgHost`'s `ensure_local`
//! check (`pid.node() == node.name()`).
//!
//! # The notification sink
//!
//! `PgHost` notifications go to `SendTarget::LocalPid(subscriber)`. A DREAM
//! subscriber pid has no `AsyncMailbox` subscribed inside this Node, so a
//! direct send would silently drop (`Node::send` no-ops on an unknown local
//! pid). The task therefore subscribes ONE dedicated *sink* mailbox and uses
//! the sink pid as the `PgHost` subscriber for every DREAM subscription,
//! recording `Ref -> DREAM-subscriber-pid`. Each loop turn the task drains the
//! sink, looks up the DREAM destination by the notification's `Ref`, and emits
//! a [`HostEvent`] over the std-mpsc the scheduler drains. This is the same
//! "tokio task feeds a `std::sync::mpsc`" shape A7 uses for active-mode socket
//! delivery (`dreamvm_resources::socket_delivery`).
//!
//! # Loop shape
//!
//! ```text
//!   select! {
//!     cmd  = command_rx.recv()  => service the command (mutate / reply)
//!     ev   = pg.mailbox().recv() => peer protocol msg / member MonitorDown
//!   }
//!   drain the sink mailbox -> forward notifications out as HostEvents
//! ```
//!
//! Mirrors OTP `pg`'s scope `gen_server` loop, which interleaves
//! `handle_call` / `handle_cast` (the command side) with `handle_info`
//! (inbound protocol + monitor downs) -- `lib/kernel/src/pg.erl`.

use std::collections::HashMap;
use std::sync::mpsc::Sender as StdSender;

use erly_node_substrate::SubstrateEvent;
use erly_node_tokio::{
    CapturedMessage, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeError,
    NodeSubstrate,
};
use erly_pg_host_tokio::{PgHost, PgHostError};
use erly_symbols::{NodeName, Pid as ErlPid, Ref as ErlRef};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::command::{HostCommand, HostEvent, PgOutbound};
use crate::error::HostRuntimeError;

/// Run the host event loop to completion.
///
/// Owns `node` and `pg`, drains `command_rx` (commands from the sync DREAM
/// side), services `pg`'s own mailbox (inbound peer protocol + member monitor
/// downs), and forwards membership notifications out over `event_tx`.
///
/// Returns when the command channel closes (every sender dropped) or a
/// [`HostCommand::Shutdown`] arrives -- the supervising DREAM process owns both
/// triggers, so the host's lifetime is tied to that process.
pub(crate) async fn run(
    node: Node,
    mut pg: PgHost,
    mut command_rx: UnboundedReceiver<HostCommand>,
    event_tx: StdSender<HostEvent>,
    outbound_tx: StdSender<PgOutbound>,
) {
    // The dedicated notification sink: one mailbox that stands in as the
    // PgHost subscriber for every DREAM subscription. Its pid never escapes
    // this task; the per-subscription Ref maps it back to a DREAM pid.
    let (sink_pid, mut sink_mb) = node
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    // Enable outbound capture on the host's Mode-A node: the host's
    // self-initiated discover / local_data / update sends have no peer
    // transport here (DREAM owns the wire), so erly would drop them. Capture
    // queues them instead; we drain the queue each turn and forward each as a
    // PgOutbound the coordinator re-emits over DREAM's distribution. This is
    // what closes the cross-node convergence loop (ERLY-4 / G1).
    node.enable_outbound_capture().await;

    // The scope name + host pid are fixed for the host's lifetime; cache the
    // strings once so the per-send hot path does no extra atom work.
    let scope_name = pg.scope().as_str().to_owned();
    let self_pid = pg.self_pid().clone();

    // Ref -> DREAM subscriber pid. Populated on MonitorScope / Monitor, pruned
    // on Demonitor, consulted when routing a harvested notification.
    let mut subscribers: HashMap<ErlRef, ErlPid> = HashMap::new();

    loop {
        tokio::select! {
            cmd = command_rx.recv() => {
                match cmd {
                    Some(HostCommand::Shutdown) | None => break,
                    Some(cmd) => {
                        service_command(&node, &mut pg, &sink_pid, &mut subscribers, cmd).await;
                    }
                }
            }
            event = pg.mailbox().recv() => {
                match event {
                    Ok(ev) => {
                        // Inbound peer protocol or a member/peer MonitorDown.
                        // Errors here are protocol decode failures on a single
                        // message; log-free drop keeps the host alive (OTP's
                        // data_publisher drops unrecognised info too).
                        let _ = erly_pg_host_tokio::handle_mailbox_event(&mut pg, &node, ev).await;
                    }
                    // Mailbox closed: the node core is gone. Nothing more can
                    // arrive; end the loop.
                    Err(_) => break,
                }
            }
        }

        // Harvest any notifications PgHost delivered to the sink during this
        // turn and forward them to the scheduler keyed by DREAM subscriber.
        drain_sink(&mut sink_mb, &subscribers, &event_tx);

        // Drain any self-initiated outbound pg sends the host produced this
        // turn (discover replies, mutual discover-back, broadcast deltas) and
        // forward them to the coordinator for re-emission over the wire.
        drain_outbound(&node, &scope_name, &self_pid, &outbound_tx).await;
    }
}

/// Drain the host node's captured outbound sends and forward each as a
/// [`PgOutbound`] for the coordinator to re-emit as a REG_SEND to the scope
/// name on the peer.
///
/// Every captured send -- whether erly produced a directed `Send` to the peer's
/// scope pid (`ToPid`, the discover reply / mutual discover-back / broadcast
/// delta) or a `RegSend` to the scope name (`ToName`, the discover-on-connect
/// probe) -- targets the peer's pg scope process. OTP's `data_publisher`
/// addresses all of them to `{Scope, Node}`, so DREAM re-emits uniformly as a
/// REG_SEND to the scope name on the captured peer node
/// (`data_publisher.erl::do_send/2`).
async fn drain_outbound(
    node: &Node,
    scope_name: &str,
    self_pid: &ErlPid,
    outbound_tx: &StdSender<PgOutbound>,
) {
    for captured in node.drain_captured_outbound().await {
        let (payload, from) = match captured.message {
            // A directed pid send: erly has no `from` (DOP_SEND carries none),
            // so use the host's own pid, matching the `Peer` embedded in the
            // term and what OTP's data_publisher sends from.
            CapturedMessage::ToPid { payload, .. } => (payload, self_pid.clone()),
            // A registered-name send already carries the host pid as `from`.
            CapturedMessage::ToName { payload, from, .. } => (payload, from),
        };
        // A dropped receiver means the coordinator tore the bridge down (the
        // host is shutting down anyway), so the send failing is benign.
        let _ = outbound_tx.send(PgOutbound {
            peer_node: captured.peer.as_str().to_owned(),
            scope_name: scope_name.to_owned(),
            from,
            term: payload,
        });
    }
}

/// Service one inbound command against the host, replying where required.
async fn service_command(
    node: &Node,
    pg: &mut PgHost,
    sink_pid: &ErlPid,
    subscribers: &mut HashMap<ErlRef, ErlPid>,
    cmd: HostCommand,
) {
    match cmd {
        HostCommand::Join { group, pids, reply } => {
            // OTP's pg:join/3 with a list issues a single atomic
            // data_publisher:update over the whole add set after validating
            // locality for every pid (`pg.erl::join/3` lines 236-241,
            // `ensure_local/1` lines 657-668); join_many mirrors that.
            let mut sub = node.substrate().await;
            let result = pg
                .join_many(&mut sub, group, pids.clone())
                .map_err(|e| map_host_error(e, &sub, &pids));
            let _ = reply.send(result);
        }
        HostCommand::Leave { group, pids, reply } => {
            // leave_many validates locality for ALL pids before mutating, and
            // returns NotJoined only when none were members -- OTP's
            // list-path `not_joined` semantics (`pg.erl::leave/3` lines
            // 259-268). Map NotJoined to Ok(false) (the BIF emits the
            // `not_joined` atom); a non-local pid stays a typed error.
            let mut sub = node.substrate().await;
            let result = match pg.leave_many(&mut sub, &group, &pids) {
                Ok(()) => Ok(true),
                Err(PgHostError::NotJoined { .. }) => Ok(false),
                Err(e) => Err(map_host_error(e, &sub, &pids)),
            };
            let _ = reply.send(result);
        }
        HostCommand::MonitorScope { subscriber, reply } => {
            // Subscribe the sink, not the DREAM pid: notifications land in the
            // sink mailbox and the Ref maps them back to `subscriber`.
            let mut sub = node.substrate().await;
            let result = match pg.monitor_scope(&mut sub, sink_pid.clone()) {
                Ok((ref_, snapshot)) => {
                    subscribers.insert(ref_.clone(), subscriber);
                    Ok((ref_, snapshot))
                }
                Err(e) => Err(map_host_error(e, &sub, &[])),
            };
            let _ = reply.send(result);
        }
        HostCommand::Monitor {
            group,
            subscriber,
            reply,
        } => {
            let mut sub = node.substrate().await;
            let result = match pg.monitor(&mut sub, group, sink_pid.clone()) {
                Ok((ref_, members)) => {
                    subscribers.insert(ref_.clone(), subscriber);
                    Ok((ref_, members))
                }
                Err(e) => Err(map_host_error(e, &sub, &[])),
            };
            let _ = reply.send(result);
        }
        HostCommand::Demonitor { ref_, reply } => {
            let mut sub = node.substrate().await;
            let removed = pg.demonitor(&mut sub, ref_.clone());
            subscribers.remove(&ref_);
            let _ = reply.send(removed);
        }
        HostCommand::GetMembers { group, reply } => {
            let _ = reply.send(pg.get_members(&group));
        }
        HostCommand::GetLocalMembers { group, reply } => {
            let _ = reply.send(pg.get_local_members(&group));
        }
        HostCommand::WhichGroups { reply } => {
            let _ = reply.send(pg.which_groups());
        }
        HostCommand::EnablePeerBroadcast => {
            // Register the scope name on the host's own erly node and probe
            // currently-connected peers. On the Mode-A host node the registration
            // is local bookkeeping and the discover probes target the host node's
            // (empty) peer set; the cross-node wire is DREAM's distribution, which
            // delivers inbound discover/local_data/update via `PeerMessage`. This
            // call still flips the host into peer-broadcast mode so subsequent
            // joins/leaves are eligible for `broadcast_update` once a peer is
            // learned via the inbound path. Errors are dropped: a failed register
            // (e.g. a duplicate name) leaves the host local-only, which is the
            // safe degraded mode.
            //
            // Mode-A host node has no distribution peers at enable time; the
            // empty initial_peers slice is correct. Future peers arrive via
            // inbound PeerConnected commands (erly-pg-host-core/src/host.rs:368).
            let mut sub = node.substrate().await;
            let _ = pg.enable_peer_broadcast(&mut sub, &[]);
        }
        HostCommand::PeerMessage { term } => {
            // An inbound scope message from DREAM's wire (REG_SEND -> scope name
            // -> host process mailbox -> here). Drive it through the peer-broadcast
            // state machine exactly as a message delivered to the host's own
            // mailbox would be. A non-protocol term returns Ok(false); a decode
            // failure on one message is dropped (OTP's data_publisher drops
            // unrecognised info), keeping the host alive.
            let mut sub = node.substrate().await;
            let _ = pg.handle_peer_message(&mut sub, &term);
        }
        HostCommand::PeerConnected { peer_node } => {
            // handle_peer_connected was removed from PgHost; the equivalent is
            // handle_event with SubstrateEvent::NodeUp, which sends discover to
            // the newly-connected peer (erly-pg-host-core/src/host.rs:693-695).
            if let Ok(peer) = NodeName::parse(&peer_node) {
                let mut sub = node.substrate().await;
                let _ = pg.handle_event(&mut sub, SubstrateEvent::NodeUp(peer));
            }
        }
        HostCommand::PeerDisconnected { peer_node } => {
            if let Ok(peer) = NodeName::parse(&peer_node) {
                let mut sub = node.substrate().await;
                let _ = pg.handle_peer_disconnected(&mut sub, &peer);
            }
        }
        // Shutdown is handled in the loop (it breaks); reaching here is a
        // construction error, but treat it as a no-op rather than panic.
        HostCommand::Shutdown => {}
    }
}

/// Drain the sink mailbox, mapping each `{Ref, action, Group, Pids}`
/// notification to its DREAM subscriber and forwarding it as a [`HostEvent`].
///
/// A notification whose `Ref` is not in `subscribers` (a demonitor raced the
/// notification) is dropped -- the subscription is gone, so there is no DREAM
/// mailbox to deliver to. Non-`Message` events on the sink (the sink is never
/// monitored or linked) are ignored.
fn drain_sink(
    sink_mb: &mut erly_node_tokio::AsyncMailbox,
    subscribers: &HashMap<ErlRef, ErlPid>,
    event_tx: &StdSender<HostEvent>,
) {
    while let Ok(Some(event)) = sink_mb.try_recv() {
        let MailboxEvent::Message(term) = event else {
            continue;
        };
        let Some(ref_) = notification_ref(&term) else {
            continue;
        };
        let Some(subscriber) = subscribers.get(&ref_) else {
            continue;
        };
        // The receiver is dropped only if the scheduler tore the bridge down;
        // a send failure then means the host is shutting down anyway.
        let _ = event_tx.send(HostEvent {
            subscriber: subscriber.clone(),
            notification: term,
        });
    }
}

/// Extract the leading `Ref` of a `{Ref, join|leave, Group, Pids}`
/// notification tuple, or `None` if `term` is not that shape.
///
/// OTP `pg.erl::notify/5` always builds the notification as a 4-tuple whose
/// first element is the subscription reference; matching on that shape lets the
/// task route by `Ref` without re-decoding the whole tuple.
/// Map a `PgHostError` from a `join_many` / `leave_many` to the typed
/// [`HostRuntimeError`] the BIF surface consumes.
///
/// `PgHostError::PidNotLocal` does not carry the offending pid, but the task
/// owns the node identity and the pid list, so it identifies the first
/// non-local pid here -- exactly the element OTP's `ensure_local/1`
/// `lists:foreach` reports as `Bad` in `error:{nolocal, Bad}`
/// (`pg.erl::ensure_local/1` lines 657-668). That typed pid lets the BIF build
/// the `{nolocal, Pid}` reason without string-matching a flattened message.
fn map_host_error(
    err: PgHostError<NodeError>,
    sub: &erly_node_tokio::NodeSubstrateGuard<'_>,
    pids: &[ErlPid],
) -> HostRuntimeError {
    match err {
        PgHostError::PidNotLocal => {
            // Identify the first non-local pid so the BIF can build the typed
            // `{nolocal, Pid}` reason (pg.erl::ensure_local/1 lines 657-668).
            // Use the substrate's `is_local_pid` to match what PgHost checked
            // (erly-pg-host-core/src/host.rs:783-786).
            let bad = pids
                .iter()
                .find(|p| !sub.is_local_pid(p))
                .cloned()
                .or_else(|| pids.first().cloned());
            match bad {
                Some(pid) => HostRuntimeError::PidNotLocal { pid },
                None => HostRuntimeError::Host {
                    reason: PgHostError::<NodeError>::PidNotLocal.to_string(),
                },
            }
        }
        other => HostRuntimeError::Host {
            reason: other.to_string(),
        },
    }
}

fn notification_ref(term: &erly_etf::Term) -> Option<ErlRef> {
    match term {
        erly_etf::Term::Tuple(elems) if elems.len() == 4 => match &elems[0] {
            erly_etf::Term::Reference(r) => Some(r.clone()),
            _ => None,
        },
        _ => None,
    }
}
