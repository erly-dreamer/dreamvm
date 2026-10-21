//! Distribution-to-scheduler event inbox.
//!
//! A thread-safe, non-blocking channel that the distribution coordinator
//! pushes [`DistEvent`]s onto and the scheduler drains at slot entry.
//! This is the substrate for decoupling `DreamNode::poll_all` from
//! ProcessState or the resident Store so the dist coordinator can live on its own
//! thread without holding a `Mutex<Scheduler>`.
//!
//! # Placement
//!
//! This crate is the lowest shared home of both the distribution side and the
//! scheduler. Placing `DistEvent` here lets both sides reach it without creating
//! an inverted dependency edge. The same placement logic applies as
//! [`crate::socket_delivery`] and [`crate::async_bif`].
//!
//! # Payloads
//!
//! - [`DistEvent::Exit`] / [`DistEvent::MonitorPExit`] retain a compiled ETF
//!   reason until the destination process owner materializes and applies it.
//!
//! - Pids and refs use the in-VM wrappers [`dreamvm_term::Pid`] /
//!   [`dreamvm_term::Ref`], the canonical `erly_symbols` types wrapped for
//!   in-VM use.
//!
//! - [`DistInboxNodeDownCause`] is a small local enum that mirrors the
//!   four variants of `dreamvm_distribution::NodeDownCause`. Depending on that
//!   crate directly would introduce an upward edge. The variants are stable
//!   (each maps to an OTP `nodedown_reason` atom) and are reproduced here by
//!   value.
//!
//! `NodeUp` and `NodeDown` keep their connection snapshot on the primary shard;
//! the scheduler derives a lightweight [`DistEvent::NodeUpShard`] or
//! [`DistEvent::NodeDownShard`] for every sibling's scheduler-local work.
//!
//! # Sans-IO
//!
//! `std::sync::Mutex` and `Arc` only. No Tokio, no `.await`.

use std::collections::VecDeque;

#[cfg(not(loom))]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(not(loom))]
use std::sync::{Arc, Mutex};

#[cfg(loom)]
use loom::sync::atomic::{AtomicUsize, Ordering};
#[cfg(loom)]
use loom::sync::{Arc, Mutex};

use crate::cross_sched::{OwnedMessageEnvelope, SelectedEtfExitEnvelope, SelectedEtfExitReason};
use dreamvm_term::{Pid, Port, Ref, VmIdentityDomain};
use erly_symbols::{Atom, NodeName};

#[cfg(test)]
thread_local! {
    static DIST_INBOX_SINGLE_EVENT_RESERVATION_REFUSAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Immutable selected authority for one inbound distributed-spawn request.
///
/// The distribution owner validates the wire identities and compiles the two
/// variable ETF graphs before publishing the event. The destination scheduler
/// remains the only authority that can materialize either graph into resident
/// storage. Wrapping the recipes in [`Arc`] lets an event cross the exact
/// scheduler-owner route without cloning a graph or inventing a temporary term
/// owner.
#[derive(Debug, Clone)]
pub enum SelectedInboundDistSpawnRequest {
    /// A structurally valid request ready for option validation and child
    /// admission at its scheduler owner.
    Build {
        /// Canonical module atom from the wire MFA.
        module: Atom,
        /// Canonical function atom from the wire MFA.
        function: Atom,
        /// Arity declared by the wire MFA.
        arity: u32,
        /// Complete ETF argument-list recipe.
        arguments: std::sync::Arc<dreamvm_etf::SelectedEtfTermBuildRecipe>,
        /// Bounded, OTP-validated process and relationship options.
        options: SelectedInboundDistSpawnOptions,
    },
    /// A protocol-level request failure that still requires a spawn reply.
    Reject(SelectedInboundDistSpawnRejection),
}

/// Original traced request roles retained before option acceptance or rejection.
///
/// The wire MFA and verbatim option recipe describe the synthetic request
/// message. They are independent of the validated child options and actual
/// argument-list arity used by the child admission owner.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct SelectedInboundDistSpawnTrace {
    /// Canonical module from the original wire MFA.
    pub module: Atom,
    /// Canonical function from the original wire MFA.
    pub function: Atom,
    /// Original wire MFA arity, before child argument-list interpretation.
    pub arity: u32,
    /// Exact ordered options, including an improper tail when present.
    pub options: std::sync::Arc<dreamvm_etf::SelectedEtfTermBuildRecipe>,
    /// Original label recipe and typed wire token fields.
    pub token: crate::SelectedEtfSeqTraceToken,
}

/// Scalar selected priority retained by an inbound spawn request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectedInboundDistSpawnPriority {
    /// Maximum process priority.
    Max,
    /// High process priority.
    High,
    /// Normal process priority.
    Normal,
    /// Low process priority.
    Low,
}

/// Process-creation and relationship options accepted from one wire request.
///
/// The distribution parser validates the complete ETF option list against
/// OTP's closed grammar before this value is published. This carrier contains
/// no term tree or process word, so a retained inbox front remains rootless.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectedInboundDistSpawnOptions {
    /// Establish a link between the remote requester and the child.
    pub link: bool,
    /// Establish a monitor from the remote requester to the child.
    pub monitor: bool,
    /// Requested initial heap size in words.
    pub min_heap_size: Option<usize>,
    /// Requested process priority.
    pub priority: Option<SelectedInboundDistSpawnPriority>,
    /// Requested maximum heap size in words.
    pub max_heap_size: Option<usize>,
    /// Whether exceeding the maximum heap size terminates the child.
    pub max_heap_size_kill: Option<bool>,
    /// Whether exceeding the maximum heap size emits an error report.
    pub max_heap_size_error_logger: Option<bool>,
    /// Requested number of minor collections before a full sweep.
    pub fullsweep_after: Option<u32>,
    /// Requested initial binary virtual heap size in words.
    pub min_bin_vheap_size: Option<usize>,
    /// Whether the child stores mailbox payloads off heap.
    pub message_queue_data_off_heap: Option<bool>,
    /// Whether the child may use asynchronous distribution sends.
    pub async_dist: Option<bool>,
    /// Requested one-based scheduler binding.
    pub scheduler: Option<usize>,
}

/// Terminal selected rejection for an inbound distributed-spawn request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectedInboundDistSpawnRejection {
    /// The option list is improper or outside OTP's accepted grammar.
    BadOpt,
    /// A bounded representation or atom admission could not be reserved.
    SystemLimit,
}

/// Shared inner storage.
///
/// The queue is unbounded on purpose: inbound dist events are framed protocol
/// data decoded off the wire, and dropping one corrupts the peer's
/// link/monitor/message state. Blocking the producer risks a self-deadlock in
/// the synchronous no-runtime `run_scheduled` path, where the frame decoder and
/// the scheduler drain can be the same thread. A hard bound belongs upstream as
/// inbound TCP flow control, where the dist frame reader stops reading when
/// [`DistInboxReceiver::depth`] is high.
struct DistInboxInner {
    /// The VM whose authority domain receives every queued event.
    identity_domain: VmIdentityDomain,
    /// The queued events, consumed from one durable FIFO head.
    queue: Mutex<VecDeque<DistEvent>>,
    /// Current queued depth for the empty fast paths.
    queued: AtomicUsize,
    doorbell: Option<std::sync::Arc<crate::scheduler_doorbell::SchedulerDoorbell>>,
}

impl DistInboxInner {
    fn new(
        identity_domain: VmIdentityDomain,
        doorbell: Option<std::sync::Arc<crate::scheduler_doorbell::SchedulerDoorbell>>,
    ) -> Self {
        Self {
            identity_domain,
            queue: Mutex::new(VecDeque::new()),
            queued: AtomicUsize::new(0),
            doorbell,
        }
    }

    fn ring(&self) {
        if let Some(doorbell) = &self.doorbell {
            doorbell.ring();
        }
    }
}

/// The local completion owner of an outbound distribution monitor.
///
/// Ordinary BEAM monitors deliver `DOWN` to a process. An off-VM Rust call
/// instead completes a channel alias keyed by the same monitor reference. The
/// peer connection records this distinction; the dist inbox carries it beside
/// the ordinary monitor-exit event without inventing a local process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DistMonitorRecipient {
    /// Deliver through the ordinary process monitor path.
    Process(Pid),
    /// Complete the off-VM channel alias keyed by the monitor ref.
    ChannelAlias,
}

/// The cause of a remote node going down, at this crate's resolution.
///
/// Mirrors `dreamvm_distribution::NodeDownCause` without depending on it. Two
/// distinct atoms hang off each variant:
///
/// - The **local link/monitor exit reason** ([`exit_reason_atom`]),
///   delivered as `{'EXIT', Pid, Reason}` / `{'DOWN', ..., Reason}`
///   to processes linked to / monitoring a pid on the dead peer.
///   Always `noconnection`. OTP's connection-down teardown hardcodes
///   it for both signal kinds -- `monitor_connection_down` sends
///   `am_noconnection` and `link_connection_down` calls
///   `erts_proc_sig_send_link_exit_noconnection` -- so this atom
///   distinguishes no cause at all, not a tick timeout and not a
///   forced disconnect.
///
/// - The **`monitor_nodes` `nodedown_reason` info-field**
///   ([`nodedown_reason_atom`]), delivered inside `{nodedown, Node,
///   Info}` to subscribers who asked for it. Here OTP does
///   distinguish: `disconnect` for an operator-forced
///   `erlang:disconnect_node/1`, `connection_closed` for a passive
///   drop, `net_tick_timeout` / `send_net_tick_failed` for the tick
///   causes.
///
/// | variant            | exit reason        | nodedown_reason      |
/// |--------------------|--------------------|----------------------|
/// | `Disconnect`       | `noconnection`     | `disconnect`         |
/// | `ConnectionClosed` | `noconnection`     | `connection_closed`  |
/// | `NetTickTimeout`   | `noconnection`     | `net_tick_timeout`   |
/// | `SendNetTickFailed`| `noconnection`     | `send_net_tick_failed`|
/// | `BadFrame`         | `noconnection`     | `connection_closed`  |
///
/// OTP references: the `net_kernel` `nodedown_reasons` documentation
/// (`disconnect` for forced close, `connection_closed` for a passive close)
/// and `disconnect_ctrlr` (`exit(Ctrlr, disconnect)`), plus
/// `monitor_connection_down` / `link_connection_down` in
/// `erts_do_net_exits`'s cleanup, which supply the exit reason.
///
/// [`exit_reason_atom`]: Self::exit_reason_atom
/// [`nodedown_reason_atom`]: Self::nodedown_reason_atom
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DistInboxNodeDownCause {
    /// Operator-forced `erlang:disconnect_node/1`. Local exit reason:
    /// `noconnection`; `nodedown_reason`: `disconnect`.
    Disconnect,
    /// Peer closed the connection (EOF / reset / undecodable frame).
    /// Local exit reason: `noconnection`; `nodedown_reason`:
    /// `connection_closed`.
    ConnectionClosed,
    /// No keepalive traffic within `net_ticktime`. Local exit reason:
    /// `noconnection`; `nodedown_reason`: `net_tick_timeout`.
    NetTickTimeout,
    /// Sending a keepalive tick failed. Local exit reason:
    /// `noconnection`; `nodedown_reason`: `send_net_tick_failed`.
    SendNetTickFailed,
    /// erly surfaced a fatal `BadFrame`. Folds to `noconnection` /
    /// `connection_closed`.
    BadFrame,
}

impl DistInboxNodeDownCause {
    /// The local link/monitor exit-reason atom name for this cause.
    ///
    /// Always `noconnection`. OTP's connection-down cleanup does not
    /// carry the cause into either signal: `monitor_connection_down`
    /// sends `am_noconnection` unconditionally and
    /// `link_connection_down` calls
    /// `erts_proc_sig_send_link_exit_noconnection`, which hardcodes the
    /// same atom. Only the `nodedown_reason` info-field distinguishes a
    /// tick timeout, a forced disconnect, and a passive drop.
    pub fn exit_reason_atom(self) -> &'static str {
        match self {
            Self::NetTickTimeout
            | Self::Disconnect
            | Self::ConnectionClosed
            | Self::SendNetTickFailed
            | Self::BadFrame => "noconnection",
        }
    }

    /// The `monitor_nodes` `nodedown_reason` info-field atom name.
    ///
    /// Distinct from [`exit_reason_atom`]: OTP reports `disconnect`
    /// for an explicit `erlang:disconnect_node/1` but `connection_closed`
    /// for a passive drop, even though both deliver `noconnection` to
    /// links/monitors. See `net_kernel.erl` `m:net_kernel#nodedown_reasons`.
    ///
    /// [`exit_reason_atom`]: Self::exit_reason_atom
    pub fn nodedown_reason_atom(self) -> &'static str {
        match self {
            Self::Disconnect => "disconnect",
            Self::NetTickTimeout => "net_tick_timeout",
            Self::SendNetTickFailed => "send_net_tick_failed",
            Self::ConnectionClosed | Self::BadFrame => "connection_closed",
        }
    }
}

/// An inbound event queued by the dist coordinator for the scheduler to apply.
///
/// ETF conversion and identity-domain classification happen on the dist side
/// before push; the scheduler receives ready-to-apply values. The default build
/// detaches term payloads before enqueue. The selected message variants retain
/// one `OwnedMessageEnvelope` until destination import. Exit reasons are then
/// converted to the process layer's `ExitReason`, keeping `DistEvent` free of
/// any dependency on that higher crate.
#[derive(Debug, Clone)]
pub enum DistEvent {
    /// Completion of the original ordinary native-fiber distribution send.
    /// The producer publishes this after the frame's busy notifications.
    NativeFiberSendComplete {
        /// Exact original VM-owned sender.
        sender: Pid,
        /// Non-reusable original send operation reference.
        receipt: Ref,
        /// Whether the frame was admitted, rather than rejected before enqueue.
        admitted: bool,
    },
    /// An auto-connect failed before the peer ever joined the node pool.
    ///
    /// Only `monitor_node` watches receive a DOWN. Global node subscriptions,
    /// established relationships, and the native net_kernel host see no node
    /// departure for a connection that never existed.
    MonitorNodeConnectFailed {
        /// The node whose pending dial failed.
        node: NodeName,
        /// The primary routes this watch-only event to scheduler siblings.
        primary: bool,
    },
    /// A message sent to a local process from a remote peer.
    ///
    /// `trace_token` is `Some` when the sender used `DOP_SEND_TT` or
    /// `DOP_SEND_SENDER_TT` (the token-carrying variants). The apply
    /// path (`apply_events_to_table`) attaches it to the message envelope
    /// via `deliver_external_with_token` so the receiver can install it
    /// on `remove_message`, matching OTP's `ERL_MESSAGE_TOKEN` mechanism.
    ///
    /// Carried as a detached DREAM term (a 5-tuple `{Flags, Label, Serial,
    /// Sender, LastCnt}`) rather than the process layer's `SeqTraceToken`
    /// type to avoid an upward dependency. The apply path converts it via
    /// `SeqTraceToken::try_from_term`. This mirrors the pattern for exit
    /// reasons in [`DistEvent::Exit`].
    ///
    /// OTP reference: the `DOP_SEND_TT` / `DOP_SEND_SENDER_TT` decode path
    /// reads `token = tuple[4]` and passes it to `erts_queue_dist_message` as
    /// the `token` argument.
    Send {
        /// The local destination pid.
        to: Pid,
        /// The message term, already converted from ETF.
        /// Seq-trace token from the remote sender, raw 5-tuple term, if any.
        /// Complete immutable payload and typed token retained after decode.
        message: OwnedMessageEnvelope,
    },
    /// An exit signal arriving from a remote peer, either a direct
    /// `EXIT` or a link propagation.
    ///
    /// `reason` is detached; the scheduler materializes and converts it to
    /// `ExitReason` before applying it to the resident.
    ///
    /// `trace_token` is `Some` when the wire opcode was `DOP_EXIT_TT` (op 13)
    /// or `DOP_EXIT2_TT` (op 18). Carried as a detached DREAM term (a 5-tuple
    /// `{Flags, Label, Serial, Sender, LastCnt}`) for the same separation
    /// reason as `DistEvent::Send`.
    ///
    /// OTP reference: the `DOP_EXIT_TT` (op 13) decode reads `token = tuple[4]`
    /// and `reason = tuple[5]` (5-tuple `{13, From, To, Token, Reason}`). The
    /// token is installed on the receiving process when the exit signal is
    /// converted to a `{'EXIT', From, Reason}` message (trap_exit processes
    /// only), matching the `ERL_MESSAGE_TOKEN` install path.
    Exit {
        /// The local target pid.
        to: Pid,
        /// The remote sender pid.
        from: Pid,
        /// Detached exit reason; scheduler converts to `ExitReason`.
        /// Compiled reason and typed token retained until destination import.
        envelope: SelectedEtfExitEnvelope,
        /// `true` if propagated over a link (OTP `EXIT2`); `false`
        /// for a direct `EXIT` (not via link).
        link_exit: bool,
    },
    /// A remote node established a link to a local process.
    Link {
        /// The local pid that is the link target.
        to: Pid,
        /// The remote pid that initiated the link.
        from: Pid,
    },
    /// A remote node unlinked from a local process (OTP `UNLINK_ID`).
    Unlink {
        /// The local pid that was linked.
        to: Pid,
        /// The remote pid that is unlinking.
        from: Pid,
        /// The OTP `UNLINK_ID` correlation id.
        id: u64,
    },
    /// A remote node acknowledged a local-initiated unlink (OTP
    /// `UNLINK_ID_ACK`). The local initiator (`to`) drains this as
    /// `Signal::UnlinkAck`, which removes `from` from its `links` set iff the
    /// `id` matches the pending `links_unlinking` entry.
    ///
    /// OTP reference: the `DOP_UNLINK_ID_ACK` decode path; the initiator-side
    /// removal runs in the unlink-ack signal handling.
    UnlinkAck {
        /// The local pid that initiated the unlink (receives the ack).
        to: Pid,
        /// The remote pid that is acknowledging.
        from: Pid,
        /// The OTP `UNLINK_ID` correlation id being acknowledged.
        id: u64,
    },
    /// A remote process requested a monitor on a local pid.
    MonitorP {
        /// Peer connection that carried the request.
        peer_node: NodeName,
        /// The local pid being monitored.
        to: Pid,
        /// The monitor reference.
        ref_: Ref,
        /// The remote pid requesting the monitor.
        by: Pid,
    },
    /// A remote process demonitored a local pid.
    DemonitorP {
        /// The local pid that was monitored.
        to: Pid,
        /// The monitor reference to remove.
        ref_: Ref,
    },
    /// A `DOWN` signal for a monitor held by a local process.
    ///
    /// `reason` is detached; the scheduler materializes and converts it.
    MonitorPExit {
        /// The connection-classified local completion owner.
        recipient: DistMonitorRecipient,
        /// The monitor reference.
        ref_: Ref,
        /// The remote object that was monitored.
        ///
        /// Name targets remain names on the distribution wire. The scheduler
        /// combines the name with the origin monitor's stored node to build
        /// the OTP `{Name, Node}` DOWN object.
        from: DistMonitorObject,
        /// Detached exit reason; scheduler converts to `ExitReason`.
        /// Compiled reason retained until destination import.
        reason: SelectedEtfExitReason,
    },
    /// A message sent to a *registered name* on the local node from a remote
    /// peer (`DOP_REG_SEND` op 6 / `DOP_REG_SEND_TT` op 16).
    ///
    /// Carries the registered name as a raw string so the scheduler can look
    /// it up in its atom and name authorities without requiring a
    /// pre-interned `AtomIndex`. The scheduler resolves the name, finds the
    /// local pid, and delivers the message, matching OTP's
    /// `erts_whereis_process` path in the `DOP_REG_SEND` handler.
    ///
    /// `trace_token` is `Some` when the sender used `DOP_REG_SEND_TT` (op 16,
    /// the token-carrying variant). The apply path attaches it to the message
    /// envelope via `deliver_external_with_token`, matching OTP's
    /// `erts_queue_dist_message(..., token, ...)` call in the `DOP_REG_SEND_TT`
    /// handler: `token = tuple[5]`.
    ///
    /// Carried as a detached DREAM term (a 5-tuple `{Flags, Label, Serial,
    /// Sender, LastCnt}`) for the same separation reason as
    /// `DistEvent::Send`.
    ///
    /// A name that does not resolve to a live process is silently dropped per
    /// OTP (the same policy as the existing `route_message::RegSend` arm).
    RegSend {
        /// The registered name on the local node (e.g. `"pg"`).
        to_name: String,
        /// The message term, already converted from ETF.
        /// Seq-trace token from the remote sender, raw 5-tuple term, if any.
        ///
        /// `Some` when the wire opcode was `DOP_REG_SEND_TT` (op 16); `None`
        /// for plain `DOP_REG_SEND` (op 6). OTP reference: the `DOP_REG_SEND_TT`
        /// handler reads `token = tuple[5]`, then passes it to
        /// `erts_queue_dist_message`.
        /// Complete immutable payload and typed token retained after decode.
        message: OwnedMessageEnvelope,
    },
    /// A previously-down (or new) remote node became reachable.
    NodeUp {
        /// The node name that came up.
        node: NodeName,
        /// The per-peer distribution connection id, when known.
        ///
        /// OTP's `monitor_nodes` MAP subscribers receive a `connection_id`
        /// key in the nodeup Info map (`#{connection_id => CId, ...}`); the
        /// emulator sources it from `dep->connection_id` via
        /// `send_nodes_mon_msgs`. DREAM threads the node
        /// coordinator's per-peer `connection_id` through here so the
        /// scheduler drain can populate that key. `None` maps to OTP's
        /// `am_undefined` (the emulator uses `~0` mapped to `undefined` when no
        /// connection id is available), which keeps the test producers and
        /// host-runtime synthetic events consistent.
        connection_id: Option<u64>,
        /// Whether the peer connected as a HIDDEN node (did not negotiate
        /// `DFLAG_PUBLISHED`). Drives the `monitor_nodes` per-subscription
        /// `node_type` filter and the reported `node_type` Info value: a
        /// `visible`-only subscriber must not see a hidden node's nodeup, and
        /// an `all` subscriber's Info reports `hidden` for it. OTP source:
        /// `send_nodes_mon_msgs`, where the `type` argument is `am_visible` or
        /// `am_hidden` per the peer's dist entry.
        is_hidden: bool,
    },

    /// Scheduler-local half of node-up observer delivery.
    ///
    /// The primary scheduler derives this from [`Self::NodeUp`] and sends it
    /// to every sibling. Each shard visits its own `monitor_nodes`
    /// subscribers, while `net_kernel` notification remains primary-owned.
    NodeUpShard {
        /// The node name that came up.
        node: NodeName,
        /// The per-peer distribution connection id, when known.
        connection_id: Option<u64>,
        /// Whether the peer connected as a hidden node.
        is_hidden: bool,
    },
    /// A `DOP_GROUP_LEADER` control message: set a local process's group leader.
    ///
    /// Delivered by a remote peer via `DOP_GROUP_LEADER` (opcode 7).  When the
    /// scheduler applies this event it sets `process.group_leader = Some(leader)`
    /// on the target process. If `to` is not in the local resident Store the
    /// event is silently dropped (matching OTP's `erts_proc_sig_send_group_leader`
    /// which enqueues the signal and discards it when the target process is gone).
    ///
    /// OTP reference: the `DOP_GROUP_LEADER` handler, where `from = tuple[2]`
    /// is the leader and `to = tuple[3]` is the member.
    SetGroupLeader {
        /// The local process whose group leader is being updated.
        to: Pid,
        /// The new group leader pid.
        leader: Pid,
    },

    /// A `DOP_MONITOR_P` control message targeting a *registered name* on the
    /// local node (rather than a pid).
    ///
    /// `collect_dist_events` cannot resolve the name because it has no access
    /// to ProcessState. It defers the resolution to the scheduler's drain
    /// path: `apply_dist_events` resolves `name` via `whereis_name`, and then
    /// either delivers `Signal::Monitor` to the found pid or synthesises a
    /// `noproc` reply.
    ///
    /// OTP reference: the `DOP_MONITOR_P` handler, `is_atom(watched)` branch.
    MonitorPName {
        /// Peer connection that carried the request.
        peer_node: NodeName,
        /// The registered name to resolve (atom string).
        name: String,
        /// The monitor reference.
        ref_: Ref,
        /// The remote pid requesting the monitor (the watcher).
        by: Pid,
    },

    /// An exit signal targeting a *registered name* on the local node, carried
    /// over `DOP_ALTACT_SIG_SEND` (opcode 37) with the `EXIT` and `NAME` flag
    /// bits (OTP 28+, `DFLAG_ALTACT_SIG`).
    ///
    /// `collect_dist_events` cannot resolve the name because it has no access to
    /// ProcessState. The scheduler drain resolves `name` via `whereis_name`
    /// and, if it names a live local pid, pushes a direct (`exit/2`-style, not
    /// link-propagated) `Signal::Exit`.  If the name does not resolve to a live
    /// local pid the signal is silently dropped, matching OTP, which resolves
    /// the name with `erts_whereis_name_to_id` and drops the message when the
    /// result is not an internal pid (no noproc reply for an ALTACT name exit).
    ///
    /// `reason` is detached after conversion from ETF at collect time;
    /// the scheduler converts it to `ExitReason` before applying.
    ///
    /// OTP reference: the `DOP_ALTACT_SIG_SEND` handler,
    /// `ERTS_DOP_ALTACT_SIG_FLG_NAME` routes to `erts_whereis_name_to_id`, then
    /// the `ERTS_DOP_ALTACT_SIG_FLG_EXIT` branch routes to
    /// `erts_proc_sig_send_dist_exit`.
    RegExit {
        /// The registered name to resolve (atom string).
        name: String,
        /// The remote sender pid (the `from` of the exit).
        from: Pid,
        /// Detached exit reason; the scheduler converts to `ExitReason`.
        /// Compiled reason and typed token retained until destination import.
        envelope: SelectedEtfExitEnvelope,
    },

    /// An exit signal targeting a *process alias* on the local node, carried over
    /// `DOP_ALTACT_SIG_SEND` (opcode 37) with the `EXIT` + `ALIAS` flag bits
    /// (OTP 28+, `DFLAG_ALTACT_SIG`).
    ///
    /// `collect_dist_events` carries the alias `Ref` through; the scheduler
    /// drain resolves it in ProcessState's alias authority to the owning pid and
    /// pushes a direct (not link-propagated) `Signal::Exit`.  A deregistered /
    /// unaliased ref is a no-op, matching OTP, which passes the ref to
    /// `erts_proc_sig_send_dist_exit` and resolves the owner at delivery time.
    ///
    /// `reason` is detached after conversion from ETF at collect time;
    /// the scheduler converts it to `ExitReason` before applying.
    ///
    /// OTP reference: the `DOP_ALTACT_SIG_SEND` handler,
    /// `ERTS_DOP_ALTACT_SIG_FLG_ALIAS` keeps `to` a ref; the `EXIT` branch
    /// routes to `erts_proc_sig_send_dist_exit`, which resolves the alias
    /// owner.
    AliasExit {
        /// The process alias reference on the local node.
        alias: Ref,
        /// The remote sender pid (the `from` of the exit).
        from: Pid,
        /// Detached exit reason; the scheduler converts to `ExitReason`.
        /// Compiled reason and typed token retained until destination import.
        envelope: SelectedEtfExitEnvelope,
        /// EEP-76 wire priority flag (`ERTS_DOP_ALTACT_SIG_FLG_PRIO`), carried
        /// verbatim from the inbound `DOP_ALTACT_SIG_SEND` exit. The drain
        /// honours it only when the resolved alias is itself an active priority
        /// alias (OTP's receiver-side `prio & ERTS_ML_FLG_PRIO_ALIAS` gate),
        /// the exit-signal analogue of the [`DistEvent::AliasSend`] `priority`
        /// field.
        priority: bool,
    },

    /// A `DOP_DEMONITOR_P` control message targeting a *registered name* on the
    /// local node (rather than a pid).
    ///
    /// `collect_dist_events` cannot resolve the name because it has no access to
    /// ProcessState. The scheduler drain resolves `name` via `whereis_name`
    /// and, if it names a live local pid, removes the matching `monitors_in`
    /// entry (keyed by `ref`) on that process, the same removal the pid-target
    /// [`DistEvent::DemonitorP`] performs.  An unresolved name is a no-op.
    ///
    /// OTP reference: the `DOP_DEMONITOR_P` handler, `is_atom(watched)` branch,
    /// which looks up the name-keyed monitor by ref and deletes it.
    DemonitorPName {
        /// Peer connection that carried the request.
        peer_node: NodeName,
        /// The registered name to resolve (atom string).
        name: String,
        /// The monitor reference to remove.
        ref_: Ref,
    },

    /// A message sent to a local process via its process alias (`DOP_ALIAS_SEND`,
    /// opcode 33 / `DOP_ALIAS_SEND_TT`, opcode 34).
    ///
    /// The alias is a [`Ref`] that was previously registered in the local
    /// ProcessState's alias authority by `erlang:alias/1` or `erlang:monitor/3`
    /// with the `{alias, ...}` option (OTP 24+).  At apply time the ref is
    /// resolved to the owning pid and the message is delivered.  If no alias
    /// entry is found (alias was demonitored or unaliased) the message is
    /// silently dropped, matching OTP `erts_proc_sig_send_alias_msg` behaviour.
    ///
    /// OTP reference: the `DOP_ALIAS_SEND` receive handler.
    /// Wire shape (op 33): `{33, FromPid, AliasRef}` plus payload;
    /// op 34 (`DOP_ALIAS_SEND_TT`) is the 4-tuple `{34, FromPid, AliasRef,
    /// Token}`.
    AliasSend {
        /// The process alias reference on the local node.
        alias: Ref,
        /// The message payload, already converted from ETF.
        /// EEP-76 priority flag. `true` only when the message arrived via
        /// `DOP_ALTACT_SIG_SEND` (op 37) with the `ERTS_DOP_ALTACT_SIG_FLG_PRIO`
        /// bit set. The apply site delivers it as a priority message only when
        /// the resolved alias is also an active priority alias
        /// (`erlang:alias([priority])`), matching OTP's receiver-side gate
        /// `prio & (flags & ERTS_ML_FLG_PRIO_ALIAS)` in `erl_proc_sig_queue`.
        /// Always `false` for the legacy `DOP_ALIAS_SEND` (op 33/34), which has
        /// no priority form on the wire.
        /// Seq-trace token from the remote sender, raw 5-tuple term, if any.
        ///
        /// `Some` when the wire opcode was `DOP_ALIAS_SEND_TT` (op 34,
        /// `token = tuple[4]`) or `DOP_ALTACT_SIG_SEND` (op 37) with the
        /// `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` bit set. `None` for the plain
        /// `DOP_ALIAS_SEND` (op 33) and for an op-37 send without the TOKEN
        /// bit, both of which OTP queues with a `NIL` token.
        ///
        /// An alias send is a USER message, so the receiver INSTALLs a carried
        /// token and RESETs on a tokenless one -- it never preserves. The apply
        /// path routes this through `deliver_external_alias`, the alias
        /// counterpart of `DistEvent::Send`'s
        /// `deliver_external_user`.
        ///
        /// OTP reference: `dist.c` `case DOP_ALIAS_SEND_TT` reads
        /// `token = tuple[4]`, and the `DOP_ALTACT_SIG_SEND` arm reads
        /// `token = tuple[5]` under the TOKEN flag; both hand it to
        /// `erts_proc_sig_send_dist_altact_msg(from, to, edep, ede_hfrag,
        /// token, prio)`.
        /// Complete immutable payload, typed token, and wire-priority intent.
        message: OwnedMessageEnvelope,
    },

    /// A remote node requested a spawn on this node (`DOP_SPAWN_REQUEST`, op 29/30).
    ///
    /// The local node must spawn the process and reply via `DOP_SPAWN_REPLY`.
    /// Produced by `collect_dist_events`; consumed by `apply_events_to_table`
    /// which spawns the process and parks a `DOP_SPAWN_REPLY` in
    /// `ApplyOutcome::replies`.
    ///
    /// OTP reference: the `DOP_SPAWN_REQUEST` receive path.
    SpawnRequest {
        /// Peer connection that carried the request.
        ///
        /// Reply and relationship bookkeeping must use this connection, not
        /// infer a route from the semantic `from` pid.
        peer_node: NodeName,
        /// Correlation reference to include in the reply.
        request_id: Ref,
        /// The requesting process pid (receives the reply).
        from: Pid,
        /// The group leader for the new process.
        group_leader: Pid,
        /// Module to spawn.
        /// Function to spawn.
        /// Arity of the function.
        /// Detached argument list (already converted from ETF).
        /// Detached wire `Opts` list, verbatim (already converted from ETF).
        ///
        /// Carried whole rather than pre-reduced to link/monitor booleans
        /// because the receiver validates a CLOSED set and answers `badopt`
        /// for anything outside it -- a decision that needs every element,
        /// including the ones this node does not act on. `link` and `monitor`
        /// map to OTP's `SPO_LINK` / `SPO_MONITOR` and to reply flag bits 0
        /// and 1 (`ERTS_DIST_SPAWN_FLAG_LINK` / `_MONITOR`); the rest feed
        /// `erl_create_process`'s `ErlSpawnOpts`.
        ///
        /// OTP: `erts_parse_spawn_opts(&so, opts, NULL, 0)` at `dist.c:2930`.
        /// Canonical selected request or its exact reply-producing rejection.
        request: SelectedInboundDistSpawnRequest,
        /// Original traced request roles, including reply-producing rejections.
        trace: Option<SelectedInboundDistSpawnTrace>,
    },

    /// A selected inbound spawn reply could not become wire-visible because
    /// its exact peer disappeared before frame installation.
    ///
    /// The child was already published locally with private link/monitor
    /// halves. Its owner consumes this durable event before the reply FIFO head
    /// retires and removes only those unconfirmed relationship halves.
    SpawnRequestReplyLost {
        /// Published child whose unconfirmed relationships must be removed.
        child: Pid,
        /// Remote requester named by the failed reply.
        remote_parent: Pid,
        /// Exact spawn request reference used as the monitor identity.
        request_id: Ref,
        /// Whether an unconfirmed child-side link was installed.
        link: bool,
        /// Whether an unconfirmed child-side monitor was installed.
        monitor: bool,
    },

    /// A spawn reply arrived from a remote node (`DOP_SPAWN_REPLY`, op 31/32).
    ///
    /// Delivers `{spawn_reply, Ref, ok, Pid}` or `{spawn_reply, Ref, error,
    /// Reason}` to the waiting local process. Produced by
    /// `collect_dist_events`; consumed by `apply_events_to_table`.
    ///
    /// OTP reference: the `DOP_SPAWN_REPLY` receive path.
    SpawnReply {
        /// The local process that is waiting for the reply.
        to: Pid,
        /// The correlation reference from the original spawn request.
        request_id: Ref,
        /// `true` if the spawn succeeded; `false` on error.
        ok: bool,
        /// On success: the new process's pid. On error: not meaningful (zero).
        pid: Pid,
        /// On error: the error reason atom name. Empty on success.
        error_reason: String,
        /// Whether the reply's `ERTS_DIST_SPAWN_FLAG_LINK` bit is set: the
        /// target established the requested link to the new child.
        link: bool,
        /// Whether the reply's `ERTS_DIST_SPAWN_FLAG_MONITOR` bit is set: the
        /// target node established the requested monitor on the new child.
        ///
        /// The initiator uses this to install the local origin monitor
        /// (`monitors_out[spawn_ref] = child`) that the reverse
        /// `DOP_MONITOR_P_EXIT` Down is gated on. OTP creates this monitor
        /// optimistically at `dist_spawn_request` time (as `am_pending`) and the
        /// spawn_reply confirms or points it at the child; DREAM installs it on
        /// the confirming reply. Bit 1 of the spawn flags.
        monitor: bool,
        /// Original reply token for the requester's atomic mailbox insertion.
        trace_token: Option<crate::SelectedEtfSeqTraceToken>,
    },

    /// Scheduler-local half of a node-down cleanup.
    ///
    /// The primary scheduler derives this from [`Self::NodeDown`] after routing
    /// the connection's link and monitor snapshot as pid-targeted events. Every
    /// shard uses it to retire unpublished work, resolve distributed-spawn
    /// requests, and notify its own `monitor_nodes` subscribers. The primary
    /// retains the connection's exact link and monitor snapshot.
    NodeDownShard {
        /// The peer whose scheduler-owned state can no longer complete.
        node: NodeName,
        /// Exact displaced connection incarnation, absent for synthetic events.
        connection_epoch: Option<dreamvm_term::VmNodeConnectionEpoch>,
        /// The disconnect cause used for process exits and observer messages.
        cause: DistInboxNodeDownCause,
        /// Whether the disconnected peer was hidden.
        is_hidden: bool,
        /// Whether this was an observable node departure rather than a
        /// physical-connection replacement.
        notify_node_observers: bool,
    },

    /// A local process crossed a peer's `+zdbbl` distribution output-queue busy
    /// limit and (in OTP) suspends until the queue drains.
    ///
    /// Pushed by the distribution coordinator when
    /// `PeerConnection::take_busy_dist_suspends` reports a sender that drove the
    /// peer's outbound queue over `erlang:system_info(dist_buf_busy_limit)`
    /// (`+zdbbl`). The scheduler's `apply_dist_events` delivers `{monitor,
    /// SusPid, busy_dist_port, DistPort}` to the `system_monitor` process when
    /// the `busy_dist_port` flag is set, mirroring the `busy_port` (local port)
    /// drain that fires from `PortTable::take_busy_suspends`.
    ///
    /// OTP reference: `monitor_busy_dist_port(ctx->c_p, cid)` on the busy
    /// up-crossing, and `monitor_generic(p, am_busy_dist_port, spec)` which
    /// builds `TUPLE4(am_monitor, p->common.id, am_busy_dist_port, cid)`, where
    /// `cid` is the distribution controller port (`DistPort`).
    BusyDistPort {
        /// The local process that crossed the busy limit (`ctx->c_p`).
        sus_pid: Pid,
        /// The distribution controller port for the peer (`cid`), reported as
        /// the `Port` element of the monitor tuple.
        dist_port: Port,
    },

    /// A local process must be TRULY suspended (parked off the run queue) because
    /// it drove a peer's outbound distribution queue over `+zdbbl` AND the queue
    /// STAYED busy (the accumulating-producer back-pressure path).
    ///
    /// The behavioral half of `busy_dist_port` back-pressure that [`Self::BusyDistPort`]
    /// (the `system_monitor` observability hook) does NOT carry: pushed by the
    /// distribution coordinator when `PeerConnection::take_busy_dist_parks`
    /// reports a sender whose frame crossed the busy limit under the accumulating
    /// producer (where the queue does not drain within the same send). The
    /// scheduler's drain suspends the resident on the busy distribution port,
    /// holding the sender off the run queue until a matching
    /// [`Self::ResumeDistSenders`] fires on the down-crossing.
    ///
    /// It is a SEPARATE event from [`Self::BusyDistPort`] because the two fire
    /// under different conditions: the monitor hook fires on every busy
    /// up-crossing regardless of flush model (harmless observability), whereas a
    /// real park is only safe when a later drain will resume it -- the
    /// synchronous-flush path (a single oversized frame that drains within the
    /// send) fires the monitor but must NOT park a sender that nothing would ever
    /// resume.
    ///
    /// OTP reference: `erts_suspend` suspends the sending process on the busy
    /// up-crossing.
    SuspendDistSender {
        /// The local process to suspend (`ctx->c_p`).
        sus_pid: Pid,
        /// The busy peer's distribution controller port to park the sender on.
        dist_port: Port,
    },

    /// Every local process parked on a peer's busy distribution port must resume
    /// because that peer's outbound queue drained below `+zdbbl / 2`.
    ///
    /// The down-crossing counterpart of [`Self::SuspendDistSender`]: pushed by
    /// the distribution coordinator when `PeerConnection::take_busy_dist_resumes`
    /// reports a peer whose queue drained below half the busy limit. The
    /// scheduler's drain resumes the residents parked on that port,
    /// which returns EVERY sender parked on that port to the run queue at once.
    ///
    /// OTP reference: when `qsize < erts_dist_buf_busy_limit/2` the emulator
    /// calls `erts_resume_processes(get_suspended_on_de(dep))`.
    ResumeDistSenders {
        /// The peer's distribution controller port whose parked senders resume.
        dist_port: Port,
    },

    /// Scheduler-internal sibling shard of [`Self::ResumeDistSenders`].
    ///
    /// Only the selected primary creates this event. It prevents a sibling
    /// from recursively fanning the same down-crossing back across the set
    /// while preserving one durable FIFO front per scheduler.
    ResumeDistSendersShard {
        /// The peer's distribution controller port whose local parked senders
        /// resume on this scheduler.
        dist_port: Port,
    },

    /// A remote node went down.
    ///
    /// `link_pairs` lists local-remote pid pairs where a link existed,
    /// so the scheduler can synthesize EXIT signals for each pair.
    /// `local_monitors` retains the connection-classified recipient for each
    /// monitor so process and off-VM channel completions follow distinct paths.
    NodeDown {
        /// The node name that went down.
        node: NodeName,
        /// Exact displaced connection incarnation, absent for synthetic events.
        connection_epoch: Option<dreamvm_term::VmNodeConnectionEpoch>,
        /// The disconnect cause; maps to the OTP `nodedown_reason` atom.
        cause: DistInboxNodeDownCause,
        /// Whether the peer was a HIDDEN node (did not negotiate
        /// `DFLAG_PUBLISHED`). Drives the `monitor_nodes` per-subscription
        /// `node_type` filter and reported `node_type` Info on nodedown,
        /// mirroring the `NodeUp` field. OTP source: `send_nodes_mon_msgs`.
        is_hidden: bool,
        /// Whether node observers should receive an externally visible
        /// nodedown notification. Physical connection replacement uses
        /// `false`: it still retires connection-owned links and monitors, but
        /// the peer never left the node pool.
        notify_node_observers: bool,
        /// `(local_pid, remote_pid)` pairs with a live link.
        link_pairs: Vec<(Pid, Pid)>,
        /// `(recipient, ref, remote_watched_object)` triples.
        local_monitors: Vec<(DistMonitorRecipient, Ref, DistMonitorObject)>,
    },
}

/// The pid-or-registered-name object carried by a distributed process monitor.
///
/// Kept in this inbox rather than using the wire crate's `MonitorTarget`, so
/// scheduler delivery does not introduce an upward dependency on
/// `dreamvm-distribution`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DistMonitorObject {
    /// A process monitor placed directly on a pid.
    Pid(Pid),
    /// A process monitor placed on a registered name.
    Name(String),
}

/// Shared inner storage for the sender/receiver halves.
type Inner = Arc<DistInboxInner>;

/// Factory for creating a matched [`DistInboxSender`] / [`DistInboxReceiver`] pair.
///
/// The struct itself holds no state; callers construct a pair explicitly in
/// the receiving VM's identity domain.
pub struct DistInbox;

impl DistInbox {
    /// Create an inbox whose events enter `identity_domain`.
    ///
    /// Runtime-owned inboxes must use the same domain as their scheduler.
    #[must_use]
    pub fn new_in_domain(
        identity_domain: VmIdentityDomain,
    ) -> (DistInboxSender, DistInboxReceiver) {
        Self::new_with_doorbell(identity_domain, None)
    }

    /// Create a scheduler-bound inbox whose accepted events ring that home's
    /// slot-head doorbell.
    #[must_use]
    pub fn new_waking(
        identity_domain: VmIdentityDomain,
        doorbell: std::sync::Arc<crate::scheduler_doorbell::SchedulerDoorbell>,
    ) -> (DistInboxSender, DistInboxReceiver) {
        Self::new_with_doorbell(identity_domain, Some(doorbell))
    }

    fn new_with_doorbell(
        identity_domain: VmIdentityDomain,
        doorbell: Option<std::sync::Arc<crate::scheduler_doorbell::SchedulerDoorbell>>,
    ) -> (DistInboxSender, DistInboxReceiver) {
        let inner: Inner = Arc::new(DistInboxInner::new(identity_domain, doorbell));
        (
            DistInboxSender {
                inner: Arc::clone(&inner),
            },
            DistInboxReceiver { inner },
        )
    }
}

/// The producer half of a [`DistInbox`].
///
/// Held by the dist coordinator (or any dist-side task). Multiple clones may
/// push concurrently; each push holds the lock for one `VecDeque::push_back`
/// call.
#[derive(Clone)]
pub struct DistInboxSender {
    inner: Inner,
}

impl DistInboxSender {
    /// Borrow the destination VM identity for inbound event construction.
    #[doc(hidden)]
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.inner.identity_domain
    }

    /// Publish an ordered event cohort after reserving the entire queue extent.
    ///
    /// On refusal, `events` remains intact and no event is visible to the
    /// consumer. A successful call drains it in one critical section.
    ///
    /// # Errors
    ///
    /// Returns the allocation refusal before publishing any event.
    pub fn try_push_batch(
        &self,
        events: &mut Vec<DistEvent>,
    ) -> Result<(), std::collections::TryReserveError> {
        self.try_push_batch_with(events, || {})
    }

    /// Reserve the full cohort, commit source bookkeeping, then publish it.
    ///
    /// The callback cannot fail or reenter this inbox. All preparation and
    /// source reservations must finish before calling this method.
    ///
    /// # Errors
    ///
    /// Refusal leaves the cohort intact and never calls `commit`.
    #[doc(hidden)]
    pub fn try_push_batch_with(
        &self,
        events: &mut Vec<DistEvent>,
        commit: impl FnOnce(),
    ) -> Result<(), std::collections::TryReserveError> {
        {
            let mut queue = self
                .inner
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            queue.try_reserve(events.len())?;
            commit();
            queue.extend(events.drain(..));
            self.inner.queued.store(queue.len(), Ordering::Release);
            self.inner.ring();
        }
        Ok(())
    }

    /// Reserve one optional event, commit source bookkeeping, then publish it.
    ///
    /// An empty event still commits source bookkeeping under the inbox lock.
    /// Refusal leaves a present event in `event` and never calls `commit`.
    /// The callback cannot fail or reenter this inbox. Finish all preparation
    /// and source reservations before calling this method; a panic in `commit`
    /// does not roll back source state already changed by the callback.
    ///
    /// # Errors
    ///
    /// Returns queue allocation refusal before calling `commit`.
    #[doc(hidden)]
    pub fn try_push_option_with(
        &self,
        event: &mut Option<DistEvent>,
        commit: impl FnOnce(),
    ) -> Result<(), std::collections::TryReserveError> {
        let mut queue = self
            .inner
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let additional = usize::from(event.is_some());
        #[cfg(test)]
        let reservation = if additional != 0
            && DIST_INBOX_SINGLE_EVENT_RESERVATION_REFUSAL.with(|refusal| refusal.replace(false))
        {
            queue.try_reserve(usize::MAX)
        } else {
            queue.try_reserve(additional)
        };
        #[cfg(not(test))]
        let reservation = queue.try_reserve(additional);
        reservation?;
        commit();
        if let Some(event) = event.take() {
            queue.push_back(event);
        }
        self.inner.queued.store(queue.len(), Ordering::Release);
        self.inner.ring();
        Ok(())
    }

    /// Publish one original event after fallible queue admission.
    ///
    /// Refusal returns that exact event without making it visible.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn try_push_one(&self, event: DistEvent) -> Result<(), DistEvent> {
        let mut queue = self
            .inner
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if queue.try_reserve(1).is_err() {
            return Err(event);
        }
        queue.push_back(event);
        self.inner.queued.store(queue.len(), Ordering::Release);
        self.inner.ring();
        Ok(())
    }

    /// Enqueue one event.
    ///
    /// Never blocks beyond the time to acquire the lock. Lock contention is
    /// expected to be negligible: the consumer either withdraws one selected
    /// FIFO head or drains the default queue in one short critical section.
    ///
    /// The event is always enqueued -- never dropped, never blocked -- because
    /// it is framed protocol data; see `DistInboxInner` for why hard bounding
    /// lives upstream.
    pub fn push(&self, event: DistEvent) {
        let mut q = self
            .inner
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.push_back(event);
        self.inner.queued.store(q.len(), Ordering::Release);
        self.inner.ring();
    }
}

/// The consumer half of a [`DistInbox`].
///
/// Held by the scheduler. Called at slot entry, before resident dequeue.
#[derive(Clone)]
pub struct DistInboxReceiver {
    inner: Inner,
}

impl DistInboxReceiver {
    /// Drain all queued events in one lock acquisition.
    ///
    /// Uses `std::mem::take`, so the queue's buffer travels to the caller and
    /// the next `push` allocates a fresh one. This holds the lock for a pointer
    /// swap rather than for a per-event move, which is what the whole-buffer
    /// drain is for; it does not recycle the allocation. Returns an empty `Vec`
    /// if nothing is queued. Never blocks.
    pub fn drain(&self) -> Vec<DistEvent> {
        if self.inner.queued.load(Ordering::Acquire) == 0 {
            return Vec::new();
        }
        let mut queue = self
            .inner
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let events = std::mem::take(&mut *queue).into_iter().collect();
        self.inner.queued.store(queue.len(), Ordering::Release);
        events
    }

    /// Withdraw the exact FIFO head for selected scheduler settlement.
    ///
    /// The caller must either commit the event or restore it with
    /// [`Self::restore_front`]. Later events remain queued and cannot overtake
    /// a publication that needs destination capacity.
    #[doc(hidden)]
    pub fn take_front(&self) -> Option<DistEvent> {
        if self.inner.queued.load(Ordering::Acquire) == 0 {
            return None;
        }
        let mut queue = self
            .inner
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let event = queue.pop_front();
        self.inner.queued.store(queue.len(), Ordering::Release);
        event
    }

    /// Restore an uncommitted selected event to the exact FIFO head.
    ///
    /// A preceding [`Self::take_front`] leaves reusable deque capacity, so the
    /// restoration itself performs no semantic work and does not allocate.
    #[doc(hidden)]
    pub fn restore_front(&self, event: DistEvent) {
        let mut queue = self
            .inner
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        queue.push_front(event);
        self.inner.queued.store(queue.len(), Ordering::Release);
    }

    /// Returns `true` if no events are queued.
    ///
    /// Used by the daemon loop to gate the idle-poll sleep: if
    /// `is_empty()` the loop can sleep; if not, it should drive the
    /// scheduler immediately.
    pub fn is_empty(&self) -> bool {
        self.inner.queued.load(Ordering::Acquire) == 0
    }

    /// Current number of undrained events: the live inbox depth.
    pub fn depth(&self) -> usize {
        self.inner.queued.load(Ordering::Acquire)
    }

    /// Drain all queued events into an existing destination buffer.
    pub fn drain_into(&self, target: &mut Vec<DistEvent>) {
        target.extend(self.drain());
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    fn pid(n: u32) -> Pid {
        let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("atom");
        Pid::external(erly_symbols::Pid::new(node, n, 0, 0))
    }

    fn send_event(to_n: u32) -> DistEvent {
        DistEvent::Send {
            to: pid(to_n),
            message: OwnedMessageEnvelope::new(
                dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("hello")),
                crate::StagedToken::Preserve,
                false,
                crate::SelectedMessageFrom::Process(pid(0)),
            ),
        }
    }

    #[test]
    fn optional_event_admission_commits_before_fifo_publication() {
        let (tx, rx) = DistInbox::new_in_domain(VmIdentityDomain::new());
        tx.push(send_event(1));
        let mut event = Some(send_event(2));
        let committed = std::cell::Cell::new(false);

        tx.try_push_option_with(&mut event, || {
            assert_eq!(rx.depth(), 1, "the new event is not visible at commit");
            committed.set(true);
        })
        .expect("one queue slot is admitted");

        assert!(committed.get());
        assert!(event.is_none());
        assert_eq!(rx.depth(), 2);
        let events = rx.drain();
        assert!(matches!(&events[0], DistEvent::Send { to, .. } if to == &pid(1)));
        assert!(matches!(&events[1], DistEvent::Send { to, .. } if to == &pid(2)));
    }

    #[test]
    fn empty_optional_admission_commits_without_changing_queue() {
        let (tx, rx) = DistInbox::new_in_domain(VmIdentityDomain::new());
        tx.push(send_event(1));
        let mut event = None;
        let committed = std::cell::Cell::new(false);

        tx.try_push_option_with(&mut event, || {
            assert_eq!(rx.depth(), 1);
            committed.set(true);
        })
        .expect("empty admission has no queue capacity requirement");

        assert!(committed.get());
        assert!(event.is_none());
        assert_eq!(rx.depth(), 1);
        let events = rx.drain();
        assert!(matches!(events.as_slice(), [DistEvent::Send { to, .. }] if to == &pid(1)));
    }

    #[test]
    fn optional_event_refusal_keeps_event_and_skips_commit() {
        let (tx, rx) = DistInbox::new_in_domain(VmIdentityDomain::new());
        tx.push(send_event(1));
        let mut event = Some(send_event(2));
        let committed = std::cell::Cell::new(false);
        DIST_INBOX_SINGLE_EVENT_RESERVATION_REFUSAL.with(|refusal| refusal.set(true));

        let _refusal = tx
            .try_push_option_with(&mut event, || committed.set(true))
            .expect_err("injected queue reservation refusal");

        assert!(!committed.get());
        assert!(matches!(event.as_ref(), Some(DistEvent::Send { to, .. }) if to == &pid(2)));
        assert_eq!(rx.depth(), 1);
        let events = rx.drain();
        assert!(matches!(events.as_slice(), [DistEvent::Send { to, .. }] if to == &pid(1)));
    }

    /// push -> drain returns the one event that was pushed.
    #[test]
    fn push_then_drain_returns_one_event() {
        let (tx, rx) = DistInbox::new_in_domain(VmIdentityDomain::new());
        tx.push(send_event(1));
        let drained = rx.drain();
        assert_eq!(drained.len(), 1);
        assert!(matches!(drained[0], DistEvent::Send { .. }));
    }

    /// Selected settlement owns only the exact head and can restore it without
    /// allowing a later event to overtake a destination-capacity retry.
    #[test]
    fn selected_head_restore_preserves_fifo_order() {
        let (tx, rx) = DistInbox::new_in_domain(VmIdentityDomain::new());
        tx.push(send_event(1));
        tx.push(send_event(2));

        let first = rx.take_front().expect("first FIFO head");
        rx.restore_front(first);

        let events = rx.drain();
        let [
            DistEvent::Send { to: first, .. },
            DistEvent::Send { to: second, .. },
        ] = events.as_slice()
        else {
            panic!("restored queue must contain the two sends")
        };
        assert_eq!(first, &pid(1));
        assert_eq!(second, &pid(2));
    }

    /// push N events -> drain returns all N in FIFO order.
    #[test]
    fn push_n_drain_returns_n_fifo() {
        let (tx, rx) = DistInbox::new_in_domain(VmIdentityDomain::new());
        for i in 1..=5 {
            tx.push(send_event(i));
        }
        let drained = rx.drain();
        assert_eq!(drained.len(), 5);
        for (i, event) in drained.iter().enumerate() {
            let expected_n = (i + 1) as u32;
            match event {
                DistEvent::Send { to, .. } => {
                    assert_eq!(
                        to.to_erly().id(),
                        expected_n,
                        "FIFO order violated at index {i}"
                    );
                }
                _ => panic!("unexpected event variant"),
            }
        }
    }

    /// drain on an empty inbox returns an empty Vec.
    #[test]
    fn drain_on_empty_returns_empty() {
        let (_tx, rx) = DistInbox::new_in_domain(VmIdentityDomain::new());
        let drained = rx.drain();
        assert!(drained.is_empty());
    }

    /// is_empty returns true after drain.
    #[test]
    fn is_empty_true_after_drain() {
        let (tx, rx) = DistInbox::new_in_domain(VmIdentityDomain::new());
        tx.push(send_event(1));
        assert!(!rx.is_empty());
        rx.drain();
        assert!(rx.is_empty());
    }

    /// Multi-threaded smoke: spawned thread pushes 100 events; main
    /// thread drains and asserts all 100 arrive (ordering not guaranteed
    /// across a thread boundary, but all items must be present).
    #[test]
    fn multithreaded_push_drain_smoke() {
        let (tx, rx) = DistInbox::new_in_domain(VmIdentityDomain::new());
        let n = 100u32;
        let handle = std::thread::spawn(move || {
            for i in 1..=n {
                tx.push(send_event(i));
            }
        });
        handle.join().expect("thread panicked");
        let drained = rx.drain();
        assert_eq!(drained.len(), n as usize);
    }

    /// The inbox is unbounded: a flood past any depth retains every framed
    /// event, since dropping one would corrupt the peer's protocol state.
    #[test]
    fn flood_retains_every_event_without_dropping() {
        let (tx, rx) = DistInbox::new_in_domain(VmIdentityDomain::new());
        let n = 8192 + 512;
        for i in 0..n {
            tx.push(send_event((i % 1000) as u32 + 1));
        }
        assert_eq!(rx.depth(), n, "every pushed event is retained");
        assert_eq!(rx.drain().len(), n, "drain returns all flooded events");
        assert_eq!(rx.depth(), 0, "queue empty after drain");
    }

    /// DistInboxNodeDownCause::exit_reason_atom returns the correct OTP atom.
    ///
    /// Every cause folds to `noconnection`: a linked or monitoring process
    /// cannot tell them apart, because OTP's `monitor_connection_down` /
    /// `erts_proc_sig_send_link_exit_noconnection` hardcode that atom.
    #[test]
    fn node_down_cause_exit_reason_atoms() {
        assert_eq!(
            DistInboxNodeDownCause::NetTickTimeout.exit_reason_atom(),
            "noconnection"
        );
        assert_eq!(
            DistInboxNodeDownCause::ConnectionClosed.exit_reason_atom(),
            "noconnection"
        );
        assert_eq!(
            DistInboxNodeDownCause::SendNetTickFailed.exit_reason_atom(),
            "noconnection"
        );
        assert_eq!(
            DistInboxNodeDownCause::BadFrame.exit_reason_atom(),
            "noconnection"
        );
        // A forced disconnect still delivers `noconnection` to links/monitors --
        // the exit reason never distinguishes it from a passive drop.
        assert_eq!(
            DistInboxNodeDownCause::Disconnect.exit_reason_atom(),
            "noconnection"
        );
    }

    /// `nodedown_reason_atom` is the subscriber info-field atom, and it is the
    /// ONLY place a forced `disconnect` splits from a passive `connection_closed`
    /// (net_kernel.erl `m:net_kernel#nodedown_reasons`).
    #[test]
    fn node_down_cause_nodedown_reason_atoms() {
        assert_eq!(
            DistInboxNodeDownCause::Disconnect.nodedown_reason_atom(),
            "disconnect"
        );
        assert_eq!(
            DistInboxNodeDownCause::ConnectionClosed.nodedown_reason_atom(),
            "connection_closed"
        );
        assert_eq!(
            DistInboxNodeDownCause::BadFrame.nodedown_reason_atom(),
            "connection_closed"
        );
        assert_eq!(
            DistInboxNodeDownCause::NetTickTimeout.nodedown_reason_atom(),
            "net_tick_timeout"
        );
        assert_eq!(
            DistInboxNodeDownCause::SendNetTickFailed.nodedown_reason_atom(),
            "send_net_tick_failed"
        );
    }

    // -- Mutex poisoning ----------------------------------------------------
    //
    // A contained panic (BIF, native process, fiber) can land while a
    // scheduler holds one of this module's locks. `resilience.md` ("Mutex
    // poisoning") requires a later acquisition to recover rather than
    // re-raise: these critical sections are plain container operations, so
    // the guarded value still satisfies its own invariants. Resolving the
    // poison with `unwrap` would re-raise the contained panic on whatever
    // thread arrived next, often outside any `catch_unwind`.

    #[test]
    fn poisoned_queue_lock_does_not_disable_the_inbox() {
        let (tx, rx) = DistInbox::new_in_domain(VmIdentityDomain::new());

        let owner = tx.clone();
        assert!(
            std::thread::spawn(move || {
                let _guard = owner.inner.queue.lock().expect("queue lock");
                panic!("poison the dist queue");
            })
            .join()
            .is_err()
        );

        tx.push(send_event(1));
        assert_eq!(rx.drain().len(), 1);
        assert!(rx.is_empty());
    }
}
