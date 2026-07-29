//! The async host task: owns the erly [`Node`] + a per-scope set of [`PgHost`]
//! registries and runs the event loop that services commands and harvests
//! notifications.
//!
//! # Why one task multiplexes many scopes
//!
//! OTP `pg` supports multiple *completely independent* scopes: a scope "is used
//! to register [the scope `gen_server`] locally, and to name an ETS table" (per
//! OTP's `pg` module), `pg:start_link/0` registers under the default scope `pg`,
//! and `pg:join(Scope, ...)` routes to the `data_publisher` registered under
//! `Scope`. A group joined in scope `s1` is therefore invisible in scope `s2`.
//! Each `erly_pg_host_tokio::PgHost` is a self-contained registry (its own
//! `groups` / `subscriptions` / `remote` maps), so the task keeps one `PgHost`
//! per scope in `scopes` and dispatches each scope-bearing command to the
//! registry it names, creating the registry lazily on first use. The default
//! scope (`default_scope`, the atom passed to
//! [`crate::PgHostHandle::spawn_in_domain`], conventionally `pg`) is pre-created so the
//! existing single-scope consumers (Phoenix.PubSub uses the default `pg` scope)
//! are unchanged.
//!
//! # Why the host needs its own erly `Node`
//!
//! [`PgHost`] is built on `erly_node_tokio::Node`: it monitors member pids via
//! `Node::monitor` (auto-removing a pid from its groups when it exits), it
//! delivers `{Ref, join|leave, Group, Pids}` notifications via `Node::send`,
//! and it sends the cross-node discover / local_data / update protocol over
//! `Node`. The DREAM coordinator (`dreamvm-node`) wraps `dreamvm-distribution`
//! for the *wire* transport, but the host's pg-scope membership bookkeeping
//! needs a `Node` of its own. That `Node` is created Mode-A (`Node::new`: no
//! listener, no EPMD) under the *DREAM node's identity* so the local DREAM
//! pids the BIFs hand in pass `PgHost`'s `ensure_local` check
//! (`pid.node() == node.name()`). All scopes share the one host `Node`; each
//! `PgHost` registers under its own distinct scope name, so they coexist
//! without collision.
//!
//! # The notification sink
//!
//! `PgHost` notifications go to `SendTarget::LocalPid(subscriber)`. A DREAM
//! subscriber pid has no `AsyncMailbox` subscribed inside this Node, so a
//! direct send would silently drop (`Node::send` no-ops on an unknown local
//! pid). The task therefore subscribes ONE dedicated *sink* mailbox and uses
//! the sink pid as the `PgHost` subscriber for every DREAM subscription,
//! recording `Ref -> DREAM-subscriber-pid`. One sink + one subscriber map serve
//! every scope: erly refs are globally unique, so a notification's `Ref` routes
//! to its DREAM subscriber regardless of which scope produced it. Each loop turn
//! the task drains the sink, looks up the DREAM destination by the
//! notification's `Ref`, and emits a [`HostEvent`] over the std-mpsc the
//! scheduler drains. This is the same "tokio task feeds a `std::sync::mpsc`"
//! shape the active-mode socket delivery path uses
//! (`dreamvm_resources::socket_delivery`).
//!
//! # Loop shape
//!
//! ```text
//!   select! {
//!     cmd  = command_rx.recv()       => service the command (route to scope)
//!     ev   = any scope mailbox.recv() => peer protocol msg / member MonitorDown
//!   }
//!   drain the sink mailbox -> forward notifications out as HostEvents
//! ```
//!
//! Mirrors OTP `pg`'s scope `gen_server` loop, which interleaves
//! `handle_call` / `handle_cast` (the command side) with `handle_info`
//! (inbound protocol + monitor downs) in the `pg` module, once per scope, here
//! multiplexed onto the one task.

use std::collections::HashMap;
use std::sync::mpsc::Sender as StdSender;

use erly_node_substrate::SubstrateEvent;
use erly_node_tokio::{
    CapturedMessage, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeError,
    NodeSubstrate,
};
use erly_pg_host_tokio::{PgHost, PgHostError};
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};
use futures_util::future::select_all;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::command::{HostCommand, HostEvent, PgOutbound};
use crate::error::HostRuntimeError;

/// Run the host event loop to completion.
///
/// Owns `node` and the per-scope `scopes` registry map (seeded with
/// `default_scope`), drains `command_rx` (commands from the sync DREAM side),
/// services each scope's mailbox (inbound peer protocol + member monitor
/// downs), and forwards membership notifications out over `event_tx`.
///
/// Returns when the command channel closes (every sender dropped) or a
/// [`HostCommand::Shutdown`] arrives -- the supervising DREAM process owns both
/// triggers, so the host's lifetime is tied to that process.
pub(crate) async fn run(
    node: Node,
    default_scope: Atom,
    initial_pg: PgHost,
    mut command_rx: UnboundedReceiver<HostCommand>,
    event_tx: StdSender<HostEvent>,
    outbound_tx: StdSender<PgOutbound>,
) {
    // One independent registry per scope. Seeded with the default scope so the
    // single-scope consumers find their registry already present; further
    // scopes are created lazily on first command (`scope_mut`).
    let mut scopes: HashMap<Atom, PgHost> = HashMap::new();
    scopes.insert(default_scope.clone(), initial_pg);

    // The dedicated notification sink: one mailbox that stands in as the
    // PgHost subscriber for every DREAM subscription across every scope. Its
    // pid never escapes this task; the per-subscription Ref maps it back to a
    // DREAM pid. One sink serves all scopes because erly refs are globally
    // unique.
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

    // The host pid is fixed for the host's lifetime; cache it once so the
    // per-send hot path does no extra work.
    let self_pid = node_self_pid(&scopes);

    // The default scope name, cached for the outbound fallback. A captured
    // `ToName` send carries its target scope name (`to_name`) directly; a
    // captured `ToPid` send does not, so it falls back to the default scope.
    // See `drain_outbound` for the erly-seam note on multi-scope `ToPid`.
    let default_scope_name = default_scope.as_str().to_owned();

    // Ref -> (DREAM subscriber pid, scope). Populated on MonitorScope /
    // Monitor, pruned on Demonitor or SubscriberDown, and consulted when
    // routing a harvested notification. The scope lets owner-exit cleanup
    // cancel the reference in the registry that created it.
    let mut subscribers: HashMap<ErlRef, (ErlPid, Atom)> = HashMap::new();

    loop {
        tokio::select! {
            cmd = command_rx.recv() => {
                match cmd {
                    Some(HostCommand::Shutdown) | None => break,
                    Some(cmd) => {
                        service_command(
                            &node, &mut scopes, &sink_pid, &mut subscribers, cmd,
                        ).await;
                    }
                }
            }
            serviced = recv_any_mailbox(&node, &mut scopes) => {
                // `recv_any_mailbox` awaits the first ready mailbox across every
                // scope and services the event against that scope's PgHost.
                // `Ok(())`: an event was serviced (or there were no scopes to
                // await). `Err(())`: a scope's mailbox closed (its node core is
                // gone) -- end the loop.
                if serviced.is_err() {
                    break;
                }
            }
        }

        // Harvest any notifications the PgHosts delivered to the shared sink
        // during this turn and forward them to the scheduler keyed by DREAM
        // subscriber.
        drain_sink(&mut sink_mb, &subscribers, &event_tx);

        // Drain any self-initiated outbound pg sends the hosts produced this
        // turn (discover replies, mutual discover-back, broadcast deltas) and
        // forward them to the coordinator for re-emission over the wire.
        drain_outbound(&node, &default_scope_name, &self_pid, &outbound_tx).await;
    }
}

/// Await the first ready mailbox across every scope registry and service the
/// event it yields against that scope's [`PgHost`].
///
/// Returns `Ok(())` when an event was serviced (or there were no scopes to
/// await) and `Err(())` when a scope's mailbox closed (its node core is gone --
/// the caller ends the loop). The `recv` futures borrow each `PgHost` mutably
/// and disjointly via `iter_mut`; once `select_all` resolves we drop them and
/// re-borrow only the winning scope to service its event against `node`.
async fn recv_any_mailbox(node: &Node, scopes: &mut HashMap<Atom, PgHost>) -> Result<(), ()> {
    if scopes.is_empty() {
        // `select_all` panics on an empty iterator; never await an empty set.
        // Park forever so `tokio::select!` keeps polling the command arm. The
        // default scope is always seeded, so this is a defensive guard.
        std::future::pending::<()>().await;
        return Ok(());
    }

    // One `(scope, recv-future)` per registry. `iter_mut` hands out disjoint
    // `&mut PgHost`, so the borrow checker accepts the concurrent futures.
    let recvs: Vec<_> = scopes
        .iter_mut()
        .map(|(scope, pg)| {
            let scope = scope.clone();
            Box::pin(async move {
                let event = pg.mailbox().recv().await;
                (scope, event)
            })
        })
        .collect();

    let ((scope, event), _idx, rest) = select_all(recvs).await;
    // The losing futures still hold `&mut PgHost` borrows from `iter_mut`; drop
    // them before re-borrowing the winning scope from `scopes`.
    drop(rest);

    match event {
        Ok(ev) => {
            // Inbound peer protocol or a member/peer MonitorDown for `scope`.
            // Errors here are protocol decode failures on a single message;
            // log-free drop keeps the host alive (OTP's data_publisher drops
            // unrecognised info too). The `select_all` futures (and their
            // borrows) are dropped now, so re-borrow only the winning scope.
            let pg = scopes.get_mut(&scope).expect("winning scope is present");
            let _ = erly_pg_host_tokio::handle_mailbox_event(pg, node, ev).await;
            Ok(())
        }
        // Mailbox closed: the node core is gone. Nothing more can arrive.
        Err(_) => Err(()),
    }
}

/// Drain the node's captured outbound sends (shared across every scope) and
/// forward each as a [`PgOutbound`] for the coordinator to re-emit as a REG_SEND
/// to the scope name on the peer.
///
/// Every captured send -- whether erly produced a directed `Send` to the peer's
/// scope pid (`ToPid`, the discover reply / mutual discover-back / broadcast
/// delta) or a `RegSend` to the scope name (`ToName`, the discover-on-connect
/// probe) -- targets the peer's pg scope process. OTP's `data_publisher`
/// addresses all of them to `{Scope, Node}`, so DREAM re-emits uniformly as a
/// REG_SEND to the scope name on the captured peer node (OTP's
/// `data_publisher:do_send/2`).
///
/// # Per-scope routing of the captured send
///
/// A captured `ToName` send carries its target scope name directly in `to_name`
/// (the peer's scope process is registered under the scope name), so DREAM
/// re-emits to that exact name -- correct for any scope.
///
/// A captured `ToPid` send does NOT carry the scope: `erly_node_tokio`'s
/// [`CapturedSend`] records only `peer` + `message`, with no originating-scope
/// tag. With a single scope (the default `pg`, the overwhelming common case --
/// Phoenix.PubSub) every `ToPid` belongs to it, so the default scope name is
/// correct. A multi-scope deployment that drives cross-node `ToPid` convergence
/// sends would need `CapturedSend` to carry the originating scope -- an
/// erly-layer change (the seam), out of this crate's scope. Until then the
/// `ToPid` fallback is the default scope name.
async fn drain_outbound(
    node: &Node,
    default_scope_name: &str,
    self_pid: &ErlPid,
    outbound_tx: &StdSender<PgOutbound>,
) {
    for captured in node.drain_captured_outbound().await {
        let (payload, from, scope_name) = match captured.message {
            // A directed pid send: erly has no `from` (DOP_SEND carries none),
            // so use the host's own pid, matching the `Peer` embedded in the
            // term and what OTP's data_publisher sends from. The capture has no
            // scope tag, so fall back to the default scope (see fn doc).
            CapturedMessage::ToPid { payload, .. } => {
                (payload, self_pid.clone(), default_scope_name.to_owned())
            }
            // A registered-name send already carries the host pid as `from` and
            // the target scope name as `to_name`.
            CapturedMessage::ToName {
                payload,
                from,
                to_name,
            } => (payload, from, to_name.as_str().to_owned()),
        };
        // A dropped receiver means the coordinator tore the bridge down (the
        // host is shutting down anyway), so the send failing is benign.
        let _ = outbound_tx.send(PgOutbound {
            peer_node: captured.peer,
            scope_name,
            from,
            term: payload,
        });
    }
}

/// Service one inbound command against the host, routing it to the scope it
/// names (creating that scope's registry on first use), replying where required.
async fn service_command(
    node: &Node,
    scopes: &mut HashMap<Atom, PgHost>,
    sink_pid: &ErlPid,
    subscribers: &mut HashMap<ErlRef, (ErlPid, Atom)>,
    cmd: HostCommand,
) {
    match cmd {
        HostCommand::Join {
            scope,
            group,
            pids,
            reply,
        } => {
            // OTP's pg:join/3 with a list issues a single atomic
            // data_publisher:update over the whole add set after validating
            // locality for every pid (`pg.erl::join/3` lines 236-241,
            // `ensure_local/1` lines 657-668); join_many mirrors that.
            let mut sub = node.substrate().await;
            let pg = scope_mut(scopes, scope, &mut sub);
            let result = pg
                .join_many(&mut sub, group, pids.clone())
                .map_err(|e| map_host_error(e, &sub, &pids));
            let _ = reply.send(result);
        }
        HostCommand::Leave {
            scope,
            group,
            pids,
            reply,
        } => {
            // leave_many validates locality for ALL pids before mutating, and
            // returns NotJoined only when none were members -- OTP's
            // list-path `not_joined` semantics (`pg.erl::leave/3` lines
            // 259-268). Map NotJoined to Ok(false) (the BIF emits the
            // `not_joined` atom); a non-local pid stays a typed error.
            let mut sub = node.substrate().await;
            let pg = scope_mut(scopes, scope, &mut sub);
            let result = match pg.leave_many(&mut sub, &group, &pids) {
                Ok(()) => Ok(true),
                Err(PgHostError::NotJoined { .. }) => Ok(false),
                Err(e) => Err(map_host_error(e, &sub, &pids)),
            };
            let _ = reply.send(result);
        }
        HostCommand::MonitorScope {
            scope,
            subscriber,
            reply,
        } => {
            // Subscribe the sink, not the DREAM pid: notifications land in the
            // sink mailbox and the Ref maps them back to `subscriber`.
            let mut sub = node.substrate().await;
            let pg = scope_mut(scopes, scope.clone(), &mut sub);
            let result = match pg.monitor_scope(&mut sub, sink_pid.clone()) {
                Ok((ref_, snapshot)) => {
                    subscribers.insert(ref_.clone(), (subscriber, scope));
                    Ok((ref_, snapshot))
                }
                Err(e) => Err(map_host_error(e, &sub, &[])),
            };
            let _ = reply.send(result);
        }
        HostCommand::Monitor {
            scope,
            group,
            subscriber,
            reply,
        } => {
            let mut sub = node.substrate().await;
            let pg = scope_mut(scopes, scope.clone(), &mut sub);
            let result = match pg.monitor(&mut sub, group, sink_pid.clone()) {
                Ok((ref_, members)) => {
                    subscribers.insert(ref_.clone(), (subscriber, scope));
                    Ok((ref_, members))
                }
                Err(e) => Err(map_host_error(e, &sub, &[])),
            };
            let _ = reply.send(result);
        }
        HostCommand::Demonitor { scope, ref_, reply } => {
            let mut sub = node.substrate().await;
            let pg = scope_mut(scopes, scope, &mut sub);
            let removed = pg.demonitor(&mut sub, ref_.clone());
            subscribers.remove(&ref_);
            let _ = reply.send(removed);
        }
        HostCommand::SubscriberDown { pid } => {
            let owned: Vec<(ErlRef, Atom)> = subscribers
                .iter()
                .filter(|(_ref, (owner, _scope))| owner == &pid)
                .map(|(ref_, (_owner, scope))| (ref_.clone(), scope.clone()))
                .collect();
            if !owned.is_empty() {
                let mut sub = node.substrate().await;
                for (ref_, scope) in owned {
                    subscribers.remove(&ref_);
                    if let Some(pg) = scopes.get_mut(&scope) {
                        let _ = pg.demonitor(&mut sub, ref_);
                    }
                }
            }
        }
        HostCommand::GetMembers {
            scope,
            group,
            reply,
        } => {
            // A query against an unknown scope is an empty registry: OTP's
            // `ets:lookup_element(Scope, Group, 2, [])` returns `[]` for an
            // absent group (`pg.erl:371`). Create-on-read keeps the scope set
            // monotonic without diverging.
            let mut sub = node.substrate().await;
            let pg = scope_mut(scopes, scope, &mut sub);
            let _ = reply.send(pg.get_members(&group));
        }
        HostCommand::GetLocalMembers {
            scope,
            group,
            reply,
        } => {
            let mut sub = node.substrate().await;
            let pg = scope_mut(scopes, scope, &mut sub);
            let _ = reply.send(pg.get_local_members(&group));
        }
        HostCommand::WhichGroups { scope, reply } => {
            let mut sub = node.substrate().await;
            let pg = scope_mut(scopes, scope, &mut sub);
            let _ = reply.send(pg.which_groups());
        }
        HostCommand::EnablePeerBroadcast { scope } => {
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
            let pg = scope_mut(scopes, scope, &mut sub);
            let _ = pg.enable_peer_broadcast(&mut sub, &[]);
        }
        HostCommand::PeerMessage { scope, term } => {
            // An inbound scope message from DREAM's wire (REG_SEND -> scope name
            // -> host process mailbox -> here). Drive it through the right
            // scope's peer-broadcast state machine exactly as a message
            // delivered to that scope's own mailbox would be. A non-protocol
            // term returns Ok(false); a decode failure on one message is dropped
            // (OTP's data_publisher drops unrecognised info), keeping the host
            // alive.
            let mut sub = node.substrate().await;
            let pg = scope_mut(scopes, scope, &mut sub);
            let _ = pg.handle_peer_message(&mut sub, &term);
        }
        HostCommand::TrackedPeerMessage { scope, term } => {
            let term = term.into_inner();
            let mut sub = node.substrate().await;
            let pg = scope_mut(scopes, scope, &mut sub);
            let _ = pg.handle_peer_message(&mut sub, &term);
        }
        HostCommand::MemberDown { pid } => {
            // A local member process exited. OTP's scope gen_server monitors
            // every member and, on its `{'DOWN', ...}`, removes the pid from
            // every group it was in -- once per occurrence -- notifying
            // subscribers with a `leave` and broadcasting the delta
            // (`pg.erl::handle_info({'DOWN', ...})`). On single-node DREAM the
            // host's own erly node never sees the exit (the member is a
            // scheduler process), so the scheduler drives this command.
            //
            // Per-occurrence removal matters: a pid joined N times to a group
            // is listed N times in `get_members`, and OTP fires N separate
            // `leave` notifications on death (verified against OTP 29.0.1).
            // `PgHost::leave` removes exactly one local occurrence and emits
            // one notification, so we call it once per occurrence, which
            // reproduces that shape exactly.
            let mut sub = node.substrate().await;
            for pg in scopes.values_mut() {
                // Snapshot the groups first: `leave` mutates `groups` (it may
                // prune an emptied group), so we cannot hold a borrow into it
                // while leaving.
                for group in pg.which_groups() {
                    let occurrences = pg
                        .get_local_members(&group)
                        .iter()
                        .filter(|p| **p == pid)
                        .count();
                    for _ in 0..occurrences {
                        // Best-effort: a concurrent leave could race a count to
                        // zero; `leave` then returns NotJoined, which is benign
                        // here (the member is already gone from that group).
                        let _ = pg.leave(&mut sub, &group, &pid);
                    }
                }
            }
        }
        HostCommand::PeerConnected { peer_node } => {
            // Node-level: a peer coming up affects every scope's overlay, so
            // every scope's data_publisher sends its own discover on nodeup
            // (erly-pg-host-core/src/host.rs:693-695). Fan out to all scopes.
            let mut sub = node.substrate().await;
            for pg in scopes.values_mut() {
                let _ = pg.handle_event(&mut sub, SubstrateEvent::NodeUp(peer_node.clone()));
            }
        }
        HostCommand::PeerDisconnected { peer_node } => {
            // Node-level: a peer going down drops its contribution from every
            // scope's overlay. Fan out to all scopes.
            let mut sub = node.substrate().await;
            for pg in scopes.values_mut() {
                let _ = pg.handle_peer_disconnected(&mut sub, &peer_node);
            }
        }
        // Shutdown is handled in the loop (it breaks); reaching here is a
        // construction error, but treat it as a no-op rather than panic.
        HostCommand::Shutdown => {}
    }
}

/// Return a mutable reference to the registry for `scope`, creating it on first
/// use.
///
/// A new scope is a fresh independent `PgHost` on the shared host node, exactly
/// as OTP's `pg:start_link(Scope)` spins up a new `data_publisher` registered
/// under `Scope`. Construction needs the substrate guard
/// (`PgHost::with_substrate` spawns the scope's own mailbox); the caller already
/// holds it for the command being serviced, so it threads it in. A construction
/// failure is unreachable in practice (the substrate `spawn_local` does not
/// fail on a live node); if it ever did, we would have no registry to serve, so
/// we surface it as a panic on the host task rather than silently corrupting the
/// scope map -- a host-task invariant violation, fail-fast per the resilience
/// doc (this is host infrastructure, not user-supplied bytecode).
fn scope_mut<'a>(
    scopes: &'a mut HashMap<Atom, PgHost>,
    scope: Atom,
    sub: &mut erly_node_tokio::NodeSubstrateGuard<'_>,
) -> &'a mut PgHost {
    if !scopes.contains_key(&scope) {
        let pg = PgHost::with_substrate(sub, scope.clone())
            .expect("host node spawn_local does not fail on a live node");
        scopes.insert(scope.clone(), pg);
    }
    scopes.get_mut(&scope).expect("scope just ensured present")
}

/// The host pid: every scope's `PgHost` shares the host node, and the host's
/// `self_pid` is the node-level pid embedded as `Peer` in outbound directed
/// sends. The default scope is always seeded, so its `self_pid` is the host pid.
fn node_self_pid(scopes: &HashMap<Atom, PgHost>) -> ErlPid {
    scopes
        .values()
        .next()
        .expect("default scope is seeded")
        .self_pid()
        .clone()
}

/// Drain the sink mailbox, mapping each `{Ref, action, Group, Pids}`
/// notification to its DREAM subscriber and forwarding it as a [`HostEvent`].
///
/// A notification whose `Ref` is not in `subscribers` (a demonitor raced the
/// notification) is dropped -- the subscription is gone, so there is no DREAM
/// mailbox to deliver to. Non-`Message` events on the sink (the sink is never
/// monitored or linked) are ignored. The sink is shared across scopes; the
/// notification's `Ref` (globally unique) routes it to the right subscriber
/// regardless of which scope produced it.
fn drain_sink(
    sink_mb: &mut erly_node_tokio::AsyncMailbox,
    subscribers: &HashMap<ErlRef, (ErlPid, Atom)>,
    event_tx: &StdSender<HostEvent>,
) {
    while let Ok(Some(event)) = sink_mb.try_recv() {
        let MailboxEvent::Message(term) = event else {
            continue;
        };
        let Some(ref_) = notification_ref(&term) else {
            continue;
        };
        let Some((subscriber, _scope)) = subscribers.get(&ref_) else {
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

/// Map a `PgHostError` from a `join_many` / `leave_many` to the typed
/// [`HostRuntimeError`] the BIF surface consumes.
///
/// `PgHostError::PidNotLocal` does not carry the offending pid, but the task
/// owns the node identity and the pid list, so it identifies the first
/// non-local pid here -- exactly the element OTP's `ensure_local/1`
/// `lists:foreach` reports as `Bad` in `error:{nolocal, Bad}`. That typed pid
/// lets the BIF build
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

/// Extract the leading `Ref` of a `{Ref, join|leave, Group, Pids}`
/// notification tuple, or `None` if `term` is not that shape.
///
/// OTP `pg:notify/5` always builds the notification as a 4-tuple whose
/// first element is the subscription reference; matching on that shape lets the
/// task route by `Ref` without re-decoding the whole tuple.
fn notification_ref(term: &erly_etf::Term) -> Option<ErlRef> {
    match term {
        erly_etf::Term::Tuple(elems) if elems.len() == 4 => match &elems[0] {
            erly_etf::Term::Reference(r) => Some(r.clone()),
            _ => None,
        },
        _ => None,
    }
}
