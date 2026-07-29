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

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use erly_erldist::{AsyncAdapter, DistEvent, DistMessage};
use erly_etf::Term;
use erly_node_substrate::{classify_system_message, try_decode_system_message};
use erly_symbols::{Atom, NodeName, Pid as ErlPid};
use tokio::sync::{Mutex, mpsc};
use tokio::time::{self, MissedTickBehavior};

use crate::core::NodeCore;
use crate::events::{NodeDownCause, NodeEvent};
use crate::gen_call::GenCallEnvelope;
use crate::mailbox::MailboxEvent;

/// Error type for peer connections.
#[derive(Debug)]
pub struct PeerConnError {
    message: &'static str,
}

impl PeerConnError {
    pub(crate) fn closed() -> Self {
        Self {
            message: "peer drive task closed",
        }
    }
}

impl std::fmt::Display for PeerConnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "peer connection error: {}", self.message)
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
    live: Arc<AtomicBool>,
    mut adapter: A,
    mut cmd_rx: mpsc::UnboundedReceiver<DistMessage>,
    core: Weak<Mutex<NodeCore>>,
) where
    A: AsyncAdapter + Send + 'static,
{
    let sweep_interval = match core.upgrade() {
        Some(core) => core.lock().await.spawn_defer_sweep_interval(),
        None => return,
    };
    let mut spawn_defer_sweep = sweep_interval.and_then(|interval| {
        let start = time::Instant::now().checked_add(interval)?;
        let mut timer = time::interval_at(start, interval);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        Some(timer)
    });

    loop {
        tokio::select! {
            // Drain outbound messages from NodeCore.
            cmd = cmd_rx.recv() => {
                match cmd {
                    None => {
                        // Sender dropped: node is shutting down. Close cleanly.
                        deregister_peer(
                            &core,
                            &peer_name,
                            peer_token,
                            NodeDownCause::Closed,
                        )
                        .await;
                        return;
                    }
                    Some(msg) => {
                        if !live.load(Ordering::Acquire) {
                            return;
                        }
                        if let Err(e) = adapter.send(msg).await {
                            let reason = NodeDownCause::Error(Arc::new(e));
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
                        let reason = NodeDownCause::Error(Arc::new(e));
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

            _ = async {
                match spawn_defer_sweep.as_mut() {
                    Some(timer) => {
                        timer.tick().await;
                    }
                    None => std::future::pending().await,
                }
            } => {
                let Some(core) = core.upgrade() else {
                    return;
                };
                let mut core = core.lock().await;
                if !core.is_peer_current(&peer_name, peer_token) {
                    return;
                }
                core.sweep_stale_spawn_requests_if_due();
            }
        }
    }
}

async fn deregister_peer(
    core: &Weak<Mutex<NodeCore>>,
    peer_name: &NodeName,
    peer_token: u64,
    reason: NodeDownCause,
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

fn extract_close_reason(events: &[DistEvent]) -> NodeDownCause {
    for e in events {
        if let DistEvent::Closed { reason } = e {
            return NodeDownCause::from(reason.clone());
        }
    }
    NodeDownCause::Closed
}

/// Route a batch of inbound dist events into `NodeCore`.
///
/// `Message` events are dispatched to `route_message`, which delivers
/// `Send` / `RegSend` / `AliasSend` / `AltactSigSend` payloads to local
/// mailboxes and actively handles links, monitors, exits, and spawn
/// requests. The remaining `DistEvent` variants are protocol bookkeeping:
/// `Tick` is a keepalive, `Closed` is handled by the caller's stop path,
/// and `BadFrame` / `FragmentFrame` are skipped non-fatally (see below).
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
            // Fragment frames: the node negotiates DFLAG_FRAGMENTS
            // (DFlags::default sets it), so DistConnection reassembles
            // fragmented payloads transparently and surfaces the rebuilt
            // Message. A bare FragmentFrame only reaches here on the
            // never-negotiated fallback path; skipped non-fatally.
            DistEvent::FragmentFrame { .. } => {}
        }
    }
}

/// Deliver a message term to a local pid, intercepting well-known shapes.
///
/// Messages for pids without a subscribed mailbox are dropped before their
/// shape is decoded. For live pids:
///
/// - `{system, {FromPid, Tag}, Request}` is delivered as `SysCall`.
/// - `{'$gen_call', {FromPid, Tag}, Request}` is delivered as `GenCall`.
/// - Everything else is delivered as `Message`.
///
/// Mirrors the logic of `NodeCore::dispatch_send_message` in
/// `erly-node-blocking`.
fn route_pid_message(core: &mut NodeCore, to: ErlPid, message: Term) {
    // Match `deliver_local`'s dead-target semantics before decoding structured
    // envelopes, whose conversion clones their request payload.
    if !core.mailbox_manager.contains(&to) {
        return;
    }

    // {system, ...}: enrich for live pids.
    if let Some(env) = try_decode_system_message(&message) {
        let sys_msg = classify_system_message(env.request);
        core.deliver_local(
            &to,
            MailboxEvent::SysCall {
                from_pid: env.from_pid,
                tag: env.tag,
                message: sys_msg,
            },
        );
        return;
    }
    // {'$gen_call', ...}: enrich for live pids.
    if let Some(envelope) = GenCallEnvelope::try_from_term(&message) {
        core.deliver_local(&to, MailboxEvent::GenCall { envelope });
        return;
    }
    core.deliver_local(&to, MailboxEvent::Message(message));
}

fn route_message(peer_name: &NodeName, msg: DistMessage, core: &mut NodeCore) {
    use erly_erldist::{AltactTarget, DistMessage};
    match msg {
        DistMessage::Send { to, message, .. } => {
            route_pid_message(core, to, message);
        }
        // Op 22 / 23: SEND_SENDER / SEND_SENDER_TT (OTP 25+, DFLAG_SEND_SENDER).
        // Same routing as Send; the `from` field carries the sender pid (not
        // used for routing on the receiving side -- we route by `to`).
        DistMessage::SendSender { to, message, .. } => {
            route_pid_message(core, to, message);
        }
        DistMessage::RegSend {
            to_name, message, ..
        } => {
            if let Some(pid) = core.named_processes.whereis(&to_name) {
                route_pid_message(core, pid, message);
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
            // Pid target, message: same decode hook as Send (gen_call / sys).
            (false, AltactTarget::Pid(pid)) => {
                route_pid_message(core, pid, payload);
            }
            // Registered-name target, message: whereis then same decode hook
            // as RegSend. OTP resolves via erts_whereis_name_to_id
            // (dist.c:2654-2666).
            (false, AltactTarget::Name(name)) => {
                if let Some(pid) = core.named_processes.whereis(&name) {
                    route_pid_message(core, pid, payload);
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
        // Op 3: EXIT (link-broken path, non-ExitPayload peers).
        // Uniform OTP exit-signal rule (erl_proc_sig_queue.c:4738-4769).
        DistMessage::Exit {
            from, to, reason, ..
        } => {
            core.deliver_inbound_exit(&to, from, reason);
        }
        // Op 8: EXIT2 (explicit exit signal, non-ExitPayload peers).
        DistMessage::Exit2 {
            from, to, reason, ..
        } => {
            core.deliver_inbound_exit(&to, from, reason);
        }
        // Op 24: PAYLOAD_EXIT (link-broken path, DFLAG_EXIT_PAYLOAD peers).
        // DFlags::default() sets DFLAG_EXIT_PAYLOAD, so an OTP peer with
        // default flags ALWAYS uses this op.
        DistMessage::PayloadExit {
            from, to, reason, ..
        } => {
            core.deliver_inbound_exit(&to, from, reason);
        }
        // Op 26: PAYLOAD_EXIT2 (explicit exit, DFLAG_EXIT_PAYLOAD peers).
        DistMessage::PayloadExit2 {
            from, to, reason, ..
        } => {
            core.deliver_inbound_exit(&to, from, reason);
        }
        // Op 21: MONITOR_P_EXIT (non-ExitPayload peers).
        // A process we were monitoring has exited; fire MonitorDown to the
        // local watcher. Mirrors blocking node.rs:2043-2062.
        DistMessage::MonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => {
            core.deliver_inbound_monitor_down(from, &to, ref_, reason, peer_name);
        }
        // Op 28: PAYLOAD_MONITOR_P_EXIT (DFLAG_EXIT_PAYLOAD peers).
        // Same logic as MonitorPExit; only the wire encoding differs.
        // Mirrors blocking node.rs:2063-2079. DFLAG_EXIT_PAYLOAD is on by
        // default, so every default-configured OTP peer uses this op for
        // monitor exits -- including gen_server:call's internal monitor.
        DistMessage::PayloadMonitorPExit {
            from,
            to,
            ref_,
            reason,
        } => {
            core.deliver_inbound_monitor_down(from, &to, ref_, reason, peer_name);
        }
        // Op 1: LINK -- inbound record. The peer established a link from a
        // remote pid to one of our local pids.
        // If `to` is dead, reply EXIT(noproc) and record nothing.
        // Mirrors blocking node.rs DistMessage::Link arm.
        DistMessage::Link { from, to } => {
            core.record_inbound_link(from, to, peer_name);
        }
        // Op 35: UNLINK_ID -- remove the link and send the ack.
        // Mirrors blocking node.rs:1971-1982.
        DistMessage::UnlinkId { id, from, to } => {
            if let Some(tx) = core.remove_inbound_link_for_unlink_id(&from, &to, peer_name) {
                let ack = DistMessage::UnlinkIdAck {
                    id,
                    from: to,
                    to: from,
                };
                let _ = tx.send(ack);
            }
        }
        // Op 36: UNLINK_ID_ACK -- ack received; link already removed on our side
        // when we sent UnlinkId. Nothing more to do.
        // Mirrors blocking node.rs:1983-1987.
        DistMessage::UnlinkIdAck { .. } => {}
        // Op 31 / 32: SPAWN_REPLY / SPAWN_REPLY_TT -- inbound reply to a
        // SPAWN_REQUEST we sent.
        // erly-node-tokio is a spawn *receiver* only on this path (inbound
        // SpawnRequest handled by dispatch_spawn_request above). A SpawnReply
        // arriving here is unsolicited; no pending table to match against.
        // Mirrors blocking node.rs:2099-2107.
        DistMessage::SpawnReply { .. } => {}
        // Op 7: GROUP_LEADER. Surface it to the caller so group-leader
        // ownership can be tracked outside the node core, matching the
        // blocking sibling's event model.
        DistMessage::GroupLeader { from, to } => {
            core.pending_events
                .push_back(NodeEvent::IncomingGroupLeader { from, to });
        }
        // Op 19: MONITOR_P -- a peer is monitoring one of our local pids or
        // names. Record in the monitor registry so that when the local pid exits
        // the peer receives a MONITOR_P_EXIT / PAYLOAD_MONITOR_P_EXIT (fired by
        // fire_monitor_down_for_pid). Mirrors blocking node.rs:1988-2012.
        DistMessage::MonitorP { from, to, ref_ } => {
            use erly_erldist::MonitorTarget;
            match to {
                MonitorTarget::Name(name) => {
                    // OTP resolves the name to a local pid at monitor creation
                    // (dist.c:2369, erts_whereis_name_to_id) and records the
                    // monitor on that pid, so a DOWN fires when the resolved
                    // pid dies. The name is kept for the DOWN object {Name, Node}.
                    if let Some(resolved) = core.named_processes.whereis(&name) {
                        core.record_name_targeted_monitor(ref_, from, name, resolved);
                    } else {
                        core.send_remote_monitor_down(
                            peer_name,
                            MonitorTarget::Name(name),
                            from,
                            ref_,
                            Term::Atom(Atom::known("noproc")),
                        );
                    }
                    // Unresolvable name: OTP replies noproc immediately and
                    // records nothing (dist.c:2405-2408). Recording a
                    // `MonitorTarget::Name` entry with no resolved pid (as we
                    // did historically) was unreachable for firing and just
                    // leaked memory per noproc-monitor request.
                }
                pid_target => {
                    core.record_inbound_monitor(ref_, from, pid_target);
                }
            }
        }
        // Op 20: DEMONITOR_P -- remove the inbound monitor registry entry so
        // the peer's DOWN is suppressed if our local pid exits later.
        // Mirrors blocking node.rs:2014-2016.
        DistMessage::DemonitorP { ref_, .. } => {
            core.remove_inbound_monitor(&ref_);
        }
        // DistMessage is #[non_exhaustive]: future OTP opcodes decoded by
        // erly-erldist will surface here. Until explicit arms are added they
        // are silently dropped, matching the historic behaviour.
        _ => {}
    }
}

#[cfg(test)]
mod decode_hook_tests {
    use erly_etf::Term;
    use erly_symbols::{Atom, Pid, Ref};

    use crate::core::NodeCore;
    use crate::mailbox::{MailboxEvent, MailboxOptions, MailboxOverflowPolicy};

    use super::route_pid_message;

    fn term_atom(s: &str) -> Term {
        Term::Atom(Atom::known(s))
    }

    fn pid(id: u32) -> Pid {
        Pid::new(Atom::known("test@host"), id, 0, 1)
    }

    fn make_ref(id: u32) -> Ref {
        Ref::new(Atom::known("test@host"), id, &[id, 0, 0]).expect("valid ref")
    }

    fn open_mailbox(core: &mut NodeCore, p: Pid) -> crate::mailbox::AsyncMailbox {
        core.mailbox_manager.subscribe(
            p,
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        )
    }

    fn gen_call_term(from: Pid, tag: Ref, request: Term) -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("$gen_call")),
            Term::Tuple(vec![Term::Pid(from), Term::Reference(tag)]),
            request,
        ])
    }

    fn sys_term(from: Pid, tag: Ref, request: Term) -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("system")),
            Term::Tuple(vec![Term::Pid(from), Term::Reference(tag)]),
            request,
        ])
    }

    fn make_core() -> NodeCore {
        let node_name = erly_symbols::NodeName::parse("test@127.0.0.1").expect("valid");
        NodeCore::new(
            node_name,
            1,
            MailboxOverflowPolicy::Unbounded,
            None,
            std::sync::Arc::new(tokio::sync::Notify::new()),
        )
    }

    #[test]
    fn gen_call_delivered_as_gen_call_for_subscribed_pid() {
        let mut core = make_core();
        let to = core.local_pid();
        let mut mailbox = open_mailbox(&mut core, to.clone());

        let from = pid(99);
        let tag = make_ref(1);
        let msg = gen_call_term(from.clone(), tag.clone(), term_atom("ping"));

        route_pid_message(&mut core, to, msg);

        let event = mailbox
            .try_recv()
            .expect("try_recv")
            .expect("event present");
        match event {
            MailboxEvent::GenCall { envelope } => {
                assert_eq!(envelope.from_pid, from);
                assert_eq!(envelope.request, term_atom("ping"));
            }
            other => panic!("expected GenCall, got {other:?}"),
        }
    }

    #[test]
    fn gen_call_delivered_as_message_for_unsubscribed_pid() {
        let mut core = make_core();
        let to = core.local_pid();
        // No mailbox subscription.

        let from = pid(99);
        let tag = make_ref(2);
        let msg = gen_call_term(from, tag, term_atom("ping"));

        // Should not panic; message is simply not delivered.
        route_pid_message(&mut core, to, msg);
    }

    #[test]
    fn sys_call_delivered_as_sys_call_for_subscribed_pid() {
        use erly_node_substrate::SystemMessage;

        let mut core = make_core();
        let to = core.local_pid();
        let mut mailbox = open_mailbox(&mut core, to.clone());

        let from = pid(100);
        let tag = make_ref(3);
        let msg = sys_term(from.clone(), tag.clone(), term_atom("get_state"));

        route_pid_message(&mut core, to, msg);

        let event = mailbox
            .try_recv()
            .expect("try_recv")
            .expect("event present");
        match event {
            MailboxEvent::SysCall {
                from_pid,
                tag: _,
                message,
            } => {
                assert_eq!(from_pid, from);
                assert!(matches!(message, SystemMessage::GetState));
            }
            other => panic!("expected SysCall, got {other:?}"),
        }
    }

    #[test]
    fn plain_message_delivered_as_message() {
        let mut core = make_core();
        let to = core.local_pid();
        let mut mailbox = open_mailbox(&mut core, to.clone());

        route_pid_message(&mut core, to, term_atom("hello"));

        let event = mailbox
            .try_recv()
            .expect("try_recv")
            .expect("event present");
        assert!(
            matches!(event, MailboxEvent::Message(ref t) if *t == term_atom("hello")),
            "expected Message(hello), got {event:?}"
        );
    }
}
