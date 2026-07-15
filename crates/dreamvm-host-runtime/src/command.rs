//! The command / event vocabulary crossing the async-host <-> sync-DREAM seam.
//!
//! # The two halves of the seam
//!
//! [`HostCommand`] flows *in* (sync DREAM -> async host task): the pg BIFs
//! (`join` / `leave` / `monitor_scope` / ...) and the node coordinator (peer
//! connect / disconnect) push a command onto a tokio channel the host task
//! drains. Commands that return a value carry a oneshot reply channel.
//!
//! [`HostEvent`] flows *out* (async host task -> sync DREAM): pg membership
//! notifications (`{Ref, join|leave, Group, Pids}`) that the host task harvests
//! from its own erly mailbox and forwards over a [`std::sync::mpsc`] the
//! scheduler drains -- the same async-task-feeds-a-std-mpsc bridge A7 uses for
//! active-mode socket delivery (`dreamvm_resources::socket_delivery`).
//!
//! The payload values are erly-layer types (`erly_etf::Term`,
//! `erly_symbols::Pid` / `Ref`): this crate is the supervision/bridge seam, not
//! the term-conversion seam. `dreamvm-bif-pg` (C7) converts to / from DREAM
//! terms on each side.

use dreamvm_process::PendingMessage;
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};
use tokio::sync::oneshot;

use crate::error::HostRuntimeError;

/// A scope membership snapshot: each known group with its current member pids.
///
/// Returned by `monitor_scope` alongside the subscription `Ref`, taken
/// atomically with the subscription (OTP `pg.erl::monitor_scope/1`).
pub type ScopeSnapshot = Vec<(EtfTerm, Vec<ErlPid>)>;

/// A command sent from the synchronous DREAM world into the async host task.
///
/// Query commands (`GetMembers` / `WhichGroups` / `GetLocalMembers`) and the
/// subscription commands (`MonitorScope` / `Monitor`) carry a [`oneshot`] reply
/// channel; the caller blocks on it via the runtime handle (see
/// [`crate::PgHostHandle`]). Fire-and-forget commands (`Join` / `Leave` /
/// peer events / `Shutdown`) carry no reply.
///
/// OTP mapping: these mirror the `gen_server:call` / `gen_server:cast` surface
/// of `pg`'s scope process (`lib/kernel/src/pg.erl`): `join_local` /
/// `leave_local` are casts; `get_members` / `which_groups` are calls.
///
/// # Scope routing
///
/// Every group-bearing command carries a `scope` atom. OTP `pg` supports
/// multiple *completely independent* scopes -- a scope is "used to register
/// [the scope `gen_server`] locally, and to name an ETS table"
/// (`pg.erl:96-105`), and `pg:start_link/0` registers under the default scope
/// `pg` (`pg.erl:194-195`). `pg:join(Scope, ...)` / `pg:get_members(Scope, ...)`
/// route to the `data_publisher` registered under `Scope` (`pg.erl:236-238`),
/// so a group joined in scope `s1` is invisible in scope `s2`. The host task
/// keeps one independent `PgHost` registry per scope and dispatches each command
/// to the registry named by its `scope` field, creating the registry on first
/// use. Node-level commands (`PeerConnected` / `PeerDisconnected` / `Shutdown`)
/// carry no scope: they fan out to every scope's registry.
pub enum HostCommand {
    /// `pg:join(Scope, Group, PidOrPids)` -- add one or more local pids to
    /// `group` in a single OTP-atomic call (`PgHost::join_many`).
    Join {
        /// The scope registry to join in (`pg.erl:236-238`).
        scope: Atom,
        /// The group key (any term; OTP `group() :: term()`, `pg.erl:168`).
        group: EtfTerm,
        /// The local member pids to add (a bare pid widens to a one-element
        /// list at the BIF boundary).
        pids: Vec<ErlPid>,
        /// Reply with the join result: `Ok(())` or a typed
        /// [`HostRuntimeError`] (a non-local pid surfaces as
        /// [`HostRuntimeError::PidNotLocal`] carrying the offending pid).
        reply: oneshot::Sender<Result<(), HostRuntimeError>>,
    },
    /// `pg:leave(Scope, Group, PidOrPids)` -- remove one or more pids from
    /// `group` in a single OTP-atomic call (`PgHost::leave_many`).
    Leave {
        /// The scope registry to leave in.
        scope: Atom,
        /// The group key.
        group: EtfTerm,
        /// The member pids to remove (a bare pid widens to a one-element list).
        pids: Vec<ErlPid>,
        /// Reply with the leave result: `Ok(true)` when at least one pid was
        /// removed, `Ok(false)` when none were members (OTP `not_joined`), or
        /// a typed [`HostRuntimeError`] (`PidNotLocal` for a non-local pid).
        reply: oneshot::Sender<Result<bool, HostRuntimeError>>,
    },
    /// `pg:monitor_scope(Scope)` -- subscribe `subscriber` to every group.
    ///
    /// Replies with the fresh monitor `Ref` and the current scope snapshot.
    /// Subsequent membership changes arrive as [`HostEvent`] values carrying
    /// this `Ref` in their notification term.
    MonitorScope {
        /// The scope registry to subscribe to.
        scope: Atom,
        /// The DREAM pid that receives `{Ref, join|leave, Group, Pids}`.
        subscriber: ErlPid,
        /// Reply with `(Ref, [(Group, [Pid])])`.
        reply: oneshot::Sender<Result<(ErlRef, ScopeSnapshot), HostRuntimeError>>,
    },
    /// `pg:monitor(Scope, Group)` -- subscribe `subscriber` to one group.
    ///
    /// Replies with the fresh monitor `Ref` and the group's current members.
    Monitor {
        /// The scope registry the group lives in.
        scope: Atom,
        /// The group to watch.
        group: EtfTerm,
        /// The DREAM pid that receives notifications for that group.
        subscriber: ErlPid,
        /// Reply with `(Ref, [Pid])`.
        reply: oneshot::Sender<Result<(ErlRef, Vec<ErlPid>), HostRuntimeError>>,
    },
    /// `pg:demonitor(Scope, Ref)` -- stop the subscription identified by `ref_`.
    ///
    /// Replies `true` if a subscription was removed, `false` for an unknown ref
    /// (matching OTP `pg:demonitor/2` returning `ok | false`).
    Demonitor {
        /// The scope registry the subscription lives in.
        scope: Atom,
        /// The subscription ref to cancel.
        ref_: ErlRef,
        /// Reply with whether a subscription was removed.
        reply: oneshot::Sender<bool>,
    },
    /// `pg:get_members(Scope, Group)` -- all members across the overlay.
    GetMembers {
        /// The scope registry to query.
        scope: Atom,
        /// The group to query.
        group: EtfTerm,
        /// Reply with the merged local + remote member list.
        reply: oneshot::Sender<Vec<ErlPid>>,
    },
    /// `pg:get_local_members(Scope, Group)` -- members on this node only.
    GetLocalMembers {
        /// The scope registry to query.
        scope: Atom,
        /// The group to query.
        group: EtfTerm,
        /// Reply with the local-only member list.
        reply: oneshot::Sender<Vec<ErlPid>>,
    },
    /// `pg:which_groups(Scope)` -- all known groups (local + remote overlay).
    WhichGroups {
        /// The scope registry to query.
        scope: Atom,
        /// Reply with the deduplicated group key list.
        reply: oneshot::Sender<Vec<EtfTerm>>,
    },
    /// Register the scope under its name and probe connected peers
    /// (`PgHost::enable_peer_broadcast`).
    ///
    /// Driven once at host start by C7's wiring, *after* the DREAM-side scope
    /// name is registered in the `ProcessTable` (so inbound REG_SEND to the
    /// scope name reaches this host). Maps to `PgHost::enable_peer_broadcast`.
    /// Fire-and-forget: the discover/local_data exchange completes
    /// asynchronously as peers reply.
    ///
    /// OTP mapping: `data_publisher:start_link/3` registers the scope gen_server
    /// under the scope name and, on init, broadcasts `discover` to every node
    /// (`data_publisher.erl::init/1`).
    EnablePeerBroadcast {
        /// The scope registry to flip into peer-broadcast mode (each scope
        /// registers under its own name; `pg.erl:96-105`).
        scope: Atom,
    },
    /// An inbound pg protocol term arrived for this scope over DREAM's
    /// distribution (a REG_SEND to the scope name, routed by
    /// `dreamvm_distribution::router` to the host process's mailbox and
    /// forwarded here by `SupervisedPgHost::handle_message`).
    ///
    /// Maps to `PgHost::handle_peer_message`, driving the discover / local_data
    /// / update peer-broadcast state machine. The cross-node wire is DREAM's
    /// distribution, not the host's Mode-A erly node; this command is how an
    /// inbound scope message reaches the host. Fire-and-forget (the host applies
    /// it and may emit notifications drained via [`HostEvent`]).
    ///
    /// OTP mapping: `data_publisher:handle_info({discover|local_data|update,
    /// ...})` -- inbound protocol messages delivered to the scope process.
    PeerMessage {
        /// The scope the inbound REG_SEND was addressed to (its registered
        /// scope name), routing the term to the right scope's state machine.
        scope: Atom,
        /// The decoded protocol term (`{discover, Peer, Version}` etc.).
        term: EtfTerm,
    },
    /// Internal accounted form of [`PeerMessage`](Self::PeerMessage) used by
    /// the supervised DREAM process bridge.
    #[doc(hidden)]
    TrackedPeerMessage {
        /// The addressed pg scope.
        scope: Atom,
        /// Accounted protocol term from the process bridge.
        term: PendingMessage<EtfTerm>,
    },
    /// A local member process exited: remove it from every group in every
    /// scope and notify subscribers, exactly as OTP's scope `gen_server` does
    /// on the member's `{'DOWN', ...}` (`pg.erl::handle_info({'DOWN', MRef,
    /// process, Pid, _Info}, ...)`).
    ///
    /// Node-level (no scope): a member can belong to groups in any number of
    /// scopes, so this fans out to every scope registry. On single-node DREAM
    /// the host's own erly node never observes the DREAM process exit (the
    /// member is a scheduler process, not an erly-node mailbox), so the
    /// scheduler is the authority that drives this -- the
    /// auto-removal-on-death the scope's member monitoring guarantees.
    ///
    /// Fire-and-forget: the removal + subscriber `leave` notifications happen
    /// asynchronously (notifications are drained via [`HostEvent`]).
    MemberDown {
        /// The exited member pid to reap from every group in every scope.
        pid: ErlPid,
    },
    /// A cluster peer connected: probe it so the overlay syncs.
    ///
    /// Node-level (no scope): a node coming up affects every scope's overlay, so
    /// the host fans this out to every scope registry (each scope's
    /// `data_publisher` sends its own `discover` on nodeup, `pg.erl`).
    ///
    /// Driven by the node coordinator's peer-connect path (C3 pool /
    /// C4 nodedown seam). Maps to `PgHost::handle_peer_connected`.
    PeerConnected {
        /// The peer node name string (e.g. `"dream2@host"`).
        peer_node: String,
    },
    /// A cluster peer disconnected: drop its contribution from the overlay.
    ///
    /// Node-level (no scope): a node going down drops its contribution from
    /// every scope's overlay, so the host fans this out to every scope registry.
    ///
    /// Driven by the node coordinator's nodedown path (C4). Maps to
    /// `PgHost::handle_peer_disconnected`.
    PeerDisconnected {
        /// The departed peer node name string.
        peer_node: String,
    },
    /// Shut the host task down: stop the event loop and drop the host.
    ///
    /// Pushed by the supervising DREAM process on its own exit so the host's
    /// lifecycle is tied to the process (start/link/monitor/shutdown).
    Shutdown,
}

/// A self-initiated pg protocol send the host produced for a peer, captured
/// off the host's Mode-A erly node and surfaced to the DREAM coordinator so it
/// can re-emit the term over DREAM's distribution.
///
/// # Why this exists
///
/// `PgHost` sends its `discover` / `local_data` / `update` terms via
/// `Node::send(SendTarget::Remote*, ...)`. The host's erly node is Mode-A (no
/// peer transport), so those sends are dropped at the erly layer -- DREAM owns
/// the wire. With `Node::enable_outbound_capture` enabled, erly queues each such
/// send instead of dropping it; the host task drains the queue every service
/// cycle and forwards each as a [`PgOutbound`] over a [`std::sync::mpsc`] the
/// coordinator drains -- the outbound twin of [`HostEvent`].
///
/// The coordinator re-emits each as a `DOP_REG_SEND` to the scope name on
/// `peer_node` (the host's `discover` / `local_data` / `update` all target the
/// peer's scope process, registered under the scope name). This is the leg that
/// closes the cross-node convergence loop: without it a peer never learns this
/// node's pg members.
///
/// OTP mapping: `data_publisher.erl` sends these to `{Scope, Node}` via
/// `erlang:send/2`, encoded as `DOP_REG_SEND` (`dist.c` `DOP_REG_SEND`).
#[derive(Debug, Clone)]
pub struct PgOutbound {
    /// The destination peer node name (e.g. `"dream2@127.0.0.1"`).
    pub peer_node: String,
    /// The scope's registered name to address on the peer.
    pub scope_name: String,
    /// The REG_SEND sender pid (the host's own pid, matching the `Peer`
    /// embedded in the protocol term, as OTP's `data_publisher` does).
    pub from: ErlPid,
    /// The protocol term to deliver (`{discover, ...}` / `{local_data, ...}` /
    /// `{update, ...}` or their v0 legacy forms).
    pub term: EtfTerm,
}

/// An event the host task surfaces to the synchronous DREAM scheduler.
///
/// Drained by the scheduler from a [`std::sync::mpsc::Receiver`], converted to
/// a DREAM term, and enqueued into the destination subscriber's mailbox. This
/// is the read-out half of the bridge, modelled on A7's
/// [`dreamvm_resources::socket_delivery::PendingDelivery`].
#[derive(Debug, Clone)]
pub struct HostEvent {
    /// The DREAM subscriber pid the notification is destined for.
    ///
    /// Recorded at subscription time (the `subscriber` argument to
    /// `MonitorScope` / `Monitor`); the host task carries it back out so the
    /// scheduler knows which mailbox to enqueue into.
    pub subscriber: ErlPid,
    /// The notification term, exactly as OTP `pg` builds it:
    /// `{Ref, join, Group, Pids}` or `{Ref, leave, Group, Pids}`
    /// (`pg.erl::notify/5`). Carried as an `erly_etf::Term`; C7 converts it to
    /// the DREAM term enqueued into the subscriber's mailbox.
    pub notification: EtfTerm,
}
