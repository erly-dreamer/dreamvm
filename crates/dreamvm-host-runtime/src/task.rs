//! The async host task: owns a per-scope set of [`PgHost`] registries, each
//! bound to its own resident DREAM process, and runs the event loop that
//! services commands and inbound mail.
//!
//! # Why one task multiplexes many scopes
//!
//! OTP `pg` supports multiple *completely independent* scopes: a scope "is used
//! to register [the scope `gen_server`] locally, and to name an ETS table" (per
//! OTP's `pg` module), `pg:start_link/0` registers under the default scope `pg`,
//! and `pg:join(Scope, ...)` routes to the `data_publisher` registered under
//! `Scope`. A group joined in scope `s1` is therefore invisible in scope `s2`.
//! Each [`PgHost`] is a self-contained registry (its own `groups` /
//! `subscriptions` / `remote` maps), so the task keeps one scope per entry in
//! `scopes` and dispatches each scope-bearing command to the registry it names,
//! creating the registry lazily on first use. The default scope
//! (`default_scope`, the atom passed to [`crate::PgHostHandle::spawn_in_domain`],
//! conventionally `pg`) is created up front so the existing single-scope
//! consumers (Phoenix.PubSub uses the default `pg` scope) are unchanged.
//!
//! # Why every scope owns a real resident pid
//!
//! [`PgHost`] is not a reply-only host. It monitors every member it is asked to
//! `join`, it is registered under its scope name, and peers address it at its
//! own `self_pid` -- that pid rides in the `Peer` field of the outbound
//! `discover` / `local_data` / `update` terms, so a peer's reply comes straight
//! back to it. Each of those jobs needs a pid in the scheduler's resident
//! graph:
//!
//! - `apply_host_monitor` bails on `!is_alive(from)`, so a monitor taken from a
//!   non-resident identity is dropped and the `MonitorDown` that reaps a dead
//!   member never fires;
//! - resident name registration answers `ProcessNotAlive` for a non-resident
//!   pid, and the drain discards the error, so the scope name never binds;
//! - `apply_host_send` resolves `from` through `local_pid_key`, so an outbound
//!   protocol send from a non-resident identity is dropped;
//! - and a peer replying to that pid addresses a process with no mailbox.
//!
//! A scheduler-wired [`DreamSubstrateTx::spawn_local`] returns a private joined
//! PID reservation in its mailbox marker, but does not itself install a
//! resident body. `PgHost::with_substrate` has no path to transfer that
//! reservation back to the scheduler, so it is still the wrong constructor
//! here. Each scope instead spawns a real [`PgScopeProcess`] through the
//! scheduler's [`SpawnChildRequest`] round-trip (which is what makes scope
//! creation `async`) and builds its registry with `PgHost::with_pid` around that
//! pid, exactly as `global_host.rs` does for `global_name_server`.
//!
//! # Why every scope owns its own substrate
//!
//! [`DreamSubstrateTx`]'s recorded self-pid is first-wins, and it supplies the
//! `from` on every outbound [`HostOp::Send`]. One substrate shared across scopes
//! would therefore stamp every scope's protocol traffic with the *first* scope's
//! pid; a peer records that sender as the scope's peer pid and replies straight
//! to it, collapsing two scopes into one peer identity on the far side. So each
//! scope gets its own [`DreamSubstrateTx::with_self_pid`] bound to its own
//! resident pid. Nothing in a single-scope test can catch this, which is why it
//! is stated here rather than left to the tests.
//!
//! # The notification sink
//!
//! `PgHost` delivers notifications to `SendTarget::LocalPid(subscriber)`. The
//! task subscribes each scope's *own resident pid* as the `PgHost` subscriber
//! and records `Ref -> (DREAM subscriber pid, scope)`, so a notification is
//! delivered by the scheduler into the scope process's mailbox, arrives back
//! here as ordinary inbound mail, and is routed to its DREAM subscriber as a
//! [`HostEvent`]. Erly refs are globally unique, so one map serves every scope.
//!
//! Routing notifications through the scope process rather than sending them
//! directly to the DREAM subscriber is deliberate for now: it keeps the
//! [`crate::PgHostEvents`] read-out bridge -- and the scheduler-side delivery
//! that consumes it -- unchanged across the substrate move. Sending straight to
//! the subscriber (and retiring the map) is a later step.
//!
//! # Loop shape
//!
//! ```text
//!   select! {
//!     cmd = command_rx.recv()   => service the command (route to scope)
//!     msg = inbound_rx.recv()   => a scope process's mail: notification,
//!                                  member DOWN, or peer protocol term
//!   }
//! ```
//!
//! Mirrors OTP `pg`'s scope `gen_server` loop, which interleaves
//! `handle_call` / `handle_cast` (the command side) with `handle_info`
//! (inbound protocol + monitor downs) in the `pg` module, once per scope, here
//! multiplexed onto the one task.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::Sender as StdSender;

use dreamvm_etf::owned_to_etf;
use dreamvm_node_substrate::{DreamSubstrateTx, HostMailbox, HostOpSender};
use dreamvm_process::{PendingMessage, PendingMessageTracker, SpawnOpts};
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{ChildConfig, ChildPlan, SpawnChildRequest};

use dreamvm_term::OwnedTerm;
use dreamvm_term::Pid as DreamPid;

use erly_etf::Term as EtfTerm;
use erly_node_substrate::{GenCallEnvelope, NodeSubstrate, SubstrateEvent, try_from_down_object};
use erly_pg_host_core::{PgHost, PgHostError};
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::command::{HostCommand, HostEvent};
use crate::error::HostRuntimeError;
use crate::handle::PgSchedulerWiring;

/// The erly host error the pg registries return once bound to DREAM's substrate.
type PgError = PgHostError<dreamvm_node_substrate::SubstrateError>;

/// One scope: its erly registry, the substrate that carries the registry's
/// effects, and the resident DREAM process both are bound to.
struct ScopeState {
    /// The erly registry for this scope.
    pg: PgHost<HostMailbox>,
    /// This scope's own substrate, bound to `pid` as its send/reply origin.
    tx: DreamSubstrateTx,
    /// The scope's resident process, retired when the host task ends.
    pid: DreamPid,
}

impl Drop for ScopeState {
    /// The scope process belongs to the host task, which is the only thing
    /// that ever reads its mail. Left alive after a shutdown or a task panic
    /// it would keep the scope name and member monitors while dropping every
    /// message, and block the next host from binding the name.
    fn drop(&mut self) {
        let _ = self
            .tx
            .exit(self.pid.to_erly(), EtfTerm::Atom(Atom::known("shutdown")));
    }
}

/// A mailbox term delivered to one scope's resident process.
pub(crate) struct ScopeInbound {
    /// The scope whose process received it.
    scope: Atom,

    /// The canonical owned term, still accounted against the receiving process.
    message: PendingMessage<OwnedTerm>,
}

/// The inbound bridge between every scope's resident process and the host task.
///
/// One channel serves all scopes; each [`PgScopeProcess`] tags its own scope
/// onto every term it forwards. The task holds the sender too (it hands clones
/// to scopes created later), so the receiver never observes a closed channel.
pub(crate) struct PgInbound {
    tx: UnboundedSender<ScopeInbound>,
    rx: UnboundedReceiver<ScopeInbound>,
}

impl PgInbound {
    /// Build an empty inbound bridge.
    pub(crate) fn new() -> Self {
        let (tx, rx) = unbounded_channel();
        Self { tx, rx }
    }
}

/// The resident DREAM process backing one pg scope.
///
/// Its resident pid is the identity the scope name resolves to, the
/// identity `PgHost` monitors members from, and the `Peer` a remote scope
/// replies to. Its only job is to forward mail to the host task: inbound peer
/// protocol terms (a `REG_SEND` to `{Scope, Node}`), `{'DOWN', ...}` signals
/// from the member monitors the registry took, and the registry's own
/// notifications, which are addressed here and routed on by `Ref`.
pub(crate) struct PgScopeProcess {
    scope: Atom,
    inbound_tx: UnboundedSender<ScopeInbound>,
    pending: PendingMessageTracker,
    runtime_receiver: Option<dreamvm_sched::ResidentRuntimeReceiver>,
    runtime: Option<Arc<dreamvm_sched::ResidentRuntime>>,
}

impl PgScopeProcess {
    fn new(
        scope: Atom,
        inbound_tx: UnboundedSender<ScopeInbound>,
        runtime_receiver: dreamvm_sched::ResidentRuntimeReceiver,
    ) -> Self {
        Self {
            scope,
            inbound_tx,
            pending: PendingMessageTracker::new(),
            runtime_receiver: Some(runtime_receiver),
            runtime: None,
        }
    }
}

impl RustProcess for PgScopeProcess {
    fn pending_message_tracker(&self) -> Option<PendingMessageTracker> {
        Some(self.pending.clone())
    }

    /// Forward one selected mailbox owner without reconstructing a process
    /// term or retaining a resident heap borrow across the host-task channel.
    fn handle_message_owned(&mut self, msg: OwnedTerm) -> Vec<OwnedTerm> {
        if self.runtime.is_none() {
            self.runtime = self
                .runtime_receiver
                .as_mut()
                .and_then(dreamvm_sched::ResidentRuntimeReceiver::take_if_active);
            if self.runtime.is_some() {
                self.runtime_receiver.take();
            }
        }
        let _ = self.inbound_tx.send(ScopeInbound {
            scope: self.scope.clone(),
            message: self.pending.track(msg),
        });
        Vec::new()
    }
}

/// Run the host event loop to completion.
///
/// Creates the `default_scope` registry up front, drains `command_rx` (commands
/// from the sync DREAM side), services every scope process's mail, and forwards
/// membership notifications out over `event_tx`.
///
/// Returns when the command channel closes (every sender dropped) or a
/// [`HostCommand::Shutdown`] arrives -- the supervising DREAM process owns both
/// triggers, so the host's lifetime is tied to that process. Every scope
/// process the task created exits with it, whichever way the task ends.
pub(crate) async fn run(
    default_scope: Atom,
    wiring: PgSchedulerWiring,
    mut command_rx: UnboundedReceiver<HostCommand>,
    inbound: PgInbound,
    event_tx: StdSender<HostEvent>,
) {
    let PgInbound {
        tx: inbound_tx,
        rx: mut inbound_rx,
    } = inbound;

    // One independent registry per scope, each on its own resident process.
    // Seeded with the default scope so single-scope consumers find their
    // registry already present; further scopes are created lazily (`scope_mut`).
    let mut scopes: HashMap<Atom, ScopeState> = HashMap::new();
    // A failure here means the scheduler is already gone. The loop below still
    // runs so admitted commands resolve (each answers HostGone) instead of
    // hanging on a reply that will never come.
    let _ = scope_mut(&mut scopes, &default_scope, &wiring, &inbound_tx).await;

    // Ref -> (DREAM subscriber pid, scope). Populated on MonitorScope /
    // Monitor, pruned on Demonitor or SubscriberDown, and consulted when
    // routing a notification back out. The scope lets owner-exit cleanup cancel
    // the reference in the registry that created it.
    let mut subscribers: HashMap<ErlRef, (ErlPid, Atom)> = HashMap::new();

    loop {
        tokio::select! {
            cmd = command_rx.recv() => {
                match cmd {
                    Some(HostCommand::Shutdown) | None => break,
                    Some(cmd) => {
                        service_command(
                            &mut scopes, &wiring, &inbound_tx, &mut subscribers, cmd,
                        ).await;
                    }
                }
            }
            msg = inbound_rx.recv() => {
                // This task holds a sender clone, so `None` is unreachable; treat
                // it as an end-of-life signal rather than spinning on a closed
                // channel.
                let Some(msg) = msg else { break };
                service_inbound(
                    &mut scopes,
                    &mut subscribers,
                    &wiring.host_op_tx,
                    &event_tx,
                    msg,
                );
            }
        }
    }
}

/// Route one scope process's mailbox term.
///
/// These shapes arrive here, in the order they are tried:
///
/// 1. `{'DOWN', Ref, process, Object, Reason}` -- a member (or subscriber)
///    monitor firing. [`PgHost::handle_event`] removes the dead pid from every
///    group it was in and notifies subscribers, which is OTP `pg`'s
///    `handle_info({'DOWN', ...})`.
/// 2. `{Ref, join|leave, Group, Pids}` whose `Ref` is a known subscription --
///    one of this host's own notifications, addressed to the scope process and
///    routed on to its DREAM subscriber.
/// 3. a local `'$gen_call'` for `{subscribe, {group, Group}}` -- the subset
///    used by `Fiber::pg_monitor`; its reply keeps the original gen-call tag.
/// 4. anything else -- an inbound peer protocol term
///    (`discover` / `local_data` / `update`). A non-protocol term is dropped
///    inside the registry, as OTP's `data_publisher` drops unrecognised info.
///
/// A term that does not convert to ETF is dropped: it cannot be any of these
/// four shapes.
fn service_inbound(
    scopes: &mut HashMap<Atom, ScopeState>,
    subscribers: &mut HashMap<ErlRef, (ErlPid, Atom)>,
    host_op_tx: &HostOpSender,
    event_tx: &StdSender<HostEvent>,
    inbound: ScopeInbound,
) {
    let ScopeInbound { scope, message } = inbound;
    let Some(state) = scopes.get_mut(&scope) else {
        return;
    };
    let term = message.into_inner();

    let Ok(etf) = owned_to_etf(term) else {
        return;
    };

    if let Some(event) = decode_monitor_down(&etf) {
        let _ = state.pg.handle_event(&mut state.tx, event);
        return;
    }
    if let Some(ref_) = notification_ref(&etf)
        && let Some((subscriber, _scope)) = subscribers.get(ref_)
    {
        // The receiver is dropped only if the scheduler tore the bridge down;
        // a send failure then means the host is shutting down anyway.
        let _ = event_tx.send(HostEvent {
            subscriber: subscriber.clone(),
            notification: etf,
        });
        return;
    }

    if let Some(envelope) = GenCallEnvelope::try_from_term(&etf)
        && is_subscribe_request(&envelope.request)
    {
        let group = subscription_group(&envelope.request);
        let subscriber_is_live = host_op_tx.has_live_pid_directory_entry(&envelope.from_pid);
        let scope_is_live = host_op_tx.has_live_pid_directory_entry(&state.pid.to_erly());

        let reply = match (group, subscriber_is_live, scope_is_live) {
            (Some(group), true, true) => {
                match monitor_group(state, subscribers, envelope.from_pid.clone(), scope, group) {
                    Ok((ref_, members)) => EtfTerm::Tuple(vec![
                        EtfTerm::Reference(ref_),
                        EtfTerm::List {
                            elements: members.into_iter().map(EtfTerm::Pid).collect(),
                            tail: Box::new(EtfTerm::Nil),
                        },
                    ]),
                    Err(_) => managed_subscription_error(),
                }
            }
            _ => managed_subscription_error(),
        };
        // The host owns no reply mailbox authority of its own. The substrate
        // routes this through the caller's exact original Mref/alias tag.
        let _ = state.tx.reply_gen_call(&envelope, reply);
        return;
    }

    let _ = state.pg.handle_peer_message(&mut state.tx, &etf);
}

fn is_subscribe_request(request: &EtfTerm) -> bool {
    matches!(request, EtfTerm::Tuple(parts) if parts.len() == 2
        && matches!(&parts[0], EtfTerm::Atom(name) if name.as_str() == "subscribe"))
}

fn subscription_group(request: &EtfTerm) -> Option<EtfTerm> {
    let EtfTerm::Tuple(parts) = request else {
        return None;
    };
    if parts.len() != 2 || !matches!(&parts[0], EtfTerm::Atom(name) if name.as_str() == "subscribe")
    {
        return None;
    }
    let EtfTerm::Tuple(subscription) = &parts[1] else {
        return None;
    };
    if subscription.len() != 2
        || !matches!(&subscription[0], EtfTerm::Atom(kind) if kind.as_str() == "group")
    {
        return None;
    }
    Some(subscription[1].clone())
}

fn managed_subscription_error() -> EtfTerm {
    EtfTerm::Tuple(vec![
        EtfTerm::Atom(Atom::known("error")),
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("pg_error")),
            EtfTerm::Atom(Atom::known("host")),
        ]),
    ])
}

fn monitor_group(
    state: &mut ScopeState,
    subscribers: &mut HashMap<ErlRef, (ErlPid, Atom)>,
    subscriber: ErlPid,
    scope: Atom,
    group: EtfTerm,
) -> Result<(ErlRef, Vec<ErlPid>), HostRuntimeError> {
    let sink = state.pg.self_pid().clone();
    match state.pg.monitor(&mut state.tx, group, sink) {
        Ok((ref_, members)) => {
            subscribers.insert(ref_.clone(), (subscriber, scope));
            Ok((ref_, members))
        }
        Err(error) => Err(map_host_error(error, &state.tx, &[])),
    }
}

/// Service one inbound command against the host, routing it to the scope it
/// names (creating that scope's registry on first use), replying where required.
async fn service_command(
    scopes: &mut HashMap<Atom, ScopeState>,
    wiring: &PgSchedulerWiring,
    inbound_tx: &UnboundedSender<ScopeInbound>,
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
            let Some(state) = scope_mut(scopes, &scope, wiring, inbound_tx).await else {
                let _ = reply.send(Err(HostRuntimeError::HostGone));
                return;
            };
            let result = state
                .pg
                .join_many(&mut state.tx, group, pids.clone())
                .map_err(|e| map_host_error(e, &state.tx, &pids));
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
            let Some(state) = scope_mut(scopes, &scope, wiring, inbound_tx).await else {
                let _ = reply.send(Err(HostRuntimeError::HostGone));
                return;
            };
            let result = match state.pg.leave_many(&mut state.tx, &group, &pids) {
                Ok(()) => Ok(true),
                Err(PgHostError::NotJoined { .. }) => Ok(false),
                Err(e) => Err(map_host_error(e, &state.tx, &pids)),
            };
            let _ = reply.send(result);
        }
        HostCommand::MonitorScope {
            scope,
            subscriber,
            reply,
        } => {
            // Subscribe the scope's own resident pid, not the DREAM pid:
            // notifications land in the scope process's mailbox and the Ref
            // maps them back to `subscriber` (see the module doc).
            let Some(state) = scope_mut(scopes, &scope, wiring, inbound_tx).await else {
                let _ = reply.send(Err(HostRuntimeError::HostGone));
                return;
            };
            let sink = state.pg.self_pid().clone();
            let result = match state.pg.monitor_scope(&mut state.tx, sink) {
                Ok((ref_, snapshot)) => {
                    subscribers.insert(ref_.clone(), (subscriber, scope));
                    Ok((ref_, snapshot))
                }
                Err(e) => Err(map_host_error(e, &state.tx, &[])),
            };
            let _ = reply.send(result);
        }
        HostCommand::Monitor {
            scope,
            group,
            subscriber,
            reply,
        } => {
            let Some(state) = scope_mut(scopes, &scope, wiring, inbound_tx).await else {
                let _ = reply.send(Err(HostRuntimeError::HostGone));
                return;
            };
            let result = monitor_group(state, subscribers, subscriber, scope, group);
            let _ = reply.send(result);
        }
        HostCommand::Demonitor { scope, ref_, reply } => {
            let Some(state) = scope_mut(scopes, &scope, wiring, inbound_tx).await else {
                let _ = reply.send(false);
                return;
            };
            let removed = state.pg.demonitor(&mut state.tx, ref_.clone());
            subscribers.remove(&ref_);
            let _ = reply.send(removed);
        }
        HostCommand::SubscriberDown { pid } => {
            let owned: Vec<(ErlRef, Atom)> = subscribers
                .iter()
                .filter(|(_ref, (owner, _scope))| owner == &pid)
                .map(|(ref_, (_owner, scope))| (ref_.clone(), scope.clone()))
                .collect();
            for (ref_, scope) in owned {
                subscribers.remove(&ref_);
                if let Some(state) = scopes.get_mut(&scope) {
                    let _ = state.pg.demonitor(&mut state.tx, ref_);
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
            let members = match scope_mut(scopes, &scope, wiring, inbound_tx).await {
                Some(state) => state.pg.get_members(&group),
                None => Vec::new(),
            };
            let _ = reply.send(members);
        }
        HostCommand::GetLocalMembers {
            scope,
            group,
            reply,
        } => {
            let members = match scope_mut(scopes, &scope, wiring, inbound_tx).await {
                Some(state) => state.pg.get_local_members(&group),
                None => Vec::new(),
            };
            let _ = reply.send(members);
        }
        HostCommand::WhichGroups { scope, reply } => {
            let groups = match scope_mut(scopes, &scope, wiring, inbound_tx).await {
                Some(state) => state.pg.which_groups(),
                None => Vec::new(),
            };
            let _ = reply.send(groups);
        }
        HostCommand::EnablePeerBroadcast { scope } => {
            // Flip the scope into peer-broadcast mode so subsequent joins and
            // leaves broadcast their delta. `enable_peer_broadcast` also
            // registers the scope name, which scope creation has already done
            // for the same pid; the table rejects that second binding and the
            // drain discards the error, so the existing binding stands.
            //
            // The initial_peers slice is empty: the peer set is DREAM's, not the
            // host's, and peers arrive through `PeerConnected` (which the node
            // coordinator drives from its pool, including for peers already
            // connected at attach time). A register failure leaves the host
            // local-only, the safe degraded mode.
            if let Some(state) = scope_mut(scopes, &scope, wiring, inbound_tx).await {
                let _ = state.pg.enable_peer_broadcast(&mut state.tx, &[]);
            }
        }
        HostCommand::PeerMessage { scope, term } => {
            // An inbound scope message routed here by the caller rather than
            // through the scope process's own mailbox. Drive it through the
            // right scope's peer-broadcast state machine exactly as a mailbox
            // delivery would. A non-protocol term returns Ok(false); a decode
            // failure on one message is dropped (OTP's data_publisher drops
            // unrecognised info), keeping the host alive.
            if let Some(state) = scope_mut(scopes, &scope, wiring, inbound_tx).await {
                let _ = state.pg.handle_peer_message(&mut state.tx, &term);
            }
        }
        HostCommand::MemberDown { pid } => {
            // A local member process exited. Each scope now monitors its members
            // from a resident pid, so the scheduler's own `{'DOWN', ...}` reaches
            // the registry through `service_inbound` and is the primary route.
            // This command remains the explicit entry point for a caller that
            // observed the exit itself, and is idempotent against that route:
            // whichever arrives second finds nothing left to remove.
            //
            // Per-occurrence removal matters: a pid joined N times to a group
            // is listed N times in `get_members`, and OTP fires N separate
            // `leave` notifications on death (verified against OTP 29.0.5).
            // `PgHost::leave` removes exactly one local occurrence and emits
            // one notification, so we call it once per occurrence, which
            // reproduces that shape exactly.
            for state in scopes.values_mut() {
                // Snapshot the groups first: `leave` mutates `groups` (it may
                // prune an emptied group), so we cannot hold a borrow into it
                // while leaving.
                for group in state.pg.which_groups() {
                    let occurrences = state
                        .pg
                        .get_local_members(&group)
                        .iter()
                        .filter(|p| **p == pid)
                        .count();
                    for _ in 0..occurrences {
                        // Best-effort: a concurrent leave could race a count to
                        // zero; `leave` then returns NotJoined, which is benign
                        // here (the member is already gone from that group).
                        let _ = state.pg.leave(&mut state.tx, &group, &pid);
                    }
                }
            }
        }
        HostCommand::PeerConnected { peer_node } => {
            // Node-level: a peer coming up affects every scope's overlay, so
            // every scope's data_publisher sends its own discover on nodeup.
            // Fan out to all scopes.
            for state in scopes.values_mut() {
                let _ = state
                    .pg
                    .handle_event(&mut state.tx, SubstrateEvent::NodeUp(peer_node.clone()));
            }
        }
        HostCommand::PeerDisconnected { peer_node } => {
            // Node-level: a peer going down drops its contribution from every
            // scope's overlay. Fan out to all scopes.
            for state in scopes.values_mut() {
                let _ = state.pg.handle_peer_disconnected(&mut state.tx, &peer_node);
            }
        }
        // Shutdown is handled in the loop (it breaks); reaching here is a
        // construction error, but treat it as a no-op rather than panic.
        HostCommand::Shutdown => {}
    }
}

/// Return the state for `scope`, creating it on first use.
///
/// A new scope is a fresh independent registry on a fresh resident process,
/// exactly as OTP's `pg:start_link(Scope)` spins up a new `data_publisher`
/// registered under `Scope`.
///
/// Returns `None` only when the scheduler can no longer spawn the scope's
/// process -- the VM is stopping, or its process limit is reached. Callers
/// answer their pending reply rather than leaving it hanging.
async fn scope_mut<'a>(
    scopes: &'a mut HashMap<Atom, ScopeState>,
    scope: &Atom,
    wiring: &PgSchedulerWiring,
    inbound_tx: &UnboundedSender<ScopeInbound>,
) -> Option<&'a mut ScopeState> {
    if !scopes.contains_key(scope) {
        let state = create_scope(scope, wiring, inbound_tx).await?;
        scopes.insert(scope.clone(), state);
    }
    scopes.get_mut(scope)
}

/// Spawn a scope's resident process and build the registry and substrate bound
/// to it.
///
/// Ordering is load-bearing: the pid is resident before either the substrate or
/// the registry names it, so the monitors the registry takes
/// and the sends it makes have an authoritative origin from the first
/// operation.
async fn create_scope(
    scope: &Atom,
    wiring: &PgSchedulerWiring,
    inbound_tx: &UnboundedSender<ScopeInbound>,
) -> Option<ScopeState> {
    let pid = spawn_scope_process(scope.clone(), wiring, inbound_tx.clone()).await?;

    // This scope's own substrate. Per-scope, never shared: `send_from` stamps
    // this pid on every outbound protocol send, and that pid is the identity a
    // peer records for this scope (see the module doc).
    let mut tx = DreamSubstrateTx::with_self_pid(
        wiring.host_op_tx.clone(),
        wiring.pid_gen.clone(),
        pid.clone(),
    );
    // `HostMailbox` is the substrate's placeholder mailbox token: DREAM's real
    // mailbox is in the scheduler-owned resident Store, drained through the
    // scope process rather than through `PgHost::mailbox`.
    let pg = PgHost::<HostMailbox>::with_pid(pid.to_erly(), HostMailbox::resident(), scope.clone());

    // Bind the scope name to the resident pid so a peer's REG_SEND to
    // `{Scope, Node}` lands in this scope's mailbox. `with_pid` deliberately
    // registers no name (an erly caller may register through another path), so
    // the binding is ours to make, and making it here rather than waiting for
    // `enable_peer_broadcast` means a scope is addressable from the moment it
    // exists. A failure means the scheduler is gone; the scope is then inert,
    // which is the correct degraded behaviour.
    let _ = tx.register(scope.clone(), pid.to_erly());

    Some(ScopeState { pg, tx, pid })
}

/// Spawn one scope's resident [`PgScopeProcess`] on the scheduler thread.
///
/// The `RustProcess` is installed as a rust host in the same factory run, so the
/// scheduler drives its mailbox from the moment the pid exists.
async fn spawn_scope_process(
    scope: Atom,
    wiring: &PgSchedulerWiring,
    inbound_tx: UnboundedSender<ScopeInbound>,
) -> Option<DreamPid> {
    let (request, reply) = SpawnChildRequest::new_async(ChildPlan::new(
        SpawnOpts::default(),
        Box::new(move |admission, runtime_receiver| {
            admission.seat_rust_process(
                PgScopeProcess::new(scope, inbound_tx, runtime_receiver),
                ChildConfig::new("pg_scope"),
            )
        }),
    ));
    wiring.spawn_child_tx.send(request).ok()?;
    // The lease is claimed immediately: the scope process has no initialization
    // handshake, and its lifetime is the host task's, not a supervisor's.
    reply
        .await
        .ok()?
        .ok()?
        .activate()
        .await
        .ok()?
        .finish_ready()
        .await
        .ok()
}

/// Decode a `{'DOWN', Ref, process, Object, Reason}` mailbox term into the
/// [`SubstrateEvent::MonitorDown`] the registry dispatches on.
///
/// `Ref` is the key `handle_event` looks up -- it names the member monitor the
/// registry took at `join`, or the subscriber monitor it took at
/// `monitor_scope`. Returns `None` for any other term, which the caller then
/// tries as a notification or a peer protocol message.
fn decode_monitor_down(etf: &EtfTerm) -> Option<SubstrateEvent> {
    let EtfTerm::Tuple(els) = etf else {
        return None;
    };
    if els.len() != 5 {
        return None;
    }
    let EtfTerm::Atom(tag) = els.first()? else {
        return None;
    };
    if tag.as_str() != "DOWN" {
        return None;
    }
    let EtfTerm::Reference(ref_) = &els[1] else {
        return None;
    };
    Some(SubstrateEvent::MonitorDown {
        ref_: ref_.clone(),
        target: try_from_down_object(&els[3])?,
        reason: els[4].clone(),
    })
}

/// Map a `PgHostError` from a `join_many` / `leave_many` to the typed
/// [`HostRuntimeError`] the BIF surface consumes.
///
/// `PgHostError::PidNotLocal` does not carry the offending pid, but the task
/// owns the scope's substrate and the pid list, so it identifies the first
/// non-local pid here -- exactly the element OTP's `ensure_local/1`
/// `lists:foreach` reports as `Bad` in `error:{nolocal, Bad}`. That typed pid
/// lets the BIF build the `{nolocal, Pid}` reason without string-matching a
/// flattened message.
fn map_host_error(err: PgError, tx: &DreamSubstrateTx, pids: &[ErlPid]) -> HostRuntimeError {
    match err {
        PgHostError::PidNotLocal => {
            // Identify the first non-local pid so the BIF can build the typed
            // `{nolocal, Pid}` reason (pg.erl::ensure_local/1 lines 657-668).
            // Use the substrate's `is_local_pid` to match what PgHost checked.
            let bad = pids
                .iter()
                .find(|p| !tx.is_local_pid(p))
                .cloned()
                .or_else(|| pids.first().cloned());
            match bad {
                Some(pid) => HostRuntimeError::PidNotLocal { pid },
                None => HostRuntimeError::Host {
                    reason: PgError::PidNotLocal.to_string(),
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
fn notification_ref(term: &EtfTerm) -> Option<&ErlRef> {
    match term {
        EtfTerm::Tuple(elems) if elems.len() == 4 => match &elems[0] {
            EtfTerm::Reference(r) => Some(r),
            _ => None,
        },
        _ => None,
    }
}
