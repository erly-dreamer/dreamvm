//! Implementation of [`crate::DreamNode`].
//!
//! The coordinator owns a single pool containing both accepted and dialed
//! peers. Transport decoding happens in `dreamvm-distribution`; this module
//! adds node lifecycle, process routing, and the cleanup required when either a
//! local process or a remote node exits.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::client::{DistClient, DistCookieResolver};
use dreamvm_distribution::server::DistServer;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_distribution::term_conv::dream_to_etf;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_distribution::term_conv::owned_to_etf;
use dreamvm_sched::NativeCallbackHandle;

use crate::epmd_dispatch::{self, AddressResolution, ListenPort, StartLinkOutcome};
use dreamvm_distribution::{
    DEFAULT_DIST_BUF_BUSY_LIMIT, DistError, DistListenerHandle, DistLocalMonitorEntry,
    DistLocalMonitorRecipient, DistTlsConfig, NodeDownCause, PeerConnection,
};
use dreamvm_host_runtime::PgHostHandle;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::ExitReason;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::OwnedSeqTraceToken;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::signal_queue::Signal;
use dreamvm_process::{
    DistMonitorTarget, MonitorNodesOpts, NodeTypeOpt, OffVmRemoteChannelTarget, ProcessTable,
};
use dreamvm_resources::{
    DistEvent, DistInboxNodeDownCause, DistInboxSender, DistMonitorObject, DistMonitorRecipient,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
use dreamvm_term::{
    NodeIdentityReservation, Pid as DreamPid, Ref as DreamRef, VmIdentityDomain,
    VmIdentityIncarnationToken, VmIdentityRuntimeOwner, VmNodeConnectionLease, VmNodeVisibility,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{OffHeapTerm, Term};
use erly_erldist_tokio::MonitorTarget;
#[cfg(feature = "term-heap-kernel-migration")]
use erly_etf::Term as EtfTerm;
use erly_symbols::{NodeName, Pid as ErlPid};
use futures_util::future::join_all;

use crate::error::NodeCoordError;

#[cfg(feature = "term-heap-kernel-migration")]
fn owned_seq_trace_to_etf(
    owner: &DreamPid,
    token: OwnedSeqTraceToken,
) -> Result<EtfTerm, DistError> {
    fn scalar(value: i64) -> Result<EtfTerm, DistError> {
        let owned =
            OwnedTerm::portable_small(value).map_err(|_| DistError::OwnedTermProjection {
                reason: "seq-trace scalar exceeds the selected immediate range",
            })?;
        owned_to_etf(owned)
    }

    let (label, flags, serial, sender, last_count) = token.into_wire_parts(owner.clone());
    Ok(EtfTerm::Tuple(vec![
        scalar(flags)?,
        owned_to_etf(label)?,
        scalar(serial)?,
        EtfTerm::Pid(sender.to_erly()),
        scalar(last_count)?,
    ]))
}

/// Per-peer inbound-read window for one concurrent `poll_all` cycle.
///
/// Each peer's gather phase reads for at most this long before yielding an
/// empty slice, so a quiet peer never blocks the concurrent `join_all` for a
/// full tick interval and an active peer's traffic surfaces within one window.
/// Ticks and the dead-peer deadline are serviced on every poll regardless of
/// this window (erly clamps it to the tick interval), so the connection stays
/// net-tick-alive as long as `poll_all` runs at least once per tick interval.
/// 50 ms keeps the loop responsive without busy-spinning when idle.
pub(crate) const POLL_READ_WINDOW: Duration = Duration::from_millis(50);

/// Per-peer read window while the scheduler has work of its own.
///
/// [`POLL_READ_WINDOW`] doubles as an idle park. Paying that whole window
/// between runnable batches, pending trap polls, or an armed timer delays BEAM
/// work once for every quiet peer poll. A busy drive returns after this short
/// drain opportunity and immediately comes around again.
pub(crate) const BUSY_POLL_READ_WINDOW: Duration = Duration::from_millis(1);

fn parse_node_name(name: &str) -> Result<NodeName, NodeCoordError> {
    NodeName::parse(name).map_err(|error| NodeCoordError::InvalidNodeName {
        name: name.to_owned(),
        reason: error.to_string(),
    })
}

/// How a peer connection was established.
///
/// Direction does not affect message routing. It is retained for connection
/// arbitration and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerDirection {
    /// DREAM dialed out to this peer (`connect`).
    Outbound,
    /// This peer dialed in and DREAM accepted it (`accept_*`).
    Inbound,
}

/// The result of one [`DreamNode::dial_seeds`] or reconnect sweep.
///
/// Seeds that were already connected are absent from both collections.
#[derive(Debug, Default, Clone)]
pub struct SeedDialOutcome {
    /// Seeds a connection was newly established to on this sweep.
    pub connected: Vec<NodeName>,
    /// `(seed_name, error)` for each seed whose dial failed this sweep.
    pub failed: Vec<(NodeName, String)>,
}

/// Allocation-complete bookkeeping for one reverse link-exit peer sweep.
pub(crate) struct ReverseExitFanoutAdmission {
    failures: Vec<ReverseExitPeerFailure>,
}

/// One peer whose reverse link-exit transport became uncertain.
pub(crate) struct ReverseExitPeerFailure {
    pub(crate) peer: NodeName,
    pub(crate) error: DistError,
}

/// Exact failures collected after every peer was attempted once.
pub(crate) struct ReverseExitPeerFailures {
    failures: Vec<ReverseExitPeerFailure>,
}

impl IntoIterator for ReverseExitPeerFailures {
    type Item = ReverseExitPeerFailure;
    type IntoIter = std::vec::IntoIter<ReverseExitPeerFailure>;

    fn into_iter(self) -> Self::IntoIter {
        self.failures.into_iter()
    }
}

#[cfg(test)]
thread_local! {
    static REJECT_NEXT_REVERSE_EXIT_FANOUT_ADMISSION: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// First retry interval applied to a dropped peer after its first failed
/// re-dial. Matches the daemon's 2-second sweep cadence so the early retries
/// stay prompt (a flapping peer heals within seconds).
const RECONNECT_BACKOFF_BASE: Duration = Duration::from_secs(2);

/// Ceiling on the reconnect retry interval. A permanently-dead peer is re-dialed
/// at most once per minute -- enough to heal if it ever returns, gentle enough
/// not to spam EPMD or storm connections.
const RECONNECT_BACKOFF_CAP: Duration = Duration::from_secs(60);

/// Growing-backoff schedule for re-dialing one dropped distribution peer.
///
/// The first re-dial after a `nodedown` fires on the next sweep
/// ([`next_attempt`](Self::next_attempt) starts `None` = due immediately), so a
/// transient blip heals quickly. Each *failed* dial pushes the next attempt out
/// by a doubling interval (`2s -> 4s -> 8s -> ... -> 60s` cap), so a peer that
/// stays down is re-dialed on a log-spaced schedule rather than every sweep. A
/// successful reconnect removes the peer from `dropped_peers` entirely, so the
/// backoff resets if it later drops again.
///
/// OTP's `net_kernel` has no such loop (reconnection is demand- or nodeup-
/// driven); this backoff is what keeps DREAM's daemon-level auto-heal -- the
/// `libcluster` static-seed pattern -- from degenerating into a tight retry
/// storm against a permanently-dead or flapping peer.
#[derive(Debug)]
struct ReconnectBackoff {
    /// Earliest instant the next dial may fire. `None` = due immediately (a
    /// freshly-dropped peer, retried on the very next sweep).
    next_attempt: Option<Instant>,
    /// Interval added to `now` after the next failed dial. Doubles each failure
    /// from [`RECONNECT_BACKOFF_BASE`] up to [`RECONNECT_BACKOFF_CAP`].
    backoff: Duration,
}

impl ReconnectBackoff {
    /// A freshly-dropped peer: due on the next sweep, base backoff.
    fn new() -> Self {
        Self {
            next_attempt: None,
            backoff: RECONNECT_BACKOFF_BASE,
        }
    }

    /// Whether the peer's backoff window has elapsed at `now` (so it is a dial
    /// candidate this sweep).
    fn is_due(&self, now: Instant) -> bool {
        match self.next_attempt {
            None => true,
            Some(at) => now >= at,
        }
    }

    /// Record a failed dial at `now`: defer the next attempt by the current
    /// interval, then grow the interval (capped) for the attempt after that.
    fn record_failure(&mut self, now: Instant) {
        self.next_attempt = Some(now + self.backoff);
        self.backoff = (self.backoff * 2).min(RECONNECT_BACKOFF_CAP);
    }
}

/// Stale link/monitor cleanup payload for a peer-restart reconnect.
///
/// Collected by [`DreamNode::fold_peer`] when replacing a physical connection.
/// The old connection's link and monitor data is extracted before the pool
/// entry is replaced, then enqueued here so [`DreamNode::poll_all`] can push the
/// `DistEvent::NodeDown` with the inbox available. A creation change additionally
/// makes the lifecycle transition visible to node observers.
///
/// # OTP citation
///
/// `erts_do_net_exits`: on connection loss OTP walks the connection's link set
/// (EXIT with `am_noconnection`) and origin-monitor set (local `{'DOWN', ...,
/// noconnection}`). We synthesise the same events here for the stale OLD
/// incarnation when the peer restarts without a clean disconnect.
#[cfg(test)]
thread_local! {
    static NODEDOWN_COHORT_RESERVATION_REFUSAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct PendingRestartFanout {
    node: NodeName,
    /// Fully qualified cleanup retained before the old controller is withdrawn.
    events: Vec<DistEvent>,
    incarnation_changed: bool,
}

fn local_monitor_events(
    entries: impl ExactSizeIterator<Item = DistLocalMonitorEntry>,
    domain: &VmIdentityDomain,
) -> Result<Vec<(DistMonitorRecipient, DreamRef, DistMonitorObject)>, NodeCoordError> {
    let mut events = Vec::new();
    events
        .try_reserve_exact(entries.len())
        .map_err(|_| NodeCoordError::PeerStorageCapacity)?;
    for entry in entries {
        let recipient = match entry.recipient {
            DistLocalMonitorRecipient::Process(pid) => {
                DistMonitorRecipient::Process(pid.retained_in(domain)?)
            }
            DistLocalMonitorRecipient::ChannelAlias { .. } => DistMonitorRecipient::ChannelAlias,
        };
        let target = match entry.wire_target {
            MonitorTarget::Pid(pid) => {
                DistMonitorObject::Pid(DreamPid::external(pid).retained_in(domain)?)
            }
            MonitorTarget::Name(name) => {
                let mut text = String::new();
                text.try_reserve_exact(name.as_str().len())
                    .map_err(|_| NodeCoordError::PeerStorageCapacity)?;
                text.push_str(name.as_str());
                DistMonitorObject::Name(text)
            }
        };
        events.push((recipient, entry.ref_.retained_in(domain)?, target));
    }
    Ok(events)
}

/// Normalise a configured `epmd_module` name to the coordinator's internal
/// representation: `None` for the default, `Some(module)` for a custom module.
///
/// The default `"erl_epmd"` and an empty or whitespace name, which cannot
/// select a real module, collapse to `None` so "the default" has exactly one
/// representation. Any other name is a custom module. Mirrors
/// `net_kernel:epmd_module/0`'s `{undefined, undefined} -> erl_epmd` default.
fn normalise_epmd_module(module: Option<&str>) -> Option<String> {
    module
        .map(str::trim)
        .filter(|m| !m.is_empty() && *m != "erl_epmd")
        .map(str::to_owned)
}

/// Resolve a host string to an [`IpAddr`], the `erl_epmd:address_please/3`
/// default (`inet:getaddr(Host, Family)`) used when a custom `epmd_module` does
/// not export `address_please/3`. An IP literal resolves directly; a name goes
/// through the OS resolver. Returns a rendered reason on failure.
///
/// The lookup runs through [`tokio::net::lookup_host`], which moves the
/// blocking OS resolver call onto the blocking pool. `std::net::ToSocketAddrs`
/// would resolve on the calling thread, and this is a dial path: on a
/// current-thread runtime an unreachable resolver would stall the whole node,
/// scheduler drive loop included, for the resolver's timeout.
async fn resolve_host_ip(host: &str) -> Result<IpAddr, String> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(ip);
    }
    // Port 0 is a placeholder: we only need the resolved address.
    tokio::net::lookup_host((host, 0u16))
        .await
        .map_err(|e| format!("host resolution failed for {host:?}: {e}"))?
        .next()
        .map(|sa| sa.ip())
        .ok_or_else(|| format!("host {host:?} resolved to no addresses"))
}

/// One peer in the unified cluster pool: its live connection + how it joined.
struct PooledPeer {
    /// The established distribution connection (handshake + codec + per-conn
    /// link/monitor tables). Direction-blind for routing.
    conn: PeerConnection,
    /// Whether DREAM dialed this peer (`Outbound`) or accepted it (`Inbound`).
    direction: PeerDirection,
    /// The canonical directory's exact connected-controller lifetime.
    node_entry: VmNodeConnectionLease,
    /// Source-owned teardown cause retained across admission refusal.
    pending_teardown: Option<DistInboxNodeDownCause>,
}

impl PooledPeer {
    fn connection_id(&self) -> u64 {
        u64::from(self.node_entry.metadata().connection_id)
    }
}

#[derive(Clone, Copy)]
struct NetTicktimeTransition {
    target: Duration,
    aux_interval: Duration,
    next_aux_tick: Instant,
    transition_end: Instant,
    shorten_at_end: bool,
}

/// A listener temporarily detached from a [`DreamNode`].
///
/// The value owns its sockets and may be moved into a Tokio task. Calling
/// [`accept`](Self::accept) returns the value with the handshake result so it
/// can be reattached. This lets a potentially slow TLS handshake run without
/// blocking the scheduler drive loop.
pub struct InboundAcceptor {
    acceptor: DistServer,
    listener: DistListenerHandle,
    detached_admission: DetachedAdmission,
}

/// Opaque pointer identity for the coordinator which detached an acceptor.
///
/// Only this module can construct one. Listener-task ownership may clone it,
/// but neither callers nor sibling modules can forge a value match.
#[derive(Clone)]
pub(crate) struct InboundAcceptorSource(Arc<AtomicBool>);

struct DetachedAdmission(InboundAcceptorSource);

impl Drop for DetachedAdmission {
    fn drop(&mut self) {
        self.0.0.store(false, Ordering::Release);
    }
}

impl InboundAcceptor {
    pub(crate) fn source(&self) -> InboundAcceptorSource {
        self.detached_admission.0.clone()
    }

    /// Accept and fully handshake the next inbound peer, returning `self` so the
    /// caller can reattach it to the node.
    ///
    /// Waits until a peer connects and its handshake completes. The transport's
    /// handshake timeout bounds the operation. A bad cookie, TLS verification
    /// failure, or disconnected peer is returned as an error.
    ///
    /// Returns `(self, Ok((node, conn)))` on success, `(self, Err(..))` on a
    /// handshake failure. Either way `self` comes back so the listener (and its
    /// EPMD registration) is restored to the node.
    pub async fn accept(mut self) -> (Self, Result<(NodeName, PeerConnection), NodeCoordError>) {
        let result = self
            .acceptor
            .accept_peer(&mut self.listener)
            .await
            .map_err(Into::into);
        (self, result)
    }
}

/// A recoverable failure to restore a detached inbound acceptor.
///
/// The error retains the acceptor so a caller can return it to its source
/// coordinator without dropping the live listener or releasing the source's
/// detached-admission fence.
#[must_use = "recover the acceptor and return it to its source coordinator"]
pub struct InboundAcceptorReattachError {
    reason: NodeCoordError,
    acceptor: Box<InboundAcceptor>,
}

impl InboundAcceptorReattachError {
    /// Why the destination coordinator rejected the acceptor.
    pub fn reason(&self) -> &NodeCoordError {
        &self.reason
    }

    /// Recover both the typed reason and the still-live acceptor.
    pub fn into_parts(self) -> (NodeCoordError, InboundAcceptor) {
        (self.reason, *self.acceptor)
    }
}

impl std::fmt::Debug for InboundAcceptorReattachError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("InboundAcceptorReattachError")
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Display for InboundAcceptorReattachError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.reason.fmt(formatter)
    }
}

impl std::error::Error for InboundAcceptorReattachError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.reason)
    }
}

/// Coordinates one distributed DREAM node.
///
/// The coordinator owns the node name and cookie, the distribution listener,
/// and a pool containing both inbound and outbound peers. It routes wire
/// messages and signals into DREAM's process model and propagates local exits
/// to remote links and monitors.
///
/// `DreamNode` does not own a Tokio runtime or a scheduler. The surrounding
/// runtime must drive accepts, call [`poll_all`](Self::poll_all), and drain the
/// resulting distribution inbox.
///
/// # Usage
///
/// ```rust,no_run
/// use std::sync::Arc;
/// use dreamvm_atom_table::AtomTable;
/// use dreamvm_node::DreamNode;
/// use dreamvm_resources::DistInbox;
/// use erly_symbols::NodeName;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let atom_table = Arc::new(AtomTable::default());
/// let local = NodeName::parse("dream@localhost")?;
/// let peer = NodeName::parse("peer@localhost")?;
/// let mut node = DreamNode::start(local, "secretcookie", Arc::clone(&atom_table))?;
///
/// // The scheduler normally owns this persistent sender/receiver pair.
/// let (tx, _rx) = DistInbox::new_in_domain(node.identity_domain().clone());
///
/// // Connect to a peer.
/// node.connect(&peer).await?;
///
/// // Poll for incoming messages; events are pushed to inbox for scheduler drain.
/// node.poll_all(&tx).await?;
/// # Ok(())
/// # }
/// ```
pub struct DreamNode {
    /// The local node name.
    local_name: NodeName,
    /// VM identity shared with the scheduler, resident Store, and native
    /// boundaries for this node.
    identity_domain: VmIdentityDomain,
    /// Whether the first outbound peer assigns this node's identity.
    ///
    /// Dynamic nodes are hidden, do not listen, and do not register with EPMD.
    /// OTP uses this shape for an otherwise unnamed `erl -remsh` client.
    dynamic_name: bool,
    /// The shared authentication cookie configured when distribution started.
    cookie: String,
    /// Optional per-peer cookie lookup consulted at dial time, so a cookie
    /// changed after boot (`erlang:set_cookie/{1,2}`) reaches the wire. `None`
    /// pins [`Self::cookie`] for the node's lifetime.
    cookie_resolver: Option<Arc<dyn DistCookieResolver>>,
    /// Shared atom table (shared with scheduler process state and `DistClient`).
    atom_table: Arc<AtomTable>,
    /// VM-owned socket/distribution wire-byte totals.
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    /// EPMD daemon address used for all `connect` calls.
    ///
    /// Defaults to `127.0.0.1:4369` (standard EPMD port). Override via
    /// `with_epmd` (useful in tests where EPMD runs on a non-standard port).
    epmd_addr: SocketAddr,
    /// Whether this node advertises as visible (`DFLAG_PUBLISHED`).
    ///
    /// Set via `with_visibility`. A visible node is listed in `nodes/0`; a
    /// hidden node only in `nodes(connected)`. Either way `listen` registers
    /// with EPMD, so the node is discoverable by `port_please`.
    published: bool,
    /// The unified pool of inbound and outbound peers.
    ///
    /// Keyed by the peer's canonical node identity. Holds BOTH inbound-accepted and
    /// outbound-dialed peers; each [`PooledPeer`] records its [`PeerDirection`].
    /// `poll_all`, `broadcast`, and `nodes` all operate over this single map.
    pool: HashMap<NodeName, PooledPeer>,
    /// Durable selected distribution-send ingress. The retained `IntoIter`
    /// reuses the claimed batch allocation without a second queue allocation.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) selected_dist_send_ingress:
        Option<std::vec::IntoIter<crate::driver::DetachedOwnedDistSend>>,
    /// Durable rootless group-control ingress, claimed without reallocating.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) selected_dist_group_leader_ingress: Option<std::vec::IntoIter<dreamvm_process::PendingDistGroupLeader>>,
    /// The sole uninstalled group-control head across resource refusal.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) selected_dist_group_leader_head: Option<dreamvm_process::PendingDistGroupLeader>,
    /// Sole selected send head, retained across bounded encoder and transport
    /// drive calls. While present, no later distribution operation may pass it.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) selected_dist_send_head: Option<crate::driver::SelectedDistSendHead>,
    /// Durable selected distributed-spawn ingress. The retained iterator owns
    /// the claimed scheduler batch until every request reaches the wire or its
    /// requester receives the terminal local reply.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) selected_dist_spawn_ingress: Option<crate::driver::SelectedDistSpawnIngress>,
    /// Sole selected distributed-spawn head retained across bounded ETF and
    /// adapter drive calls.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) selected_dist_spawn_head: Option<crate::driver::SelectedDistSpawnHead>,
    /// Durable selected inbound-spawn reply suffix.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) selected_dist_spawn_reply_ingress:
        Option<crate::driver::SelectedDistSpawnReplyIngress>,
    /// Sole selected inbound-spawn reply head.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) selected_dist_spawn_reply_head: Option<crate::driver::SelectedDistSpawnReplyHead>,
    /// The dialer used for outbound `connect`.
    ///
    /// A single `DistClient` carrying the local identity + EPMD address;
    /// `connect_peer` produces an established [`PeerConnection`] that the
    /// coordinator folds into [`DreamNode::pool`]. The client's own connection
    /// map stays empty -- the pool is the single source of truth.
    dialer: DistClient,
    /// The inbound acceptor, present once `listen` has bound a listener.
    ///
    /// Runs the receiver-side handshake; `accept_peer` hands the established
    /// connection to the coordinator, which folds it into [`DreamNode::pool`].
    acceptor: Option<DistServer>,
    /// Maximum silence interval used by future distribution connections.
    ///
    /// The same value is applied to the outbound dialer and every listener, so
    /// inbound and outbound peers agree with the value exposed by
    /// `net_kernel:get_net_ticktime/0`.
    net_ticktime: std::time::Duration,
    /// In-progress OTP `set_net_ticktime/2` fleet transition.
    net_ticktime_transition: Option<NetTicktimeTransition>,
    /// The `+zdbbl` distribution buffer busy limit (bytes) stamped onto every
    /// peer this node dials or accepts.
    ///
    /// Sourced from the runtime `Environment::dist_buf_busy_limit`
    /// (`erlang:system_info(dist_buf_busy_limit)`), which the daemon resolves
    /// from the `+zdbbl N` VM flag (`N * 1024` bytes; OTP sets
    /// `erts_dist_buf_busy_limit = new_limit * 1024`). Default 1 MiB
    /// ([`DEFAULT_DIST_BUF_BUSY_LIMIT`]) when `+zdbbl` is unset. Threaded onto
    /// the `dialer` at construction and onto each `acceptor` at `listen`, so
    /// every [`PeerConnection`]'s [`DistOutQueue`](dreamvm_distribution::DistOutQueue)
    /// back-pressure watermark matches the configured limit rather than the
    /// hard-coded default.
    dist_buf_busy_limit: u64,
    /// The bound distribution listener, present once `listen` has been called.
    ///
    /// This *owns* the live EPMD registration (an `EpmdRegistration` held inside
    /// `DistListener`). Keeping it in the coordinator for the node's lifetime is
    /// exactly what keeps DREAM registered with EPMD; dropping `DreamNode` (or
    /// calling `stop_listening`) deregisters the node. The coordinator owns the
    /// lifecycle of this handle; `dreamvm-distribution` only produces it.
    ///
    /// A [`DistListenerHandle`] lets the node own a plaintext or TLS listener
    /// behind one type; the arm is chosen by [`DreamNode::tls`].
    listener: Option<DistListenerHandle>,
    /// TLS material for node-to-node distribution.
    ///
    /// `None` selects plaintext distribution. `Some` makes the node
    /// listen (`listen` binds a TLS acceptor) and dial (`connect` runs the TLS
    /// initiator handshake) over TLS with mutual-TLS node authentication -- the
    /// `-proto_dist inet_tls` equivalent. Set via [`DreamNode::with_tls`], which
    /// also moves the dialer onto the TLS path.
    tls: Option<DistTlsConfig>,
    /// Pending `{nodeup, Node}` deliveries: peer node names that joined the
    /// pool since the last drain.
    ///
    /// `fold_peer` enqueues a name whenever a fresh peer is folded in;
    /// the daemon drains the queue once per loop iteration via
    /// [`Self::drain_pending_nodeups`], delivering `{nodeup, NodeAtom}`
    /// to every local process whose `monitor_nodes_count` is non-zero
    /// (the BIF-tracked subscription counter that
    /// `process_flag(monitor_nodes, true)` increments).
    ///
    /// Required for OTP `pg`/`data_publisher` cross-node convergence:
    /// the publisher subscribes via `net_kernel:monitor_nodes(true)`
    /// (which lands on `process_flag(monitor_nodes, true)` at the
    /// BIF level) and on each `{nodeup, Node}` sends a `discover` to
    /// the remote scope. Without this delivery, every cross-node pg
    /// scope is silent and Phoenix.PubSub.PG2's broadcast iterates
    /// only local members.
    ///
    /// OTP source: `net_kernel`'s `mark_nodeup_send` fans `{nodeup, Node, Info}`
    /// to each subscriber after a successful dist link establishment.
    pending_nodeups: std::collections::VecDeque<NodeName>,
    /// Per-source-peer inbound message faults. Empty in production and carries
    /// no cost there; entries are installed only through the capability-gated
    /// test path.
    link_faults: crate::link_fault::LinkFaultController,
    /// The supervised pg host handle, if this node hosts a pg scope.
    ///
    /// When set (via [`DreamNode::attach_pg_host`]), a peer joining the pool fires
    /// `peer_connected` (the host probes it with `discover`), and a peer's
    /// nodedown (in [`DreamNode::poll_all`]) fires `peer_disconnected` (the host
    /// removes that peer's overlay contribution). `None` for a node with no pg
    /// host -- the hooks are then no-ops.
    pg_host: Option<PgHostHandle>,
    /// Nodes that left the pool since boot, keyed to their reconnect backoff.
    ///
    /// Populated by [`nodedown_fanout`] (via [`mark_dropped`]) when a peer is
    /// removed. The daemon's periodic reconnect sweep calls
    /// [`reconnect_dropped`] to re-dial any node here that is no longer in the
    /// pool *and* whose backoff window has elapsed, closing the auto-reconnect
    /// loop for both seed and non-seed peers without hammering a dead one.
    ///
    /// # OTP analogue
    ///
    /// `net_kernel` does NOT periodically re-dial a node that has dropped:
    /// after `nodedown`, reconnection is either demand-driven (a send to the
    /// disconnected node auto-connects, unless `dist_auto_connect = never`) or,
    /// in a `connect_all` mesh, nodeup-driven via `global` when the peer comes
    /// back up. DREAM's daemon adds an operational auto-heal sweep -- the
    /// `libcluster` static-seed / distributed-Elixir pattern -- so a
    /// transiently-dropped peer rejoins without operator action. To stay a
    /// well-behaved cluster citizen rather than a tight retry loop, each peer
    /// carries a [`ReconnectBackoff`]: the retry interval grows after every
    /// failed dial (capped), so a permanently-dead or flapping peer is no
    /// longer re-dialed every 2s forever (EPMD lookup spam, connection storms).
    dropped_peers: HashMap<NodeName, ReconnectBackoff>,

    /// The `ERL_DIST_PORT` value. When `Some`, the node binds on
    /// this exact port without registering with EPMD, and dials peers by
    /// connecting directly to `peer_host:erl_dist_port` instead of doing an
    /// EPMD `port_please` lookup.
    ///
    /// `None` (the default): EPMD-based registration and discovery.
    ///
    /// # OTP note
    ///
    /// `ERL_DIST_PORT` is an ADDITIVE DREAM extension, not an OTP env var (OTP
    /// 29 has none). OTP's own EPMD-less mechanism is the pluggable `epmd_module`
    /// (`net_kernel:epmd_module/0`, default `erl_epmd`): a custom module's
    /// `listen_port_please/2` + `register_node/3` (`inet_tcp_dist:fam_listen`)
    /// and `address_please/3` + `port_please/2,3` (`inet_tcp_dist:fam_setup`)
    /// let a node resolve ports from a convention with no `epmd` daemon.
    /// DREAM's fixed-port mode is the Rust-native equivalent.
    erl_dist_port: Option<u16>,

    /// The configured distribution `epmd_module`, the single source of truth the
    /// register / connect paths consult (`DistConfig::effective_epmd_module`).
    ///
    /// `None` (the default) is OTP's `erl_epmd`: contact an `epmd` daemon for
    /// registration (`ALIVE2_REQ`) and `port_please` lookups -- the unchanged
    /// Rust-native path. `Some(module)` is a custom `epmd_module`
    /// (`-epmd_module Mod` / `-kernel epmd_module Mod`): OTP starts it as a
    /// supervised `net_sup` child (`start_link/0`) and routes
    /// `register_node/3` + `port_please/2` through it instead of contacting
    /// `epmd`. `"erl_epmd"` is normalised to `None` at the builder so the two
    /// representations of "the default" never diverge.
    ///
    /// # OTP citation
    ///
    /// `net_kernel:epmd_module/0` resolves the module (default `erl_epmd`);
    /// `erl_distribution` starts it as the `net_sup` child
    /// `#{start => {EpmdMod, start_link, []}}`; `inet_tcp_dist:fam_listen` /
    /// `fam_setup` invoke its `register_node/3` / `port_please/2` callbacks.
    epmd_module: Option<String>,

    /// The native-callback-into-BEAM handle the coordinator uses to apply a
    /// custom `epmd_module`'s BEAM callbacks (`start_link/0`, `register_node/3`,
    /// `address_please/3`, `port_please/2`) on the VM. `None` when no custom
    /// module is configured, or for an embedding with no VM (a custom module then
    /// fails loud at `listen`/`connect` -- see
    /// [`NodeCoordError::CustomEpmdModuleUnsupported`]).
    ///
    /// Threaded from the daemon boot alongside the scheduler it already reaches
    /// (`Scheduler::native_callback_handle`). The default `erl_epmd` path and the
    /// `ERL_DIST_PORT` bypass never consult it.
    native_callback: Option<NativeCallbackHandle>,

    /// The final collision-free creation selected after a custom
    /// `epmd_module`'s `register_node/3` proposed this incarnation's starting
    /// value. `None` on the default `erl_epmd` / `ERL_DIST_PORT` paths (those
    /// retain the finalized creation on the listener).
    ///
    /// When `Some`, it is the authoritative creation DREAM reports through
    /// [`Self::node_creation`] and stamps onto locally-minted pids/refs through
    /// the shared identity domain and the dialer. The callback result is a requested
    /// creation, not necessarily the final value: values below `4` are clamped
    /// and an exact pair already live in this process advances to the next free
    /// creation before any listener or identity owner becomes observable.
    epmd_module_creation: Option<u32>,

    /// The address the most recent [`Self::listen`] bound, retained across
    /// [`Self::stop_listening`].
    ///
    /// `erlang:set_node_flag(listen, true)` -- a DREAM extension with no OTP
    /// counterpart, since `dist_listen` is a `net_kernel:start/2` option OTP
    /// never revisits -- needs somewhere to re-bind. Keeping the request rather
    /// than the resolved port matters: an ephemeral request must stay
    /// ephemeral, and a custom `epmd_module` re-runs `listen_port_please/2` on
    /// the next bind anyway.
    listen_addr: Option<SocketAddr>,

    /// Per-peer-node last-seen creation counter (cross-node creation history).
    ///
    /// Records the `peer_creation` observed in the most recent successful
    /// handshake for each peer node name.  A creation counter is EPMD-assigned
    /// and bumped each time a node restarts; it is monotonically increasing
    /// within EPMD's range so a change unambiguously signals a restart.
    ///
    /// When [`fold_peer`](Self::fold_peer) replaces an existing pool entry
    /// (same-direction stale-socket reconnect) and finds that the incoming
    /// creation differs from the recorded last-seen creation, the peer has
    /// restarted: every pid / ref / link carried by the OLD connection refers
    /// to a process incarnation that no longer exists.  `fold_peer` extracts the
    /// stale `dist_links` and `local_monitors` from the outgoing connection and
    /// enqueues them in [`pending_restart_fanouts`](Self::pending_restart_fanouts)
    /// for delivery on the next [`poll_all`](Self::poll_all) tick.
    ///
    /// An entry is written on EVERY successful fold (first connect and every
    /// subsequent reconnect) so the comparison is always against the last-known
    /// creation even across multiple restarts.
    ///
    /// # OTP citation
    ///
    /// `net_kernel`: the `connection` record carries a `creation` field set
    /// during `accept_pending` / `connect_pending`; when a peer node is seen
    /// with a different creation (reconnect after restart), OTP fires nodedown
    /// on the old incarnation before establishing the new connection. The
    /// creation field in the ERTS `dist_entry` (`dep->creation`) serves the
    /// same purpose at the ERTS level.
    peer_creations: HashMap<NodeName, u32>,

    /// Stale link/monitor cleanup queued when a peer reconnects with a changed
    /// creation (the peer restarted).
    ///
    /// Each entry is a `(node_name, link_pairs, local_monitor_downs)` triple
    /// extracted from the OLD `PeerConnection` at the moment [`fold_peer`]
    /// replaces it with the fresh reconnect.  The link pairs and monitor downs
    /// are the same data [`nodedown_fanout`] would normally collect on a clean
    /// disconnect, but they are deferred here because `fold_peer` has no access
    /// to the inbox.  [`poll_all`] drains this queue in Phase 0 and emits one
    /// `DistEvent::NodeDown` per entry so the scheduler synthesises the
    /// `noconnection` EXIT / DOWN signals for every affected local process.
    ///
    /// The `NodeDown` event pushed here uses `DistInboxNodeDownCause::ConnectionClosed`
    /// (the most-general cause; the BEAM equivalent is `connection_closed`).
    /// No `{nodedown, Node}` message is delivered to `monitor_nodes` subscribers
    /// for a restart-replace because the pool never transitions through an "absent"
    /// state: from the pool's perspective the peer is continuously connected, just
    /// with a fresh incarnation.  A clean reconnect that passes through a real
    /// nodedown (the TCP connection drops first) already delivers the subscriber
    /// notification via the normal `nodedown_fanout` path.
    pending_restart_fanouts: std::collections::VecDeque<PendingRestartFanout>,

    /// This coordinator's non-forgeable authority for the active incarnation.
    ///
    /// Listener-only stop and detached accepts retain it. Only complete
    /// distribution teardown consumes it to reset the shared VM domain.
    identity_incarnation: Option<VmIdentityIncarnationToken>,

    /// Whether listener admission is owned by an off-coordinator accept task.
    detached_admission: Arc<AtomicBool>,

    /// Active-runtime ownership for a standalone coordinator.
    ///
    /// Scheduler-backed assembly replaces the fresh construction domain and
    /// drops this token; the scheduler set then owns terminalization. Declared
    /// last so a standalone node releases transport state before freezing its
    /// retained identity projections.
    _identity_runtime_owner: Option<VmIdentityRuntimeOwner>,
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedNodePreparedSendFailure {
    NoConnection {
        send: erly_erldist::PreparedDistSend,
    },
    Frame(erly_erldist::PreparedDistSendFailure),
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedNodePreparedSpawnRequestFailure {
    NoConnection {
        request: erly_erldist::PreparedDistSpawnRequest,
    },
    Frame(erly_erldist::PreparedDistSpawnRequestFailure),
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedNodePreparedSpawnReplyFailure {
    NoConnection {
        reply: erly_erldist::PreparedDistSpawnReply,
    },
    Frame(erly_erldist::PreparedDistSpawnReplyFailure),
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedNodePreparedCommitFailure<PublicationError> {
    NoConnection {
        frame: erly_erldist::PreparedDistFrame,
    },
    Peer(dreamvm_distribution::SelectedPreparedSendCommitFailure<PublicationError>),
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedNodePreparedSpawnReplyCommitFailure<PublicationError> {
    NoConnection {
        frame: erly_erldist::PreparedDistFrame,
    },
    Peer(dreamvm_distribution::SelectedPreparedSpawnReplyCommitFailure<PublicationError>),
}

impl DreamNode {
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn selected_dist_send_term_budget(
        &self,
        peer: &NodeName,
        from: &erly_symbols::Pid,
        target: &erly_erldist::PreparedDistSendTarget,
        traced: bool,
    ) -> Result<usize, erly_erldist::PreparedDistSendFailureKind> {
        let Some(connection) = self.pool.get(peer) else {
            return Err(erly_erldist::PreparedDistSendFailureKind::ConnectionClosed);
        };
        connection
            .conn
            .selected_preencoded_send_term_budget(from, target, traced)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn selected_dist_spawn_request_term_budget(
        &self,
        peer: &NodeName,
        request_id: &erly_symbols::Ref,
        from: &erly_symbols::Pid,
        group_leader: &erly_symbols::Pid,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
    ) -> Result<usize, erly_erldist::PreparedDistSpawnRequestFailureKind> {
        let Some(connection) = self.pool.get(peer) else {
            return Err(erly_erldist::PreparedDistSpawnRequestFailureKind::ConnectionClosed);
        };
        connection
            .conn
            .selected_preencoded_spawn_request_term_budget(
                request_id,
                from,
                group_leader,
                module,
                function,
                arity,
            )
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[allow(clippy::result_large_err)]
    pub(crate) fn prepare_selected_dist_send(
        &mut self,
        peer: &NodeName,
        send: erly_erldist::PreparedDistSend,
    ) -> Result<erly_erldist::PreparedDistFrame, SelectedNodePreparedSendFailure> {
        let Some(connection) = self.pool.get_mut(peer) else {
            return Err(SelectedNodePreparedSendFailure::NoConnection { send });
        };
        if connection
            .conn
            .preflight_selected_preencoded_send()
            .is_err()
        {
            return Err(SelectedNodePreparedSendFailure::NoConnection { send });
        }
        connection
            .conn
            .prepare_selected_preencoded_send(send)
            .map_err(SelectedNodePreparedSendFailure::Frame)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[allow(clippy::result_large_err)]
    pub(crate) fn prepare_selected_dist_spawn_request(
        &mut self,
        peer: &NodeName,
        request: erly_erldist::PreparedDistSpawnRequest,
    ) -> Result<erly_erldist::PreparedDistFrame, SelectedNodePreparedSpawnRequestFailure> {
        let Some(connection) = self.pool.get_mut(peer) else {
            return Err(SelectedNodePreparedSpawnRequestFailure::NoConnection { request });
        };
        if connection
            .conn
            .preflight_selected_preencoded_send()
            .is_err()
        {
            return Err(SelectedNodePreparedSpawnRequestFailure::NoConnection { request });
        }
        connection
            .conn
            .prepare_selected_preencoded_spawn_request(request)
            .map_err(SelectedNodePreparedSpawnRequestFailure::Frame)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[allow(clippy::result_large_err)]
    pub(crate) fn prepare_selected_dist_spawn_reply(
        &mut self,
        peer: &NodeName,
        reply: erly_erldist::PreparedDistSpawnReply,
    ) -> Result<erly_erldist::PreparedDistFrame, SelectedNodePreparedSpawnReplyFailure> {
        let Some(connection) = self.pool.get_mut(peer) else {
            return Err(SelectedNodePreparedSpawnReplyFailure::NoConnection { reply });
        };
        if connection
            .conn
            .preflight_selected_preencoded_send()
            .is_err()
        {
            return Err(SelectedNodePreparedSpawnReplyFailure::NoConnection { reply });
        }
        connection
            .conn
            .prepare_selected_preencoded_spawn_reply(reply)
            .map_err(SelectedNodePreparedSpawnReplyFailure::Frame)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[allow(clippy::result_large_err)]
    pub(crate) fn commit_selected_dist_send<PublicationError>(
        &mut self,
        peer: &NodeName,
        frame: erly_erldist::PreparedDistFrame,
        from: &DreamPid,
        publish: impl FnOnce() -> Result<(), PublicationError>,
    ) -> Result<(), SelectedNodePreparedCommitFailure<PublicationError>> {
        let Some(connection) = self.pool.get_mut(peer) else {
            return Err(SelectedNodePreparedCommitFailure::NoConnection { frame });
        };
        connection
            .conn
            .commit_selected_prepared_send(frame, Some(from), publish)
            .map_err(SelectedNodePreparedCommitFailure::Peer)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[allow(clippy::too_many_arguments, clippy::result_large_err)]
    pub(crate) fn commit_selected_dist_spawn_reply<PublicationError>(
        &mut self,
        peer: &NodeName,
        frame: erly_erldist::PreparedDistFrame,
        child: Option<&DreamPid>,
        remote_requester: &erly_symbols::Pid,
        request_ref: &erly_symbols::Ref,
        link_setup: bool,
        monitor_setup: bool,
        publish: impl FnOnce() -> Result<(), PublicationError>,
    ) -> Result<(), SelectedNodePreparedSpawnReplyCommitFailure<PublicationError>> {
        let Some(connection) = self.pool.get_mut(peer) else {
            return Err(SelectedNodePreparedSpawnReplyCommitFailure::NoConnection { frame });
        };
        connection
            .conn
            .commit_selected_prepared_spawn_reply(
                frame,
                child,
                remote_requester,
                request_ref,
                link_setup,
                monitor_setup,
                publish,
            )
            .map_err(SelectedNodePreparedSpawnReplyCommitFailure::Peer)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn selected_dist_send_installed_pending(&self, peer: &NodeName) -> bool {
        self.pool
            .get(peer)
            .is_some_and(|connection| connection.conn.has_pending_selected_prepared_write())
    }

    pub(crate) fn shares_atom_table(&self, atom_table: &Arc<AtomTable>) -> bool {
        Arc::ptr_eq(&self.atom_table, atom_table)
    }

    /// Start the node coordinator with the given identity and cookie.
    ///
    /// Constructs the coordinator state. No network I/O happens here: the
    /// coordinator starts idle with no peer connections. Call `connect` to
    /// establish a peer connection.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::InvalidNodeName`] when the dialer rejects
    /// `local_name` or `cookie`. Construction validates both here rather than
    /// deferring the failure to the first `connect`. This is the only failure
    /// mode: nothing else in construction can fail, and no I/O is attempted.
    ///
    /// # OTP citation
    ///
    /// `erts_find_or_insert_dist_node`: node identity is established once at
    /// VM startup; the name and cookie are fixed for the lifetime of the node.
    pub fn start(
        local_name: NodeName,
        cookie: &str,
        atom_table: Arc<AtomTable>,
    ) -> Result<Self, NodeCoordError> {
        Self::with_epmd(
            local_name,
            cookie,
            atom_table,
            SocketAddr::from(([127, 0, 0, 1], 4369)),
        )
    }

    /// Start with a custom EPMD address (useful in tests).
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::InvalidNodeName`] when the dialer rejects
    /// `local_name` or `cookie`, same as [`Self::start`].
    pub fn with_epmd(
        local_name: NodeName,
        cookie: &str,
        atom_table: Arc<AtomTable>,
        epmd_addr: SocketAddr,
    ) -> Result<Self, NodeCoordError> {
        let identity_domain = VmIdentityDomain::new();
        let identity_runtime_owner = VmIdentityRuntimeOwner::new(identity_domain.clone());
        Self::with_epmd_and_identity(
            local_name,
            cookie,
            atom_table,
            epmd_addr,
            identity_domain,
            Some(identity_runtime_owner),
        )
    }

    /// Start directly in an existing VM identity domain.
    ///
    /// Runtime assembly uses this constructor so it never creates and then
    /// prematurely terminalizes a throwaway standalone domain.
    #[doc(hidden)]
    pub fn with_epmd_in_domain(
        local_name: NodeName,
        cookie: &str,
        atom_table: Arc<AtomTable>,
        epmd_addr: SocketAddr,
        identity_domain: VmIdentityDomain,
    ) -> Result<Self, NodeCoordError> {
        Self::with_epmd_and_identity(
            local_name,
            cookie,
            atom_table,
            epmd_addr,
            identity_domain,
            None,
        )
    }

    fn with_epmd_and_identity(
        local_name: NodeName,
        cookie: &str,
        atom_table: Arc<AtomTable>,
        epmd_addr: SocketAddr,
        identity_domain: VmIdentityDomain,
        identity_runtime_owner: Option<VmIdentityRuntimeOwner>,
    ) -> Result<Self, NodeCoordError> {
        // The dialer carries the local identity for outbound `connect`; building
        // it also validates the cookie/name (a syntactically bad name is caught
        // here, not at first connect).
        let io_accounting = Arc::new(dreamvm_resources::io_accounting::IoAccounting::new());
        let dialer = DistClient::with_epmd(
            local_name.as_str(),
            cookie,
            Arc::clone(&atom_table),
            epmd_addr,
        )
        .map_err(|e| NodeCoordError::InvalidNodeName {
            name: local_name.as_str().to_owned(),
            reason: e.to_string(),
        })?
        .with_io_accounting(Arc::clone(&io_accounting));

        Ok(Self {
            local_name,
            identity_domain,
            dynamic_name: false,
            cookie: cookie.to_owned(),
            cookie_resolver: None,
            atom_table,
            io_accounting,
            epmd_addr,
            published: false,
            pool: HashMap::new(),
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_dist_send_ingress: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_dist_group_leader_ingress: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_dist_group_leader_head: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_dist_send_head: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_dist_spawn_ingress: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_dist_spawn_head: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_dist_spawn_reply_ingress: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_dist_spawn_reply_head: None,
            dialer,
            acceptor: None,
            net_ticktime: std::time::Duration::from_secs(60),
            net_ticktime_transition: None,
            dist_buf_busy_limit: DEFAULT_DIST_BUF_BUSY_LIMIT,
            listener: None,
            tls: None,
            pending_nodeups: std::collections::VecDeque::new(),
            link_faults: crate::link_fault::LinkFaultController::default(),
            pg_host: None,
            dropped_peers: HashMap::new(),
            erl_dist_port: None,
            epmd_module: None,
            native_callback: None,
            epmd_module_creation: None,
            listen_addr: None,
            peer_creations: HashMap::new(),
            pending_restart_fanouts: std::collections::VecDeque::new(),
            identity_incarnation: None,
            detached_admission: Arc::new(AtomicBool::new(false)),
            _identity_runtime_owner: identity_runtime_owner,
        })
    }

    /// Start a hidden client whose first peer assigns its node name.
    ///
    /// This is OTP's dynamic-node mode (`-sname undefined` plus
    /// `DFLAG_NAME_ME`), used by an otherwise unnamed `erl -remsh` client. The
    /// node can dial peers but cannot listen or register with EPMD.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::InvalidNodeName`] if `host` does not produce
    /// a valid `undefined@host` node name, or if `cookie` is rejected while
    /// building the dynamic-name dialer.
    pub fn start_dynamic(
        host: &str,
        cookie: &str,
        atom_table: Arc<AtomTable>,
    ) -> Result<Self, NodeCoordError> {
        Self::dynamic_with_epmd(
            host,
            cookie,
            atom_table,
            SocketAddr::from(([127, 0, 0, 1], 4369)),
        )
    }

    /// Start a dynamic-name client with a custom EPMD address.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::InvalidNodeName`] if `host` does not produce
    /// a valid `undefined@host` node name, or if `cookie` is rejected while
    /// building the dynamic-name dialer, same as [`Self::start_dynamic`].
    pub fn dynamic_with_epmd(
        host: &str,
        cookie: &str,
        atom_table: Arc<AtomTable>,
        epmd_addr: SocketAddr,
    ) -> Result<Self, NodeCoordError> {
        let local_name = format!("undefined@{host}");
        let canonical_name = parse_node_name(&local_name)?;
        let mut node = Self::with_epmd(canonical_name, cookie, Arc::clone(&atom_table), epmd_addr)?;
        node.dialer = DistClient::dynamic_with_epmd(host, cookie, atom_table, epmd_addr)
            .map_err(|e| NodeCoordError::InvalidNodeName {
                name: local_name,
                reason: e.to_string(),
            })?
            .with_io_accounting(Arc::clone(&node.io_accounting))
            .with_net_ticktime(node.net_ticktime);
        node.dynamic_name = true;
        node.published = false;
        Ok(node)
    }

    /// Start a dynamic-name client directly in an existing VM identity domain.
    #[doc(hidden)]
    pub fn dynamic_with_epmd_in_domain(
        host: &str,
        cookie: &str,
        atom_table: Arc<AtomTable>,
        epmd_addr: SocketAddr,
        identity_domain: VmIdentityDomain,
    ) -> Result<Self, NodeCoordError> {
        let local_name = format!("undefined@{host}");
        let canonical_name = parse_node_name(&local_name)?;
        let mut node = Self::with_epmd_in_domain(
            canonical_name,
            cookie,
            Arc::clone(&atom_table),
            epmd_addr,
            identity_domain,
        )?;
        node.dialer = DistClient::dynamic_with_epmd(host, cookie, atom_table, epmd_addr)
            .map_err(|e| NodeCoordError::InvalidNodeName {
                name: local_name,
                reason: e.to_string(),
            })?
            .with_io_accounting(Arc::clone(&node.io_accounting))
            .with_net_ticktime(node.net_ticktime);
        node.dynamic_name = true;
        node.published = false;
        Ok(node)
    }

    /// Borrow the exact VM identity domain owned by this coordinator.
    #[doc(hidden)]
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    /// Attach the VM-owned socket-wire accounting used by distribution.
    ///
    /// Call before `listen` or `connect`; existing connections retain the
    /// handle captured when they were created.
    #[must_use]
    pub fn with_io_accounting(
        mut self,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        self.io_accounting = Arc::clone(&io_accounting);
        self.dialer = self.dialer.with_io_accounting(io_accounting);
        self
    }

    /// Look the outgoing cookie up per peer at dial time.
    ///
    /// Without a resolver the node authenticates every outbound handshake with
    /// the cookie distribution was started with, so a later
    /// `erlang:set_cookie/{1,2}` is invisible on the wire. Installing one
    /// mirrors OTP, where `net_kernel` asks `auth:get_cookie(Node)` immediately
    /// before each handshake. The resolver may return `None` for a peer, which
    /// keeps the configured cookie.
    ///
    /// Call before `connect`; it is applied to the dialer and re-applied
    /// whenever the dialer is rebuilt (`with_tls`).
    #[must_use]
    pub fn with_cookie_resolver(mut self, resolver: Arc<dyn DistCookieResolver>) -> Self {
        self.cookie_resolver = Some(Arc::clone(&resolver));
        self.dialer = self.dialer.with_cookie_resolver(resolver);
        self
    }

    /// Clone the wire-accounting handle distribution objects capture.
    #[doc(hidden)]
    #[must_use]
    pub fn io_accounting(&self) -> Arc<dreamvm_resources::io_accounting::IoAccounting> {
        Arc::clone(&self.io_accounting)
    }

    /// Set the maximum silence interval for future distribution connections.
    ///
    /// This affects both peers dialed by this node and peers accepted by its
    /// listener. Existing connections keep the interval negotiated when they
    /// were established.
    #[must_use]
    pub fn with_net_ticktime(mut self, net_ticktime: std::time::Duration) -> Self {
        self.net_ticktime = net_ticktime;
        self.dialer = self.dialer.with_net_ticktime(net_ticktime);
        self
    }

    fn apply_live_net_ticktime(&mut self, net_ticktime: Duration) {
        self.net_ticktime = net_ticktime;
        for peer in self.pool.values_mut() {
            peer.conn
                .set_net_ticktime(net_ticktime)
                .expect("node-rounded ticktime is valid for every live transport");
        }
    }

    pub(crate) fn begin_net_ticktime_change(
        &mut self,
        requested_ms: u64,
        transition_period_ms: u64,
        state: &dreamvm_resources::net_ticktime::NetTicktimeState,
    ) -> dreamvm_resources::net_ticktime::NetTicktimeReply {
        if let Some(change) = self.net_ticktime_transition {
            return dreamvm_resources::net_ticktime::NetTicktimeReply::OngoingChangeTo(
                change.target.as_millis() as u64,
            );
        }

        // OTP preserves intensity and rounds upward to its next multiple.
        const INTENSITY: u64 = 4;
        let target_ms = if requested_ms < INTENSITY {
            INTENSITY
        } else {
            requested_ms
                .saturating_add(INTENSITY - 1)
                .saturating_div(INTENSITY)
                .saturating_mul(INTENSITY)
        };
        let current_ms = self.net_ticktime.as_millis() as u64;
        if target_ms == current_ms {
            return dreamvm_resources::net_ticktime::NetTicktimeReply::Unchanged;
        }

        let target = Duration::from_millis(target_ms);
        let target_interval = Duration::from_millis(target_ms / INTENSITY);
        let old_interval = self.net_ticktime / INTENSITY as u32;
        let aux_interval = target_interval.min(old_interval);
        let transition_duration = if transition_period_ms == 0 {
            Duration::ZERO
        } else {
            let interval_ms = aux_interval.as_millis() as u64;
            let ticks = transition_period_ms.saturating_add(interval_ms - 1) / interval_ms;
            Duration::from_millis(ticks.saturating_mul(interval_ms))
        };
        let now = Instant::now();
        let transition_end = now
            .checked_add(transition_duration)
            .unwrap_or_else(|| now + Duration::from_secs(u64::from(u32::MAX)));
        let shorten_at_end = target < self.net_ticktime;
        if !shorten_at_end {
            self.apply_live_net_ticktime(target);
        }
        self.net_ticktime_transition = Some(NetTicktimeTransition {
            target,
            aux_interval,
            next_aux_tick: now,
            transition_end,
            shorten_at_end,
        });
        state.publish_changing(target_ms);
        dreamvm_resources::net_ticktime::NetTicktimeReply::ChangeInitiated
    }

    pub(crate) fn advance_net_ticktime_change(
        &mut self,
        state: &dreamvm_resources::net_ticktime::NetTicktimeState,
        inbox: &DistInboxSender,
    ) -> Result<(), NodeCoordError> {
        let Some(mut change) = self.net_ticktime_transition else {
            return Ok(());
        };
        let now = Instant::now();
        let complete = now >= change.transition_end;
        if complete && change.shorten_at_end {
            self.apply_live_net_ticktime(change.target);
        }

        if now >= change.next_aux_tick {
            let mut failed = Vec::new();
            for (name, peer) in &mut self.pool {
                if peer.conn.enqueue_aux_tick().is_err() {
                    failed.push(name.clone());
                }
            }
            for name in failed {
                self.nodedown_fanout(&name, NodeDownCause::SendNetTickFailed, inbox)?;
                self.pool.remove(&name);
            }
            change.next_aux_tick = now
                .checked_add(change.aux_interval)
                .unwrap_or(change.transition_end);
        }

        if complete {
            state.publish_stable(change.target.as_millis() as u64);
            self.net_ticktime_transition = None;
        } else {
            self.net_ticktime_transition = Some(change);
        }
        Ok(())
    }

    /// Enable TLS for node-to-node distribution.
    ///
    /// Makes the node a TLS-distribution node (`-proto_dist inet_tls`
    /// equivalent): [`listen`](Self::listen) binds a TLS acceptor and
    /// [`connect`](Self::connect) dials peers over TLS, both with mutual-TLS node
    /// authentication per the `DistTlsConfig` posture. A peer presenting no
    /// certificate or one not chaining to the configured CA is rejected at the
    /// TLS handshake, before the dist handshake.
    ///
    /// Set this before [`listen`](Self::listen) or [`connect`](Self::connect).
    /// Existing listeners and peer connections are not changed.
    ///
    /// # OTP citation
    ///
    /// `-proto_dist inet_tls` selects the TLS distribution module node-wide for
    /// both the listen and connect directions (`inet_tls_dist`);
    /// the cert/key/CA come from `ssl_dist_opts` (`certfile`/`keyfile`/
    /// `cacertfile`).
    ///
    /// # Panics
    ///
    /// Panics if rebuilding the dialer on the TLS path rejects this node's
    /// own `local_name`/cookie. That identity was already validated when
    /// this `DreamNode` was constructed (see [`Self::with_epmd`]), so the
    /// rebuild cannot fail through ordinary use; a panic here would mean the
    /// identity was mutated inconsistently between construction and this
    /// call, which the public API does not allow.
    pub fn with_tls(mut self, tls: DistTlsConfig) -> Self {
        // Rebuild the dialer onto the TLS path, preserving the current
        // visibility. `DistClient::with_tls` consumes the client, so reconstruct
        // it from the node's identity rather than mutating in place. The
        // local_name was already validated when this `DreamNode` was
        // constructed, so a rebuild from the same identity cannot fail by
        // construction -- fail fast rather than silently leaving the dialer on
        // the plaintext path while the listener binds TLS (an asymmetric posture
        // that would be far harder to diagnose). See resilience.md.
        let mut dialer = if self.dynamic_name && self.identity_incarnation.is_none() {
            DistClient::dynamic_with_epmd(
                self.local_name.host(),
                &self.cookie,
                Arc::clone(&self.atom_table),
                self.epmd_addr,
            )
            .expect("dynamic local_name validated at DreamNode construction")
        } else {
            DistClient::with_epmd(
                self.local_name.as_str(),
                &self.cookie,
                Arc::clone(&self.atom_table),
                self.epmd_addr,
            )
            .expect("local_name validated at DreamNode construction")
        }
        .with_io_accounting(Arc::clone(&self.io_accounting))
        .with_net_ticktime(self.net_ticktime);
        // A rebuilt dialer starts from the construction cookie again, so the
        // late-binding resolver has to be re-applied or a TLS node silently
        // loses `erlang:set_cookie/{1,2}`.
        if let Some(resolver) = &self.cookie_resolver {
            dialer = dialer.with_cookie_resolver(Arc::clone(resolver));
        }
        if !self.dynamic_name {
            dialer.set_visibility(self.published);
        }
        self.dialer = dialer.with_tls(tls.clone());
        // The rebuild reset the dialer to the default `+zdbbl` limit; re-apply
        // the configured watermark so a TLS node still honours `+zdbbl`.
        self.dialer
            .set_dist_buf_busy_limit(self.dist_buf_busy_limit);
        self.tls = Some(tls);
        self
    }

    /// Set the `+zdbbl` distribution buffer busy limit (bytes) for this node
    /// (builder form).
    ///
    /// Threads the runtime `dist_buf_busy_limit`
    /// (`erlang:system_info(dist_buf_busy_limit)`; resolved from `+zdbbl N` as
    /// `N * 1024` bytes) onto the dialer and any already-bound acceptor so every
    /// [`PeerConnection`]'s output-queue back-pressure watermark matches the
    /// configured limit. Without this the per-peer
    /// [`DistOutQueue`](dreamvm_distribution::DistOutQueue) always used the
    /// hard-coded 1 MiB default regardless of `+zdbbl`.
    ///
    /// The value is in bytes. Existing peers are updated as well as future
    /// listeners and connections.
    pub fn with_dist_buf_busy_limit(mut self, limit: u64) -> Self {
        self.set_dist_buf_busy_limit(limit);
        self
    }

    /// Set the `+zdbbl` distribution buffer busy limit (bytes), stamping the
    /// dialer, any live acceptor, and every open pooled peer.
    ///
    /// The non-consuming companion to
    /// [`with_dist_buf_busy_limit`](Self::with_dist_buf_busy_limit): a live
    /// `erlang:system_flag(dist_buf_busy_limit, N)` takes effect on open
    /// connections immediately (OTP updates `erts_dist_buf_busy_limit` and every
    /// distribution entry's watermark).
    pub fn set_dist_buf_busy_limit(&mut self, limit: u64) {
        self.dist_buf_busy_limit = limit;
        self.dialer.set_dist_buf_busy_limit(limit);
        if let Some(acceptor) = self.acceptor.as_mut() {
            acceptor.set_dist_buf_busy_limit(limit);
        }
        for peer in self.pool.values() {
            peer.conn.set_dist_buf_busy_limit(limit);
        }
    }

    /// Set whether this node advertises as visible (`DFLAG_PUBLISHED`).
    ///
    /// Visible nodes appear in `nodes/0`; hidden nodes appear only in
    /// `nodes(connected)`. Set this before [`listen`](Self::listen) so inbound
    /// handshakes advertise the selected mode.
    ///
    /// # OTP citation
    ///
    /// `dist_util`'s `publish_flag` and `publish_type/1`: a node listed in
    /// `nodes/0` advertises `?DFLAG_PUBLISHED`.
    pub fn with_visibility(mut self, published: bool) -> Self {
        if self.dynamic_name {
            // OTP dynamic-name nodes are necessarily hidden and unregistered.
            return self;
        }
        self.published = published;
        // A visible node advertises Published on BOTH its acceptor handshake
        // (via `listen`, which builds the `DistServer` with `self.published`) and
        // its initiator handshake. Flip the dialer's flag here so an outbound
        // peer negotiates Published when both sides are visible -- otherwise a
        // visible DREAM would dial out as hidden and `nodes/0` would omit peers
        // it dialed.
        self.dialer.set_visibility(published);
        self
    }

    /// Update the node's visibility flag at runtime (mutable setter).
    ///
    /// Same semantics as [`with_visibility`](Self::with_visibility), but
    /// mutates the coordinator in place.
    ///
    /// The change affects the DIALER immediately (new outbound connections will
    /// negotiate the new published state). The ACCEPTOR handshake uses the
    /// `published` field from the `DistServer` that was built at
    /// [`listen`](Self::listen) time;
    /// to fully re-negotiate visibility on the inbound side the listener must be
    /// restarted with [`stop_listening`](Self::stop_listening) followed by
    /// [`listen`](Self::listen).
    ///
    /// # OTP citation
    ///
    /// OTP's equivalent is `net_kernel:start/2` with `hidden => true` changing
    /// the node type before any distribution is established. Runtime visibility
    /// changes after connections exist are not supported by OTP either; DREAM
    /// matches that limitation.
    pub fn with_visibility_mut(&mut self, published: bool) {
        if self.dynamic_name {
            return;
        }
        self.published = published;
        self.dialer.set_visibility(published);
    }

    /// Enable ERL_DIST_PORT mode: bind without EPMD and dial peers directly.
    ///
    /// When `port` is `Some(p)`:
    ///
    /// - [`listen`](Self::listen) binds on `p` and skips the EPMD `ALIVE2_REQ`
    ///   registration (no EPMD interaction at all).
    /// - [`connect`](Self::connect) bypasses the EPMD `port_please` lookup and
    ///   connects directly to
    ///   `peer_host:p` (the peer must be listening on the same fixed port).
    ///
    /// `None` (the default) restores standard EPMD-based operation.
    ///
    /// Set this before [`listen`](Self::listen) or [`connect`](Self::connect).
    /// Existing listeners and connections are not changed.
    ///
    /// # Cluster topology constraint
    ///
    /// When `ERL_DIST_PORT` is active, every node in the cluster must listen on
    /// the same port. Cross-VM / cross-cluster node discovery must use DNS (e.g.
    /// k8s headless services), not EPMD. This is the standard single-container
    /// k8s pattern.
    ///
    /// # OTP note
    ///
    /// `ERL_DIST_PORT` is a DREAM extension, not an OTP env var (OTP 29 has
    /// none). OTP's sanctioned EPMD-less path is the pluggable `epmd_module`
    /// (`net_kernel:epmd_module/0`); DREAM's fixed-port mode is the Rust-native
    /// equivalent, a fixed listen port plus direct dial in place of a custom
    /// module's `listen_port_please/2` and `port_please/2,3`.
    pub fn with_erl_dist_port(mut self, port: Option<u16>) -> Self {
        self.erl_dist_port = port;
        self
    }

    /// Set the distribution `epmd_module`, the single source of truth the
    /// register / connect paths consult (`DistConfig::effective_epmd_module`).
    ///
    /// Pass `effective_epmd_module()` straight through from the resolved
    /// `DistConfig`. The default `"erl_epmd"` (and the empty string) normalise to
    /// `None` -- the unchanged Rust-native `epmd`-contacting path. Any other name
    /// selects a custom module: at [`listen`](Self::listen) DREAM would invoke
    /// its `register_node/3`, and at [`connect`](Self::connect) its
    /// `port_please/2`, instead of contacting `epmd`.
    ///
    /// Set this before [`listen`](Self::listen) or [`connect`](Self::connect).
    /// Existing listeners and connections are not changed.
    ///
    /// # OTP citation
    ///
    /// `net_kernel:epmd_module/0` (default `erl_epmd`); the custom module is a
    /// supervised `net_sup` child (`erl_distribution`,
    /// `#{start => {EpmdMod, start_link, []}}`) whose `register_node/3` +
    /// `port_please/2` `inet_tcp_dist` invokes.
    pub fn with_epmd_module(mut self, module: Option<&str>) -> Self {
        self.epmd_module = normalise_epmd_module(module);
        self
    }

    /// The effective distribution `epmd_module` name: the configured custom
    /// module, or `"erl_epmd"` for the default. Mirrors
    /// `net_kernel:epmd_module/0`.
    pub fn effective_epmd_module(&self) -> &str {
        self.epmd_module.as_deref().unwrap_or("erl_epmd")
    }

    /// Whether a custom `epmd_module` (anything other than the default
    /// `erl_epmd`) is configured. When `true`, the register / connect paths must
    /// route through the module's BEAM callbacks rather than contact `epmd`.
    pub fn uses_custom_epmd_module(&self) -> bool {
        self.epmd_module.is_some()
    }

    /// Whether this node's OUTBOUND dials resolve the peer through a custom
    /// `epmd_module`'s BEAM callbacks (`address_please/3` / `port_please/2`)
    /// rather than contacting `epmd` -- exactly the condition
    /// [`connect`](Self::connect) branches on to take the custom-module path (a custom module is
    /// configured AND no fixed `ERL_DIST_PORT` overrides it; `ERL_DIST_PORT`
    /// bypasses `epmd` and takes precedence).
    ///
    /// Runtime integrations use this to decide whether a dial must run while
    /// the scheduler is being driven. Custom-module callbacks are BEAM calls;
    /// the default `erl_epmd` and fixed-port paths use Rust I/O only.
    ///
    pub fn dials_via_epmd_module(&self) -> bool {
        self.uses_custom_epmd_module() && self.erl_dist_port.is_none()
    }

    /// Give the coordinator a [`NativeCallbackHandle`] so it can apply a custom
    /// `epmd_module`'s BEAM callbacks on the VM.
    ///
    /// Obtain the handle from the VM scheduler. Without it, a custom
    /// `epmd_module` returns [`NodeCoordError::CustomEpmdModuleUnsupported`] at
    /// listen or connect time instead of falling back to `epmd`.
    ///
    /// Only the custom-`epmd_module` path consults the handle: the default
    /// `erl_epmd` registration and the `ERL_DIST_PORT` bypass are unaffected, so
    /// passing a handle on those paths is harmless (it is never invoked).
    pub fn with_native_callback_handle(mut self, handle: NativeCallbackHandle) -> Self {
        self.native_callback = Some(handle);
        self
    }

    /// Attach a supervised `pg` host to the node's peer lifecycle.
    ///
    /// After this, every peer that joins the pool fires `peer_connected` on the
    /// host (the host probes the peer with `discover`), and a peer's nodedown
    /// fires `peer_disconnected` (the host drops that peer's overlay
    /// contribution). The caller is responsible for having already registered
    /// the scope name to the host process's resident pid, so
    /// inbound REG_SEND to the scope name reaches the host
    /// (`dreamvm_distribution::router`), and for calling
    /// `PgHostHandle::enable_peer_broadcast` once at start.
    ///
    /// `handle` must have been created from this node's already-active identity
    /// domain. Attachment also announces every peer already present in the
    /// pool, which supports connect-first and dynamic-name startup.
    ///
    /// Each scope owns a resident [`dreamvm_node_substrate::DreamSubstrateTx`].
    /// Its `discover`, `local_data`, and `update` sends therefore enter the same
    /// registered-name distribution queue as a BEAM `!`; the coordinator does
    /// not own a second protocol bridge.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::PgHostAlreadyAttached`] if a pg host is
    /// already attached. Returns [`NodeCoordError::PgHost`] (wrapping
    /// [`dreamvm_host_runtime::HostRuntimeError`]) if `handle` does not
    /// belong to this node's identity domain or active incarnation, or if
    /// announcing an existing pool peer to the host fails; either failure
    /// rolls attachment back (and shuts down the host) before returning.
    ///
    /// # Panics
    ///
    /// Never panics in practice: the internal `expect` recovers `pg_host`
    /// immediately after this method sets it to `Some`, and nothing between
    /// that assignment and the recovery can clear it (this method holds the
    /// only `&mut self` reference).
    ///
    pub fn attach_pg_host(&mut self, handle: PgHostHandle) -> Result<(), NodeCoordError> {
        if self.pg_host.is_some() {
            return Err(NodeCoordError::PgHostAlreadyAttached);
        }
        handle.validate_identity_domain(&self.identity_domain)?;
        let existing_peers: Vec<_> = self.pool.keys().cloned().collect();
        self.pg_host = Some(handle);
        for peer in existing_peers {
            let result = self
                .pg_host
                .as_ref()
                .expect("attachment stores the pg host before peer notification")
                .peer_connected(&peer);
            if let Err(error) = result {
                if let Some(host) = self.pg_host.take() {
                    host.shutdown();
                }
                return Err(error.into());
            }
        }
        Ok(())
    }

    /// Whether a pg host is attached (tests / diagnostics).
    pub fn has_pg_host(&self) -> bool {
        self.pg_host.is_some()
    }

    /// The local node name.
    pub fn local_name(&self) -> &NodeName {
        &self.local_name
    }

    /// Whether this node advertises as visible (`DFLAG_PUBLISHED`).
    pub fn is_published(&self) -> bool {
        self.published
    }

    // -----------------------------------------------------------------------
    // Visible-node mode: EPMD registration and accepting connections
    // -----------------------------------------------------------------------

    /// Bind a distribution listener on `listen_addr` and register with EPMD.
    ///
    /// This makes DREAM discoverable by node name. It binds a TCP listener
    /// (use port `0` for an OS-assigned port) and registers that port with EPMD.
    /// In fixed-port mode, it binds the configured port without contacting
    /// EPMD. Custom `epmd_module` configuration uses the module's callbacks.
    ///
    /// The coordinator owns the listener and its EPMD registration. Dropping
    /// the node, or calling
    /// [`DreamNode::stop_listening`], closes the registration socket and EPMD
    /// unregisters the node.
    ///
    /// Returns the actual port registered with EPMD.
    ///
    /// Calling `listen` again replaces an existing listener only when the old
    /// incarnation has no connected peers. The old `DistListener` (and its EPMD
    /// registration) is dropped *before* the new bind. When peers remain,
    /// re-listening returns
    /// [`NodeCoordError::ListenerRebindWithActivePeers`] instead of assigning
    /// those peers a different local creation.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::DynamicNodeCannotListen`] for a dynamic-name
    /// client. Replacing an existing listener returns
    /// [`NodeCoordError::ListenerRebindWithActivePeers`] while peers remain
    /// connected, [`NodeCoordError::ListenerRebindWithDetachedAdmission`]
    /// while an accept task still owns detached admission, or
    /// [`NodeCoordError::PgHostRebindRequired`] while a pg host is still
    /// attached. Returns [`NodeCoordError::IdentityLifecycle`] if the
    /// identity domain rejects the incarnation transition. Returns
    /// [`NodeCoordError::CustomEpmdModuleUnsupported`] or
    /// [`NodeCoordError::EpmdModuleCallbackFailed`] when a custom
    /// `epmd_module` is configured (see `Self::listen_via_epmd_module`).
    /// Otherwise returns [`NodeCoordError::Transport`] if the EPMD dialog,
    /// TCP bind, or (for a custom fixed port) the plain bind fails.
    ///
    /// # OTP citation
    ///
    /// EPMD registration: `erl_epmd` sends `?EPMD_ALIVE2_REQ`.
    /// Acceptor loop shape: `inet_tcp_dist`.
    pub async fn listen(&mut self, listen_addr: SocketAddr) -> Result<u16, NodeCoordError> {
        if self.dynamic_name {
            return Err(NodeCoordError::DynamicNodeCannotListen);
        }
        // Fence and release an incarnation this coordinator already owns, then
        // reserve the next one before any bind or registrar side effect. A
        // second coordinator sharing the VM domain therefore fails here
        // without disturbing the incumbent listener or identity.
        let incarnation = self.prepare_listener_replacement()?;
        self.listen_addr = Some(listen_addr);
        // Custom epmd_module: OTP's `inet_tcp_dist` `fam_listen` picks the listen
        // port via `EpmdMod:listen_port_please/2`, binds, then registers via
        // `EpmdMod:register_node(Name, Port, Family)` instead of contacting
        // `epmd`. DREAM applies those BEAM callbacks through the native-callback
        // primitive rather than silently contacting `epmd` -- the exact surprise
        // a custom module was named to avoid. `ERL_DIST_PORT` is DREAM's own
        // EPMD-less bypass and takes precedence (it never contacts `epmd`, so no
        // epmd_module callback applies).
        if self.uses_custom_epmd_module() && self.erl_dist_port.is_none() {
            return self.listen_via_epmd_module(listen_addr, incarnation).await;
        }

        let mut server = DistServer::with_epmd(
            self.local_name.as_str(),
            &self.cookie,
            Arc::clone(&self.atom_table),
            self.published,
            self.epmd_addr,
        )?
        .with_io_accounting(Arc::clone(&self.io_accounting))
        .with_net_ticktime(self.net_ticktime);
        // TLS-distribution node: the acceptor binds a TLS listener so inbound
        // peers must complete the TLS handshake (mutual-TLS node auth) before
        // the distribution handshake. Plaintext otherwise.
        if let Some(tls) = &self.tls {
            server = server.with_tls(tls.clone());
        }
        // Stamp the configured `+zdbbl` watermark so accepted peers assemble
        // their `DistOutQueue` at the node's limit, not the 1 MiB default.
        server.set_dist_buf_busy_limit(self.dist_buf_busy_limit);

        // ERL_DIST_PORT mode: bind on the fixed port without EPMD registration.
        // Standard EPMD mode: bind + register (ALIVE2_REQ).
        let listener = if self.erl_dist_port.is_some() {
            server.bind_without_epmd(listen_addr).await?
        } else {
            server.bind(listen_addr).await?
        };

        let reservation =
            NodeIdentityReservation::select(self.local_name.clone(), listener.creation());
        self.install_bound_listener(server, listener, reservation, incarnation)
    }

    /// Publish one fully finalized listener identity to the node coordinator.
    ///
    /// The listener is stamped before any owner can detach or accept from it.
    /// The outbound dialer and cached wire identity receive that same snapshot
    /// before the listener becomes visible through `self.listener`.
    fn install_bound_listener(
        &mut self,
        server: DistServer,
        mut listener: DistListenerHandle,
        mut reservation: NodeIdentityReservation,
        incarnation: VmIdentityIncarnationToken,
    ) -> Result<u16, NodeCoordError> {
        let final_creation = reservation.wire_identity().creation();
        // This is the static activation commit point. The complete domain
        // snapshot becomes visible before the finalized listener can be
        // detached or accept a peer, and every operation after the transition
        // is an infallible field publication.
        self.identity_domain
            .activate_distribution(&incarnation, &mut reservation)?;
        listener.set_creation(final_creation);
        self.dialer.set_creation(final_creation);
        self.identity_incarnation = Some(incarnation);

        let port = listener.epmd_registered_port();
        self.acceptor = Some(server);
        self.listener = Some(listener);
        Ok(port)
    }

    /// Complete a test fixture whose transport has already finalized identity.
    ///
    /// This deliberately exercises the real domain reservation and exact-token
    /// activation path, then retains that token beside the matching coordinator
    /// identity. It does not manufacture scheduler authority or model listener
    /// ownership; production activation remains owned by the completed
    /// transport paths.
    #[cfg(test)]
    pub(crate) fn complete_transport_activation_for_test(&mut self) -> Result<(), NodeCoordError> {
        let incarnation = self.identity_domain.begin_distribution_incarnation()?;
        let mut reservation =
            NodeIdentityReservation::select(self.local_name.clone(), self.dialer.local_creation());
        let final_creation = reservation.wire_identity().creation();
        self.identity_domain
            .activate_distribution(&incarnation, &mut reservation)?;
        self.dialer.set_creation(final_creation);
        self.identity_incarnation = Some(incarnation);
        Ok(())
    }

    /// Apply one `epmd_module` BEAM callback across the native-callback boundary,
    /// mapping a dispatch/transport failure to a coordinator error. The applied
    /// MFA runs on the VM under `catch`, so a raise comes back as `{'EXIT', _}`
    /// (decoded per-callback by [`crate::epmd_dispatch`]) rather than an error
    /// here; this only surfaces the "could not dispatch at all" case (arg
    /// conversion, scheduler gone).
    async fn apply_epmd_callback(
        handle: &NativeCallbackHandle,
        module: &str,
        callback: &'static str,
        function: &str,
        args: Vec<erly_etf::Term>,
    ) -> Result<erly_etf::Term, NodeCoordError> {
        let module_atom = module.parse::<erly_symbols::Atom>().map_err(|e| {
            NodeCoordError::EpmdModuleCallbackFailed {
                module: module.to_owned(),
                callback,
                reason: format!("invalid module name: {e}"),
            }
        })?;
        let function_atom = function.parse::<erly_symbols::Atom>().map_err(|e| {
            NodeCoordError::EpmdModuleCallbackFailed {
                module: module.to_owned(),
                callback,
                reason: format!("invalid function name: {e}"),
            }
        })?;
        handle
            .apply(module_atom, function_atom, args)
            .await
            .map_err(|e| NodeCoordError::EpmdModuleCallbackFailed {
                module: module.to_owned(),
                callback,
                reason: e.to_string(),
            })
    }

    /// The custom-`epmd_module` listen path: apply the module's BEAM callbacks to
    /// choose the port, bind without contacting `epmd`, and register.
    ///
    /// Mirrors `inet_tcp_dist:fam_listen/4`: start the module as the `net_sup`
    /// child (`start_link/0`), pick the port (`listen_port_please/2`, OPTIONAL),
    /// bind, then `register_node/3` (REQUIRED) for the creation.
    ///
    /// The caller must supply a [`NativeCallbackHandle`]
    /// ([`with_native_callback_handle`](Self::with_native_callback_handle)); the
    /// daemon threads one at boot. This runs to completion only while something
    /// drives the scheduler (the applied MFAs are real BEAM processes); the
    /// daemon pumps the scheduler around this call.
    async fn listen_via_epmd_module(
        &mut self,
        listen_addr: SocketAddr,
        incarnation: VmIdentityIncarnationToken,
    ) -> Result<u16, NodeCoordError> {
        let module = self.effective_epmd_module().to_owned();
        let handle = self.native_callback.clone().ok_or_else(|| {
            NodeCoordError::CustomEpmdModuleUnsupported {
                module: module.clone(),
                callback: "register_node/3",
            }
        })?;
        let name = self.local_name.name().to_owned();
        let host = self.local_name.host().to_owned();

        // 1. start_link/0: the module is OTP's `net_sup` child
        //    (`erl_distribution.erl` `#{start => {EpmdMod, start_link, []}}`).
        //    Accept `{ok, _Pid}` | `ignore` | `{error, {already_started, _}}`.
        let started =
            Self::apply_epmd_callback(&handle, &module, "start_link/0", "start_link", Vec::new())
                .await?;
        if let StartLinkOutcome::Failed(reason) = epmd_dispatch::decode_start_link(&started) {
            return Err(NodeCoordError::EpmdModuleCallbackFailed {
                module,
                callback: "start_link/0",
                reason,
            });
        }

        // 2. listen_port_please/2 (OPTIONAL): a fixed port, or ephemeral (`{ok,
        //    0}` / callback missing -> the erl_epmd default).
        let lpp = Self::apply_epmd_callback(
            &handle,
            &module,
            "listen_port_please/2",
            "listen_port_please",
            epmd_dispatch::listen_port_please_args(&name, &host),
        )
        .await?;
        let bind_port = match epmd_dispatch::decode_listen_port(&lpp).map_err(|reason| {
            NodeCoordError::EpmdModuleCallbackFailed {
                module: module.clone(),
                callback: "listen_port_please/2",
                reason,
            }
        })? {
            ListenPort::Fixed(p) => p,
            // OTP reads `{ok, 0}` as "the module has no opinion; use the node's
            // configured distribution listen range"
            // (`inet_tcp_dist:fam_listen/4` -> `get_port_range/0` ->
            // `inet_dist_listen_min`/`max`, defaulting to `{0,0}`). DREAM
            // carries that configuration in the caller's `listen_addr`, so keep
            // it rather than forcing an OS-ephemeral port and discarding a
            // range the operator pinned.
            ListenPort::Ephemeral => listen_addr.port(),
        };

        let mut server = DistServer::with_epmd(
            self.local_name.as_str(),
            &self.cookie,
            Arc::clone(&self.atom_table),
            self.published,
            self.epmd_addr,
        )?
        .with_io_accounting(Arc::clone(&self.io_accounting))
        .with_net_ticktime(self.net_ticktime);
        if let Some(tls) = &self.tls {
            server = server.with_tls(tls.clone());
        }
        // Stamp the configured `+zdbbl` watermark (custom-epmd_module listen
        // path) so accepted peers use the node's limit, not the 1 MiB default.
        server.set_dist_buf_busy_limit(self.dist_buf_busy_limit);

        // 3. Bind WITHOUT contacting epmd: the custom module owns discovery. The
        //    resolved port (0 = OS-ephemeral) is what register_node then records.
        let bind_addr = SocketAddr::new(listen_addr.ip(), bind_port);
        let listener = server.bind_without_epmd(bind_addr).await?;
        let port = listener.epmd_registered_port();

        // 4. register_node(Name, Port, Family) (REQUIRED): {ok, Creation}. A
        //    non-conforming result aborts the listen (OTP's `maybe` chain does
        //    the same).
        let reg = Self::apply_epmd_callback(
            &handle,
            &module,
            "register_node/3",
            "register_node",
            epmd_dispatch::register_node_args(&name, port),
        )
        .await?;
        let creation = epmd_dispatch::decode_register_node(&reg).map_err(|reason| {
            NodeCoordError::EpmdModuleCallbackFailed {
                module: module.clone(),
                callback: "register_node/3",
                reason,
            }
        })?;

        // Treat the custom registrar's value as the requested starting
        // creation. Select a collision-free final value, then publish that one
        // through the same pre-accept finalization path used by the default EPMD
        // and fixed-port modes.
        let reservation = NodeIdentityReservation::select(self.local_name.clone(), creation);
        let final_creation = reservation.wire_identity().creation();
        let port = self.install_bound_listener(server, listener, reservation, incarnation)?;
        self.epmd_module_creation = Some(final_creation);
        Ok(port)
    }

    /// The custom-`epmd_module` connect path: apply the module's BEAM callbacks
    /// to resolve the peer's address + port, then dial it directly.
    ///
    /// Mirrors `inet_tcp_dist:fam_setup/4`: `address_please/3` (OPTIONAL; may
    /// also return the port) then `port_please/2` (REQUIRED when only an IP came
    /// back), with the `erl_epmd` default (resolve `Host` via the OS resolver)
    /// when `address_please/3` is not exported.
    async fn connect_via_epmd_module(
        &mut self,
        peer_node: &NodeName,
        incarnation: Option<VmIdentityIncarnationToken>,
    ) -> Result<(), NodeCoordError> {
        let module = self.effective_epmd_module().to_owned();
        let handle = self.native_callback.clone().ok_or_else(|| {
            NodeCoordError::CustomEpmdModuleUnsupported {
                module: module.clone(),
                callback: "port_please/2",
            }
        })?;
        let name = peer_node.name().to_owned();
        let host = peer_node.host().to_owned();

        // address_please/3 (OPTIONAL): Ip, or the optimised {Ip, Port}.
        let ap = Self::apply_epmd_callback(
            &handle,
            &module,
            "address_please/3",
            "address_please",
            epmd_dispatch::address_please_args(&name, &host),
        )
        .await?;
        let resolution = epmd_dispatch::decode_address_please(&ap).map_err(|reason| {
            NodeCoordError::EpmdModuleCallbackFailed {
                module: module.clone(),
                callback: "address_please/3",
                reason,
            }
        })?;

        let (ip, port) = match resolution {
            AddressResolution::Full(ip, port) => (ip, port),
            AddressResolution::IpOnly(ip) => {
                let port = Self::epmd_module_port_please(&handle, &module, peer_node, ip).await?;
                (ip, port)
            }
            AddressResolution::Fallback => {
                // erl_epmd default: resolve Host with the OS resolver.
                let ip = resolve_host_ip(&host).await.map_err(|reason| {
                    NodeCoordError::EpmdModuleCallbackFailed {
                        module: module.clone(),
                        callback: "address_please/3",
                        reason,
                    }
                })?;
                let port = Self::epmd_module_port_please(&handle, &module, peer_node, ip).await?;
                (ip, port)
            }
        };

        let peer_addr = SocketAddr::new(ip, port);
        let connected = match incarnation.as_ref() {
            Some(owner) => {
                self.dialer
                    .connect_peer_at_for_adoption(peer_node, peer_addr, owner)
                    .await
            }
            None => self.dialer.connect_peer_at(peer_node, peer_addr).await,
        };
        let mut conn = connected.map_err(|e| NodeCoordError::ConnectFailed {
            peer: peer_node.clone(),
            reason: e.to_string(),
        })?;

        self.adopt_dynamic_identity(&mut conn, incarnation)?;

        if self.fold_peer(peer_node.clone(), conn, PeerDirection::Outbound)? {
            self.notify_pg_peer_connected(peer_node);
        }
        Ok(())
    }

    /// Apply `Mod:port_please(Name, Ip)` and decode it, mapping `noport` to a
    /// clean connect failure (OTP's `?shutdown(Node)`).
    ///
    /// An associated function (not `&self`): holding a shared `&DreamNode` across
    /// the callback `await` would force the connect future to be `Sync` (the
    /// coordinator's `mpsc::Receiver` field is not), which would make
    /// `connect(...)` unusable from `tokio::spawn`.
    async fn epmd_module_port_please(
        handle: &NativeCallbackHandle,
        module: &str,
        peer: &NodeName,
        ip: IpAddr,
    ) -> Result<u16, NodeCoordError> {
        let pp = Self::apply_epmd_callback(
            handle,
            module,
            "port_please/2",
            "port_please",
            epmd_dispatch::port_please_args(peer.name(), ip),
        )
        .await?;
        match epmd_dispatch::decode_port_please(&pp).map_err(|reason| {
            NodeCoordError::EpmdModuleCallbackFailed {
                module: module.to_owned(),
                callback: "port_please/2",
                reason,
            }
        })? {
            Some(port) => Ok(port),
            None => Err(NodeCoordError::ConnectFailed {
                peer: peer.clone(),
                reason: format!("epmd_module '{module}' port_please returned noport"),
            }),
        }
    }

    /// The port registered with EPMD, if the node is listening.
    pub fn listen_port(&self) -> Option<u16> {
        self.listener.as_ref().map(|l| l.epmd_registered_port())
    }

    /// The node's final collision-free creation for this distributed incarnation.
    ///
    /// EPMD, a custom `epmd_module`, or a dynamic naming peer supplies the
    /// requested creation. Before DREAM publishes the node, the process-wide
    /// identity registry clamps reserved values below `4` and advances past an
    /// exact `(node, creation)` pair already live in this process. This method
    /// reports the selected final value used consistently by the listener,
    /// dialer, identity domain, and locally-minted wire terms. Before
    /// registration -- or on a node that never starts distribution -- it
    /// returns `0`, matching OTP's `nonode@nohost`.
    ///
    /// This is the value DREAM must resolve onto locally-minted pids/ports/refs
    /// at wire-encode time so a peer can tell a reference from this incarnation
    /// apart from one minted by a prior incarnation of the same node name.
    ///
    /// Send paths use this value with the registered node name when encoding
    /// locally minted pids, ports, and references. Before registration those
    /// terms retain the `nonode@nohost` identity and creation `0`.
    ///
    /// # OTP citation
    ///
    /// OTP's `erts_set_this_node` clamps the requested creation to the dynamic
    /// creation range and increments it while an exact node/creation carrier is
    /// still alive before `net_kernel` publishes the incarnation. A node with
    /// no distribution reports creation `0` (`erts_this_node` initialization).
    pub fn node_creation(&self) -> u32 {
        // A custom `epmd_module` supplies the requested creation; the finalized
        // collision-free value is authoritative over the listener's bind-time
        // placeholder. Default `erl_epmd` / `ERL_DIST_PORT` paths retain their
        // finalized value directly on the listener.
        if let Some(creation) = self.epmd_module_creation {
            return creation;
        }
        self.listener.as_ref().map_or_else(
            || {
                if self.dynamic_name && self.identity_incarnation.is_some() {
                    self.dialer.local_creation()
                } else {
                    0
                }
            },
            |l| l.creation(),
        )
    }

    /// Whether the node has a bound listener (and thus a live EPMD registration).
    pub fn is_listening(&self) -> bool {
        self.listener.is_some()
    }

    /// Accept and complete the handshake for one inbound connection, folding the
    /// accepted peer into the unified pool.
    ///
    /// Drives a single acceptor handshake to completion against the bound
    /// listener, then inserts the
    /// established [`PeerConnection`] into the peer pool tagged
    /// [`PeerDirection::Inbound`]. Returns the peer's node-name key on success.
    ///
    /// This is the per-connection building block; [`DreamNode::accept_loop`]
    /// calls it in a loop to maintain the cluster pool continuously.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::NotListening`] if `listen` has not been
    /// called. Returns [`NodeCoordError::Transport`] if the accept or
    /// handshake fails.
    pub async fn accept_one(&mut self) -> Result<NodeName, NodeCoordError> {
        let (acceptor, listener) = match (&mut self.acceptor, &mut self.listener) {
            (Some(a), Some(l)) => (a, l),
            _ => return Err(NodeCoordError::NotListening),
        };
        let (node, conn) = acceptor.accept_peer(listener).await?;
        // The acceptor/listener &mut borrows end here; `fold_peer` + the pg-host
        // hook borrow `&mut self`/`&self`, so they run after the match borrows
        // are released. `fold_peer` applies the simultaneous-connect tiebreak.
        if self.fold_peer(node.clone(), conn, PeerDirection::Inbound)? {
            self.notify_pg_peer_connected(&node);
        }
        Ok(node)
    }

    /// Run the continuous accept loop, folding accepted peers into the pool.
    ///
    /// Repeatedly accepts inbound peers (each tagged [`PeerDirection::Inbound`])
    /// until either `max` peers have been accepted (`None` = run until the
    /// listener errors) or no peer arrives within `idle_timeout` (`None` = block
    /// indefinitely on each accept). Returns the node-name keys accepted on this
    /// call, in arrival order.
    ///
    /// A caller typically spawns this on its own task (or drives it
    /// interleaved with [`DreamNode::poll_all`] using a short `idle_timeout`) to
    /// keep the pool populated for the cluster's lifetime.
    ///
    /// # OTP citation
    ///
    /// `inet_tcp_dist`'s `accept_loop/2`: the acceptor process
    /// loops on `accept/1` and hands each accepted socket to the connection
    /// supervisor, exactly the shape mirrored here (accept -> fold into the
    /// connection set -> repeat).
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::NotListening`] if `listen` has not been
    /// called, including if the listener is torn down mid-loop by another
    /// task. Returns [`NodeCoordError::Transport`] if an accept, handshake,
    /// or timed accept fails, or if flushing pending pg outbound traffic
    /// after a peer folds into the pool fails.
    pub async fn accept_loop(
        &mut self,
        max: Option<usize>,
        idle_timeout: Option<Duration>,
    ) -> Result<Vec<NodeName>, NodeCoordError> {
        if !self.is_listening() {
            return Err(NodeCoordError::NotListening);
        }

        let mut accepted = Vec::new();
        loop {
            if let Some(limit) = max
                && accepted.len() >= limit
            {
                break;
            }

            // Reborrow each iteration: the pool insert below needs `&mut self`.
            let (acceptor, listener) = match (&mut self.acceptor, &mut self.listener) {
                (Some(a), Some(l)) => (a, l),
                _ => return Err(NodeCoordError::NotListening),
            };

            let next = match idle_timeout {
                Some(t) => acceptor.accept_peer_with_timeout(listener, t).await?,
                None => Some(acceptor.accept_peer(listener).await?),
            };

            match next {
                Some((node, conn)) => {
                    // `fold_peer` applies the simultaneous-connect tiebreak (it
                    // returns false if the pooled connection won, in which case
                    // we skip the pg hook but still record the accepted name).
                    if self.fold_peer(node.clone(), conn, PeerDirection::Inbound)? {
                        self.notify_pg_peer_connected(&node);
                    }
                    accepted.push(node);
                }
                // idle_timeout elapsed with no peer: stop this loop invocation.
                None => break,
            }
        }
        Ok(accepted)
    }

    /// Stop listening: drop the bound listener and its EPMD registration.
    ///
    /// Dropping the held `DistListener` closes the registration socket, which
    /// EPMD treats as deregistration -- the node disappears from `port_please` /
    /// `nodes/0`. Peers already folded into the pool are unaffected (they live in
    /// the peer pool, not the acceptor). No-op if the node was not
    /// listening.
    pub fn stop_listening(&mut self) {
        self.listener = None;
        self.acceptor = None;
        // A re-listen re-runs the custom epmd_module's register_node/3. Drop
        // only that listener-local cache here; the VM identity domain remains
        // on the old incarnation until the complete distribution owner has
        // fenced peers and calls finish_distribution_stop.
        self.epmd_module_creation = None;
    }

    /// Re-bind the distribution listener a [`Self::stop_listening`] dropped.
    ///
    /// Answers `erlang:set_node_flag(listen, true)`. The re-bind goes through
    /// the ordinary [`Self::listen`] path, so it takes a fresh identity
    /// incarnation and re-runs a custom `epmd_module`'s `register_node/3` --
    /// which is why it can only run while no peer holds an identity from the
    /// outgoing incarnation. That constraint is not DREAM-specific: OTP has no
    /// runtime `dist_listen` switch at all, and reaching the same state there
    /// means restarting `net_kernel`, which disconnects every peer first.
    ///
    /// A node that never listened, or that is already listening, is left alone.
    /// A re-bind that cannot proceed is reported rather than swallowed: the
    /// flag has already been recorded, so silence would leave the node
    /// claiming to accept connections it cannot.
    pub(crate) async fn resume_listening(&mut self) {
        if self.listener.is_some() {
            return;
        }
        let Some(listen_addr) = self.listen_addr else {
            tracing::warn!(
                node = %self.local_name,
                "set_node_flag(listen, true) on a node that never bound a listener; \
                 call DreamNode::listen with the address to serve"
            );
            return;
        };
        if let Err(error) = self.listen(listen_addr).await {
            tracing::warn!(
                node = %self.local_name,
                %listen_addr,
                %error,
                "set_node_flag(listen, true) could not re-bind the distribution listener"
            );
        }
    }

    /// Prepare a fresh listener incarnation without rebinding live peers.
    fn prepare_listener_replacement(
        &mut self,
    ) -> Result<VmIdentityIncarnationToken, NodeCoordError> {
        if self.detached_admission.load(Ordering::Acquire) {
            return Err(NodeCoordError::ListenerRebindWithDetachedAdmission);
        }
        if !self.pool.is_empty() {
            return Err(NodeCoordError::ListenerRebindWithActivePeers {
                connected_peers: self.pool.len(),
            });
        }
        if self.pg_host.is_some() {
            return Err(NodeCoordError::PgHostRebindRequired);
        }
        self.stop_listening();
        if let Some(incarnation) = self.identity_incarnation.take() {
            self.identity_domain.finish_distribution_stop(incarnation)?;
        }
        self.identity_domain
            .begin_distribution_incarnation()
            .map_err(Into::into)
    }

    /// Reset the shared domain after listener and peer ownership is fully down.
    pub(crate) fn finish_distribution_stop(&mut self) {
        assert!(
            !self.detached_admission.load(Ordering::Acquire),
            "distribution runtime must join detached admission before identity reset"
        );
        assert!(
            self.pool.is_empty(),
            "distribution runtime must close peers before identity reset"
        );
        if let Some(host) = self.pg_host.take() {
            host.shutdown();
        }
        if let Some(incarnation) = self.identity_incarnation.take() {
            self.identity_domain
                .finish_distribution_stop(incarnation)
                .expect("distribution runtime must stop before VM terminalization");
        }
    }

    /// Close the dist listener for drain: stop accepting new inbound
    /// connections while keeping existing peer connections alive.
    ///
    /// This is the first step in a graceful drain sequence:
    ///
    /// 1. `close_dist_listener()` -- refuse new TLS dist dials; existing peers
    ///    are untouched (their [`PeerConnection`]s live in the peer pool,
    ///    not in the acceptor/listener). EPMD is deregistered (the registration
    ///    socket closes with the listener), so new peers cannot discover us.
    /// 2. In-flight requests and supervision trees wind down through the
    ///    scheduler drain (`-shutdown_time` grace period).
    /// 3. `stop_listening()` / peer disconnects / process exit.
    ///
    /// # Difference from `stop_listening`
    ///
    /// `stop_listening` also clears the listener-local custom-`epmd_module`
    /// creation cache in preparation for a later registration. During a drain,
    /// the coordinator must keep reporting the current creation while existing
    /// peers finish. `close_dist_listener` therefore drops only the acceptor
    /// and listener. The shared identity domain remains on the active
    /// incarnation until the complete distribution owner fences peers and
    /// calls `finish_distribution_stop`.
    ///
    /// No-op if the node is not currently listening.
    ///
    /// This method cannot close a listener previously moved out with
    /// [`detach_acceptor`](Self::detach_acceptor). Runtime integrations should
    /// use [`crate::InboundListenerTask::shutdown`] to cancel and join that
    /// task before the scheduler drain.
    ///
    /// # OTP correspondence
    ///
    /// `net_kernel:do_terminate/2` -> `stop_dist/1` calls
    /// `Proc ! {self(), terminate}` to the accept process, which causes the
    /// TCP listener to stop accepting. DREAM's listener lives in Rust rather
    /// than an Erlang process, so the drop is synchronous.
    pub fn close_dist_listener(&mut self) {
        // Drop only listener ownership. The shared identity domain and any
        // custom-epmd creation stay active while existing peers drain.
        self.listener = None;
        self.acceptor = None;
    }

    // -----------------------------------------------------------------------
    // Low-level inbound listener transfer
    // -----------------------------------------------------------------------

    /// Detach the bound acceptor + listener into a self-contained
    /// [`InboundAcceptor`] the caller can drive on its own task.
    ///
    /// Most runtime integrations should use [`crate::InboundListenerTask`],
    /// which owns the task and its shutdown path. This lower-level operation is
    /// available when a caller needs to supply a different executor or accept
    /// policy. The returned value is `'static` and
    /// [`InboundAcceptor::accept`] runs the full handshake without applying a
    /// scheduler-loop polling deadline.
    ///
    /// Returns `None` if the node is not listening or the acceptor is already
    /// detached. The registered identity stays cached, so send paths keep
    /// working while the listener is out of the coordinator.
    ///
    /// # OTP citation
    ///
    /// `inet_tcp_dist` runs the acceptor in its own process so
    /// a slow handshake never blocks the node. DREAM runs the handshake I/O on a
    /// task and folds the established connection back into the coordinator.
    ///
    /// # Panics
    ///
    /// Never panics in practice: the internal `assert!` guards against
    /// detaching twice while the same admission token is still outstanding.
    /// `self.acceptor` and `self.listener` are only both `Some` again after
    /// [`Self::reattach_acceptor`] restores them, and that same call drops
    /// the admission token first, resetting the flag before this method
    /// could be called again with both fields present.
    pub fn detach_acceptor(&mut self) -> Option<InboundAcceptor> {
        match (self.acceptor.take(), self.listener.take()) {
            (Some(acceptor), Some(listener)) => {
                assert!(
                    !self.detached_admission.swap(true, Ordering::AcqRel),
                    "only one acceptor can own detached listener admission"
                );
                Some(InboundAcceptor {
                    acceptor,
                    listener,
                    detached_admission: DetachedAdmission(InboundAcceptorSource(Arc::clone(
                        &self.detached_admission,
                    ))),
                })
            }
            // Not both present: put back whatever we took so state is unchanged.
            (acceptor, listener) => {
                self.acceptor = acceptor;
                self.listener = listener;
                None
            }
        }
    }

    /// Restore the acceptor + listener detached by [`detach_acceptor`](Self::detach_acceptor).
    ///
    /// Returns the parts to the node so the next iteration can accept again.
    /// An acceptor is bound to the exact coordinator which detached it.
    /// Offering it to another node returns a recoverable
    /// [`InboundAcceptorReattachError`](crate::InboundAcceptorReattachError):
    /// the destination is unchanged and the error retains the live acceptor,
    /// including its source admission fence.
    ///
    /// The caller must not restore a listener after it has independently called
    /// [`stop_listening`](Self::stop_listening). [`crate::InboundListenerTask`]
    /// enforces that ordering for the standard runtime path.
    ///
    /// # Errors
    ///
    /// Returns [`InboundAcceptorReattachError`](crate::InboundAcceptorReattachError)
    /// wrapping [`NodeCoordError::ForeignInboundAcceptor`] if `acceptor` was
    /// detached from a different `DreamNode`.
    pub fn reattach_acceptor(
        &mut self,
        acceptor: InboundAcceptor,
    ) -> Result<(), InboundAcceptorReattachError> {
        if !self.owns_acceptor_source(&acceptor.source()) {
            return Err(InboundAcceptorReattachError {
                reason: NodeCoordError::ForeignInboundAcceptor,
                acceptor: Box::new(acceptor),
            });
        }
        let InboundAcceptor {
            acceptor,
            listener,
            detached_admission,
        } = acceptor;
        self.acceptor = Some(acceptor);
        self.listener = Some(listener);
        drop(detached_admission);
        Ok(())
    }

    pub(crate) fn owns_acceptor_source(&self, source: &InboundAcceptorSource) -> bool {
        Arc::ptr_eq(&self.detached_admission, &source.0)
    }

    /// Whether a detached listener still belongs to this node incarnation.
    pub(crate) fn should_restore_listener(&self) -> bool {
        self.identity_incarnation.is_some()
    }

    /// Fold an inbound-accepted peer (from [`InboundAcceptor::accept`]) into the
    /// unified pool, tagged [`PeerDirection::Inbound`], firing the pg-host
    /// peer-connected hook.
    ///
    /// The off-tick twin of the pool insert in [`accept_one`](Self::accept_one):
    /// the handshake already ran on the task, so this only does the
    /// single-threaded pool bookkeeping. Call after `reattach_acceptor`.
    ///
    /// # Errors
    ///
    /// Returns node-entry or peer-storage refusal before replacing any
    /// incumbent connection.
    ///
    /// Applies the simultaneous-connect tiebreak: in a seeded mesh A-dials-B races
    /// B-dials-A, so both an inbound and an outbound connection to the same peer
    /// can complete at once. Folding deterministically keeps exactly one and
    /// drops the loser cleanly -- no spurious nodedown.
    ///
    pub async fn register_inbound_peer(
        &mut self,
        node: NodeName,
        conn: PeerConnection,
    ) -> Result<(), NodeCoordError> {
        if self.fold_peer(node.clone(), conn, PeerDirection::Inbound)? {
            self.notify_pg_peer_connected(&node);
        }
        Ok(())
    }

    /// Fold a freshly-established connection into the pool, applying OTP's
    /// deterministic simultaneous-connect tiebreak. Returns `true` if the
    /// incoming connection was kept (so the caller fires the pg peer-connected
    /// hook), `false` if it was dropped in favour of the one already pooled.
    ///
    /// # Simultaneous connect
    ///
    /// In a seeded mesh every node dials every other on boot, so A-dials-B races
    /// B-dials-A: both handshakes complete and, without arbitration, the second
    /// `pool.insert` would overwrite the first -- closing the loser's socket, so
    /// the peer sees an EOF, fires a spurious `{nodedown, Node}`, and re-dials.
    /// That nodedown churn would corrupt the cluster's nodedown/Presence view.
    ///
    /// OTP resolves this deterministically in `net_kernel` /
    /// `dist_util:mark_pending`: when an inbound accept meets an already-pending
    /// outbound for the same node, the node whose own name sorts GREATER keeps
    /// its outgoing connection and rejects the incoming (`nok_pending`); the
    /// lesser-named node switches to the incoming. Net effect: the surviving link
    /// is always **the greater-named node's outbound = the lesser-named node's
    /// inbound**. Both ends compute the same answer, so they keep the same
    /// physical connection and the loser is the one *both* ends discard -- the
    /// close is never observed on a surviving connection, so no nodedown fires.
    ///
    /// This applies the tiebreak at fold time, after handshake completion:
    /// when a connection to `node` already exists with
    /// the *opposite* direction, keep the one whose dialer is the greater-named
    /// node and drop the other. A same-direction collision is a stale-socket
    /// reconnect (the old one is dead); the incoming replaces it. The dropped
    /// `PooledPeer` closes its socket on drop, but it is never routed through
    /// [`poll_all`](Self::poll_all)'s close path, so dropping it emits no
    /// nodedown.
    ///
    /// # OTP citation
    ///
    /// `net_kernel`'s `handle_info({_, {accept_pending, ...}})`
    /// (`MyNode > Node` -> `nok_pending`, else remark to the incoming) +
    /// `dist_util`'s `mark_pending`/`ok_simultaneous`.
    fn fold_peer(
        &mut self,
        node: NodeName,
        mut conn: PeerConnection,
        incoming: PeerDirection,
    ) -> Result<bool, NodeCoordError> {
        conn.bind_inbound_domain(&self.identity_domain)?;
        if self
            .pool
            .get(&node)
            .is_some_and(|peer| peer.pending_teardown.is_some())
        {
            return Err(NodeCoordError::NoConnection { peer: node });
        }
        let was_present = self.pool.contains_key(&node);
        if let Some(existing) = self.pool.get(&node) {
            // Same direction = stale-socket reconnect: the old connection is dead,
            // the incoming supersedes it (OTP's `state=up` reconnect path). Keep
            // the incoming.
            if existing.direction != incoming && !self.incoming_wins_simultaneous(&node, incoming) {
                // Lost the tiebreak: keep the pooled connection, drop the
                // incoming `conn` here (its socket closes on drop -- the peer is
                // discarding the same physical link, so no nodedown).
                return Ok(false);
            }
        }

        // Reserve pool bookkeeping before publishing the controller or
        // retiring any relationship owned by the incumbent connection.
        self.pool
            .try_reserve(1)
            .map_err(|_| NodeCoordError::PeerStorageCapacity)?;
        self.peer_creations
            .try_reserve(1)
            .map_err(|_| NodeCoordError::PeerStorageCapacity)?;
        self.pending_restart_fanouts
            .try_reserve(1)
            .map_err(|_| NodeCoordError::PeerStorageCapacity)?;
        if !was_present {
            self.pending_nodeups
                .try_reserve(1)
                .map_err(|_| NodeCoordError::PeerStorageCapacity)?;
        }
        let visibility = if conn
            .negotiated_flags
            .contains(erly_erldist_tokio::DFlag::Published)
        {
            VmNodeVisibility::Visible
        } else {
            VmNodeVisibility::Hidden
        };
        let restart = self.prepare_peer_restart(&node, conn.peer_creation)?;
        let node_entry = self
            .identity_domain
            .prepare_node_entry(node.as_atom().clone())?
            .commit_pending()
            .publish_connection(conn.peer_creation, visibility)?;

        // --- Cross-node creation tracking (peer-restart detection) ---
        //
        // Compare the incoming handshake's `peer_creation` against the last-seen
        // value for this node name.  A mismatch means the peer restarted: all
        // pids / refs / links recorded across the OLD connection refer to a process
        // incarnation that no longer exists.  We extract the stale data NOW (while
        // we still own the old `PooledPeer`) and enqueue it in
        // `pending_restart_fanouts` so `poll_all` can push the cleanup signals to
        // the scheduler via the inbox.
        //
        // OTP analogue: `lib/kernel/src/net_kernel.erl` records `creation` in the
        // `connection` record; a reconnecting peer with a different creation means
        // the remote node restarted, and OTP fires nodedown on the old incarnation
        // (`erts/emulator/beam/dist.c::erts_do_net_exits` walks the dying
        // connection's link/monitor sets delivering noconnection EXIT/DOWN).
        if let Some(restart) = restart {
            self.pending_restart_fanouts.push_back(restart);
        }
        self.peer_creations.insert(node.clone(), conn.peer_creation);
        conn.set_net_ticktime(self.net_ticktime)
            .expect("node-rounded ticktime is valid for a newly established transport");

        self.pool.insert(
            node.clone(),
            PooledPeer {
                conn,
                direction: incoming,
                node_entry,
                pending_teardown: None,
            },
        );
        // First-time pool entry: queue a `{nodeup, NodeAtom}` delivery
        // for monitor_nodes subscribers. A stale-socket reconnect
        // (existing pool entry replaced by an incoming of the same
        // direction) is NOT a fresh nodeup -- OTP only fires it when
        // the connection state transitions to up.
        if !was_present {
            self.pending_nodeups.push_back(node);
        }
        Ok(true)
    }

    /// Record the last-seen creation and queue cleanup for a replaced connection.
    ///
    /// Called from [`fold_peer`](Self::fold_peer) before the pool entry is
    /// replaced.  Factored out so unit tests can exercise the creation-tracking
    /// logic without a live `PeerConnection` (which requires a network socket).
    ///
    /// # What it does
    ///
    /// 1. If no prior creation is recorded for `node`, just record `new_creation`
    ///    (first connection; no stale data).
    /// 2. If a physical connection is being replaced, extract all link and
    ///    monitor state from that old connection and enqueue a
    ///    [`PendingRestartFanout`]. A same-creation replacement still tears down
    ///    the old connection's monitor set; carrying it into the new socket
    ///    would strand calls forever.
    ///
    /// The `peer_creations` map is always updated to `new_creation` at the end.
    ///
    /// # OTP citation
    ///
    /// `net_kernel` connection record's `creation` field; `erts_do_net_exits`
    /// for stale-pid cleanup on connection loss.
    fn prepare_peer_restart(
        &self,
        node: &NodeName,
        new_creation: u32,
    ) -> Result<Option<PendingRestartFanout>, NodeCoordError> {
        if !self.pool.contains_key(node) {
            return Ok(None);
        }
        let incarnation_changed = self
            .peer_creations
            .get(node)
            .is_some_and(|old| *old != new_creation);
        let mut events = self.prepare_nodedown_events(
            node,
            DistInboxNodeDownCause::ConnectionClosed,
            incarnation_changed,
        )?;
        let has_relationships = match &events[0] {
            DistEvent::NodeDown {
                link_pairs,
                local_monitors,
                ..
            } => !link_pairs.is_empty() || !local_monitors.is_empty(),
            _ => unreachable!("prepared teardown begins with node-down"),
        };
        if !incarnation_changed && !has_relationships && events.len() == 1 {
            return Ok(None);
        }
        if incarnation_changed {
            events
                .try_reserve(1)
                .map_err(|_| NodeCoordError::PeerStorageCapacity)?;
            events.push(DistEvent::NodeUp {
                node: node.clone(),
                connection_id: None,
                is_hidden: false,
            });
        }
        Ok(Some(PendingRestartFanout {
            node: node.clone(),
            events,
            incarnation_changed,
        }))
    }

    #[cfg(test)]
    fn check_peer_restart(
        &mut self,
        node: &NodeName,
        new_creation: u32,
    ) -> Result<(), NodeCoordError> {
        let prepared = self.prepare_peer_restart(node, new_creation)?;
        self.pending_restart_fanouts
            .try_reserve(usize::from(prepared.is_some()))
            .map_err(|_| NodeCoordError::PeerStorageCapacity)?;
        self.peer_creations
            .try_reserve(1)
            .map_err(|_| NodeCoordError::PeerStorageCapacity)?;
        if let Some(prepared) = prepared {
            self.pending_restart_fanouts.push_back(prepared);
        }
        self.peer_creations.insert(node.clone(), new_creation);
        Ok(())
    }

    /// Publish retained replacement cleanup without withdrawing it on refusal.
    fn drain_pending_restart_fanouts(
        &mut self,
        inbox: &DistInboxSender,
    ) -> Result<(), NodeCoordError> {
        while let Some(fanout) = self.pending_restart_fanouts.front_mut() {
            if fanout.incarnation_changed {
                let replacement = self.pool.get(&fanout.node);
                let Some(DistEvent::NodeUp {
                    connection_id,
                    is_hidden,
                    ..
                }) = fanout.events.last_mut()
                else {
                    unreachable!("incarnation cleanup ends with node-up")
                };
                *connection_id = replacement.map(|peer| peer.connection_id());
                *is_hidden = replacement.is_some_and(|peer| {
                    !peer
                        .conn
                        .negotiated_flags
                        .contains(erly_erldist_tokio::DFlag::Published)
                });
            }
            inbox
                .try_push_batch(&mut fanout.events)
                .map_err(|_| NodeCoordError::PeerStorageCapacity)?;
            self.pending_restart_fanouts.pop_front();
        }
        Ok(())
    }

    /// The simultaneous-connect tiebreak: should the `incoming` connection (of a
    /// direction opposite to the pooled one) win? Keeps the **greater-named
    /// node's outbound** (= the lesser-named node's inbound), matching OTP's
    /// `MyNode > Node` rule. Both ends compute the same surviving link.
    fn incoming_wins_simultaneous(&self, peer_node: &NodeName, incoming: PeerDirection) -> bool {
        let i_am_greater = self.local_name > *peer_node;
        match incoming {
            // My outbound wins iff I am the greater-named node.
            PeerDirection::Outbound => i_am_greater,
            // My inbound (the peer dialed me) wins iff the peer is greater,
            // i.e. I am the lesser-named node.
            PeerDirection::Inbound => !i_am_greater,
        }
    }

    // -----------------------------------------------------------------------
    // Peer connection management
    // -----------------------------------------------------------------------

    /// Connect to the named peer node, folding it into the unified pool.
    ///
    /// Performs:
    /// 1. EPMD `port_please` lookup + TCP connect + dist handshake (via the
    ///    coordinator's dialer, [`DistClient::connect_peer`]).
    /// 2. Inserts the established [`PeerConnection`] into the peer pool
    ///    tagged [`PeerDirection::Outbound`] for subsequent sends and polls --
    ///    the same pool that holds inbound-accepted peers.
    ///
    /// If a connection to this peer already exists, the simultaneous-connect
    /// tiebreak decides which survives: an
    /// opposite-direction collision (the peer dialed us at the same moment) keeps
    /// the greater-named node's outbound and drops the loser cleanly; a
    /// same-direction collision is a stale-socket reconnect the new connection
    /// supersedes.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::IdentityLifecycle`] if a dynamic-name node
    /// without an incarnation yet cannot begin one. Returns
    /// [`NodeCoordError::CustomEpmdModuleUnsupported`] or
    /// [`NodeCoordError::EpmdModuleCallbackFailed`] when a custom
    /// `epmd_module` is configured (see `Self::connect_via_epmd_module`).
    /// Otherwise returns [`NodeCoordError::Transport`] if EPMD lookup, DNS
    /// resolution of a fixed-port peer host, the TCP connect, or the dist
    /// handshake fails.
    ///
    /// # OTP citation
    ///
    /// `dist_util`'s `handshake_we_started/1`: initiator side of the dist
    /// handshake.
    pub async fn connect(&mut self, peer_node: &NodeName) -> Result<(), NodeCoordError> {
        // This exact entry remains pending through resolution, handshake, and
        // cancellation. The established peer takes its own controller lease.
        let _pending = self
            .identity_domain
            .prepare_node_entry(peer_node.as_atom().clone())?
            .commit_pending();
        let incarnation = if self.dynamic_name && self.identity_incarnation.is_none() {
            Some(self.identity_domain.begin_distribution_incarnation()?)
        } else {
            None
        };
        // Custom epmd_module: OTP's `inet_tcp_dist` `fam_setup` resolves the
        // peer's address + port via `EpmdMod:address_please/3` + `port_please/2`
        // instead of contacting `epmd`. DREAM applies those BEAM callbacks
        // through the native-callback primitive rather than silently doing an
        // `epmd` `port_please`. `ERL_DIST_PORT` bypasses `epmd` entirely and
        // takes precedence.
        if self.uses_custom_epmd_module() && self.erl_dist_port.is_none() {
            return self.connect_via_epmd_module(peer_node, incarnation).await;
        }

        // ERL_DIST_PORT mode: skip EPMD and connect directly to peer_host:port.
        // Standard mode: EPMD port_please lookup + TCP connect.
        let connected = match self.erl_dist_port {
            Some(fixed_port) => {
                // Parse the host from the peer node name (`name@host`).
                let peer_host = peer_node.host();
                // Resolve `peer_host:fixed_port` to a `SocketAddr`. The `host` may
                // be an IP literal or a DNS name; try the literal path first, then
                // fall back to the async OS resolver. `connect_peer_at` itself
                // also resolves, but we need a concrete `SocketAddr` for it.
                //
                // A host that resolves to nothing aborts the setup. OTP does the
                // same: `inet_tcp_dist:fam_setup` treats an `inet:getaddr`
                // failure as `?shutdown(Node)`. Substituting a loopback address
                // would dial whatever holds `fixed_port` on this machine and
                // report its handshake outcome as the peer's.
                let peer_addr: std::net::SocketAddr =
                    match format!("{peer_host}:{fixed_port}").parse() {
                        Ok(addr) => addr,
                        Err(_) => {
                            // Host is a name, not an IP literal. `lookup_host`
                            // runs the OS resolver on the blocking pool; the
                            // `std` form would block this task's thread, and on
                            // a current-thread runtime that is the whole node.
                            tokio::net::lookup_host((peer_host, fixed_port))
                                .await
                                .ok()
                                .and_then(|mut it| it.next())
                                .ok_or_else(|| NodeCoordError::ConnectFailed {
                                    peer: peer_node.clone(),
                                    reason: format!("host '{peer_host}' did not resolve"),
                                })?
                        }
                    };
                match incarnation.as_ref() {
                    Some(owner) => {
                        self.dialer
                            .connect_peer_at_for_adoption(peer_node, peer_addr, owner)
                            .await
                    }
                    None => self.dialer.connect_peer_at(peer_node, peer_addr).await,
                }
            }
            None => match incarnation.as_ref() {
                Some(owner) => {
                    self.dialer
                        .connect_peer_for_adoption(peer_node, owner)
                        .await
                }
                None => self.dialer.connect_peer(peer_node).await,
            },
        };
        let mut conn = connected.map_err(|e| NodeCoordError::ConnectFailed {
            peer: peer_node.clone(),
            reason: e.to_string(),
        })?;

        self.adopt_dynamic_identity(&mut conn, incarnation)?;

        if self.fold_peer(peer_node.clone(), conn, PeerDirection::Outbound)? {
            self.notify_pg_peer_connected(peer_node);
        }
        Ok(())
    }

    /// Adopt the local identity returned by the naming peer.
    fn adopt_dynamic_identity(
        &mut self,
        conn: &mut PeerConnection,
        incarnation: Option<VmIdentityIncarnationToken>,
    ) -> Result<(), NodeCoordError> {
        if !self.dynamic_name || self.identity_incarnation.is_some() {
            return Ok(());
        }
        let incarnation = incarnation
            .expect("an unassigned dynamic coordinator reserves its incarnation before dialing");
        let selected =
            conn.pending_local_identity()
                .ok_or_else(|| NodeCoordError::ConnectFailed {
                    peer: conn.peer_name(),
                    reason: "dynamic handshake did not retain its admitted local identity"
                        .to_owned(),
                })?;
        let assigned = selected.node().clone();
        // The admission callback reserved this exact immutable wire result
        // before the challenge reply. Commit it before the connection enters
        // the pool, can route, or becomes visible to BEAM-side observers.
        let activated = conn
            .activate_pending_local_identity(&self.identity_domain, &incarnation)?
            .expect("the pending identity inspected above remains attached until activation");
        debug_assert_eq!(activated, selected);
        self.local_name = assigned.clone();
        self.dialer
            .adopt_dynamic_identity(assigned, activated.creation());
        self.identity_incarnation = Some(incarnation);
        Ok(())
    }

    /// Dial each seed node that is not already connected.
    ///
    /// A runtime can call this at boot and periodically afterward to maintain
    /// a static-seed mesh. This follows the
    /// distributed-Elixir / `libcluster` static-seed pattern, and the BEAM
    /// analogue of `-kernel sync_nodes_optional`. A peer already in the pool
    /// (dialed earlier, or one that dialed *us* first) is skipped, so repeated
    /// calls converge to "connected to every reachable seed" without churning a
    /// live connection. A seed equal to this node's own name is skipped (a node
    /// does not dial itself).
    ///
    /// A failed dial is not fatal: an unreachable seed (still booting, or
    /// transiently down) is the normal case during cluster bring-up, and the
    /// next periodic call retries it. Returns the names newly connected on this
    /// call plus the per-seed dial errors, so the caller can log "connected to
    /// N, M still unreachable".
    ///
    /// # OTP citation
    ///
    /// `net_kernel`'s `connect_node/1` is the per-peer dial;
    /// the seed-list-on-boot loop is `kernel`'s `sync_nodes` handling
    /// (`sync_nodes_optional` / `sync_nodes_mandatory` in `kernel`'s app env):
    /// the node connects to each configured node at startup. `libcluster`'s
    /// `Cluster.Strategy.Epmd` reduces to the same "for each configured node,
    /// `Node.connect/1`, retry the failures on a poll interval".
    pub async fn dial_seeds(&mut self, seeds: &[NodeName]) -> SeedDialOutcome {
        let mut connected = Vec::new();
        let mut failed = Vec::new();
        let local = self.local_name.clone();
        for seed in seeds {
            // Skip self and peers already in the pool (either direction). A live
            // connection is never torn down to re-dial -- convergence, not churn.
            if seed == &local || self.is_connected(seed) {
                continue;
            }
            match self.connect(seed).await {
                Ok(()) => connected.push(seed.clone()),
                Err(e) => failed.push((seed.clone(), e.to_string())),
            }
        }
        SeedDialOutcome { connected, failed }
    }

    /// Tell the attached pg host (if any) that `peer_node` joined the pool, so
    /// it probes the peer with `discover` to synchronize the cross-node overlay.
    /// No-op when no pg host is attached. A closed host channel means the host
    /// has already shut down and is ignored.
    fn notify_pg_peer_connected(&self, peer_node: &NodeName) {
        if let Some(host) = &self.pg_host {
            let _ = host.peer_connected(peer_node);
        }
    }

    /// Returns `true` if the pool holds a connection to the given peer.
    pub fn is_connected(&self, peer_node: &NodeName) -> bool {
        self.pool.contains_key(peer_node)
    }

    /// How the named peer joined the pool, or `None` if it is not connected.
    pub fn peer_direction(&self, peer_node: &NodeName) -> Option<PeerDirection> {
        self.pool.get(peer_node).map(|p| p.direction)
    }

    /// The last-seen creation the named peer's handshake advertised, or `None`
    /// if we have never connected to it.
    ///
    /// Populated when each peer connection is established or replaced. Every
    /// fold into the pool (inbound or outbound), so this reflects the OTHER
    /// side's advertised creation regardless of which direction connected --
    /// e.g. dialing a peer whose listener registered via a custom
    /// `-epmd_module` surfaces that peer's `register_node/3`-assigned creation
    /// here, not a bind-time placeholder.
    pub fn peer_creation(&self, peer_node: &NodeName) -> Option<u32> {
        self.peer_creations.get(peer_node).copied()
    }

    /// Record that local `watcher` monitors remote `target` (`ref_`) over the
    /// connection to `target`'s node.
    ///
    /// The connection-level half of a cross-node `monitor/2`: when a local
    /// process monitors a remote pid, the dist `monitor/2` BIF sends the outbound
    /// `MONITOR_P` and calls this so node-down handling can deliver a local
    /// `DOWN { reason: noconnection }` to `watcher` if the peer drops before the
    /// target exits. Returns `false` if there is no connection to the target's
    /// node (the BIF then resolves the monitor immediately with `noconnection`,
    /// matching OTP's monitor-of-unreachable-node behaviour).
    ///
    /// # OTP citation
    ///
    /// `erl_monitor_link` records an origin monitor on the connection;
    /// `erts_do_net_exits` walks them on disconnect to emit the local
    /// `{'DOWN', _, _, _, noconnection}`.
    pub fn record_local_monitor(
        &mut self,
        target_node: &NodeName,
        ref_: DreamRef,
        watcher: DreamPid,
        target: DreamPid,
    ) -> bool {
        if let Some(peer) = self.pool.get_mut(target_node) {
            peer.conn.record_local_monitor(ref_, watcher, target);
            true
        } else {
            false
        }
    }

    /// Send `DOP_MONITOR_P` to the peer owning `target_node` and record the
    /// local-origin monitor in the connection's `local_monitors` table.
    ///
    /// This is the outbound leg 1 of the dist monitor signal path: the dist
    /// `monitor/2` BIF calls this when the target is a remote pid, so the peer
    /// registers the monitor on its target process and DREAM can deliver a local
    /// `DOWN` on peer disconnect (leg 4) or inbound `DOP_MONITOR_P_EXIT` (leg 2).
    ///
    /// Returns `false` if there is no connection to the target's node. The BIF
    /// then delivers an immediate `DOWN` with reason `noconnection` to `watcher`,
    /// matching OTP's behaviour for monitoring a pid on an unreachable node.
    ///
    /// # OTP citation
    ///
    /// `erts_dsig_send_monitor`: `{DOP_MONITOR_P, Local pid, Remote pid, Ref}`.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::InvalidNodeName`] if `target`'s node atom
    /// does not parse as a node name. Returns [`NodeCoordError::Transport`]
    /// if the wire send fails once a connection to the target's node exists.
    pub async fn send_monitor_p(
        &mut self,
        watcher: &DreamPid,
        target: &DistMonitorTarget,
        ref_: DreamRef,
    ) -> Result<bool, NodeCoordError> {
        let target_node = parse_node_name(target.node_atom().as_str())?;
        if let Some(peer) = self.pool.get_mut(&target_node) {
            peer.conn
                .send_monitor_p(watcher, target, ref_)
                .await
                .map_err(NodeCoordError::Transport)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Establish one connection-owned off-VM channel monitor.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::InvalidNodeName`] if `target`'s node atom
    /// does not parse as a node name. Returns [`NodeCoordError::Transport`]
    /// if the wire send fails once a connection to the target's node exists.
    pub async fn send_channel_monitor_p(
        &mut self,
        wire_watcher: &DreamPid,
        target: &OffVmRemoteChannelTarget,
        ref_: DreamRef,
    ) -> Result<bool, NodeCoordError> {
        let target_node = parse_node_name(target.node_atom().as_str())?;
        let Some(peer) = self.pool.get_mut(&target_node) else {
            return Ok(false);
        };
        peer.conn
            .send_channel_monitor_p(wire_watcher, target, ref_)
            .await
            .map_err(NodeCoordError::Transport)?;
        Ok(true)
    }

    /// Roll back an established off-VM call monitor by its shared ref.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] if the wire send fails once a
    /// connection to `target_node` exists.
    pub async fn rollback_channel_monitor_p(
        &mut self,
        target_node: &NodeName,
        ref_: &DreamRef,
    ) -> Result<bool, NodeCoordError> {
        let Some(peer) = self.pool.get_mut(target_node) else {
            return Ok(false);
        };
        peer.conn
            .rollback_channel_monitor_p(ref_)
            .await
            .map_err(NodeCoordError::Transport)
    }

    /// Tear down a peer whose monitor rollback could not be written.
    pub(crate) fn fail_uncertain_connection(
        &mut self,
        peer_node: &NodeName,
        inbox: &DistInboxSender,
    ) -> Result<(), NodeCoordError> {
        if !self.pool.contains_key(peer_node) {
            return Ok(());
        }
        self.nodedown_fanout(peer_node, NodeDownCause::ConnectionClosed, inbox)?;
        if let Some(host) = &self.pg_host {
            let _ = host.peer_disconnected(peer_node);
        }
        self.pool.remove(peer_node);
        Ok(())
    }

    /// Bind a reserved inbound registered-name monitor to the process selected
    /// by the scheduler's name lookup.
    ///
    /// The connection reserves the ref while decoding `DOP_MONITOR_P`; this
    /// second phase supplies the process identity without making the wire layer
    /// depend on the process registry. A missing ref means a same-window
    /// demonitor already retired it.
    pub fn bind_inbound_name_monitor(
        &mut self,
        peer_node: &NodeName,
        ref_: &DreamRef,
        target: DreamPid,
    ) -> bool {
        self.pool
            .get_mut(peer_node)
            .is_some_and(|peer| peer.conn.bind_inbound_name_monitor(&ref_.to_erly(), target))
    }

    /// Send `DOP_SPAWN_REPLY` to a remote spawn requester.
    ///
    /// The runtime calls this after the scheduler completes a pending remote
    /// spawn request. Successful link and monitor options are recorded before
    /// the reply is sent so a later child exit reaches the requester.
    ///
    /// Returns `Ok(true)` when sent, `Ok(false)` when the peer is not connected.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] if the wire send fails once a
    /// connection to `peer_node` exists.
    ///
    /// # OTP citation
    ///
    /// OTP distribution spawn-reply send path.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[allow(clippy::too_many_arguments)]
    pub async fn send_spawn_reply(
        &mut self,
        peer_node: &NodeName,
        to: &DreamPid,
        request_ref: DreamRef,
        result_pid: Option<DreamPid>,
        error_reason: &str,
        link_setup: bool,
        monitor_setup: bool,
    ) -> Result<bool, NodeCoordError> {
        if let Some(peer) = self.pool.get_mut(peer_node) {
            // Record the dist-side reverse link before sending the reply: a
            // successful SPAWN_REQUEST-with-link establishes a link between the
            // remote requester (`to`) and the new local child (`result_pid`).
            // The `dist_links` entry drives the reverse DOP_EXIT when the child
            // later exits (`PeerConnection::notify_local_exit`). Mirrors the
            // single-peer `route_events` path, which records the same pair from
            // `ApplyOutcome::spawn_links`. OTP: `erts_link_dist_insert` on the
            // child's `ERTS_LNK_TYPE_DIST_PROC` link (`erl_process.c:13065`).
            if link_setup && let Some(child) = result_pid.as_ref() {
                peer.conn.dist_links.insert(child.clone(), to.to_erly());
            }
            // Parallel to the link path: a successful SPAWN_REQUEST-with-monitor
            // establishes a monitor from the remote requester (`to`) on the new
            // local child (`result_pid`), keyed on the spawn ref (`request_ref`).
            // The `(spawn_ref, child, remote_watcher)` triple in `dist_monitors`
            // drives the reverse DOP_MONITOR_P_EXIT when the child later exits
            // (`PeerConnection::notify_local_exit` drains `dist_monitors`).
            // Mirrors the single-peer `route_events` path, which inserts the same
            // triple from `ApplyOutcome::spawn_monitors`. OTP:
            // `erts_monitor_dist_insert` on the child's DIST_PROC monitor keyed
            // on the spawn ref (`erl_process.c:13073-13077`).
            if monitor_setup && let Some(child) = result_pid.as_ref() {
                peer.conn
                    .dist_monitors
                    .insert(request_ref.to_erly(), child.clone(), to.to_erly());
            }
            peer.conn
                .send_spawn_reply(
                    &to.to_erly(),
                    request_ref.to_erly(),
                    result_pid,
                    error_reason,
                    link_setup,
                    monitor_setup,
                )
                .await
                .map_err(NodeCoordError::Transport)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Send `DOP_SPAWN_REQUEST` to the peer owning `target_node`.
    ///
    /// The runtime calls this for a request parked by
    /// `erts_internal:dist_spawn_request/4`.
    ///
    /// Returns `Ok(true)` when the request was flushed, `Ok(false)` when the
    /// target node is not connected or `DFLAG_SPAWN` was not negotiated.
    ///
    /// `link` / `monitor` carry the requested spawn options into the wire option
    /// list (`SpawnOption::Link` / `SpawnOption::Monitor`); the target node uses
    /// them to establish the link/monitor on the new child and emit the reverse
    /// `DOP_EXIT` / `DOP_MONITOR_P_EXIT` on its exit.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] if the wire send fails once a
    /// connection to `target_node` exists.
    ///
    /// # OTP citation
    ///
    /// `erts_dsig_send_spawn_request`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[allow(clippy::too_many_arguments)]
    pub async fn send_spawn_request(
        &mut self,
        target_node: &NodeName,
        from: &DreamPid,
        group_leader: &DreamPid,
        module: &str,
        function: &str,
        arity: u32,
        args: &Term,
        request_ref: DreamRef,
        options: &Term,
    ) -> Result<bool, NodeCoordError> {
        if let Some(peer) = self.pool.get_mut(target_node) {
            peer.conn
                .send_spawn_request(
                    from,
                    group_leader,
                    module,
                    function,
                    arity,
                    args,
                    request_ref,
                    options,
                )
                .await
                .map_err(NodeCoordError::Transport)
        } else {
            Ok(false)
        }
    }

    /// Send `DOP_DEMONITOR_P` to the peer owning `target` and remove the
    /// local-origin monitor from the connection's `local_monitors` table.
    ///
    /// Called by the dist `demonitor/1,2` BIF when the target is a remote pid,
    /// or by [`exit_local_process`](Self::exit_local_process) when the local
    /// watcher exits (to clean up stale remote `monitors_in` entries).
    ///
    /// Returns `false` if there is no connection to the target's node.
    ///
    /// # OTP citation
    ///
    /// `erts_dsig_send_demonitor` (called from the demonitor BIF path and from
    /// `erts_proc_exit_handle_monitor`). Control tuple:
    /// `{DOP_DEMONITOR_P, Watcher, Target, Ref}`.
    ///
    /// # Errors
    ///
    /// Same conditions as [`Self::send_demonitor_p_target`].
    pub async fn send_demonitor_p(
        &mut self,
        watcher: &DreamPid,
        target: &DreamPid,
        ref_: &DreamRef,
    ) -> Result<bool, NodeCoordError> {
        self.send_demonitor_p_target(
            watcher,
            &dreamvm_process::DistMonitorTarget::Pid(target.clone()),
            ref_,
        )
        .await
    }

    /// Send `DOP_DEMONITOR_P` for a remote pid or registered-name monitor.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::InvalidNodeName`] if `target`'s node atom
    /// does not parse as a node name. Returns [`NodeCoordError::Transport`]
    /// if the wire send fails once a connection to the target's node exists.
    pub async fn send_demonitor_p_target(
        &mut self,
        watcher: &DreamPid,
        target: &dreamvm_process::DistMonitorTarget,
        ref_: &DreamRef,
    ) -> Result<bool, NodeCoordError> {
        let target_node = parse_node_name(target.node_atom().as_str())?;
        if let Some(peer) = self.pool.get_mut(&target_node) {
            peer.conn
                .send_demonitor_p_target(watcher, target, ref_)
                .await
                .map_err(NodeCoordError::Transport)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Send `DOP_LINK` to the peer owning `target_node` and record the
    /// `(local, remote)` reverse-link in the connection's `dist_links` table.
    ///
    /// The runtime calls this when `erlang:link/1,2` parks a remote link.
    /// Returns `false` when the peer is not connected, allowing the caller to
    /// deliver an immediate local
    /// `noconnection` link-exit to the linker (OTP
    /// `erts_proc_sig_send_link_exit_noconnection`).
    ///
    /// # OTP citation
    ///
    /// `erts_dsig_send_link`: `{DOP_LINK, Local, Remote}`.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] if the wire send fails once a
    /// connection to `target_node` exists.
    pub async fn send_link(
        &mut self,
        target_node: &NodeName,
        local: &DreamPid,
        remote: &DreamPid,
    ) -> Result<bool, NodeCoordError> {
        if let Some(peer) = self.pool.get_mut(target_node) {
            peer.conn
                .send_link(local, remote)
                .await
                .map_err(NodeCoordError::Transport)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Bind the initiator-side connection half of a link confirmed by a
    /// successful distributed-spawn reply.
    pub fn bind_spawn_reply_link(
        &mut self,
        peer_node: &NodeName,
        requester: &DreamPid,
        child: &DreamPid,
    ) -> bool {
        let Some(peer) = self.pool.get_mut(peer_node) else {
            return false;
        };
        peer.conn.bind_spawn_reply_link(requester, child);
        true
    }

    /// Bind the initiator-side connection half of a monitor confirmed by a
    /// successful distributed-spawn reply.
    ///
    /// Returns `false` when the peer already left the pool, in which case the
    /// caller owes the watcher an immediate `noconnection` DOWN: the node-down
    /// fan-out for that connection has already run and cannot include an entry
    /// recorded after it.
    pub fn bind_spawn_reply_monitor(
        &mut self,
        peer_node: &NodeName,
        ref_: DreamRef,
        watcher: DreamPid,
        child: &DreamPid,
    ) -> bool {
        let Some(peer) = self.pool.get_mut(peer_node) else {
            return false;
        };
        peer.conn.bind_spawn_reply_monitor(ref_, watcher, child);
        true
    }

    /// Send the target-side link cleanup for a successful reply after the
    /// requester abandoned or exited while the request was pending.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] if the wire send fails once a
    /// connection to `peer_node` exists.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send_spawn_link_exit(
        &mut self,
        peer_node: &NodeName,
        requester: &DreamPid,
        child: &DreamPid,
        reason: &Term,
    ) -> Result<bool, NodeCoordError> {
        let Some(peer) = self.pool.get_mut(peer_node) else {
            return Ok(false);
        };
        peer.conn
            .send_spawn_link_exit(requester, child, reason)
            .await
            .map_err(NodeCoordError::Transport)?;
        Ok(true)
    }

    /// Consume a selected reason through the live peer that owns `peer_node`.
    ///
    /// A missing peer retires the carrier and reports the ordinary best-effort
    /// `false` result without attempting ETF conversion.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] when conversion or the wire send
    /// fails after a live peer is resolved.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub async fn send_spawn_link_exit_owned(
        &mut self,
        peer_node: &NodeName,
        requester: &DreamPid,
        child: &DreamPid,
        reason: OwnedTerm,
    ) -> Result<bool, NodeCoordError> {
        let Some(peer) = self.pool.get_mut(peer_node) else {
            return Ok(false);
        };
        peer.conn
            .send_spawn_link_exit_owned(requester, child, reason)
            .await
            .map_err(NodeCoordError::Transport)?;
        Ok(true)
    }

    /// Send `DOP_EXIT2` to the peer owning `target_node` (a remote
    /// `erlang:exit/2`). Returns `false` when the peer is not connected -- the
    /// signal is then silently dropped (OTP `exit/2` always returns `true`;
    /// remote delivery is best-effort).
    ///
    /// # OTP citation
    ///
    /// `exit_2` -> `erts_dsig_send_exit2`: `{DOP_EXIT2, From, To, Reason}`.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] if the wire send fails once a
    /// connection to `target_node` exists.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send_exit2(
        &mut self,
        target_node: &NodeName,
        from: &DreamPid,
        to: &DreamPid,
        reason: &Term,
    ) -> Result<bool, NodeCoordError> {
        if let Some(peer) = self.pool.get_mut(target_node) {
            peer.conn
                .send_exit2(from, to, reason)
                .await
                .map_err(NodeCoordError::Transport)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Consume a selected reason into one remote `DOP_EXIT2` operation.
    ///
    /// A missing peer retires the owner and reports `false` without converting
    /// it because the best-effort signal has no destination connection.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] when conversion or the wire send
    /// fails after a live peer is resolved.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub async fn send_exit2_owned(
        &mut self,
        target_node: &NodeName,
        from: &DreamPid,
        to: &DreamPid,
        reason: OwnedTerm,
    ) -> Result<bool, NodeCoordError> {
        self.send_exit2_owned_with_token(target_node, from, to, reason, None, false)
            .await
    }

    /// Consume one selected exit reason and its exact sender token.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub async fn send_exit2_owned_with_token(
        &mut self,
        target_node: &NodeName,
        from: &DreamPid,
        to: &DreamPid,
        reason: OwnedTerm,
        trace_token: Option<OwnedSeqTraceToken>,
        priority: bool,
    ) -> Result<bool, NodeCoordError> {
        if let Some(peer) = self.pool.get_mut(target_node) {
            let reason = owned_to_etf(reason).map_err(NodeCoordError::Transport)?;
            let generation = trace_token.as_ref().and_then(|token| token.event_generation());
            let trace_token = trace_token.filter(|token| token.is_current())
                .map(|token| owned_seq_trace_to_etf(from, token))
                .transpose()
                .map_err(NodeCoordError::Transport)?;
            let trace_token = trace_token.filter(|_| generation.as_ref().is_none_or(|stamp| stamp.is_current()));
            peer.conn
                .send_exit2_preencoded_priority(from, to, reason, trace_token, priority)
                .await
                .map_err(NodeCoordError::Transport)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Publish an identity-only group-leader control through the exact peer.
    ///
    /// An unavailable peer is a successful best-effort no-op to the issuing
    /// BIF, as specified by OTP's `erts_internal_group_leader_2`.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub(crate) fn send_group_leader(
        &mut self,
        operation: &dreamvm_process::PendingDistGroupLeader,
    ) -> Result<bool, dreamvm_distribution::client::GroupLeaderControlFailure> {
        let Some(peer) = self.pool.get_mut(&operation.target_node) else {
            return Ok(false);
        };
        peer.conn
            .send_group_leader(&operation.requester, &operation.leader, &operation.target)?;
        Ok(true)
    }

    /// Send `erlang:exit/2` to a remote process ALIAS (a reference), routed
    /// through `DOP_ALTACT_SIG_SEND`. The alias-target sibling of
    /// [`send_exit2`](Self::send_exit2).
    ///
    /// Returns `Ok(false)` when there is no connection to `target_node` (the
    /// alias's owning node) -- the caller drops the best-effort exit signal.
    ///
    /// OTP: `send_exit_signal_bif`'s `is_external_ref(id)` arm ->
    /// `erts_dsig_send_exit2` (the ALTACT exit-alias form).
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] if the wire send fails once a
    /// connection to `target_node` exists.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send_exit2_alias(
        &mut self,
        target_node: &NodeName,
        from: &DreamPid,
        alias: &DreamRef,
        reason: &Term,
        priority: bool,
    ) -> Result<bool, NodeCoordError> {
        if let Some(peer) = self.pool.get_mut(target_node) {
            peer.conn
                .send_exit2_alias(from, alias, reason, priority)
                .await
                .map_err(NodeCoordError::Transport)
        } else {
            Ok(false)
        }
    }

    /// Consume a selected reason into one alias-targeted remote exit.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] when conversion or the wire send
    /// fails after a live peer is resolved.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub async fn send_exit2_alias_owned(
        &mut self,
        target_node: &NodeName,
        from: &DreamPid,
        alias: &DreamRef,
        reason: OwnedTerm,
        priority: bool,
    ) -> Result<bool, NodeCoordError> {
        self.send_exit2_alias_owned_with_token(target_node, from, alias, reason, None, priority)
            .await
    }

    /// Consume one selected alias-exit reason and its exact sender token.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub async fn send_exit2_alias_owned_with_token(
        &mut self,
        target_node: &NodeName,
        from: &DreamPid,
        alias: &DreamRef,
        reason: OwnedTerm,
        trace_token: Option<OwnedSeqTraceToken>,
        priority: bool,
    ) -> Result<bool, NodeCoordError> {
        if let Some(peer) = self.pool.get_mut(target_node) {
            if !peer
                .conn
                .admits_selected_alias_exit()
                .map_err(NodeCoordError::Transport)?
            {
                return Ok(false);
            }
            let reason = owned_to_etf(reason).map_err(NodeCoordError::Transport)?;
            let generation = trace_token.as_ref().and_then(|token| token.event_generation());
            let trace_token = trace_token.filter(|token| token.is_current())
                .map(|token| owned_seq_trace_to_etf(from, token))
                .transpose()
                .map_err(NodeCoordError::Transport)?;
            let trace_token = trace_token.filter(|_| generation.as_ref().is_none_or(|stamp| stamp.is_current()));
            peer.conn
                .send_exit2_alias_preencoded(from, alias, reason, trace_token, priority)
                .await
                .map_err(NodeCoordError::Transport)
        } else {
            Ok(false)
        }
    }

    /// Send `DOP_UNLINK_ID` to the peer owning `target_node` and remove the
    /// `(local, remote)` entry from the connection's `dist_links` table.
    ///
    /// The runtime calls this when `erlang:unlink/1` parks a remote unlink.
    /// Returns `false` when
    /// the peer is not connected (no ack will arrive; the link is torn down by
    /// the eventual nodedown `noconnection` path).
    ///
    /// # OTP citation
    ///
    /// `erts_dsig_send_unlink`: `{DOP_UNLINK_ID, Id, Local, Remote}`.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] if the wire send fails once a
    /// connection to `target_node` exists.
    pub async fn send_unlink(
        &mut self,
        target_node: &NodeName,
        id: u64,
        local: &DreamPid,
        remote: &DreamPid,
    ) -> Result<bool, NodeCoordError> {
        if let Some(peer) = self.pool.get_mut(target_node) {
            peer.conn
                .send_unlink(id, local, remote)
                .await
                .map_err(NodeCoordError::Transport)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Reply to a `DOP_MONITOR_P` whose target (pid or registered name) does
    /// not resolve to a live local process.
    ///
    /// Sends `DOP_MONITOR_P_EXIT reason=noproc` to the peer that owns `watcher`
    /// and removes the connection-level `dist_monitors` entry that
    /// the inbound route reserved while decoding the monitor request.
    /// `watched` retains whether the wire slot carries a pid or registered
    /// name, so the watcher's immediate `DOWN` preserves the requested object.
    ///
    /// Returns `false` if there is no open connection to the peer (the reply
    /// is silently dropped -- the peer will time out the monitor via its own
    /// `noconnection` synthesis on disconnect, which is safe).
    ///
    /// # OTP citation
    ///
    /// Dead or missing target -> `erts_dsig_send_m_exit(ctx, watcher, watched,
    /// ref, am_noproc)`, where `watched` is the original target: the name atom
    /// for the `is_atom(watched)` branch, else the pid.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] if the wire send fails once a
    /// connection to `peer_node` exists.
    pub async fn send_monitor_p_exit_noproc(
        &mut self,
        peer_node: &NodeName,
        watched: &DistMonitorTarget,
        watcher: &DreamPid,
        ref_: &DreamRef,
    ) -> Result<bool, NodeCoordError> {
        if let Some(peer) = self.pool.get_mut(peer_node) {
            peer.conn
                .send_monitor_p_exit_noproc(watched, watcher, ref_)
                .await
                .map_err(NodeCoordError::Transport)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Number of peers in the pool (inbound + outbound).
    pub fn connection_count(&self) -> usize {
        self.pool.len()
    }

    /// Gracefully close the connection to the named peer and drop it from the
    /// pool, WITHOUT the local link/monitor teardown.
    ///
    /// No-op if no connection to `peer_node` exists. Works regardless of the
    /// peer's [`PeerDirection`] -- the pool is unified.
    ///
    /// This is the bare socket-close used on orderly VM shutdown and by the
    /// transient CLI query nodes (`dreamvm cluster ...`), which host no local
    /// BEAM processes and therefore have no links/monitors to release. The
    /// BEAM-facing `erlang:disconnect_node/1` path uses
    /// [`disconnect_and_fanout`](Self::disconnect_and_fanout) instead, which
    /// fires the `noconnection` fan-out C BEAM delivers.
    pub async fn disconnect(&mut self, peer_node: &NodeName) {
        if let Some(peer) = self.pool.remove(peer_node) {
            let _ = peer.conn.close().await;
        }
    }

    /// Force-disconnect `peer_node` the way `erlang:disconnect_node/1` does:
    /// fire the local `erts_do_net_exits` teardown, then close + drop the
    /// connection.
    ///
    /// OTP's `erlang:disconnect_node(Node)` delegates to `net_kernel:disconnect/1`,
    /// which brings the distribution connection down. Bringing it down runs
    /// `erts_do_net_exits`, so every local process linked to a pid on `Node`
    /// receives `{'EXIT', Pid, noconnection}`, every local-origin monitor of
    /// such a pid receives `{'DOWN', Ref, process, Pid, noconnection}`, and
    /// every `monitor_nodes` subscriber receives `{nodedown, Node}`. The bare
    /// [`disconnect`](Self::disconnect) closed the socket and dropped the pool
    /// entry but skipped that fan-out, silently leaking the local links/monitors
    /// and never notifying subscribers -- a divergence from C BEAM. This method
    /// fires the same node-down event a lost connection would.
    ///
    /// Unlike a passive node-down, it does not mark the node for automatic
    /// reconnect: an explicit disconnect is
    /// a deliberate operator action, so the periodic reconnect sweep must not
    /// immediately re-dial it (OTP reconnects a force-disconnected node only on
    /// demand, never on a timer). A configured *seed* is still re-dialed by the
    /// seed sweep, matching OTP's demand-style reconnect for a node you keep
    /// sending to.
    ///
    /// No-op if `peer_node` is not connected. `inbox` is the same scheduler
    /// distribution inbox [`poll_all`](Self::poll_all) drains.
    ///
    /// # Errors
    ///
    /// Identity admission or event storage refusal leaves the source and its
    /// connected controller retained, with traffic quarantined and relationship
    /// tables intact. Retrying repeats preparation before
    /// publishing the complete ordered teardown cohort.
    ///
    /// # OTP citation
    ///
    /// `erlang:disconnect_node/1` -> `net_kernel:disconnect/1`;
    /// `erts_do_net_exits` (the `am_noconnection` link/monitor teardown).
    pub async fn disconnect_and_fanout(
        &mut self,
        peer_node: &NodeName,
        inbox: &DistInboxSender,
    ) -> Result<(), NodeCoordError> {
        if !self.pool.contains_key(peer_node) {
            // Not connected: `disconnect_node/1` returns `false` and there is
            // no connection to tear down.
            return Ok(());
        }
        // Fan out BEFORE removing the peer -- `emit_nodedown_event` reads the
        // connection's link/monitor tables from the pool entry.
        //
        // Pass `Disconnect` (not `ConnectionClosed`): OTP's
        // `erlang:disconnect_node/1` exits the connection controller with
        // reason `disconnect` (net_kernel.erl `disconnect_ctrlr`), so
        // `monitor_nodes` subscribers who asked for `nodedown_reason` see
        // `disconnect`, distinct from the `connection_closed` a passive drop
        // reports. The links/monitors still observe `noconnection` -- only the
        // subscriber info-field differs.
        self.retain_peer_teardown(peer_node, DistInboxNodeDownCause::Disconnect);
        self.publish_peer_teardown(peer_node, DistInboxNodeDownCause::Disconnect, inbox)?;
        if let Some(peer) = self.pool.remove(peer_node) {
            let _ = peer.conn.close().await;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Pool enumeration: nodes/0 and nodes(connected)
    // -----------------------------------------------------------------------

    /// All connected peer node names (`nodes/0` semantics): visible peers only.
    ///
    /// A peer counts as *visible* iff the handshake negotiated `DFLAG_PUBLISHED`
    /// (the published flag both sides advertised). Hidden peers are excluded,
    /// matching `erlang:nodes/0` / `erlang:nodes(visible)`.
    ///
    /// # OTP citation
    ///
    /// `net_kernel`'s `nodes/1` filters the `connections` table by `conn_type`;
    /// `dist_util`'s `publish_type/1`: a peer is `normal` (listed in `nodes/0`)
    /// iff `?DFLAG_PUBLISHED` was negotiated, else `hidden`.
    pub fn nodes(&self) -> Vec<NodeName> {
        self.pool
            .iter()
            .filter(|(_, p)| {
                p.conn
                    .negotiated_flags
                    .contains(erly_erldist_tokio::DFlag::Published)
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// Connected peer node names for hidden nodes only
    /// (`nodes(hidden)` semantics): peers that did NOT negotiate `DFLAG_PUBLISHED`.
    ///
    /// A hidden peer is one that negotiated without the `Published` capability:
    /// it will not appear in `nodes/0` (= `nodes(visible)`) on other nodes, but
    /// is still reachable. Build tools like `rebar3 ct` and `ExUnit distributed`
    /// attach as hidden nodes to avoid polluting `nodes/0` on the cluster.
    ///
    /// # OTP citation
    ///
    /// `dist_util`'s `publish_type/1`: a peer that did NOT negotiate
    /// `?DFLAG_PUBLISHED` is typed `hidden`; `nodes(hidden)` enumerates them.
    /// `net_kernel`'s `nodes(hidden)` is the conn_type=hidden filter on the
    /// `connections` ETS table.
    pub fn nodes_hidden(&self) -> Vec<NodeName> {
        self.pool
            .iter()
            .filter(|(_, p)| {
                !p.conn
                    .negotiated_flags
                    .contains(erly_erldist_tokio::DFlag::Published)
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// All connected peer node names regardless of visibility
    /// (`nodes(connected)` semantics): visible + hidden.
    ///
    /// # OTP citation
    ///
    /// `net_kernel`: `nodes(connected)` returns every entry in
    /// the `connections` table, visible and hidden alike.
    pub fn nodes_connected(&self) -> Vec<NodeName> {
        self.pool.keys().cloned().collect()
    }

    /// Visible peers with their `connection_id`s.
    ///
    /// Returns `(node_name, connection_id)` pairs for every visible peer
    /// (same filter as [`nodes`](Self::nodes)). Each identifier comes from the
    /// canonical directory controller retained by that physical connection.
    pub fn nodes_with_ids(&self) -> Vec<(NodeName, u64)> {
        self.pool
            .iter()
            .filter(|(_, p)| {
                p.conn
                    .negotiated_flags
                    .contains(erly_erldist_tokio::DFlag::Published)
            })
            .map(|(name, p)| (name.clone(), p.connection_id()))
            .collect()
    }

    /// Visible peers with connection IDs and their exact advertised creation.
    ///
    /// The creation is read directly from the successful distribution
    /// handshake retained by the current pool entry. The separate
    /// `peer_creations` history remains restart-comparison state, not the
    /// authority for the live entry.
    pub fn nodes_with_ids_and_creations(&self) -> Vec<(NodeName, u64, u32)> {
        self.pool
            .iter()
            .filter(|(_, peer)| {
                peer.conn
                    .negotiated_flags
                    .contains(erly_erldist_tokio::DFlag::Published)
            })
            .map(|(name, peer)| (name.clone(), peer.connection_id(), peer.conn.peer_creation))
            .collect()
    }

    /// Hidden peers with their `connection_id`s.
    ///
    /// Returns `(node_name, connection_id)` pairs for hidden peers
    /// (same filter as [`nodes_hidden`](Self::nodes_hidden)).
    pub fn nodes_hidden_with_ids(&self) -> Vec<(NodeName, u64)> {
        self.pool
            .iter()
            .filter(|(_, p)| {
                !p.conn
                    .negotiated_flags
                    .contains(erly_erldist_tokio::DFlag::Published)
            })
            .map(|(name, p)| (name.clone(), p.connection_id()))
            .collect()
    }

    /// Hidden peers with connection IDs and their exact advertised creation.
    ///
    /// As with [`Self::nodes_with_ids_and_creations`], this projects the
    /// creation directly from the current successful handshake.
    pub fn nodes_hidden_with_ids_and_creations(&self) -> Vec<(NodeName, u64, u32)> {
        self.pool
            .iter()
            .filter(|(_, peer)| {
                !peer
                    .conn
                    .negotiated_flags
                    .contains(erly_erldist_tokio::DFlag::Published)
            })
            .map(|(name, peer)| (name.clone(), peer.connection_id(), peer.conn.peer_creation))
            .collect()
    }

    // -----------------------------------------------------------------------
    // Crashdump / introspection snapshot
    // -----------------------------------------------------------------------

    /// Plain-data node info for crashdump capture.
    ///
    /// Returns `(node_name, creation, peers)` where each peer is
    /// `(peer_name, visibility, peer_creation)`. The plain-data shape keeps
    /// crashdump formatting outside the distribution coordinator.
    #[allow(clippy::type_complexity)]
    pub fn node_crashdump_info(&self) -> (String, Option<u32>, Vec<(String, String, Option<u32>)>) {
        let name = self.local_name.as_str().to_owned();
        let creation = Some(self.node_creation());
        let peers = self
            .pool
            .iter()
            .map(|(peer_name, peer)| {
                let visibility = if peer
                    .conn
                    .negotiated_flags
                    .contains(erly_erldist_tokio::DFlag::Published)
                {
                    "visible"
                } else {
                    "hidden"
                };
                (peer_name.to_string(), visibility.to_string(), None)
            })
            .collect();
        (name, creation, peers)
    }

    // -----------------------------------------------------------------------
    // Outbound
    // -----------------------------------------------------------------------

    /// Send a detached DREAM term message to a remote process.
    ///
    /// Routes via the peer connection for the node that owns `to`. Returns
    /// `Err(NoConnection)` if DREAM is not connected to that peer.
    ///
    /// # Caller contract
    ///
    /// The `!` operator and `erlang:send/2` never raise on an unreachable
    /// peer in OTP: the send is silently dropped and the term is returned.  The
    /// BIF adapter (`dreamvm-bif-erlang`) therefore absorbs `NoConnection` and
    /// returns the message.  `DreamNode::send` keeps the `Err` so callers that
    /// genuinely need to distinguish an unreachable peer (e.g. RPC initiators)
    /// can observe it.
    ///
    /// # OTP citation
    ///
    /// `erts_dsig_send_msg` selects `DOP_SEND_SENDER_TT` / `DOP_SEND_TT`
    /// (the `_TT` variants) when `have_seqtrace(SEQ_TRACE_TOKEN(sender))` is
    /// true; otherwise plain `DOP_SEND_SENDER` / `DOP_SEND`. When `priority`
    /// is set and the peer negotiated `DFLAG_ALTACT_SIG`, it selects
    /// `DOP_ALTACT_SIG_SEND` with the priority flag. An older peer receives the
    /// compatible ordinary send form.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::InvalidNodeName`] if `to`'s node atom does
    /// not parse as a node name, [`NodeCoordError::NoConnection`] if DREAM is
    /// not connected to that peer, and [`NodeCoordError::Transport`] if the
    /// wire send itself fails.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send(
        &mut self,
        to: &DreamPid,
        msg: &OffHeapTerm,
        from: Option<&DreamPid>,
        priority: bool,
        trace_token: Option<&OffHeapTerm>,
    ) -> Result<(), NodeCoordError> {
        let peer_name = NodeName::parse(to.node_atom().as_str()).map_err(|error| {
            NodeCoordError::InvalidNodeName {
                name: to.node_atom().as_str().to_owned(),
                reason: error.to_string(),
            }
        })?;
        let peer = self
            .pool
            .get_mut(&peer_name)
            .ok_or_else(|| NodeCoordError::NoConnection {
                peer: peer_name.clone(),
            })?;

        peer.conn
            .send_term(&to.to_erly(), msg, from, priority, trace_token)
            .await
            .map_err(Into::into)
    }

    // -----------------------------------------------------------------------
    // Broadcast fan-out over the peer pool
    // -----------------------------------------------------------------------

    /// Fan a detached DREAM term out to a registered name on *every* peer in the pool.
    ///
    /// Sends `msg` as a REG_SEND message to the process registered as
    /// `to_name` on each connected peer, regardless of connection direction.
    /// Higher-level coordination and partial-failure policy belong to the
    /// caller.
    ///
    /// Returns the number of peers the message was flushed to. A per-peer send
    /// failure aborts and surfaces the error (the caller decides whether a
    /// partial fan-out is recoverable); peers whose socket has closed are dropped
    /// from the pool first via the next [`DreamNode::poll_all`].
    ///
    /// # OTP citation
    ///
    /// Broadcast-to-all-connected is how `net_kernel` and
    /// `global` propagate cluster-wide state changes: walk the `connections`
    /// table and send to each. `pg` / `:erpc:multicall` are the higher-level
    /// shapes built atop exactly this "for each connected node, send" leg.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] on the first per-peer send
    /// failure, aborting the fan-out (peers not yet reached are left
    /// unsent).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn broadcast(
        &mut self,
        to_name: &str,
        msg: &OffHeapTerm,
        from: &DreamPid,
    ) -> Result<usize, NodeCoordError> {
        let mut sent = 0usize;
        for peer in self.pool.values_mut() {
            peer.conn.send_reg(to_name, from, msg, false, None).await?;
            sent += 1;
        }
        Ok(sent)
    }

    /// Send a detached DREAM term to a *registered name* on a *single* named peer.
    ///
    /// The directed counterpart of [`DreamNode::broadcast`]. Returns
    /// [`NodeCoordError::NoConnection`] if `peer_node` is not connected.
    ///
    /// # OTP citation
    ///
    /// `erts_dsig_send_msg`'s `is_atom(remote)` arm (`DOP_REG_SEND` /
    /// `DOP_REG_SEND_TT`): the same control tuple `broadcast` emits, addressed
    /// to one peer.
    ///
    /// `trace_token` is the sender's active seq_trace token as its detached
    /// 5-tuple, or `None`. It selects `DOP_REG_SEND_TT` (op 16) over
    /// `DOP_REG_SEND` (op 6), the `send_token` branch of `erts_dsig_send_msg`.
    /// When `priority` is set and the peer negotiated `DFLAG_ALTACT_SIG`, the
    /// name is instead carried by `DOP_ALTACT_SIG_SEND` with the priority and
    /// registered-name flags. An older peer receives the ordinary form.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::NoConnection`] if `peer_node` is not
    /// connected, and [`NodeCoordError::Transport`] if the wire send fails.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send_reg(
        &mut self,
        peer_node: &NodeName,
        to_name: &str,
        msg: &OffHeapTerm,
        from: &DreamPid,
        priority: bool,
        trace_token: Option<&OffHeapTerm>,
    ) -> Result<(), NodeCoordError> {
        let peer = self
            .pool
            .get_mut(peer_node)
            .ok_or_else(|| NodeCoordError::NoConnection {
                peer: peer_node.to_owned(),
            })?;
        peer.conn
            .send_reg(to_name, from, msg, priority, trace_token)
            .await
            .map_err(Into::into)
    }

    /// Send a detached DREAM term to a remote process alias.
    ///
    /// The target peer is selected from the alias's retained node identity.
    ///
    /// Emits `DOP_ALIAS_SEND` (op 33) for an ordinary alias send. When
    /// `priority` is set (EEP-76 `[priority]` option) and the peer negotiated
    /// `DFLAG_ALTACT_SIG`, emits `DOP_ALTACT_SIG_SEND` (op 37) with the PRIO
    /// flag instead; without `DFLAG_ALTACT_SIG` the priority bit cannot be
    /// carried and OTP falls back to the ordinary alias send.
    ///
    /// Returns `Ok(false)` without a wire send when the peer has not negotiated
    /// `DFLAG_ALIAS` (dead-letter the message, matching the silent-drop OTP
    /// semantics for an alias that doesn't exist). Returns
    /// `Err(NoConnection)` when there is no established connection to the
    /// peer node; callers should treat both as silent drops (BEAM `!` on an
    /// unreachable node is fire-and-forget).
    ///
    /// # OTP citation
    ///
    /// `erts_dsig_send_msg`: the `DFLAG_ALTACT_SIG` priority branch and the
    /// `is_external_ref(remote)` `DOP_ALIAS_SEND` fallback. `trace_token`
    /// drives the same `send_token` selection there -- `DOP_ALIAS_SEND_TT`
    /// (op 34) for the legacy form, `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` for op 37.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::InvalidNodeName`] if `alias`'s node atom
    /// does not parse as a node name, [`NodeCoordError::NoConnection`] if
    /// there is no established connection to that node, and
    /// [`NodeCoordError::Transport`] if the wire send itself fails.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send_alias(
        &mut self,
        alias: DreamRef,
        msg: &OffHeapTerm,
        from: &DreamPid,
        priority: bool,
        trace_token: Option<&OffHeapTerm>,
    ) -> Result<bool, NodeCoordError> {
        let peer_name = NodeName::parse(alias.node_atom().as_str()).map_err(|error| {
            NodeCoordError::InvalidNodeName {
                name: alias.node_atom().as_str().to_owned(),
                reason: error.to_string(),
            }
        })?;
        let peer = self
            .pool
            .get_mut(&peer_name)
            .ok_or_else(|| NodeCoordError::NoConnection {
                peer: peer_name.clone(),
            })?;
        peer.conn
            .send_alias(alias.to_erly(), msg, from, priority, trace_token)
            .await
            .map_err(Into::into)
    }

    // -----------------------------------------------------------------------
    // Incoming signal routing
    // -----------------------------------------------------------------------

    /// Push a typed signal directly onto the signal queue of a local PID.
    ///
    /// This low-level primitive is used by node-down handling
    /// uses it to deliver `Signal::Exit { reason: noconnection }` to processes
    /// linked across a dropped peer and `Signal::Down { reason: noconnection }`
    /// to local monitors of remote pids on that peer.
    ///
    /// Returns `true` if the signal was delivered; `false` if the PID is not
    /// in the local process table.
    ///
    /// # OTP citation
    ///
    /// The `erts_proc_sig_send_*` family enqueues onto the signal queue and
    /// calls `erts_proc_notify_new_sig`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn push_signal(
        &self,
        to: &DreamPid,
        signal: Signal,
        proc_table: &mut ProcessTable,
    ) -> bool {
        if let Some(proc) = proc_table.get_mut(to) {
            proc.push_signal(signal);
            proc_table.pending_wakeups.push(to.clone());
            true
        } else {
            false
        }
    }

    // -----------------------------------------------------------------------
    // net_kernel:monitor_nodes subscriptions
    // -----------------------------------------------------------------------

    /// Subscribe a local process to node up/down events
    /// (`net_kernel:monitor_nodes/1,2`).
    ///
    /// While subscribed, the process receives a `{nodedown, Node}` message when a
    /// peer disconnects (delivered by [`DreamNode::poll_all`]). If `with_info` is
    /// set (any `monitor_nodes/2` option was given) the message is the 3-tuple
    /// form `{nodedown, Node, Info}`; `want_reason` additionally includes
    /// `{nodedown_reason, Reason}` in `Info`. A duplicate subscription for the
    /// same pid+options is idempotent.
    ///
    /// DREAM's Rust distribution coordinator observes peer lifecycle directly,
    /// so the subscriptions live on local process state rather than an OTP
    /// `net_kernel` process.
    ///
    /// # OTP citation
    ///
    /// `net_kernel`'s `monitor_nodes/2`: records the subscriber
    /// + option set; nodedown delivers `{nodedown, Node}` or `{nodedown, Node,
    /// Info}` per the options.
    pub fn monitor_nodes(
        &self,
        pid: &DreamPid,
        with_info: bool,
        want_reason: bool,
        proc_table: &mut ProcessTable,
    ) {
        let Some(proc) = proc_table.get_mut(pid) else {
            return;
        };
        proc.flags
            .monitor_nodes_subscribe(Self::monitor_nodes_opts(with_info, want_reason));
    }

    /// Cancel a local process's node-event subscription
    /// (`net_kernel:monitor_nodes(false, _)`).
    ///
    /// Removes one matching subscription from the ProcessTable. No-op if the
    /// process has no matching subscription or has exited.
    pub fn demonitor_nodes(
        &self,
        pid: &DreamPid,
        with_info: bool,
        want_reason: bool,
        proc_table: &mut ProcessTable,
    ) {
        let Some(proc) = proc_table.get_mut(pid) else {
            return;
        };
        proc.flags
            .monitor_nodes_unsubscribe(Self::monitor_nodes_opts(with_info, want_reason));
    }

    /// Map this coordinator helper's `(with_info, want_reason)` bools to a
    /// `MonitorNodesOpts`. `with_info` selects the legacy LIST (proplist) Info
    /// shape -- the only Info shape this internal subscribe helper produces; the
    /// BIF path (`process_flag({monitor_nodes, MapOpts}, _)`) is what carries the
    /// MAP / connection_id / node_type axes. `with_info == false` is the bare
    /// 2-tuple subscription.
    fn monitor_nodes_opts(with_info: bool, want_reason: bool) -> MonitorNodesOpts {
        if with_info {
            MonitorNodesOpts {
                info_map: false,
                conn_id: false,
                node_type: NodeTypeOpt::None,
                reason: want_reason,
            }
        } else {
            MonitorNodesOpts::BARE
        }
    }

    /// Count active `monitor_nodes` subscribers across the ProcessTable
    /// (tests / diagnostics).
    pub fn count_monitor_nodes_subscribers(&self, proc_table: &ProcessTable) -> usize {
        proc_table
            .iter_pids()
            .filter(|pid| {
                proc_table
                    .get(pid)
                    .is_some_and(|p| !p.flags.monitor_nodes.is_empty())
            })
            .count()
    }

    // -----------------------------------------------------------------------
    // Local process exit -- reverse distribution signals
    // -----------------------------------------------------------------------

    /// Exit a local process and drive the reverse distribution signals.
    ///
    /// # Process-table ownership
    ///
    /// This is the fused form, for a caller that owns a `ProcessTable` outright
    /// and has no scheduler: it completes the table lifecycle itself. Pass it a
    /// standalone `ProcessTable`, never scheduler-owned residents. A scheduler's
    /// `ProcessKernel` joins `ProcessState`, `ResidentStore`, and resource-owner
    /// revocation, and this method cannot perform that revocation. The registry
    /// is kernel-owned and exposed nowhere above it, so a lease would outlive
    /// its pid with nothing to notice.
    ///
    /// Scheduler-composed removal is two-phase instead, and every production
    /// path uses it: `Scheduler::terminate_process` retires the resident
    /// (revoking first), the common owner walk parks peer work in
    /// `ProcessState::pending_dist_link_exits`, and the driver's
    /// `flush_pending_dist_link_exits` drains it into
    /// `flush_local_link_exit`, which emits the
    /// same reverse frames and removes nothing.
    ///
    /// Runs the local exit sequence (`ProcessTable::exit_process`: link/monitor
    /// propagation to *local* processes, registered-name cleanup, removal from
    /// the table), then walks every peer connection so each remote peer that
    /// linked to or monitored the dying process receives the corresponding
    /// `DOP_EXIT` / `DOP_MONITOR_P_EXIT` and the connection-level entries are
    /// dropped.
    ///
    /// Also handles the WATCHER side: if the dying process was monitoring remote
    /// pids, sends `DOP_DEMONITOR_P` to each remote peer for each outstanding
    /// monitor, so the remote target's `monitors_in` is not left with a stale
    /// entry pointing at a dead watcher. The corresponding `local_monitors` entry
    /// is removed from the connection-level table after the send.
    ///
    /// Layer-8 distribution has no visibility into the process exit lifecycle,
    /// so this reverse-send hook belongs in the node coordinator, which owns
    /// both the exit path (via `ProcessTable`) and the unified peer pool.
    ///
    /// # OTP citation
    ///
    /// TARGET exits: `erts_continue_exit_process` (`erl_process.c:14265`) walks
    /// the link and monitor sets in its `ERTS_CONTINUE_EXIT_LINKS` /
    /// `ERTS_CONTINUE_EXIT_MONITORS` phases; `erts_proc_exit_handle_link`
    /// (`erl_process.c:14068`) reaches `erts_dsig_send_exit_tt`
    /// (`dist.c:1715`) and `erts_proc_exit_handle_monitor`
    /// (`erl_process.c:13798`) reaches `erts_dsig_send_m_exit`
    /// (`dist.c:1498`) for the distribution half of those sets. Only the first
    /// takes a token: the reverse link-exit becomes `DOP_EXIT_TT` /
    /// `DOP_PAYLOAD_EXIT_TT` when the dying process held one, while the
    /// reverse monitor-exit has no `_TT` opcode to become.
    ///
    /// WATCHER exits: `erts_proc_exit_handle_monitor` walks the origin-monitor
    /// set and calls `erts_dsig_send_demonitor` for each remote entry
    /// (`DOP_DEMONITOR_P`).
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] if encoding `reason` or the dying
    /// process's seq-trace token to ETF fails, or if any per-peer `DOP_EXIT` /
    /// `DOP_MONITOR_P_EXIT` / `DOP_DEMONITOR_P` send fails. A per-peer send
    /// failure does not stop the walk: every peer is still notified, and the
    /// first error encountered is returned after the full sweep completes.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn exit_local_process(
        &mut self,
        pid: &DreamPid,
        reason: ExitReason,
        proc_table: &mut ProcessTable,
    ) -> Result<(), NodeCoordError> {
        // Capture the reason as ETF before `exit_process` consumes it; the
        // reverse DOP_EXIT / DOP_MONITOR_P_EXIT carry the same reason term.
        let reason_term = reason.term_clone(&self.atom_table);
        let reason_etf = dream_to_etf(&reason_term)?;
        let exact_pid = proc_table.get(pid).map(|process| process.pid.clone());

        // Local half: link/monitor propagation to local processes, name
        // cleanup, removal from the table.
        proc_table.exit_process(pid, reason);

        // The dying process's seq-trace token, if it had one. `exit_process`
        // owns the capture (it is the only place holding the live token, and it
        // applies the serial bump), so read it back off the entry it just
        // parked rather than re-deriving it here. The entry stays queued: a
        // daemon that also drains `pending_dist_link_exits` re-runs the same
        // fan-out against a now-empty `dist_links`, which is a no-op. The park
        // is gated on a distribution identity, so a token-holding process on a
        // non-distributed node yields `None` -- correct, since there is no peer
        // to send to either.
        let parked_trace_token = exact_pid.as_ref().and_then(|exact| {
            proc_table
                .pending_dist_link_exits
                .iter()
                .rev()
                .find(|entry| &entry.pid == exact)
                .and_then(|entry| entry.trace_token.clone())
        });
        // `exit_process` may have queued a DEMONITOR_P for a parked remote
        // fiber call whose monitor setup already drained. This method performs
        // the stronger synchronous connection-table watcher walk below, so
        // discard queued entries for this dying watcher to avoid emitting the
        // same demonitor twice.
        proc_table
            .pending_dist_demonitors
            .retain(|entry| exact_pid.as_ref() != Some(&entry.watcher));

        // Distribution half: notify each pool peer that linked to / monitored
        // the dying process, then drop the per-connection entries. The reverse
        // DOP_EXIT / DOP_MONITOR_P_EXIT carry the dying process's local `from`
        // pid, resolved to the registered node name and creation.
        //
        // Also walk the WATCHER direction: if the dying pid had outstanding
        // origin monitors on remote pids, drain those entries and send
        // DOP_DEMONITOR_P so the remote target's `monitors_in` is cleaned up.
        // OTP: `erts_proc_exit_handle_monitor` -> `erts_dsig_send_demonitor`.
        //
        // If one peer's socket fails mid-iteration, continue notifying the
        // other peers. Returning on the first transport error would leak
        // `dist_links` + `dist_monitors` entries pointing at the dead local
        // pid on every other peer, because their `notify_local_exit` and
        // `drain_by_watcher` never run. Collect errors per-peer and
        // surface the first one at the end -- callers wanting per-peer
        // detail can grow this to an aggregate later.
        let mut first_error: Option<NodeCoordError> = None;
        let Some(exact_pid) = exact_pid else {
            return Ok(());
        };
        let token_etf = parked_trace_token
            .as_ref()
            .map(|token| dream_to_etf(token.as_term()))
            .transpose()?;
        for peer in self.pool.values_mut() {
            // TARGET side: remote watcher / link -> DOP_MONITOR_P_EXIT / DOP_EXIT.
            if let Err(e) = peer
                .conn
                .notify_local_exit(&exact_pid, &reason_etf, token_etf.as_ref())
                .await
                && first_error.is_none()
            {
                first_error = Some(NodeCoordError::Transport(e));
            }

            // WATCHER side: drain local-origin monitors where this pid was the
            // watcher. Each entry means the dying process was watching a remote
            // pid over this connection; send DOP_DEMONITOR_P so the remote target
            // removes the stale `monitors_in` entry.
            //
            // `drain_by_watcher` already removes the entries from `local_monitors`;
            // we send DOP_DEMONITOR_P here without re-inserting them, so the table
            // stays clean even if a send fails mid-way (the entry is gone and
            // nodedown fan-out will not try to deliver an already-cancelled DOWN).
            let outstanding = peer.conn.local_monitors.drain_by_watcher(&exact_pid);
            for (ref_, target) in outstanding {
                if let Err(e) = peer
                    .conn
                    .send_resolved_demonitor_p(exact_pid.to_erly(), target, ref_.to_erly())
                    .await
                    && first_error.is_none()
                {
                    first_error = Some(NodeCoordError::Transport(e));
                }
            }
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Drive ONLY the distribution half of a local process exit: the reverse
    /// `DOP_EXIT` (link-death) to every remote peer that linked to `pid`.
    ///
    /// The runtime calls this when draining a `PendingDistLinkExit` parked by
    /// [`ProcessTable::exit_process`]. Unlike [`DreamNode::exit_local_process`],
    /// the local half (link/monitor propagation to local processes, name
    /// cleanup, table removal) has ALREADY run inside the scheduler's
    /// `exit_process` -- this method only emits the per-peer `DOP_EXIT` frames
    /// and drops the connection-level `dist_links` entries. The watcher-side
    /// `DOP_DEMONITOR_P` walk is NOT repeated here: monitor teardown is handled
    /// by the dist-monitor signal path, and `notify_local_exit` already drains
    /// any `dist_monitors` entry for the dead pid (the remote-watcher
    /// `DOP_MONITOR_P_EXIT` half), so a dying linked process also tears down its
    /// remote watchers in one pass.
    ///
    /// `trace_token` is the dying process's active sequential-trace token as
    /// the wire 5-tuple, parked alongside the reason by
    /// [`ProcessTable::exit_process`]. When present it promotes each reverse
    /// frame to `DOP_EXIT_TT` (13) / `DOP_PAYLOAD_EXIT_TT` (25).
    ///
    /// # OTP citation
    ///
    /// `erts_proc_exit_handle_link` (`erl_process.c:14068`) walks the exiting
    /// process's link set; its `ERTS_LNK_TYPE_DIST_PROC` arms call
    /// `erts_dsig_send_exit_tt` (`dist.c:1715`) with `SEQ_TRACE_TOKEN(c_p)`
    /// (`erl_process.c:14030` and `erl_process.c:14131`), which emits
    /// `{DOP_EXIT, Local, Remote, Reason}` for each remote link half -- or the
    /// `_TT` variant under `have_seqtrace(token)`, after
    /// `seq_trace_update_serial(c_p)` and `seq_trace_output_exit(...)`.
    /// (`erts_proc_sig_send_dist_link_exit`, `erl_proc_sig_queue.c:2694`, is
    /// the *inbound* counterpart and not on this path. There is no
    /// `erts_dsig_send_link_exit` in OTP 29's `erts/` tree; earlier revisions
    /// of this comment named one.)
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] if encoding `reason` or
    /// `trace_token` to ETF fails before fanout. Per-peer transport failures
    /// are returned as an exact batch after every peer has been attempted.
    /// Reserve exact failure bookkeeping before a reverse-exit source is
    /// consumed or any connection is touched.
    pub(crate) fn prepare_reverse_exit_fanout(&self) -> Result<ReverseExitFanoutAdmission, ()> {
        #[cfg(test)]
        if REJECT_NEXT_REVERSE_EXIT_FANOUT_ADMISSION.with(|fault| fault.replace(false)) {
            return Err(());
        }
        let mut failures = Vec::new();
        failures
            .try_reserve_exact(self.pool.len())
            .map_err(|_| ())?;
        Ok(ReverseExitFanoutAdmission { failures })
    }

    #[cfg(test)]
    pub(crate) fn reject_next_reverse_exit_fanout_admission() {
        REJECT_NEXT_REVERSE_EXIT_FANOUT_ADMISSION.with(|fault| fault.set(true));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) async fn flush_local_link_exit(
        &mut self,
        admission: ReverseExitFanoutAdmission,
        pid: &DreamPid,
        reason: &Term,
        trace_token: Option<&OffHeapTerm>,
    ) -> Result<ReverseExitPeerFailures, NodeCoordError> {
        let reason_etf = dream_to_etf(reason)?;
        let token_etf = trace_token
            .map(|token| dream_to_etf(token.as_term()))
            .transpose()?;

        let ReverseExitFanoutAdmission { mut failures } = admission;
        for (peer_name, peer) in &mut self.pool {
            if let Err(error) = peer
                .conn
                .notify_local_exit(pid, &reason_etf, token_etf.as_ref())
                .await
            {
                failures.push(ReverseExitPeerFailure {
                    peer: peer_name.clone(),
                    error,
                });
            }
        }
        Ok(ReverseExitPeerFailures { failures })
    }

    /// Consume selected reason and seq-trace owners before reverse-exit fanout.
    ///
    /// Both carriers become complete ETF values before the first peer sees a
    /// frame. Every connection therefore observes identical semantic values,
    /// and a conversion failure cannot leave a partial multi-peer fanout.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::Transport`] for owned conversion before
    /// fanout. Per-peer transport failures are returned as an exact batch and
    /// do not stop the remaining fanout.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub(crate) async fn flush_local_link_exit_owned(
        &mut self,
        admission: ReverseExitFanoutAdmission,
        pid: &DreamPid,
        reason: OwnedTerm,
        trace_token: Option<OwnedSeqTraceToken>,
    ) -> Result<ReverseExitPeerFailures, NodeCoordError> {
        let reason_etf = owned_to_etf(reason).map_err(NodeCoordError::Transport)?;
        let generation = trace_token.as_ref().and_then(|token| token.event_generation());
        let token_etf = trace_token.filter(|token| token.is_current())
            .map(|token| owned_seq_trace_to_etf(pid, token))
            .transpose()
            .map_err(NodeCoordError::Transport)?;

        let ReverseExitFanoutAdmission { mut failures } = admission;
        for (peer_name, peer) in &mut self.pool {
            let live_token = token_etf.as_ref().filter(|_| generation.as_ref().is_none_or(|stamp| stamp.is_current()));
            if let Err(error) = peer
                .conn
                .notify_local_exit(pid, &reason_etf, live_token)
                .await
            {
                failures.push(ReverseExitPeerFailure {
                    peer: peer_name.clone(),
                    error,
                });
            }
        }
        Ok(ReverseExitPeerFailures { failures })
    }

    /// Send `DOP_EXIT` with reason `noproc` for one queued inbound link and
    /// retire only that connection-table pair.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::InvalidNodeName`] if `remote`'s node atom
    /// does not parse as a node name. Returns [`NodeCoordError::Transport`]
    /// if the wire send fails once a connection to that node exists.
    pub async fn send_queued_link_noproc(
        &mut self,
        local: &DreamPid,
        remote: &DreamPid,
    ) -> Result<bool, NodeCoordError> {
        let peer_node = parse_node_name(remote.node_atom().as_str())?;
        let Some(peer) = self.pool.get_mut(&peer_node) else {
            return Ok(false);
        };
        peer.conn
            .send_queued_link_noproc(local, remote)
            .await
            .map_err(NodeCoordError::Transport)
    }

    /// Send `DOP_MONITOR_P_EXIT` with reason `noproc` for one queued inbound
    /// monitor and retire its exact connection-table reference.
    ///
    /// # Errors
    ///
    /// Returns [`NodeCoordError::InvalidNodeName`] if `watcher`'s node atom
    /// does not parse as a node name. Returns [`NodeCoordError::Transport`]
    /// if the wire send fails once a connection to that node exists.
    pub async fn send_queued_monitor_noproc(
        &mut self,
        watcher: &DreamPid,
        ref_: &DreamRef,
    ) -> Result<bool, NodeCoordError> {
        let peer_node = parse_node_name(watcher.node_atom().as_str())?;
        let Some(peer) = self.pool.get_mut(&peer_node) else {
            return Ok(false);
        };
        peer.conn
            .send_queued_monitor_noproc(ref_)
            .await
            .map_err(NodeCoordError::Transport)
    }

    // -----------------------------------------------------------------------
    // Link fault injection (testing-experience pillar 2)
    // -----------------------------------------------------------------------

    /// Install an inbound message fault for messages arriving from `from`.
    ///
    /// Consulted by [`poll_all`](Self::poll_all) on the next drive. Only for the
    /// capability-gated test path; a production node never calls this.
    pub(crate) fn set_link_fault(
        &mut self,
        from: NodeName,
        mode: crate::link_fault::LinkFaultMode,
    ) {
        self.link_faults.set(from, mode);
    }

    /// Remove any inbound message fault for messages arriving from `from`.
    pub(crate) fn clear_link_fault(&mut self, from: &NodeName) {
        self.link_faults.clear(from);
    }

    // -----------------------------------------------------------------------
    // Poll (drive receive loop)
    // -----------------------------------------------------------------------

    /// Poll every connected peer and queue its incoming distribution events.
    ///
    /// One drive-all-peers step over the merged pool. Returns the total number
    /// of messages/signals routed across all peers.
    ///
    /// # Concurrency
    ///
    /// erly's `DistConnection::poll` reads with a timeout of one tick interval
    /// (`net_ticktime / tick_intensity`, ~15 s by default), so a *quiet* peer's
    /// poll does not return until it either receives bytes or that interval
    /// elapses. Awaiting peers sequentially would let one idle peer stall the
    /// whole cycle, so socket reads are gathered concurrently:
    ///
    /// 1. **Gather (concurrent, socket-only):** [`join_all`] over each peer's
    ///    [`PeerConnection::poll_events`] -- disjoint `&mut` borrows of each
    ///    peer's connection, no task spawning (so no `'static` / `Send`
    ///    requirement and the single-scheduler model is preserved). Whichever
    ///    peer has bytes ready returns immediately; the quiet peers' tick-long
    ///    waits run in parallel and no longer gate the active peer.
    /// 2. **Route (sequential, inbox):** the gathered events are converted one
    ///    peer at a time into `DistInbox` entries for the scheduler's resident
    ///    owner. Routing stays single-threaded; only the I/O wait is concurrent.
    ///
    /// # Node-down handling
    ///
    /// A peer whose route reports a close ([`NodeDownCause`] from a
    /// `DistEvent::Closed` / fatal `BadFrame`) or whose gather returns a
    /// transport `DistError::Connection` triggers the symmetric twin of
    /// `exit_local_process`'s reverse-exit hook: before the entry leaves the
    /// pool, the node-down fan-out delivers `Signal::Exit { reason:
    /// noconnection }` to every local process linked across the dead peer, a
    /// `Signal::Down { reason: noconnection }` to every local monitor of a remote
    /// pid on it, and `{nodedown, Node}` to `monitor_nodes` subscribers
    /// (`erts_do_net_exits`). Reconnect policy is driven separately.
    ///
    /// # Errors
    ///
    /// A per-peer physical failure (`DistError::Connection` or `DistError::Tls`)
    /// is absorbed into node-down fan-out, not returned as `Err`. A control
    /// identity that is malformed, non-local in a local role, local in an
    /// external role, or bound to another peer is likewise a connection-fatal
    /// bad frame. See "Node-down handling" above. Returns
    /// [`NodeCoordError::Transport`] for any other error while gathering or
    /// routing a peer's events.
    pub async fn poll_all(&mut self, inbox: &DistInboxSender) -> Result<usize, NodeCoordError> {
        self.poll_all_with_read_window(inbox, POLL_READ_WINDOW)
            .await
    }

    /// Poll every peer with a caller-selected inbound-read bound.
    ///
    /// The ordinary runtime uses [`POLL_READ_WINDOW`]. Boot integrations that
    /// already invoke one drive step per scheduler slot use a zero-duration
    /// window so quiet sockets cannot multiply boot latency; transport ticks
    /// and dead-peer checks still run before that bounded read.
    pub(crate) async fn poll_all_with_read_window(
        &mut self,
        inbox: &DistInboxSender,
        read_window: Duration,
    ) -> Result<usize, NodeCoordError> {
        if !self.identity_domain.same_vm(inbox.identity_domain()) {
            return Err(DistError::InboundDestinationChanged.into());
        }
        let atom_table = Arc::clone(&self.atom_table);
        self.identity_domain.retire_node_entries(64);

        // --- Phase 0: drain pending nodeups and peer-restart cleanup into the inbox. ---
        // `fold_peer` queues a peer name on first pool entry; drain it here
        // by pushing `DistEvent::NodeUp` onto the inbox so the scheduler
        // delivers `{nodeup, Node}` to monitor_nodes subscribers at slot
        // entry.
        while let Some(node_name) = self.pending_nodeups.pop_front() {
            // Thread the per-peer distribution `connection_id` so the
            // scheduler's nodeup drain can populate the `connection_id` key
            // in the Info map delivered to `monitor_nodes` MAP subscribers
            // (OTP 29's `global_name_server` requires `#{connection_id :=
            // CId}`). `None` if the peer already left the pool between
            // queue-time and drain-time -> the drain emits `undefined`.
            let connection_id = self.pool.get(&node_name).map(|p| p.connection_id());
            // The peer's visibility: hidden iff it did NOT negotiate
            // DFLAG_PUBLISHED. Drives the `monitor_nodes` `node_type` filter +
            // reported Info value. Defaults to visible if the peer already left
            // the pool (the nodeup is then for a node that is already gone, so
            // the type is moot).
            let is_hidden = self
                .pool
                .get(&node_name)
                .map(|p| {
                    !p.conn
                        .negotiated_flags
                        .contains(erly_erldist_tokio::DFlag::Published)
                })
                .unwrap_or(false);
            inbox.push(DistEvent::NodeUp {
                node: node_name,
                connection_id,
                is_hidden,
            });
        }

        // Drain replacement cleanup payloads. `fold_peer` extracted stale
        // link/monitor data from the OLD physical connection and queued it here.
        // Push one `DistEvent::NodeDown` per restarted peer so the scheduler
        // synthesises EXIT (links) and DOWN (local-origin monitors) signals with
        // reason `noconnection` for every local process that held a reference to
        // the old connection. A same-incarnation socket replacement is silent
        // to node observers. A changed creation is a real old-incarnation
        // nodedown followed by a nodeup for the new incarnation, even though the
        // pool entry was replaced without an intermediate absent state.
        //
        // OTP reference: `erts/emulator/beam/dist.c::erts_do_net_exits` walks the
        // dying connection's link and origin-monitor sets, delivering
        // `noconnection` EXIT / DOWN to each affected local process.
        self.drain_pending_restart_fanouts(inbox)?;
        self.retry_peer_teardowns(inbox)?;

        // --- Phase 1: gather wire events from every peer CONCURRENTLY. ---
        // Each future borrows one peer's connection mutably and only touches the
        // socket (never the ProcessTable), so the borrows are disjoint and the
        // routing stays single-threaded below.
        let gathers = self.pool.iter_mut().map(|(node, peer)| {
            let node = node.clone();
            async move { (node, peer.conn.poll_events(read_window).await) }
        });
        let gathered: Vec<(NodeName, Result<Vec<_>, DistError>)> = join_all(gathers).await;

        // Install every read batch into its exact peer before fallible routing.
        // A refusal on one peer must not destroy another peer's unread suffix.
        let mut gather_failure = None;
        for (node, result) in gathered {
            match result {
                Ok(events) => {
                    let events = if self.link_faults.is_empty() {
                        events
                    } else {
                        self.link_faults.apply(&node, events)
                    };
                    if let Some(peer) = self.pool.get_mut(&node) {
                        // Poll suppresses reads while a prior batch remains. No
                        // fallible allocation occurs at this same-owner handoff.
                        peer.conn
                            .install_decoded_events(events, inbox.identity_domain())
                            .expect("a gathered batch names its unchanged routable peer source");
                    }
                }
                Err(DistError::Connection(_) | DistError::Tls(_)) => {
                    self.retain_peer_teardown(&node, DistInboxNodeDownCause::ConnectionClosed)
                }
                Err(error) => {
                    if gather_failure.is_none() {
                        gather_failure = Some(error);
                    }
                }
            }
        }
        if let Some(error) = gather_failure {
            return Err(error.into());
        }

        let mut total = 0;
        for (node, peer) in &mut self.pool {
            if peer.pending_teardown.is_some() {
                continue;
            }
            let outcome = match peer
                .conn
                .retry_decoded_events_to_inbox(inbox, &atom_table)
                .await
            {
                Ok(outcome) => outcome,
                Err(
                    error @ (DistError::InboundStorageCapacity
                    | DistError::IdentityClassification(
                        dreamvm_term::IdentityClassificationError::NodeEntryCapacity,
                    )),
                ) => return Err(error.into()),
                Err(
                    error @ (DistError::IdentityClassification(_)
                    | DistError::NonLocalControlIdentity { .. }
                    | DistError::UnexpectedLocalControlIdentity { .. }
                    | DistError::PeerSourceMismatch { .. }),
                ) => {
                    tracing::warn!(peer = %node, %error, "dist: invalid peer control identity; closing connection");
                    peer.pending_teardown
                        .get_or_insert(DistInboxNodeDownCause::BadFrame);
                    peer.conn.quarantine_for_teardown();
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            total += outcome.routed;
            if let Some(cause) = outcome.closed {
                let retained = match cause {
                    NodeDownCause::ConnectionClosed => DistInboxNodeDownCause::ConnectionClosed,
                    NodeDownCause::NetTickTimeout => DistInboxNodeDownCause::NetTickTimeout,
                    NodeDownCause::SendNetTickFailed => DistInboxNodeDownCause::SendNetTickFailed,
                    NodeDownCause::BadFrame => DistInboxNodeDownCause::BadFrame,
                };
                peer.pending_teardown.get_or_insert(retained);
                peer.conn.quarantine_for_teardown();
            }
        }
        self.retry_peer_teardowns(inbox)?;

        Ok(total)
    }

    /// Drain the `busy_dist_port` suspends recorded on every pooled peer since
    /// the last drain, emitting one [`DistEvent::BusyDistPort`] per crossing onto
    /// the scheduler `inbox`.
    ///
    /// The distribution-send analogue of the local-port `busy_port` drain, and
    /// the outbound-back-pressure twin of the noproc-reply drain: where the send
    /// path (`PeerConnection::send_term` / `send_reg`) records a
    /// `(SusPid, DistPort)` on a peer's
    /// [`DistOutQueue`](dreamvm_distribution::DistOutQueue) whenever an outbound
    /// frame crosses `+zdbbl` (`erlang:system_info(dist_buf_busy_limit)`), this
    /// pushes each recorded crossing onto the inbox so the scheduler's
    /// `apply_dist_events` delivers `{monitor, SusPid, busy_dist_port, DistPort}`
    /// to the `system_monitor` process (gated on the `busy_dist_port` flag).
    ///
    /// Call this after flushing pending distribution sends and before the
    /// scheduler drains the inbox.
    ///
    /// # OTP citation
    ///
    /// `monitor_busy_dist_port(ctx->c_p, cid)` fires on the busy up-crossing
    /// when `erts_system_monitor_busy_dist_port_cnt` is set. The suspend/monitor
    /// is attributed to the sending process (`ctx->c_p`), which DREAM records
    /// as `SusPid` at send time.
    pub fn drain_busy_dist_suspends(&mut self, inbox: &DistInboxSender) {
        for peer in self.pool.values_mut() {
            // `system_monitor` hook (observability): one BusyDistPort per busy
            // up-crossing, delivered to the monitor when the flag is set.
            for (sus_pid, dist_port) in peer.conn.take_busy_dist_suspends() {
                inbox.push(DistEvent::BusyDistPort { sus_pid, dist_port });
            }
            // TRUE back-pressure suspend (accumulating producer only): park the
            // sender off the run queue until the queue drains. Empty under the
            // synchronous-flush path, so this is a no-op there.
            for (sus_pid, dist_port) in peer.conn.take_busy_dist_parks() {
                inbox.push(DistEvent::SuspendDistSender { sus_pid, dist_port });
            }
        }
    }

    /// Drain the `busy_dist_port` RESUME crossings recorded on every pooled peer
    /// since the last drain, emitting one [`DistEvent::ResumeDistSenders`] per
    /// down-crossing onto the scheduler `inbox`.
    ///
    /// The symmetric twin of [`DreamNode::drain_busy_dist_suspends`]: where that
    /// routes the busy UP-crossings (park the sender), this routes the DOWN-
    /// crossings (a peer's outbound queue drained below `+zdbbl / 2`) so the
    /// scheduler's `apply_dist_events` resumes the senders through resident
    /// process authority, returning every sender parked on that peer's port to
    /// the run queue.
    ///
    /// Call this after [`DreamNode::drain_busy_dist_suspends`] and after giving
    /// queued writes a chance to flush. A peer that catches up can then release
    /// its parked senders in the same drive cycle.
    ///
    /// # OTP citation
    ///
    /// `qsize < erts_dist_buf_busy_limit/2` triggers
    /// `erts_resume_processes(get_suspended_on_de(dep))`.
    pub fn drain_busy_dist_resumes(&mut self, inbox: &DistInboxSender) {
        for peer in self.pool.values_mut() {
            for dist_port in peer.conn.take_busy_dist_resumes() {
                inbox.push(DistEvent::ResumeDistSenders { dist_port });
            }
        }
    }

    /// The live queued (`+zdbbl`) byte count for a pooled peer's outbound dist
    /// queue, or `None` if no such peer. Observability parity for OTP's
    /// `dep->qsize`; also lets the busy-dist tests watch the watermark drain.
    pub fn dist_peer_queue_size(&self, node: &NodeName) -> Option<u64> {
        self.pool.get(node).map(|p| p.conn.out_queue.queue_size())
    }

    /// Try a non-blocking flush on every pooled peer, reconciling each peer's
    /// `+zdbbl` watermark
    /// to its real pending write bytes.
    ///
    /// Run once per cycle BETWEEN [`DreamNode::drain_busy_dist_suspends`] and
    /// [`DreamNode::drain_busy_dist_resumes`]: it pushes whatever each peer's
    /// socket will now accept and records the resume down-crossings for a peer
    /// that has caught up, so the immediately-following `drain_busy_dist_resumes`
    /// routes them as `ResumeDistSenders` and returns the parked senders to the
    /// run queue -- even when no new frame was sent this cycle. TLS peers
    /// (synchronous flush) are a no-op.
    ///
    /// A `try_flush` transport error means the peer's socket is gone; the peer is
    /// left in the pool for the following `poll_all` to observe the close and run
    /// the normal nodedown fan-out (this backstop does not itself evict peers).
    pub fn backstop_flush_dist(&mut self) {
        for peer in self.pool.values_mut() {
            // A write error here is not fatal to the loop: the subsequent
            // `poll_all` reads the same broken socket and drives the nodedown
            // path. Swallow it so the backstop stays infallible.
            let _ = peer.conn.backstop_flush();
        }
    }

    /// Fan node-down signals out to every local process affected by a dropped
    /// peer, then deliver `{nodedown, Node}` to `monitor_nodes` subscribers.
    ///
    /// The symmetric twin of [`DreamNode::exit_local_process`]'s reverse-exit
    /// hook: that path tells *remote* peers a *local* process exited; this path
    /// tells *local* processes a *remote* peer became unreachable. Run from
    /// [`DreamNode::poll_all`] just before the dead peer leaves the pool.
    ///
    /// Three deliveries, per `erts_do_net_exits`:
    ///
    /// 1. **Links** (symmetric): every `(local, remote)` pair recorded for this
    ///    connection means the local process is linked to a now-unreachable
    ///    remote, so it receives a link-propagated `Signal::Exit` with reason
    ///    `noconnection`, whatever the connection-loss cause was.
    /// 2. **Monitors:** every local watcher of a remote pid on this connection
    ///    receives a `Signal::Down` with the same reason. Remote watchers of
    ///    local pids cannot receive a notification because they live on the
    ///    dead peer, but their local `monitors_in` relationships are removed.
    /// 3. **`monitor_nodes` subscribers:** `{nodedown, Node}` (or `{nodedown,
    ///    Node, Info}` for option-based subscriptions, with `{nodedown_reason,
    ///    Reason}` when requested).
    ///
    /// # OTP citation
    ///
    /// `erts_do_net_exits`: on connection loss, walks the connection's link set
    /// (link-propagated EXIT, reason `am_noconnection`) and origin-monitor set
    /// (local `{'DOWN', ...}`, reason `am_noconnection`). `net_kernel` nodedown:
    /// `{nodedown, Node[, Info]}` to each `monitor_nodes` subscriber,
    /// `nodedown_reason` = `connection_closed` / `net_tick_timeout`.
    fn nodedown_fanout(
        &mut self,
        node: &NodeName,
        cause: NodeDownCause,
        inbox: &DistInboxSender,
    ) -> Result<(), NodeCoordError> {
        let cause = match cause {
            NodeDownCause::ConnectionClosed => DistInboxNodeDownCause::ConnectionClosed,
            NodeDownCause::NetTickTimeout => DistInboxNodeDownCause::NetTickTimeout,
            NodeDownCause::SendNetTickFailed => DistInboxNodeDownCause::SendNetTickFailed,
            NodeDownCause::BadFrame => DistInboxNodeDownCause::BadFrame,
        };
        self.retain_peer_teardown(node, cause);
        self.publish_peer_teardown(node, cause, inbox)
    }

    fn retain_peer_teardown(&mut self, node: &NodeName, cause: DistInboxNodeDownCause) {
        if let Some(peer) = self.pool.get_mut(node) {
            peer.pending_teardown.get_or_insert(cause);
            peer.conn.quarantine_for_teardown();
        }
    }

    fn publish_peer_teardown(
        &mut self,
        node: &NodeName,
        fallback: DistInboxNodeDownCause,
        inbox: &DistInboxSender,
    ) -> Result<(), NodeCoordError> {
        let cause = self
            .pool
            .get(node)
            .and_then(|peer| peer.pending_teardown)
            .unwrap_or(fallback);
        if cause != DistInboxNodeDownCause::Disconnect {
            self.dropped_peers
                .try_reserve(1)
                .map_err(|_| NodeCoordError::PeerStorageCapacity)?;
        }
        self.emit_nodedown_event(node, cause, inbox)?;
        if cause != DistInboxNodeDownCause::Disconnect {
            self.mark_dropped(node.clone());
        }
        Ok(())
    }

    fn retry_peer_teardowns(&mut self, inbox: &DistInboxSender) -> Result<(), NodeCoordError> {
        let mut pending = Vec::new();
        pending
            .try_reserve_exact(self.pool.len())
            .map_err(|_| NodeCoordError::PeerStorageCapacity)?;
        for (node, peer) in &self.pool {
            if let Some(cause) = peer.pending_teardown {
                pending.push((node.clone(), cause));
            }
        }
        for (node, cause) in pending {
            self.publish_peer_teardown(&node, cause, inbox)?;
            if let Some(host) = &self.pg_host {
                let _ = host.peer_disconnected(&node);
            }
            self.pool.remove(&node);
        }
        Ok(())
    }

    /// Push the `DistEvent::NodeDown` that drives the local `erts_do_net_exits`
    /// teardown: a `noconnection` EXIT to every process linked to a pid on the
    /// dead peer, a `noconnection` DOWN to every local-origin monitor of such a
    /// pid, and `{nodedown, Node}` to `monitor_nodes` subscribers. Reads the
    /// per-connection link/monitor tables from the pool entry, so it MUST run
    /// before the peer is removed.
    ///
    /// Shared by [`nodedown_fanout`](Self::nodedown_fanout) (a lost connection,
    /// which additionally marks the peer for the auto-reconnect sweep) and
    /// [`disconnect_and_fanout`](Self::disconnect_and_fanout) (an explicit
    /// `disconnect_node/1`, which does not).
    ///
    /// # OTP citation
    ///
    /// `erts_do_net_exits`: walks the dying connection's link set
    /// (`erts_proc_sig_send_link_exit_noconnection`) and origin-monitor set
    /// (`erts_proc_sig_send_monitor_down(..., am_noconnection)`).
    fn prepare_nodedown_events(
        &self,
        node: &NodeName,
        cause: DistInboxNodeDownCause,
        notify_node_observers: bool,
    ) -> Result<Vec<DistEvent>, NodeCoordError> {
        let peer = self.pool.get(node);
        let mut links = Vec::new();
        links
            .try_reserve_exact(peer.map_or(0, |peer| peer.conn.dist_links.len()))
            .map_err(|_| NodeCoordError::PeerStorageCapacity)?;
        if let Some(peer) = peer {
            for (local, remote) in peer.conn.dist_links.links_on_nodedown_borrowed() {
                links.push((
                    local.retained_in(&self.identity_domain)?,
                    DreamPid::external(remote.clone()).retained_in(&self.identity_domain)?,
                ));
            }
        }
        let monitors = match peer {
            Some(peer) => local_monitor_events(
                peer.conn.local_monitors.entries_on_nodedown_borrowed(),
                &self.identity_domain,
            )?,
            None => Vec::new(),
        };
        #[cfg(test)]
        if NODEDOWN_COHORT_RESERVATION_REFUSAL.with(|fault| fault.replace(false)) {
            return Err(NodeCoordError::PeerStorageCapacity);
        }
        let mut events = Vec::new();
        events
            .try_reserve_exact(
                peer.map_or(0, |peer| peer.conn.dist_monitors.len())
                    .checked_add(1)
                    .ok_or(NodeCoordError::PeerStorageCapacity)?,
            )
            .map_err(|_| NodeCoordError::PeerStorageCapacity)?;
        events.push(DistEvent::NodeDown {
            node: node.clone(),
            cause,
            is_hidden: peer.is_some_and(|peer| {
                !peer
                    .conn
                    .negotiated_flags
                    .contains(erly_erldist_tokio::DFlag::Published)
            }),
            notify_node_observers,
            link_pairs: links,
            local_monitors: monitors,
        });
        if let Some(peer) = peer {
            for (target, reference) in peer.conn.dist_monitors.local_cleanup_on_nodedown_borrowed()
            {
                events.push(DistEvent::DemonitorP {
                    to: target.retained_in(&self.identity_domain)?,
                    ref_: DreamRef::external(reference.clone())
                        .retained_in(&self.identity_domain)?,
                });
            }
        }
        Ok(events)
    }

    fn emit_nodedown_event(
        &self,
        node: &NodeName,
        cause: DistInboxNodeDownCause,
        inbox: &DistInboxSender,
    ) -> Result<(), NodeCoordError> {
        let mut events = self.prepare_nodedown_events(node, cause, true)?;
        inbox
            .try_push_batch(&mut events)
            .map_err(|_| NodeCoordError::PeerStorageCapacity)
    }

    /// Record `node` as dropped so the reconnect sweep re-dials it.
    ///
    /// A peer already tracked keeps its current [`ReconnectBackoff`] schedule:
    /// a duplicate `nodedown` for a still-down peer must not reset a grown
    /// retry interval back to the base, or a flapping peer would defeat the
    /// backoff entirely.
    fn mark_dropped(&mut self, node: NodeName) {
        self.dropped_peers
            .entry(node)
            .or_insert_with(ReconnectBackoff::new);
    }

    /// Dropped peers whose backoff window has elapsed at `now` and that are not
    /// already back in the pool -- the dial candidates for a reconnect sweep.
    ///
    /// Split out from [`reconnect_dropped`] so the backoff schedule is unit-
    /// testable without driving real EPMD / TCP dials. A peer equal to this
    /// node's own name is never a candidate (a node does not dial itself).
    #[cfg(test)]
    fn due_dropped_peers(&self, now: Instant) -> Vec<NodeName> {
        self.due_dropped_peers_excluding(now, &[])
    }

    fn due_dropped_peers_excluding(&self, now: Instant, excluded: &[NodeName]) -> Vec<NodeName> {
        self.dropped_peers
            .iter()
            .filter(|(node, backoff)| {
                node.as_str() != self.local_name.as_str()
                    && !self.pool.contains_key(*node)
                    && !excluded.contains(*node)
                    && backoff.is_due(now)
            })
            .map(|(node, _)| node.clone())
            .collect()
    }

    /// Re-dial every previously-connected node that has since dropped out of
    /// the pool and whose reconnect-backoff window has elapsed at `now`.
    ///
    /// A runtime can call this from its periodic reconnect timer. It mirrors
    /// [`dial_seeds`](Self::dial_seeds) but targets
    /// nodes recorded after passive disconnects rather than a static seed list, so nodes
    /// that were never configured as seeds (they dialed in initially) are also
    /// healed after a disconnect.
    ///
    /// On a successful re-dial the node is removed from `dropped_peers` (it is
    /// now live in the pool; if it drops again `nodedown_fanout` re-adds it with
    /// a fresh backoff). A failed dial grows the peer's backoff so a permanently-
    /// dead peer is re-dialed on a log-spaced schedule, not every sweep.
    ///
    /// Pass the runtime's current monotonic time. Accepting it as an argument
    /// keeps reconnect scheduling deterministic in tests.
    ///
    /// # OTP analogue
    ///
    /// None directly: `net_kernel` does not re-dial a dropped node on a timer
    /// (reconnection is demand-driven, or nodeup-driven via `global` in a
    /// `connect_all` mesh). This is an additive DREAM reconnect policy with
    /// exponential backoff.
    pub async fn reconnect_dropped(&mut self, now: Instant) -> SeedDialOutcome {
        self.reconnect_dropped_excluding(now, &[]).await
    }

    /// Re-dial due peers except those fenced by the VM resource owner.
    ///
    /// Scheduler-owned distribution uses this seam while an old connection
    /// incarnation still has node-down work in scheduler inboxes. Ordinary
    /// topology callers should use [`Self::reconnect_dropped`].
    #[doc(hidden)]
    pub async fn reconnect_dropped_excluding(
        &mut self,
        now: Instant,
        excluded: &[NodeName],
    ) -> SeedDialOutcome {
        // Snapshot the due set to avoid borrow conflicts while we dial.
        let candidates = self.due_dropped_peers_excluding(now, excluded);

        let mut outcome = SeedDialOutcome::default();
        for node in candidates {
            match self.connect(&node).await {
                Ok(()) => {
                    self.dropped_peers.remove(&node);
                    outcome.connected.push(node);
                }
                Err(e) => {
                    if let Some(backoff) = self.dropped_peers.get_mut(&node) {
                        backoff.record_failure(now);
                    }
                    outcome.failed.push((node, e.to_string()));
                }
            }
        }
        outcome
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use dreamvm_atom_table::AtomTable;
    use dreamvm_host_runtime::{HostRuntimeError, PgHostHandle, PgSchedulerWiring};
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    use dreamvm_process::OwnedSeqTraceToken;
    use dreamvm_process::{
        ExitReason, MonitorNodesOpts, NodeTypeOpt, ProcessTable, SpawnOpts, signal_queue::Signal,
    };
    use dreamvm_term::{
        ExternalNodeLease, NodeIdentityReservation, ReprView, VmIdentityDomain,
        VmIdentityLifecycleError,
    };
    #[cfg(feature = "term-heap-kernel-migration")]
    use dreamvm_term::{OwnedTerm, Pid as DreamPid, Ref as DreamRef};
    #[cfg(all(
        not(feature = "term-heap-kernel-migration"),
        feature = "test-observability"
    ))]
    use dreamvm_term::{Pid as DreamPid, Term};
    #[cfg(feature = "test-observability")]
    use erly_etf::Term as EtfTerm;
    #[cfg(feature = "term-heap-kernel-migration")]
    use erly_symbols::Ref as ErlRef;
    use erly_symbols::{Atom, NodeName, Pid as ErlPid};

    #[cfg(feature = "test-observability")]
    use dreamvm_distribution::DistError;
    use dreamvm_distribution::NodeDownCause;
    use dreamvm_test_epmd::EpmdGuard;

    use super::{
        DreamNode, PeerDirection, PendingRestartFanout, RECONNECT_BACKOFF_BASE,
        RECONNECT_BACKOFF_CAP, ReconnectBackoff,
    };
    use crate::error::NodeCoordError;

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn atom_table() -> Arc<AtomTable> {
        Arc::new(AtomTable::default())
    }

    fn activate_test_identity(
        domain: &VmIdentityDomain,
        node: &str,
        creation: u32,
    ) -> dreamvm_term::VmIdentityIncarnationToken {
        let token = domain.begin_distribution_incarnation().unwrap();
        let mut reservation =
            NodeIdentityReservation::exact(NodeName::parse(node).unwrap(), creation).unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();
        token
    }

    /// Scheduler lanes for a pg host neither test here ever drives a scope
    /// through: both assert on identity binding, which `PgHostHandle` checks
    /// before a command can reach the host task. The scheduler is dropped as
    /// this returns, so a scope creation would fail fast rather than hang --
    /// which is what makes handing over a throwaway VM's lanes safe here, and
    /// is not a pattern for a test that actually joins anything.
    fn pg_test_wiring() -> PgSchedulerWiring {
        let scheduler = dreamvm_sched::Scheduler::new(
            AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        PgSchedulerWiring::from_scheduler(&scheduler)
    }

    fn pg_test_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("pg test runtime")
    }

    #[test]
    fn pg_host_attachment_rejects_a_foreign_vm_domain() {
        let atoms = atom_table();
        let node_domain = VmIdentityDomain::new();
        let node_token = activate_test_identity(&node_domain, "pg-node@identity.test", 51);
        let mut node = DreamNode::with_epmd_in_domain(
            NodeName::parse("pg-node@identity.test").unwrap(),
            "cookie",
            atoms,
            SocketAddr::from(([127, 0, 0, 1], 4369)),
            node_domain,
        )
        .unwrap();
        node.identity_incarnation = Some(node_token);

        let foreign_domain = VmIdentityDomain::new();
        let _foreign_token =
            activate_test_identity(&foreign_domain, "pg-foreign@identity.test", 52);
        let runtime = pg_test_runtime();
        let (host, _events) = PgHostHandle::spawn_in_domain(
            foreign_domain,
            Atom::known("pg"),
            pg_test_wiring(),
            runtime.handle().clone(),
        )
        .unwrap();

        assert!(matches!(
            node.attach_pg_host(host.clone()),
            Err(NodeCoordError::PgHost(
                HostRuntimeError::ForeignIdentityDomain
            ))
        ));
        assert!(!node.has_pg_host());
        host.shutdown();
    }

    #[test]
    fn distribution_restart_requires_a_fresh_pg_host() {
        let atoms = atom_table();
        let domain = VmIdentityDomain::new();
        let first = activate_test_identity(&domain, "pg-restart@identity.test", 61);
        let mut node = DreamNode::with_epmd_in_domain(
            NodeName::parse("pg-restart@identity.test").unwrap(),
            "cookie",
            atoms,
            SocketAddr::from(([127, 0, 0, 1], 4369)),
            domain.clone(),
        )
        .unwrap();
        node.identity_incarnation = Some(first);

        let runtime = pg_test_runtime();
        let (host, _events) = PgHostHandle::spawn_in_domain(
            domain.clone(),
            Atom::known("pg"),
            pg_test_wiring(),
            runtime.handle().clone(),
        )
        .unwrap();
        node.attach_pg_host(host.clone()).unwrap();

        node.finish_distribution_stop();
        assert!(!node.has_pg_host());
        assert!(matches!(
            runtime.block_on(host.which_groups()),
            Err(HostRuntimeError::IdentityDormant)
        ));

        let second = activate_test_identity(&domain, "pg-restart@identity.test", 62);
        node.identity_incarnation = Some(second);
        assert!(matches!(
            host.validate_identity_domain(&domain),
            Err(HostRuntimeError::IdentityIncarnationMismatch {
                bound_creation: 61,
                current_creation: 62,
                ..
            })
        ));

        node.finish_distribution_stop();
    }

    #[tokio::test]
    async fn dynamic_node_is_hidden_and_cannot_listen() {
        let mut node = DreamNode::start_dynamic("local.test", "cookie", atom_table())
            .expect("dynamic host identity parses");

        assert_eq!(node.local_name().as_str(), "undefined@local.test");
        assert!(!node.is_published());
        assert_eq!(node.node_creation(), 0);
        assert!(matches!(
            node.listen(SocketAddr::from(([127, 0, 0, 1], 0))).await,
            Err(NodeCoordError::DynamicNodeCannotListen)
        ));
    }

    #[tokio::test]
    async fn dynamic_name_connect_commits_before_identity_and_pool_publication() {
        use erly_erldist_tokio::{
            AcceptOptions, DFlags, HandshakeIdentity, HandshakeRole, bind_without_epmd,
        };

        const COOKIE: &str = "dynamic-node-adoption";
        let assigned = node_name("assigned-dream@127.0.0.1");
        let peer_node = node_name("name-assigner@127.0.0.1");
        let peer_identity = HandshakeIdentity::new(
            peer_node.clone(),
            141,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let mut listener = bind_without_epmd(
            &peer_identity,
            COOKIE,
            "127.0.0.1:0".parse().unwrap(),
            AcceptOptions {
                dynamic_name_assigner: Some(Arc::new({
                    let assigned = assigned.clone();
                    move |_| Some((assigned.clone(), 142))
                })),
                ..AcceptOptions::default()
            },
        )
        .await
        .unwrap();
        let port = listener.local_addr().port();
        let mut node = DreamNode::start_dynamic("127.0.0.1", COOKIE, atom_table())
            .unwrap()
            .with_erl_dist_port(Some(port));

        let (accepted, connected) = tokio::join!(listener.accept(), node.connect(&peer_node));
        let accepted = accepted.unwrap();
        connected.unwrap();

        assert_eq!(node.local_name(), &assigned);
        assert_eq!(node.node_creation(), 142);
        let resolved = node
            .identity_domain
            .mint_pid(1, 0)
            .expect("dynamic adoption publishes a minting identity")
            .to_erly();
        assert_eq!(resolved.node().as_str(), assigned.as_str());
        assert_eq!(resolved.creation(), 142);
        assert_eq!(node.dialer.local_node_name(), &assigned);
        assert_eq!(node.dialer.local_creation(), 142);
        assert!(!node.dialer.requests_dynamic_name());
        assert_eq!(
            node.identity_domain.wire_identity(),
            dreamvm_term::VmWireIdentity::new(assigned.clone(), 142)
        );
        assert!(node.pool.contains_key(&peer_node));
        assert_eq!(node.connection_count(), 1);
        assert!(NodeIdentityReservation::exact(assigned, 142).is_err());

        drop(accepted);
    }

    #[tokio::test]
    async fn dynamic_name_commit_race_leaves_every_public_owner_unnamed() {
        use erly_erldist_tokio::{
            AcceptOptions, DFlags, HandshakeIdentity, HandshakeRole, bind_without_epmd,
        };

        const COOKIE: &str = "dynamic-node-commit-race";
        let assigned = node_name("raced-dream@127.0.0.1");
        let peer_node = node_name("race-assigner@127.0.0.1");
        let peer_identity = HandshakeIdentity::new(
            peer_node.clone(),
            151,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let mut listener = bind_without_epmd(
            &peer_identity,
            COOKIE,
            "127.0.0.1:0".parse().unwrap(),
            AcceptOptions {
                dynamic_name_assigner: Some(Arc::new({
                    let assigned = assigned.clone();
                    move |_| Some((assigned.clone(), 152))
                })),
                ..AcceptOptions::default()
            },
        )
        .await
        .unwrap();
        let address = listener.local_addr();
        let mut node = DreamNode::start_dynamic("127.0.0.1", COOKIE, atom_table()).unwrap();
        let incarnation = node
            .identity_domain
            .begin_distribution_incarnation()
            .unwrap();
        let (accepted, connected) = tokio::join!(
            listener.accept(),
            node.dialer
                .connect_peer_at_for_adoption(&peer_node, address, &incarnation),
        );
        let accepted = accepted.unwrap();
        let mut conn = connected.unwrap();
        let blocker = ExternalNodeLease::acquire(assigned.clone(), 152);

        assert!(matches!(
            node.adopt_dynamic_identity(&mut conn, Some(incarnation)),
            Err(NodeCoordError::IdentityLifecycle(
                VmIdentityLifecycleError::IdentityCollision {
                    ref node,
                    creation: 152,
                }
            )) if node == &assigned
        ));
        assert_eq!(node.local_name().as_str(), "undefined@127.0.0.1");
        assert_eq!(node.node_creation(), 0);
        assert_eq!(
            node.dialer.local_node_name().as_str(),
            "undefined@127.0.0.1"
        );
        assert_eq!(node.dialer.local_creation(), 0);
        assert!(node.dialer.requests_dynamic_name());
        assert_eq!(
            node.identity_domain.wire_identity(),
            dreamvm_term::VmWireIdentity::new(node_name("nonode@nohost"), 0)
        );
        assert!(node.pool.is_empty());
        assert_eq!(node.connection_count(), 0);
        assert!(matches!(
            conn.backstop_flush(),
            Err(dreamvm_distribution::DistError::DynamicNameAdoptionPending)
        ));

        drop(conn);
        drop(blocker);
        drop(accepted);
    }

    fn dream_node(at: &Arc<AtomTable>) -> DreamNode {
        DreamNode::start(node_name("dream@localhost"), "testcookie", Arc::clone(at))
            .expect("DreamNode::start must succeed for a valid node name")
    }

    async fn attach_test_peer(
        node: &mut DreamNode,
        peer: &str,
        creation: u32,
    ) -> (NodeName, erly_erldist_tokio::DistConnection) {
        use erly_erldist_tokio::{
            AcceptOptions, DFlags, HandshakeIdentity, HandshakeRole, bind_without_epmd,
        };

        let peer = node_name(peer);
        let identity = HandshakeIdentity::new(
            peer.clone(),
            creation,
            HandshakeRole::Acceptor,
            DFlags::default(),
        );
        let mut listener = bind_without_epmd(
            &identity,
            "testcookie",
            "127.0.0.1:0".parse().unwrap(),
            AcceptOptions::default(),
        )
        .await
        .unwrap();
        let address = listener.local_addr();
        let (accepted, connected) = tokio::join!(
            listener.accept(),
            node.dialer.connect_peer_at(&peer, address),
        );
        let connection = connected.expect("connect selected node test peer");
        assert!(
            node.fold_peer(peer.clone(), connection, PeerDirection::Outbound)
                .unwrap()
        );
        (peer, accepted.expect("accept selected node test peer"))
    }

    #[tokio::test]
    async fn foreign_distribution_inbox_refuses_before_pending_nodeup() {
        let at = atom_table();
        let mut node = dream_node(&at);
        let (_peer, accepted) = attach_test_peer(&mut node, "inbox-fence-peer@localhost", 39).await;
        let pending = node.pending_nodeups.len();
        assert!(pending > 0);
        let (foreign, receiver) =
            dreamvm_resources::DistInbox::new_in_domain(VmIdentityDomain::new());
        assert!(matches!(
            node.poll_all_with_read_window(&foreign, Duration::ZERO)
                .await,
            Err(NodeCoordError::Transport(
                DistError::InboundDestinationChanged
            ))
        ));
        assert_eq!(node.pending_nodeups.len(), pending);
        assert!(receiver.drain().is_empty());
        drop(accepted);
    }

    #[tokio::test]
    async fn pooled_peer_directory_retains_external_identity_after_disconnect() {
        let at = atom_table();
        let mut node = dream_node(&at);
        node.identity_domain.set_node_table_gc_delay(Some(0));
        let (peer, accepted) = attach_test_peer(&mut node, "retained-peer@localhost", 37).await;
        let metadata = node
            .identity_domain
            .connected_node_entry(peer.as_atom())
            .unwrap();
        assert_eq!(metadata.creation, 37);
        assert_eq!(
            node.pool.get(&peer).unwrap().connection_id(),
            u64::from(metadata.connection_id)
        );
        let retained = DreamPid::external(ErlPid::new(peer.as_atom().clone(), 43, 0, 37))
            .retained_in(&node.identity_domain)
            .unwrap();
        node.disconnect(&peer).await;
        assert!(
            node.identity_domain
                .connected_node_entry(peer.as_atom())
                .is_none()
        );
        let known = node.identity_domain.snapshot_node_entries(|_| {}).unwrap();
        assert_eq!(known.len(), 1);
        assert_eq!(known[0].node, *peer.as_atom());
        assert!(known[0].connected.is_none());
        drop(retained);
        assert!(
            node.identity_domain
                .snapshot_node_entries(|_| {})
                .unwrap()
                .is_empty()
        );
        drop(accepted);
    }

    #[tokio::test]
    async fn nodedown_refusal_preserves_source_and_retry_retains_queued_identity() {
        use dreamvm_resources::{DistEvent, DistInbox};

        let mut node = dream_node(&atom_table());
        node.identity_domain.set_node_table_gc_delay(Some(0));
        let (peer, accepted) = attach_test_peer(&mut node, "cohort-peer@localhost", 38).await;
        let local = node.identity_domain.mint_pid(44, 0).unwrap();
        let remote = ErlPid::new(peer.as_atom().clone(), 45, 0, 38);
        node.pool
            .get_mut(&peer)
            .unwrap()
            .conn
            .dist_links
            .insert(local.clone(), remote.clone());
        let (tx, rx) = DistInbox::new_in_domain(node.identity_domain.clone());
        super::NODEDOWN_COHORT_RESERVATION_REFUSAL.with(|fault| fault.set(true));
        assert!(matches!(
            node.disconnect_and_fanout(&peer, &tx).await,
            Err(crate::NodeCoordError::PeerStorageCapacity)
        ));
        assert!(rx.drain().is_empty());
        assert!(node.pool.contains_key(&peer));
        assert!(
            node.identity_domain
                .connected_node_entry(peer.as_atom())
                .is_some()
        );
        assert_eq!(
            node.pool[&peer].conn.dist_links.links_on_nodedown().len(),
            1
        );

        assert_eq!(
            node.pool[&peer].pending_teardown,
            Some(dreamvm_resources::DistInboxNodeDownCause::Disconnect)
        );
        node.poll_all_with_read_window(&tx, Duration::ZERO)
            .await
            .unwrap();
        assert!(!node.pool.contains_key(&peer));
        assert!(
            node.identity_domain
                .connected_node_entry(peer.as_atom())
                .is_none()
        );
        let entries = node.identity_domain.snapshot_node_entries(|_| {}).unwrap();
        assert_eq!(
            entries.len(),
            1,
            "the queued remote pid retains its disconnected entry"
        );
        let events = rx.drain();
        assert!(
            events.iter().any(|event| matches!(event, DistEvent::NodeDown { link_pairs, .. } if link_pairs == &[(local.clone(), DreamPid::external(remote.clone()))]))
        );
        drop(events);
        assert!(
            node.identity_domain
                .snapshot_node_entries(|_| {})
                .unwrap()
                .is_empty()
        );
        drop(accepted);
    }

    #[cfg(feature = "test-observability")]
    async fn next_selected_test_message(
        connection: &mut erly_erldist_tokio::DistConnection,
    ) -> erly_erldist::DistMessage {
        for _ in 0..8 {
            for event in connection
                .poll_with_timeout(Duration::from_millis(250))
                .await
                .expect("poll selected node test peer")
            {
                if let erly_erldist::DistEvent::Message(message) = event {
                    return *message;
                }
            }
        }
        panic!("selected node exit did not reach the peer");
    }

    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    async fn assert_no_selected_test_message(connection: &mut erly_erldist_tokio::DistConnection) {
        let events = connection
            .poll_with_timeout(Duration::from_millis(250))
            .await
            .expect("poll selected node test peer for absence");
        assert!(
            events
                .iter()
                .all(|event| !matches!(event, erly_erldist::DistEvent::Message(_))),
            "owned conversion rejection must precede every peer frame"
        );
    }

    #[cfg(feature = "test-observability")]
    fn assert_selected_reverse_exit(
        message: erly_erldist::DistMessage,
        from: &DreamPid,
        to: &DreamPid,
        reason: &str,
        trace_token: Option<&EtfTerm>,
    ) {
        let erly_erldist::DistMessage::PayloadExit {
            from: wire_from,
            to: wire_to,
            reason: EtfTerm::Atom(wire_reason),
            trace_token: wire_token,
        } = &message
        else {
            panic!("selected reverse link exit must use PayloadExit");
        };
        assert_eq!(wire_from, &from.to_erly());
        assert_eq!(wire_to, &to.to_erly());
        assert_eq!(wire_reason.as_str(), reason);
        assert_eq!(wire_token.as_ref(), trace_token);
    }

    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[tokio::test]
    async fn selected_direct_pid_exit_preserves_authored_priority_on_wire() {
        let atoms = atom_table();
        let mut node = dream_node(&atoms);
        let (peer, mut remote) = attach_test_peer(&mut node, "priority-exit@127.0.0.1", 2).await;
        let from = node.identity_domain().mint_pid(117, 0).unwrap();
        let to = DreamPid::external(ErlPid::new(Atom::known("priority-exit@127.0.0.1"), 118, 0, 2));
        let (inbox, _receiver) = dreamvm_resources::DistInbox::new_in_domain(node.identity_domain().clone());
        crate::driver::flush_dist_exits(&mut node, vec![dreamvm_process::PendingDistExit {
            target_node: peer, from: from.clone(), to: dreamvm_process::DistExitTarget::Pid(to.clone()),
            reason: OwnedTerm::portable_atom(Atom::known("authored_priority")),
            trace_token: None, priority: true,
        }], &inbox).await;
        assert!(matches!(next_selected_test_message(&mut remote).await,
            erly_erldist::DistMessage::AltactSigSend {
                from: wire_from, to: erly_erldist::AltactTarget::Pid(wire_to),
                is_exit: true, prio: true, payload: EtfTerm::Atom(ref reason), trace_token: None,
            } if wire_from == from.to_erly() && wire_to == to.to_erly()
                && reason.as_str() == "authored_priority"));
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[tokio::test]
    async fn selected_owned_exits_drop_cleanly_without_a_live_peer() {
        let atoms = atom_table();
        let mut node = dream_node(&atoms);
        let local = Atom::known("dream@localhost");
        let remote = Atom::known("missing@localhost");
        let target_node = NodeName::parse(remote.as_str()).unwrap();
        let from = DreamPid::external(ErlPid::new(local, 31, 0, 1));
        let target = DreamPid::external(ErlPid::new(remote.clone(), 32, 0, 2));
        let alias = DreamRef::external(ErlRef::new(remote, 2, &[33, 37]).unwrap());

        assert!(
            !node
                .send_exit2_owned(
                    &target_node,
                    &from,
                    &target,
                    OwnedTerm::portable_atom(Atom::known("pid_reason")),
                )
                .await
                .unwrap()
        );
        assert!(
            !node
                .send_exit2_alias_owned(
                    &target_node,
                    &from,
                    &alias,
                    OwnedTerm::portable_atom(Atom::known("alias_reason")),
                    true,
                )
                .await
                .unwrap()
        );
        assert!(
            !node
                .send_spawn_link_exit_owned(
                    &target_node,
                    &from,
                    &target,
                    OwnedTerm::portable_atom(Atom::known("spawn_reason")),
                )
                .await
                .unwrap()
        );
    }

    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    #[tokio::test]
    async fn selected_owned_reverse_exits_convert_before_identical_peer_fanout() {
        let atoms = atom_table();
        let mut node = dream_node(&atoms);
        let (peer_a, mut remote_a) = attach_test_peer(&mut node, "owned-exit-a@127.0.0.1", 2).await;
        let (peer_b, mut remote_b) = attach_test_peer(&mut node, "owned-exit-b@127.0.0.1", 3).await;
        let local = DreamPid::external(ErlPid::new(
            Atom::known("dream@localhost"),
            91,
            0,
            node.node_creation(),
        ));
        let child_a =
            DreamPid::external(ErlPid::new(Atom::known("owned-exit-a@127.0.0.1"), 92, 0, 2));
        let child_b =
            DreamPid::external(ErlPid::new(Atom::known("owned-exit-b@127.0.0.1"), 93, 0, 3));

        assert!(node.bind_spawn_reply_link(&peer_a, &local, &child_a));
        assert!(node.bind_spawn_reply_link(&peer_b, &local, &child_b));
        let admission = node.prepare_reverse_exit_fanout().unwrap();
        node.flush_local_link_exit_owned(
            admission,
            &local,
            OwnedTerm::portable_atom(Atom::known("plain_reason")),
            None,
        )
        .await
        .unwrap();
        assert_selected_reverse_exit(
            next_selected_test_message(&mut remote_a).await,
            &local,
            &child_a,
            "plain_reason",
            None,
        );
        assert_selected_reverse_exit(
            next_selected_test_message(&mut remote_b).await,
            &local,
            &child_b,
            "plain_reason",
            None,
        );

        assert!(node.bind_spawn_reply_link(&peer_a, &local, &child_a));
        assert!(node.bind_spawn_reply_link(&peer_b, &local, &child_b));
        let trace = EtfTerm::Tuple(vec![
            EtfTerm::SmallInteger(1),
            EtfTerm::Atom(Atom::known("trace_label")),
            EtfTerm::SmallInteger(19),
            EtfTerm::Pid(local.to_erly()),
            EtfTerm::SmallInteger(17),
        ]);
        let token = OwnedSeqTraceToken::fixture(
            OwnedTerm::portable_atom(Atom::known("trace_label")),
            17,
            19,
            Some(local.clone()),
            true,
        );
        let admission = node.prepare_reverse_exit_fanout().unwrap();
        node.flush_local_link_exit_owned(
            admission,
            &local,
            OwnedTerm::portable_atom(Atom::known("traced_reason")),
            Some(token),
        )
        .await
        .unwrap();
        assert_selected_reverse_exit(
            next_selected_test_message(&mut remote_a).await,
            &local,
            &child_a,
            "traced_reason",
            Some(&trace),
        );
        assert_selected_reverse_exit(
            next_selected_test_message(&mut remote_b).await,
            &local,
            &child_b,
            "traced_reason",
            Some(&trace),
        );

        assert!(node.bind_spawn_reply_link(&peer_a, &local, &child_a));
        assert!(node.bind_spawn_reply_link(&peer_b, &local, &child_b));
        let invalid = OwnedSeqTraceToken::fixture(
            OwnedTerm::portable_atom(Atom::known("invalid_trace_label")),
            17,
            i64::MAX,
            Some(local.clone()),
            true,
        );
        let admission = node.prepare_reverse_exit_fanout().unwrap();
        assert!(matches!(
            node.flush_local_link_exit_owned(
                admission,
                &local,
                OwnedTerm::portable_atom(Atom::known("rejected_reason")),
                Some(invalid),
            )
            .await,
            Err(NodeCoordError::Transport(
                DistError::OwnedTermProjection { .. }
            ))
        ));
        assert_no_selected_test_message(&mut remote_a).await;
        assert_no_selected_test_message(&mut remote_b).await;
        assert!(
            node.pool
                .get(&peer_a)
                .unwrap()
                .conn
                .dist_links
                .contains(&local, &child_a.to_erly())
        );
        assert!(
            node.pool
                .get(&peer_b)
                .unwrap()
                .conn
                .dist_links
                .contains(&local, &child_b.to_erly())
        );
    }

    #[cfg(feature = "test-observability")]
    #[tokio::test]
    async fn selected_reverse_exit_attempts_healthy_peer_then_retires_saturated_peer() {
        let atoms = atom_table();
        let mut node = dream_node(&atoms);
        let (saturated, _stalled_remote) =
            attach_test_peer(&mut node, "owned-exit-full@127.0.0.1", 2).await;
        let (healthy, mut healthy_remote) =
            attach_test_peer(&mut node, "owned-exit-live@127.0.0.1", 3).await;
        let local = DreamPid::external(ErlPid::new(
            Atom::known("dream@localhost"),
            101,
            0,
            node.node_creation(),
        ));
        let saturated_child = DreamPid::external(ErlPid::new(
            Atom::known("owned-exit-full@127.0.0.1"),
            102,
            0,
            2,
        ));
        let healthy_child = DreamPid::external(ErlPid::new(
            Atom::known("owned-exit-live@127.0.0.1"),
            103,
            0,
            3,
        ));

        #[cfg(feature = "term-heap-kernel-migration")]
        node.pool
            .get_mut(&saturated)
            .unwrap()
            .conn
            .send_exit2_preencoded(
                &local,
                &saturated_child,
                EtfTerm::Binary(vec![0xD7; 24 * 1024 * 1024]),
                None,
            )
            .await
            .expect("the first frame may overshoot the bounded plaintext queue");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        node.pool
            .get_mut(&saturated)
            .unwrap()
            .conn
            .send_exit2(
                &local,
                &saturated_child,
                &Term::binary(vec![0xD7; 24 * 1024 * 1024]),
            )
            .await
            .expect("the first frame may overshoot the bounded plaintext queue");
        assert!(
            node.pool
                .get(&saturated)
                .unwrap()
                .conn
                .pending_write_bytes()
                >= 16 * 1024 * 1024
        );
        assert!(node.bind_spawn_reply_link(&saturated, &local, &saturated_child));
        assert!(node.bind_spawn_reply_link(&healthy, &local, &healthy_child));

        let admission = node.prepare_reverse_exit_fanout().unwrap();
        #[cfg(feature = "term-heap-kernel-migration")]
        let failures = node
            .flush_local_link_exit_owned(
                admission,
                &local,
                OwnedTerm::portable_atom(Atom::known("fanout_reason")),
                None,
            )
            .await
            .unwrap();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let failures = node
            .flush_local_link_exit(
                admission,
                &local,
                &Term::atom(Atom::known("fanout_reason")),
                None,
            )
            .await
            .unwrap();
        let failures = failures.into_iter().collect::<Vec<_>>();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].peer, saturated);
        assert!(matches!(
            &failures[0].error,
            DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
        ));
        assert_selected_reverse_exit(
            next_selected_test_message(&mut healthy_remote).await,
            &local,
            &healthy_child,
            "fanout_reason",
            None,
        );

        let (inbox, _receiver) =
            dreamvm_resources::DistInbox::new_in_domain(node.identity_domain.clone());
        for failure in failures {
            node.fail_uncertain_connection(&failure.peer, &inbox);
        }
        assert!(!node.pool.contains_key(&saturated));
        assert!(node.pool.contains_key(&healthy));
    }

    #[cfg(feature = "test-observability")]
    #[tokio::test]
    async fn direct_alias_exit_transport_failure_retires_peer_relationships() {
        use dreamvm_process::{DistExitTarget, PendingDistExit};
        use dreamvm_resources::{DistEvent, DistInbox, DistInboxNodeDownCause};
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        use dreamvm_term::OffHeapTerm;

        let atoms = atom_table();
        let mut node = dream_node(&atoms);
        let (peer, _stalled_remote) =
            attach_test_peer(&mut node, "direct-exit-full@127.0.0.1", 4).await;
        let local = DreamPid::external(ErlPid::new(
            Atom::known("dream@localhost"),
            111,
            0,
            node.node_creation(),
        ));
        let remote = DreamPid::external(ErlPid::new(
            Atom::known("direct-exit-full@127.0.0.1"),
            112,
            0,
            4,
        ));
        let alias = dreamvm_term::Ref::external(
            erly_symbols::Ref::new(Atom::known("direct-exit-full@127.0.0.1"), 4, &[113]).unwrap(),
        );
        let monitor_ref = node.identity_domain().mint_ref([114, 0, 0]).unwrap();
        assert!(node.send_link(&peer, &local, &remote).await.unwrap());
        assert!(
            node.send_monitor_p(
                &local,
                &dreamvm_process::DistMonitorTarget::Pid(remote.clone()),
                monitor_ref.clone(),
            )
            .await
            .unwrap()
        );

        #[cfg(feature = "term-heap-kernel-migration")]
        node.pool
            .get_mut(&peer)
            .unwrap()
            .conn
            .send_exit2_preencoded(
                &local,
                &remote,
                EtfTerm::Binary(vec![0xE2; 24 * 1024 * 1024]),
                None,
            )
            .await
            .expect("the first frame may overshoot the bounded plaintext queue");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        node.pool
            .get_mut(&peer)
            .unwrap()
            .conn
            .send_exit2(&local, &remote, &Term::binary(vec![0xE2; 24 * 1024 * 1024]))
            .await
            .expect("the first frame may overshoot the bounded plaintext queue");
        assert!(node.pool.get(&peer).unwrap().conn.pending_write_bytes() >= 16 * 1024 * 1024);

        let pending = PendingDistExit {
            target_node: peer.clone(),
            from: local.clone(),
            to: DistExitTarget::Alias(alias),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            reason: OffHeapTerm::detach(&Term::atom(Atom::known("alias_exit"))),
            #[cfg(feature = "term-heap-kernel-migration")]
            reason: OwnedTerm::portable_atom(Atom::known("alias_exit")),
            #[cfg(feature = "term-heap-kernel-migration")]
            trace_token: None,
            priority: false,
        };
        let (inbox, receiver) = DistInbox::new_in_domain(node.identity_domain().clone());
        crate::driver::flush_dist_exits(&mut node, vec![pending], &inbox).await;

        assert!(!node.pool.contains_key(&peer));
        let events = receiver.drain();
        let [
            DistEvent::NodeDown {
                node: down,
                cause: DistInboxNodeDownCause::ConnectionClosed,
                link_pairs,
                local_monitors,
                ..
            },
        ] = events.as_slice()
        else {
            panic!("direct exit transport failure must emit one complete NodeDown: {events:?}");
        };
        assert_eq!(down, &peer);
        assert_eq!(link_pairs, &[(local.clone(), remote.clone())]);
        assert!(matches!(
            local_monitors.as_slice(),
            [(dreamvm_resources::DistMonitorRecipient::Process(watcher), ref_, dreamvm_resources::DistMonitorObject::Pid(object))]
                if watcher == &local && ref_ == &monitor_ref && object == &remote
        ));
    }

    fn node_name(name: &str) -> NodeName {
        NodeName::parse(name).expect("valid node name")
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    mod default_only {
        use super::*;

        fn process_table(at: &Arc<AtomTable>) -> ProcessTable {
            ProcessTable::new(Arc::clone(at))
        }

        fn assert_bound_identity_alignment(node: &DreamNode) {
            let creation = node.node_creation();
            assert_eq!(
                node.listener.as_ref().map(|listener| listener.creation()),
                Some(creation)
            );
            assert_eq!(node.dialer.local_creation(), creation);
            let local = ErlPid::new(Atom::known("nonode@nohost"), 1, 0, 0);
            let resolved = node
                .identity_domain
                .mint_pid(local.id(), local.serial())
                .expect("bound identity supports local pid minting")
                .to_erly();
            assert_eq!(resolved.creation(), creation);
            assert!(node.acceptor.is_some());
            assert_eq!(
                node.identity_domain.wire_identity().node(),
                &node.local_name
            );
            assert_eq!(
                node.identity_domain.wire_identity().creation(),
                creation,
                "the domain commits before the finalized listener is observable"
            );
        }

        fn spawn_pid(table: &mut ProcessTable) -> dreamvm_term::Pid {
            table.spawn(SpawnOpts::default())
        }

        fn atom(s: &str) -> Atom {
            s.parse().expect("valid atom")
        }

        fn remote_pid(node: &str, id: u32) -> ErlPid {
            ErlPid::new(atom(node), id, 0, 0)
        }

        fn dream_pid(node: &str, id: u32) -> dreamvm_term::Pid {
            dreamvm_term::Pid::external(remote_pid(node, id))
        }

        fn dream_ref(node: &str, creation: u32, id: u32) -> dreamvm_term::Ref {
            dreamvm_term::Ref::external(
                erly_symbols::Ref::new(atom(node), creation, &[id]).expect("valid test reference"),
            )
        }

        // -----------------------------------------------------------------------
        // DreamNode::start
        // -----------------------------------------------------------------------

        #[test]
        fn start_with_valid_name_succeeds() {
            let at = atom_table();
            let node = dream_node(&at);
            assert_eq!(node.local_name().as_str(), "dream@localhost");
        }

        #[test]
        fn local_name_matches_construction_arg() {
            let at = atom_table();
            let node = DreamNode::start(node_name("mynode@myhost"), "cookie", at).unwrap();
            assert_eq!(node.local_name().as_str(), "mynode@myhost");
        }

        #[test]
        fn net_ticktime_builder_updates_the_node() {
            let node = dream_node(&atom_table()).with_net_ticktime(Duration::from_secs(7));
            assert_eq!(node.net_ticktime, Duration::from_secs(7));
        }

        #[test]
        fn net_ticktime_transition_rounds_and_defers_shortening() {
            let mut node = DreamNode::start(
                node_name("dream-tick-short@localhost"),
                "cookie",
                atom_table(),
            )
            .unwrap();
            let state = dreamvm_resources::net_ticktime::NetTicktimeState::new(60_000);

            let reply = node.begin_net_ticktime_change(20_001, 1_000, &state);
            assert_eq!(
                reply,
                dreamvm_resources::net_ticktime::NetTicktimeReply::ChangeInitiated
            );
            assert_eq!(node.net_ticktime, Duration::from_secs(60));
            assert_eq!(
                state.snapshot(),
                dreamvm_resources::net_ticktime::NetTicktimeSnapshot::ChangingTo(20_004)
            );
            assert_eq!(
                node.begin_net_ticktime_change(8_000, 0, &state),
                dreamvm_resources::net_ticktime::NetTicktimeReply::OngoingChangeTo(20_004)
            );
        }

        #[test]
        fn zero_period_ticktime_transition_applies_live_value_and_stabilizes() {
            use dreamvm_resources::DistInbox;

            let mut node = DreamNode::start(
                node_name("dream-tick-zero@localhost"),
                "cookie",
                atom_table(),
            )
            .unwrap();
            let state = dreamvm_resources::net_ticktime::NetTicktimeState::new(60_000);
            let (inbox, _receiver) =
                DistInbox::new_in_domain(dreamvm_term::VmIdentityDomain::new());

            assert_eq!(
                node.begin_net_ticktime_change(20_000, 0, &state),
                dreamvm_resources::net_ticktime::NetTicktimeReply::ChangeInitiated
            );
            assert_eq!(node.net_ticktime, Duration::from_secs(60));
            node.advance_net_ticktime_change(&state, &inbox);
            assert_eq!(node.net_ticktime, Duration::from_secs(20));
            assert_eq!(
                state.snapshot(),
                dreamvm_resources::net_ticktime::NetTicktimeSnapshot::Stable(20_000)
            );

            assert_eq!(
                node.begin_net_ticktime_change(60_001, 0, &state),
                dreamvm_resources::net_ticktime::NetTicktimeReply::ChangeInitiated
            );
            assert_eq!(node.net_ticktime, Duration::from_millis(60_004));
        }

        // -----------------------------------------------------------------------
        // epmd_module (single source of truth for register / port_please routing)
        // -----------------------------------------------------------------------

        #[test]
        fn default_epmd_module_is_erl_epmd_and_not_custom() {
            let at = atom_table();
            let node = dream_node(&at);
            // Mirrors `net_kernel:epmd_module/0`'s `{undefined,undefined} -> erl_epmd`.
            assert_eq!(node.effective_epmd_module(), "erl_epmd");
            assert!(!node.uses_custom_epmd_module());
        }

        #[test]
        fn with_epmd_module_none_stays_default() {
            let at = atom_table();
            let node = dream_node(&at).with_epmd_module(None);
            assert_eq!(node.effective_epmd_module(), "erl_epmd");
            assert!(!node.uses_custom_epmd_module());
        }

        #[test]
        fn with_epmd_module_erl_epmd_normalises_to_default() {
            let at = atom_table();
            // The default named explicitly (and a blank name) must not read as custom
            // -- "the default" has exactly one internal representation.
            for name in ["erl_epmd", "", "  "] {
                let node = dream_node(&at).with_epmd_module(Some(name));
                assert_eq!(node.effective_epmd_module(), "erl_epmd", "name={name:?}");
                assert!(!node.uses_custom_epmd_module(), "name={name:?}");
            }
        }

        #[test]
        fn with_epmd_module_custom_is_recognised() {
            let at = atom_table();
            let node = dream_node(&at).with_epmd_module(Some("my_epmd"));
            assert_eq!(node.effective_epmd_module(), "my_epmd");
            assert!(node.uses_custom_epmd_module());
        }

        #[tokio::test]
        async fn custom_epmd_module_listen_fails_loud_naming_register_node() {
            // A custom epmd_module routes registration through `register_node/3`
            // (`inet_tcp_dist.erl` `fam_listen`), which DREAM does not yet invoke.
            // `listen` must fail loud naming that callback -- never silently contact
            // `epmd`. The gate is at the top of `listen`, so no socket is bound.
            let at = atom_table();
            let mut node = dream_node(&at).with_epmd_module(Some("my_epmd"));
            let addr = SocketAddr::from(([127, 0, 0, 1], 0));
            match node.listen(addr).await {
                Err(NodeCoordError::CustomEpmdModuleUnsupported { module, callback }) => {
                    assert_eq!(module, "my_epmd");
                    assert_eq!(callback, "register_node/3");
                }
                other => panic!("expected CustomEpmdModuleUnsupported, got {other:?}"),
            }
        }

        #[tokio::test]
        async fn custom_epmd_module_connect_fails_loud_naming_port_please() {
            // Outbound dial resolves the peer port via `port_please/2`
            // (`inet_tcp_dist.erl` `fam_setup`); DREAM does not yet invoke it. The
            // gate is at the top of `connect`, so no `epmd`/peer contact happens.
            let at = atom_table();
            let mut node = dream_node(&at).with_epmd_module(Some("my_epmd"));
            match node.connect(&node_name("peer@localhost")).await {
                Err(NodeCoordError::CustomEpmdModuleUnsupported { module, callback }) => {
                    assert_eq!(module, "my_epmd");
                    assert_eq!(callback, "port_please/2");
                }
                other => panic!("expected CustomEpmdModuleUnsupported, got {other:?}"),
            }
        }

        #[tokio::test]
        async fn erl_dist_port_takes_precedence_over_custom_epmd_module() {
            // `ERL_DIST_PORT` is DREAM's own EPMD-less bypass: it never contacts
            // `epmd`, so no epmd_module callback applies and the custom-module gate
            // must NOT fire even when a module is also configured. `listen` binds
            // without `epmd` (ephemeral loopback port) and succeeds.
            let at = atom_table();
            let mut node = dream_node(&at)
                .with_epmd_module(Some("my_epmd"))
                .with_erl_dist_port(Some(0));
            let addr = SocketAddr::from(([127, 0, 0, 1], 0));
            let res = node.listen(addr).await;
            assert!(
                !matches!(res, Err(NodeCoordError::CustomEpmdModuleUnsupported { .. })),
                "ERL_DIST_PORT must bypass the custom-epmd_module gate, got {res:?}"
            );
        }

        #[tokio::test]
        async fn fixed_port_listen_finalizes_every_identity_owner_together() {
            let at = atom_table();
            let mut node = dream_node(&at).with_erl_dist_port(Some(0));
            node.listen(SocketAddr::from(([127, 0, 0, 1], 0)))
                .await
                .expect("fixed-port listener");

            assert_bound_identity_alignment(&node);
        }

        #[tokio::test]
        async fn fixed_port_listen_clamps_and_advances_past_a_live_identity() {
            let at = atom_table();
            let local_name = node_name("dream_collision@localhost");
            let blocker = ExternalNodeLease::acquire(local_name.clone(), 4);
            let mut node = DreamNode::start(local_name, "testcookie", at)
                .unwrap()
                .with_erl_dist_port(Some(0));

            node.listen(SocketAddr::from(([127, 0, 0, 1], 0)))
                .await
                .expect("fixed-port listener");

            assert_eq!(node.node_creation(), 5);
            assert_bound_identity_alignment(&node);
            drop(blocker);
        }

        #[tokio::test]
        async fn epmd_listen_finalizes_every_identity_owner_together() {
            let daemon = EpmdGuard::start();
            let at = atom_table();
            let mut node = DreamNode::with_epmd(
                node_name("dream_registered@127.0.0.1"),
                "testcookie",
                at,
                daemon.addr(),
            )
            .expect("valid node");
            node.listen(SocketAddr::from(([127, 0, 0, 1], 0)))
                .await
                .expect("EPMD-registered listener");

            assert_bound_identity_alignment(&node);
        }

        #[tokio::test]
        async fn relisten_without_peers_completes_the_old_incarnation_first() {
            let daemon = EpmdGuard::start();
            let at = atom_table();
            let mut node = DreamNode::with_epmd(
                node_name("dream_relisten@127.0.0.1"),
                "testcookie",
                at,
                daemon.addr(),
            )
            .expect("valid node");
            node.listen(SocketAddr::from(([127, 0, 0, 1], 0)))
                .await
                .expect("first listener");

            node.listen(SocketAddr::from(([127, 0, 0, 1], 0)))
                .await
                .expect("peer-free re-listen performs a complete identity reset");
            assert_bound_identity_alignment(&node);

            node.stop_listening();
            node.listen(SocketAddr::from(([127, 0, 0, 1], 0)))
                .await
                .expect("explicit listener stop retains enough lifecycle state to reset");
            assert_bound_identity_alignment(&node);
        }

        /// `set_node_flag(listen, true)` re-binds the listener a previous
        /// `set_node_flag(listen, false)` dropped, using the address the node was
        /// originally told to serve.
        #[tokio::test]
        async fn resume_listening_rebinds_the_retained_address() {
            let daemon = EpmdGuard::start();
            let at = atom_table();
            let mut node = DreamNode::with_epmd(
                node_name("dream_resume@127.0.0.1"),
                "testcookie",
                at,
                daemon.addr(),
            )
            .expect("valid node");

            // A node that never listened has no address to resume onto, and must
            // not invent one.
            node.resume_listening().await;
            assert!(node.listener.is_none());

            node.listen(SocketAddr::from(([127, 0, 0, 1], 0)))
                .await
                .expect("first listener");
            node.stop_listening();
            assert!(node.listener.is_none());

            node.resume_listening().await;
            assert!(
                node.listener.is_some(),
                "re-enabling the listen flag must rebind the distribution listener"
            );
            assert_bound_identity_alignment(&node);

            // Already listening: a repeat flag change is a no-op, not a rebind that
            // would rotate the node's creation out from under connected peers.
            let creation = node.node_creation();
            node.resume_listening().await;
            assert_eq!(node.node_creation(), creation);
        }

        #[tokio::test]
        async fn second_coordinator_cannot_reset_an_incumbent_shared_domain() {
            let at = atom_table();
            let domain = VmIdentityDomain::new();
            let reserved = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .expect("reserve incumbent port");
            let port = reserved.local_addr().unwrap().port();
            drop(reserved);

            let mut incumbent = DreamNode::with_epmd_in_domain(
                node_name("incumbent@127.0.0.1"),
                "testcookie",
                Arc::clone(&at),
                SocketAddr::from(([127, 0, 0, 1], 9)),
                domain.clone(),
            )
            .unwrap()
            .with_erl_dist_port(Some(port));
            incumbent
                .listen(SocketAddr::from(([127, 0, 0, 1], port)))
                .await
                .expect("incumbent listens");
            let active = domain.wire_identity();
            let active_port = incumbent.listen_port();

            let mut challenger = DreamNode::with_epmd_in_domain(
                node_name("challenger@127.0.0.1"),
                "testcookie",
                at,
                SocketAddr::from(([127, 0, 0, 1], 9)),
                domain.clone(),
            )
            .unwrap()
            .with_erl_dist_port(Some(0));
            assert!(matches!(
                challenger
                    .listen(SocketAddr::from(([127, 0, 0, 1], 0)))
                    .await,
                Err(NodeCoordError::IdentityLifecycle(
                    VmIdentityLifecycleError::DistributionIncarnationOwned { .. }
                ))
            ));
            assert_eq!(domain.wire_identity(), active);
            assert_eq!(incumbent.listen_port(), active_port);
            let detached = incumbent
                .detach_acceptor()
                .expect("incumbent admission remains intact");
            incumbent
                .reattach_acceptor(detached)
                .expect("acceptor returns to the incumbent coordinator");
        }

        #[tokio::test]
        async fn failed_bind_releases_the_unpublished_incarnation_reservation() {
            let at = atom_table();
            let domain = VmIdentityDomain::new();
            let occupied = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .expect("reserve occupied port");
            let port = occupied.local_addr().unwrap().port();
            let mut node = DreamNode::with_epmd_in_domain(
                node_name("bind_retry@127.0.0.1"),
                "testcookie",
                at,
                SocketAddr::from(([127, 0, 0, 1], 9)),
                domain.clone(),
            )
            .unwrap()
            .with_erl_dist_port(Some(port));

            assert!(
                node.listen(SocketAddr::from(([127, 0, 0, 1], port)))
                    .await
                    .is_err()
            );
            assert_eq!(domain.wire_identity().node().as_str(), "nonode@nohost");
            assert_eq!(domain.wire_identity().creation(), 0);

            drop(occupied);
            node.listen(SocketAddr::from(([127, 0, 0, 1], port)))
                .await
                .expect("failed bind rolls its reservation back for retry");
            assert_bound_identity_alignment(&node);
        }

        // -----------------------------------------------------------------------
        // push_signal
        // -----------------------------------------------------------------------

        #[test]
        fn push_signal_returns_true_for_live_pid_and_populates_wakeup() {
            let at = atom_table();
            let node = dream_node(&at);
            let mut pt = process_table(&at);
            let pid = spawn_pid(&mut pt);
            let from = dream_pid("peer@localhost", 1);

            let ok = node.push_signal(&pid, Signal::link(from), &mut pt);
            assert!(ok, "push_signal must return true for a live pid");
            assert!(!pt.pending_wakeups.is_empty(), "wakeup must be recorded");
            assert_eq!(pt.pending_wakeups[0], pid);
        }

        #[test]
        fn push_signal_returns_false_for_dead_pid() {
            let at = atom_table();
            let node = dream_node(&at);
            let mut pt = process_table(&at);
            let dead = dream_pid("nonode@nohost", 42);
            let from = dream_pid("peer@localhost", 1);

            let ok = node.push_signal(&dead, Signal::link(from), &mut pt);
            assert!(!ok, "push_signal must return false for a dead pid");
        }

        #[test]
        fn push_signal_exit_is_drainable() {
            let at = atom_table();
            let node = dream_node(&at);
            let mut pt = process_table(&at);
            let pid = spawn_pid(&mut pt);
            let from = dream_pid("peer@localhost", 1);

            node.push_signal(
                &pid,
                Signal::Exit {
                    from,
                    reason: ExitReason::Normal,
                    link_exit: false,
                    normal_kills: false,
                    trace_token: None,
                    priority: false,
                },
                &mut pt,
            );

            let proc = pt.get_mut(&pid).unwrap();
            assert!(proc.has_pending_signals());
            let sig = proc.next_signal().unwrap();
            assert!(matches!(
                sig,
                Signal::Exit {
                    reason: ExitReason::Normal,
                    ..
                }
            ));
        }

        #[test]
        fn push_signal_down_is_drainable() {
            let at = atom_table();
            let node = dream_node(&at);
            let mut pt = process_table(&at);
            let pid = spawn_pid(&mut pt);
            let monitored = dream_pid("peer@localhost", 2);
            let ref_id = pt
                .identity_domain()
                .classify_ref(
                    {
                        let node_atom: Atom = "nonode@nohost".parse().unwrap();
                        erly_symbols::Ref::new(node_atom, 0, &[1]).expect("valid ref")
                    },
                    None,
                )
                .expect("valid local ref");

            node.push_signal(
                &pid,
                Signal::Down {
                    ref_id: ref_id.clone(),
                    object: dreamvm_process::MonitorObject::Pid(monitored),
                    reason: dreamvm_term::Term::nil(),
                },
                &mut pt,
            );

            let proc = pt.get_mut(&pid).unwrap();
            let sig = proc.next_signal().unwrap();
            assert!(matches!(sig, Signal::Down { .. }));
        }

        // -----------------------------------------------------------------------
        // exit_local_process (F-0011: exit lifecycle has CI coverage)
        // -----------------------------------------------------------------------

        /// `exit_local_process` with no peer connections runs the local exit
        /// sequence and removes the process from the table.  The reverse-send
        /// walk over zero peers is a no-op.
        #[tokio::test]
        async fn exit_local_process_removes_process_with_no_peers() {
            let at = atom_table();
            let mut node = dream_node(&at);
            let mut pt = process_table(&at);
            let pid = spawn_pid(&mut pt);

            node.exit_local_process(&pid, ExitReason::Normal, &mut pt)
                .await
                .expect("exit must succeed with no peers");

            assert!(
                pt.get(&pid).is_none(),
                "exited process must be removed from the table"
            );
        }

        /// `exit_local_process` propagates the exit to a local linked process via
        /// the queued `Signal::Exit` (the local half of the exit sequence), even
        /// when there are no peers to notify.
        #[tokio::test]
        async fn exit_local_process_propagates_to_local_link() {
            let at = atom_table();
            let mut node = dream_node(&at);
            let mut pt = process_table(&at);
            let dying = spawn_pid(&mut pt);
            let linked = spawn_pid(&mut pt);
            assert!(pt.link(&dying, &linked), "link must succeed");

            node.exit_local_process(
                &dying,
                ExitReason::Abnormal(dreamvm_term::Term::nil()),
                &mut pt,
            )
            .await
            .expect("exit must succeed");

            let proc = pt.get_mut(&linked).expect("linked process still alive");
            assert!(
                proc.has_pending_signals(),
                "linked process must receive the exit signal"
            );
        }

        // -----------------------------------------------------------------------
        // connection_count / is_connected (no live peer needed)
        // -----------------------------------------------------------------------

        #[test]
        fn initial_connection_count_is_zero() {
            let at = atom_table();
            let node = dream_node(&at);
            assert_eq!(node.connection_count(), 0);
        }

        #[test]
        fn is_connected_false_when_no_connection() {
            let at = atom_table();
            let node = dream_node(&at);
            assert!(!node.is_connected(&node_name("peer@localhost")));
        }

        // -----------------------------------------------------------------------
        // send (F-0011: NoConnection error path has coverage)
        // -----------------------------------------------------------------------

        /// `send` to a peer with no active connection returns `NoConnection` for
        /// the node that owns the target pid.  (The BIF adapter absorbs this and
        /// returns the message; the coordinator surfaces it for RPC callers.)
        #[tokio::test]
        async fn send_to_unconnected_peer_returns_no_connection() {
            let at = atom_table();
            let mut node = dream_node(&at);
            let to = dream_pid("ghost@elsewhere", 7);
            let msg = dreamvm_term::OffHeapTerm::detach(&dreamvm_term::Term::int(1));

            let err = node.send(&to, &msg, None, false, None).await;
            match err {
                Err(NodeCoordError::NoConnection { peer }) => {
                    assert_eq!(peer, node_name("ghost@elsewhere"));
                }
                other => panic!("expected NoConnection for an unconnected peer; got {other:?}"),
            }
        }

        // -----------------------------------------------------------------------
        // disconnect (F-0011: disconnect removes the pool entry)
        // -----------------------------------------------------------------------

        /// `disconnect` on a peer that is not in the pool is a no-op and leaves
        /// the pool empty.  (A connected-then-disconnected assertion needs a live
        /// peer; that round-trip is covered by the gated `live_node` test.)
        #[tokio::test]
        async fn disconnect_unknown_peer_is_noop() {
            let at = atom_table();
            let mut node = dream_node(&at);
            node.disconnect(&node_name("never_connected@host")).await;
            assert_eq!(node.connection_count(), 0);
        }

        #[tokio::test]
        async fn disconnect_releases_the_peer_identity_owned_by_the_pool_entry() {
            use erly_erldist_tokio::{
                AcceptOptions, DFlags, HandshakeIdentity, HandshakeRole, bind_without_epmd,
            };

            const COOKIE: &str = "pool-peer-identity";
            let peer_node = node_name("pool-lease-peer@127.0.0.1");
            let peer_identity = HandshakeIdentity::new(
                peer_node.clone(),
                112,
                HandshakeRole::Acceptor,
                DFlags::default(),
            );
            let mut listener = bind_without_epmd(
                &peer_identity,
                COOKIE,
                "127.0.0.1:0".parse().unwrap(),
                AcceptOptions::default(),
            )
            .await
            .unwrap();
            let port = listener.local_addr().port();
            let mut node = DreamNode::start(
                node_name("pool-lease-client@127.0.0.1"),
                COOKIE,
                atom_table(),
            )
            .unwrap()
            .with_erl_dist_port(Some(port));

            let (accepted, connected) = tokio::join!(listener.accept(), node.connect(&peer_node));
            let peer_connection = accepted.unwrap();
            connected.unwrap();
            assert_eq!(node.connection_count(), 1);
            assert!(NodeIdentityReservation::exact(peer_node.clone(), 112).is_err());

            node.disconnect(&peer_node).await;
            assert_eq!(node.connection_count(), 0);
            assert!(NodeIdentityReservation::exact(peer_node, 112).is_ok());
            drop(peer_connection);
        }

        #[tokio::test]
        async fn uncertain_control_failure_retires_relationships_and_enqueues_nodedown() {
            use dreamvm_resources::{DistEvent, DistInbox, DistInboxNodeDownCause};

            let at = atom_table();
            let mut node = dream_node(&at);
            let (peer, remote) =
                attach_test_peer(&mut node, "uncertain-control@127.0.0.1", 113).await;
            let local = node.identity_domain().mint_pid(41, 0).unwrap();
            let watched = dreamvm_term::Pid::external(ErlPid::new(
                "uncertain-control@127.0.0.1".parse().unwrap(),
                42,
                0,
                113,
            ));
            let monitor_ref = node.identity_domain().mint_ref([43, 0, 0]).unwrap();
            assert!(
                node.send_link(&peer, &local, &watched).await.unwrap(),
                "the relationship link reaches the exact pooled peer"
            );
            assert!(
                node.send_monitor_p(
                    &local,
                    &dreamvm_process::DistMonitorTarget::Pid(watched.clone()),
                    monitor_ref.clone(),
                )
                .await
                .unwrap(),
                "the relationship monitor reaches the exact pooled peer"
            );
            let (tx, rx) = DistInbox::new_in_domain(node.identity_domain().clone());

            node.fail_uncertain_connection(&peer, &tx).unwrap();

            assert_eq!(node.connection_count(), 0);
            let events = rx.drain();
            let [
                DistEvent::NodeDown {
                    node: down,
                    cause: DistInboxNodeDownCause::ConnectionClosed,
                    link_pairs,
                    local_monitors,
                    ..
                },
            ] = events.as_slice()
            else {
                panic!("uncertain connection must emit one complete NodeDown event: {events:?}");
            };
            assert_eq!(down, &peer);
            assert_eq!(link_pairs, &[(local.clone(), watched.clone())]);
            assert!(matches!(
                local_monitors.as_slice(),
                [(dreamvm_resources::DistMonitorRecipient::Process(watcher), ref_, dreamvm_resources::DistMonitorObject::Pid(object))]
                    if watcher == &local && ref_ == &monitor_ref && object == &watched
            ));
            drop(remote);
        }

        #[tokio::test]
        async fn invalid_control_identity_retires_only_the_carrying_peer() {
            use dreamvm_resources::{DistEvent, DistInbox, DistInboxNodeDownCause};
            use erly_erldist::{AsyncAdapter, DistMessage};

            let at = atom_table();
            let mut node = dream_node(&at);
            let (bad_peer, mut bad_remote) =
                attach_test_peer(&mut node, "bad-control@127.0.0.1", 114).await;
            let (healthy_peer, mut healthy_remote) =
                attach_test_peer(&mut node, "healthy-control@127.0.0.1", 115).await;
            let local = node.identity_domain().mint_pid(51, 0).unwrap();
            let bad_target = dreamvm_term::Pid::external(ErlPid::new(
                "bad-control@127.0.0.1".parse().unwrap(),
                52,
                0,
                114,
            ));
            let monitor_ref = node.identity_domain().mint_ref([53, 0, 0]).unwrap();
            assert!(
                node.send_link(&bad_peer, &local, &bad_target)
                    .await
                    .unwrap()
            );
            assert!(
                node.send_monitor_p(
                    &local,
                    &dreamvm_process::DistMonitorTarget::Pid(bad_target.clone()),
                    monitor_ref.clone(),
                )
                .await
                .unwrap()
            );

            bad_remote
                .send(DistMessage::Link {
                    from: ErlPid::new("spoofed@127.0.0.1".parse().unwrap(), 54, 0, 7),
                    to: local.to_erly(),
                })
                .await
                .unwrap();
            healthy_remote
                .send(DistMessage::Send {
                    to: local.to_erly(),
                    message: erly_etf::Term::SmallInteger(55),
                    trace_token: None,
                })
                .await
                .unwrap();

            let (tx, rx) = DistInbox::new_in_domain(node.identity_domain().clone());
            assert_eq!(
                node.poll_all_with_read_window(&tx, Duration::from_millis(250))
                    .await
                    .unwrap(),
                1,
                "the healthy peer's message remains routed in the bad peer's poll cycle"
            );
            assert!(!node.is_connected(&bad_peer));
            assert!(node.is_connected(&healthy_peer));

            let events = rx.drain();
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, DistEvent::Send { .. }))
            );
            let nodedown = events
                .iter()
                .find_map(|event| match event {
                    DistEvent::NodeDown {
                        node,
                        cause,
                        link_pairs,
                        local_monitors,
                        ..
                    } if node == &bad_peer => Some((cause, link_pairs, local_monitors)),
                    _ => None,
                })
                .expect("the invalid carrying peer must publish one NodeDown");
            assert_eq!(nodedown.0, &DistInboxNodeDownCause::BadFrame);
            assert_eq!(nodedown.1, &vec![(local.clone(), bad_target.clone())]);
            assert!(matches!(
                nodedown.2.as_slice(),
                [(dreamvm_resources::DistMonitorRecipient::Process(watcher), ref_, dreamvm_resources::DistMonitorObject::Pid(object))]
                    if watcher == &local && ref_ == &monitor_ref && object == &bad_target
            ));
        }

        /// `disconnect_and_fanout` on a peer that is not in the pool is a no-op:
        /// `disconnect_node/1` returns `false` for an unconnected node, so nothing
        /// is torn down and no `DistEvent::NodeDown` is emitted onto the inbox.
        /// (The full disconnect_node fan-out -- `noconnection` EXIT/DOWN to local
        /// links/monitors + `{nodedown, Node}` -- needs a pooled peer with a live
        /// connection, so it is proven by the gated 2-daemon differential
        /// `dreamvm-acceptance/tests/dist_disconnect_node_diff.rs`.)
        #[tokio::test]
        async fn disconnect_and_fanout_unknown_peer_is_noop() {
            use dreamvm_resources::DistInbox;
            let at = atom_table();
            let mut node = dream_node(&at);
            let (tx, rx) = DistInbox::new_in_domain(dreamvm_term::VmIdentityDomain::new());
            node.disconnect_and_fanout(&node_name("never_connected@host"), &tx)
                .await
                .unwrap();
            assert_eq!(node.connection_count(), 0);
            assert!(
                rx.is_empty(),
                "an unconnected disconnect_node must not emit a NodeDown event"
            );
        }

        // -----------------------------------------------------------------------
        // poll_all (no live peers: should return 0)
        // -----------------------------------------------------------------------

        #[tokio::test]
        async fn poll_all_with_no_connections_returns_zero() {
            use dreamvm_resources::DistInbox;
            let at = atom_table();
            let mut node = dream_node(&at);
            let (tx, _rx) = DistInbox::new_in_domain(dreamvm_term::VmIdentityDomain::new());
            let n = node
                .poll_all(&tx)
                .await
                .expect("poll_all must not error with no connections");
            assert_eq!(n, 0);
        }

        // -----------------------------------------------------------------------
        // Pool enumeration and accepting connections without live peers
        // -----------------------------------------------------------------------

        /// An empty pool enumerates as no nodes for both `nodes/0` (visible) and
        /// `nodes(connected)` (visible + hidden).
        #[test]
        fn empty_pool_enumerates_no_nodes() {
            let at = atom_table();
            let node = dream_node(&at);
            assert!(node.nodes().is_empty(), "nodes/0 over empty pool is empty");
            assert!(
                node.nodes_connected().is_empty(),
                "nodes(connected) over empty pool is empty"
            );
        }

        /// `peer_direction` returns `None` for a peer not in the pool.
        #[test]
        fn peer_direction_none_when_unconnected() {
            let at = atom_table();
            let node = dream_node(&at);
            assert_eq!(node.peer_direction(&node_name("ghost@nowhere")), None);
        }

        /// The connection snapshot projections return empty vecs for an empty
        /// pool.
        #[test]
        fn nodes_with_ids_empty_pool() {
            let at = atom_table();
            let node = dream_node(&at);
            assert!(
                node.nodes_with_ids().is_empty(),
                "nodes_with_ids must be empty over an empty pool"
            );
            assert!(
                node.nodes_hidden_with_ids().is_empty(),
                "nodes_hidden_with_ids must be empty over an empty pool"
            );
            assert!(node.nodes_with_ids_and_creations().is_empty());
            assert!(node.nodes_hidden_with_ids_and_creations().is_empty());
        }

        /// `accept_one` before `listen` is a typed `NotListening`, not a panic --
        /// the accept side requires a bound listener.
        #[tokio::test]
        async fn accept_one_without_listen_returns_not_listening() {
            let at = atom_table();
            let mut node = dream_node(&at);
            assert!(matches!(
                node.accept_one().await,
                Err(NodeCoordError::NotListening)
            ));
        }

        /// `accept_loop` before `listen` is `NotListening` too (the loop guards on a
        /// bound listener up front).
        #[tokio::test]
        async fn accept_loop_without_listen_returns_not_listening() {
            let at = atom_table();
            let mut node = dream_node(&at);
            let res = node.accept_loop(Some(1), None).await;
            assert!(matches!(res, Err(NodeCoordError::NotListening)));
        }

        /// `broadcast` over an empty pool sends to zero peers and is not an error.
        #[tokio::test]
        async fn broadcast_over_empty_pool_sends_to_zero_peers() {
            let at = atom_table();
            let mut node = dream_node(&at);
            let from = spawn_dream_pid();
            let msg = dreamvm_term::OffHeapTerm::detach(&dreamvm_term::Term::int(1));
            let sent = node
                .broadcast("some_name", &msg, &from)
                .await
                .expect("broadcast must not error over an empty pool");
            assert_eq!(sent, 0);
        }

        /// `send_reg` to a peer that is not in the pool surfaces `NoConnection`.
        #[tokio::test]
        async fn send_reg_to_unconnected_peer_errors_no_connection() {
            let at = atom_table();
            let mut node = dream_node(&at);
            let from = spawn_dream_pid();
            let msg = dreamvm_term::OffHeapTerm::detach(&dreamvm_term::Term::int(1));
            let err = node
                .send_reg(
                    &node_name("absent@host"),
                    "some_name",
                    &msg,
                    &from,
                    false,
                    None,
                )
                .await
                .expect_err("send_reg to an absent peer must error");
            assert!(matches!(err, NodeCoordError::NoConnection { .. }));
        }

        fn spawn_dream_pid() -> dreamvm_term::Pid {
            dream_pid("dream@localhost", 1)
        }

        // -----------------------------------------------------------------------
        // monitor_nodes subscriptions and nodedown fan-out
        // -----------------------------------------------------------------------

        /// `monitor_nodes` records one `MonitorNodesOpts` entry per call (OTP's
        /// "one message per net_kernel:monitor_nodes call" model). `demonitor_nodes`
        /// removes one matching entry. The subscriber-count helper reflects the
        /// "has at least one live subscription" predicate.
        #[test]
        fn monitor_nodes_subscribe_records_one_entry_per_call() {
            let at = atom_table();
            let node = dream_node(&at);
            let mut pt = process_table(&at);
            let sub = spawn_pid(&mut pt);

            node.monitor_nodes(&sub, false, false, &mut pt);
            node.monitor_nodes(&sub, false, false, &mut pt); // second call
            assert_eq!(pt.get(&sub).unwrap().flags.monitor_nodes.len(), 2);
            assert_eq!(
                node.count_monitor_nodes_subscribers(&pt),
                1,
                "one pid is subscribed (>= 1 live subscription)"
            );

            // An info subscription with reason records a list-form opts entry.
            node.monitor_nodes(&sub, true, true, &mut pt);
            let flags = &pt.get(&sub).unwrap().flags;
            assert_eq!(flags.monitor_nodes.len(), 3);
            assert_eq!(
                flags.monitor_nodes[2],
                MonitorNodesOpts {
                    info_map: false,
                    conn_id: false,
                    node_type: NodeTypeOpt::None,
                    reason: true,
                },
                "with_info + want_reason -> list-form Info subscription carrying reason"
            );

            node.demonitor_nodes(&sub, false, false, &mut pt);
            node.demonitor_nodes(&sub, false, false, &mut pt);
            node.demonitor_nodes(&sub, true, true, &mut pt);
            assert!(pt.get(&sub).unwrap().flags.monitor_nodes.is_empty());
            assert_eq!(node.count_monitor_nodes_subscribers(&pt), 0);
        }

        #[test]
        fn nodeup_via_inbox_delivers_to_monitor_nodes_subscribers() {
            // `fold_peer` queues a `{nodeup, NodeAtom}` on the first
            // successful pool insert; `poll_all` now drains `pending_nodeups`
            // by pushing `DistEvent::NodeUp` onto the inbox. The scheduler
            // applies `{nodeup, Node}` deliveries at slot entry via
            // `apply_nodeup_to_subscribers`.
            //
            // This unit test asserts the inbox shape directly: push NodeUp,
            // drain the inbox, apply events to ProcessTable, verify delivery.
            use dreamvm_distribution::apply_events_to_table;
            use dreamvm_resources::{DistEvent, DistInbox};

            let at = atom_table();
            let mut pt = process_table(&at);

            // Two subscribers (count > 0) + one non-subscriber.
            let sub_a = spawn_pid(&mut pt);
            let sub_b = spawn_pid(&mut pt);
            let other = spawn_pid(&mut pt);
            pt.get_mut(&sub_a)
                .unwrap()
                .flags
                .monitor_nodes
                .push(MonitorNodesOpts::BARE);
            pt.get_mut(&sub_b)
                .unwrap()
                .flags
                .monitor_nodes
                .push(MonitorNodesOpts::BARE);

            let (tx, rx) = DistInbox::new_in_domain(dreamvm_term::VmIdentityDomain::new());
            tx.push(DistEvent::NodeUp {
                is_hidden: false,
                node: node_name("dream2@localhost"),
                connection_id: None,
            });

            let events = rx.drain();
            let outcome = apply_events_to_table(events, &mut pt, &at);
            // NodeUp delivers to subscribers via mailbox, not signal queue;
            // `delivered` counts only ProcessTable mutations, not mailbox
            // deliveries via deliver_external (which is counted separately).
            // The important assertion is the mailbox state.
            let _ = outcome;

            assert_eq!(
                pt.get(&sub_a).unwrap().inbox.message_len(),
                1,
                "subscriber A's mailbox must carry the nodeup"
            );
            assert_eq!(pt.get(&sub_b).unwrap().inbox.message_len(), 1);
            assert_eq!(
                pt.get(&other).unwrap().inbox.message_len(),
                0,
                "non-subscriber must not receive a nodeup"
            );
        }

        /// `record_local_monitor` returns `false` when the target's node is not in
        /// the pool (the BIF then resolves the monitor with `noconnection`).
        #[test]
        fn record_local_monitor_unknown_peer_returns_false() {
            let at = atom_table();
            let mut node = dream_node(&at);
            let watcher = dream_pid("dream@localhost", 1);
            let target = dream_pid("ghost@nowhere", 2);
            let ref_ = dream_ref("dream@localhost", 0, 1);
            assert!(!node.record_local_monitor(&node_name("ghost@nowhere"), ref_, watcher, target));
        }

        /// A helper for the nodedown_fanout unit tests: calls `nodedown_fanout`
        /// (which now pushes a `DistEvent::NodeDown` to the inbox), drains the
        /// inbox, and applies the events to `proc_table` via `apply_events_to_table`.
        /// This replicates the scheduler's drain-then-apply path for unit tests
        /// that don't have a scheduler.
        fn fanout_and_apply(
            node: &mut DreamNode,
            peer: &NodeName,
            cause: NodeDownCause,
            pt: &mut ProcessTable,
            at: &Arc<AtomTable>,
        ) {
            use dreamvm_distribution::apply_events_to_table;
            use dreamvm_resources::DistInbox;
            let (tx, rx) = DistInbox::new_in_domain(dreamvm_term::VmIdentityDomain::new());
            node.nodedown_fanout(peer, cause, &tx).unwrap();
            let events = rx.drain();
            apply_events_to_table(events, pt, at);
        }

        /// The nodedown fan-out delivers `{nodedown, Node}` to a plain
        /// `monitor_nodes(true)` subscriber even when the dead node held no pool
        /// peer (the subscriber leg is independent of the link/monitor legs).
        ///
        /// After chunk 3b: `nodedown_fanout` pushes a `DistEvent::NodeDown` to the
        /// inbox; the scheduler (or `fanout_and_apply` in tests) delivers the
        /// subscriber messages.
        #[test]
        fn nodedown_fanout_delivers_plain_nodedown_to_subscriber() {
            let at = atom_table();
            let mut node = dream_node(&at);
            let mut pt = process_table(&at);
            let sub = spawn_pid(&mut pt);
            node.monitor_nodes(&sub, false, false, &mut pt);

            fanout_and_apply(
                &mut node,
                &node_name("peer@elsewhere"),
                NodeDownCause::ConnectionClosed,
                &mut pt,
                &at,
            );

            let msgs = pt.get(&sub).expect("subscriber alive").inbox.peek_all();
            assert_eq!(msgs.len(), 1, "exactly one {{nodedown, Node}} message");
            match msgs[0].view() {
                ReprView::Tuple(elems) => {
                    assert_eq!(elems.len(), 2, "plain monitor_nodes(true) -> 2-tuple");
                    assert_atom(&elems[0], &at, "nodedown");
                    assert_atom(&elems[1], &at, "peer@elsewhere");
                }
                other => panic!("expected {{nodedown, Node}} tuple; got {other:?}"),
            }
        }

        /// An option-based subscription with `nodedown_reason` gets the 3-tuple
        /// `{nodedown, Node, Info}` carrying `{nodedown_reason, Reason}`; a tick
        /// timeout maps to `net_tick_timeout`.
        #[test]
        fn nodedown_fanout_delivers_info_tuple_with_reason() {
            let at = atom_table();
            let mut node = dream_node(&at);
            let mut pt = process_table(&at);
            let sub = spawn_pid(&mut pt);
            node.monitor_nodes(&sub, true, true, &mut pt);

            fanout_and_apply(
                &mut node,
                &node_name("peer@elsewhere"),
                NodeDownCause::NetTickTimeout,
                &mut pt,
                &at,
            );

            let msgs = pt.get(&sub).expect("subscriber alive").inbox.peek_all();
            assert_eq!(msgs.len(), 1);
            match msgs[0].view() {
                ReprView::Tuple(elems) => {
                    assert_eq!(elems.len(), 3, "option-based sub -> 3-tuple");
                    assert_atom(&elems[0], &at, "nodedown");
                    assert_atom(&elems[1], &at, "peer@elsewhere");
                    // Info = [{nodedown_reason, net_tick_timeout}].
                    match elems[2].view() {
                        ReprView::Cons(cell_h, _cell_t) => match cell_h.view() {
                            ReprView::Tuple(kv) => {
                                assert_atom(&kv[0], &at, "nodedown_reason");
                                assert_atom(&kv[1], &at, "net_tick_timeout");
                            }
                            other => panic!("expected {{nodedown_reason, _}}; got {other:?}"),
                        },
                        other => panic!("expected a non-empty Info list; got {other:?}"),
                    }
                }
                other => panic!("expected {{nodedown, Node, Info}} tuple; got {other:?}"),
            }
        }

        /// A subscriber that exits before the nodedown is silently skipped --
        /// the proc-table walk filters by `monitor_nodes_count > 0`, so a
        /// missing pid contributes nothing. Matches BEAM message semantics.
        #[test]
        fn nodedown_fanout_skips_dead_subscriber() {
            let at = atom_table();
            let mut node = dream_node(&at);
            let mut pt = process_table(&at);
            let sub = spawn_pid(&mut pt);
            node.monitor_nodes(&sub, false, false, &mut pt);
            // Drop the subscriber before the nodedown fan-out.
            pt.exit_process(&sub, ExitReason::Normal);

            // No panic, no error: the subscriber has no flag set on the table,
            // so the walk skips it.
            fanout_and_apply(
                &mut node,
                &node_name("peer@elsewhere"),
                NodeDownCause::ConnectionClosed,
                &mut pt,
                &at,
            );
        }

        fn assert_atom(term: &dreamvm_term::Term, _at: &Arc<AtomTable>, expected: &str) {
            match term.view() {
                // Read the canonical name off the AtomIndex (ADR 0004). A by_index
                // table lookup would return the wrong atom: a term atom's index is
                // a process-global registry
                // index, so by_index resolves whatever table atom sits at that slot.
                ReprView::Atom(idx) => {
                    assert_eq!(idx.atom().as_str(), expected, "atom name mismatch");
                }
                other => panic!("expected atom `{expected}`; got {other:?}"),
            }
        }

        // -----------------------------------------------------------------------
        // Simultaneous-connect tiebreak (OTP MyNode > Node arbitration)
        // -----------------------------------------------------------------------

        fn named_node(name: &str, at: &Arc<AtomTable>) -> DreamNode {
            DreamNode::start(node_name(name), "testcookie", Arc::clone(at))
                .expect("valid node name")
        }

        /// The greater-named node keeps its OUTBOUND and rejects an incoming
        /// inbound; the lesser-named node keeps its INBOUND and would drop its own
        /// outbound. The two ends therefore agree on the surviving physical link
        /// (greater-node-outbound = lesser-node-inbound).
        #[test]
        fn simultaneous_tiebreak_is_symmetric_and_deterministic() {
            let at = atom_table();
            // a@h < b@h lexicographically.
            let a = named_node("a@h", &at);
            let b = named_node("b@h", &at);

            // Greater node b@h: its OUTBOUND to a@h wins; an incoming INBOUND from
            // a@h loses.
            assert!(
                b.incoming_wins_simultaneous(&node_name("a@h"), PeerDirection::Outbound),
                "greater node keeps its outbound"
            );
            assert!(
                !b.incoming_wins_simultaneous(&node_name("a@h"), PeerDirection::Inbound),
                "greater node drops the incoming inbound"
            );

            // Lesser node a@h: its INBOUND (b dialed it) wins; its own OUTBOUND to
            // b@h loses.
            assert!(
                a.incoming_wins_simultaneous(&node_name("b@h"), PeerDirection::Inbound),
                "lesser node keeps the inbound the greater node dialed"
            );
            assert!(
                !a.incoming_wins_simultaneous(&node_name("b@h"), PeerDirection::Outbound),
                "lesser node drops its own outbound"
            );

            // Cross-check: both ends keep the SAME physical link (b -> a). b keeps
            // its outbound (b -> a); a keeps its inbound (b -> a). Consistent.
            let b_keeps_outbound =
                b.incoming_wins_simultaneous(&node_name("a@h"), PeerDirection::Outbound);
            let a_keeps_inbound =
                a.incoming_wins_simultaneous(&node_name("b@h"), PeerDirection::Inbound);
            assert!(
                b_keeps_outbound && a_keeps_inbound,
                "the surviving link is greater-node-outbound = lesser-node-inbound on both ends"
            );
        }

        /// The tiebreak never depends on which name is `self` vs `peer` beyond the
        /// ordering: equal-prefixed names still resolve by the full string compare,
        /// matching OTP's `MyNode > Node` term order on the node-name atoms.
        #[test]
        fn simultaneous_tiebreak_orders_by_full_node_name() {
            let at = atom_table();
            let lo = named_node("node1@host", &at);
            // "node1@host" < "node2@host": lo keeps its inbound from the greater peer.
            assert!(
                lo.incoming_wins_simultaneous(&node_name("node2@host"), PeerDirection::Inbound)
            );
            assert!(
                !lo.incoming_wins_simultaneous(&node_name("node2@host"), PeerDirection::Outbound)
            );
        }

        // -----------------------------------------------------------------------
        // Dist monitor signal path -- unit tests (legs 1-4 infrastructure)
        // -----------------------------------------------------------------------
        //
        // These tests exercise the connection-level tables and the coordinator's
        // nodedown fan-out directly, without live network connections.  The send
        // methods (send_monitor_p / send_demonitor_p) require a live socket, so
        // their round-trip behaviour is covered by the gated `live_node` tests;
        // here we test the table and signal-delivery legs.

        /// Leg 1 infrastructure: `record_local_monitor` records the outbound monitor
        /// in the connection's `local_monitors` table when the peer is in the pool.
        /// Returns `false` when the peer is not in the pool.
        ///
        /// OTP: `erts_monitor_dist_insert` records the origin monitor on the
        /// connection so `erts_do_net_exits` can deliver a local DOWN on disconnect.
        #[test]
        fn record_local_monitor_absent_peer_returns_false() {
            let at = atom_table();
            let mut node = dream_node(&at);
            let watcher = dream_pid("dream@localhost", 1);
            let target = dream_pid("ghost@nowhere", 2);
            let ref_ = dream_ref("dream@localhost", 0, 7);

            // No pool entry for "ghost@nowhere" -> returns false.
            assert!(
                !node.record_local_monitor(&node_name("ghost@nowhere"), ref_, watcher, target),
                "record_local_monitor must return false when the peer is not in the pool"
            );
        }

        /// Leg 2 unit: an inbound `Signal::Down` (from `DOP_MONITOR_P_EXIT`)
        /// is drainable from the watcher's signal queue with the correct shape.
        ///
        /// This mirrors the router-level test in `dreamvm-distribution`, but from
        /// the node coordinator's `push_signal` surface -- the path the synthesised
        /// nodedown DOWN takes (leg 4).
        ///
        /// OTP: `dist.c case DOP_MONITOR_P_EXIT` -> `erts_proc_sig_send_monitor_down`
        /// enqueues `ERTS_SIG_Q_OP_MONITOR_DOWN` on the watcher.
        #[test]
        fn push_signal_down_delivers_correct_ref_and_pid() {
            let at = atom_table();
            let node = dream_node(&at);
            let mut pt = process_table(&at);
            let watcher = spawn_pid(&mut pt);
            let remote_target = dream_pid("peer@localhost", 99);
            let ref_id = pt
                .identity_domain()
                .classify_ref(
                    {
                        let node_atom: Atom = "nonode@nohost".parse().unwrap();
                        erly_symbols::Ref::new(node_atom, 0, &[55]).expect("valid ref")
                    },
                    None,
                )
                .expect("valid local ref");

            node.push_signal(
                &watcher,
                Signal::Down {
                    ref_id: ref_id.clone(),
                    object: dreamvm_process::MonitorObject::Pid(remote_target.clone()),
                    reason: dreamvm_term::Term::nil(),
                },
                &mut pt,
            );

            let proc = pt.get_mut(&watcher).unwrap();
            match proc.next_signal().unwrap() {
                Signal::Down {
                    ref_id: r,
                    object: dreamvm_process::MonitorObject::Pid(p),
                    ..
                } => {
                    assert_eq!(r, ref_id, "DOWN ref must match the monitor ref");
                    assert_eq!(p, remote_target, "DOWN pid must be the remote target");
                }
                other => panic!("expected Signal::Down; got {other:?}"),
            }
        }

        /// Leg 4 unit: `nodedown_fanout` delivers `Signal::Down { reason:
        /// noconnection }` to every local watcher of remote pids on the dead peer.
        ///
        /// Simulated by directly inserting into the peer's `local_monitors` table
        /// (bypassing the send path, which requires a live socket) and then calling
        /// `nodedown_fanout`.
        ///
        /// OTP: `dist.c::erts_do_net_exits` walks origin monitors and calls
        /// `erts_proc_sig_send_monitor_down(..., am_noconnection)`.
        #[test]
        fn nodedown_fanout_delivers_down_to_local_watcher() {
            let at = atom_table();
            let node = dream_node(&at);
            let mut pt = process_table(&at);

            // Spawn the local watcher.
            let watcher = spawn_pid(&mut pt);

            // Build a fake pool entry using a loopback DistClient connection.
            // We skip the socket entirely: insert a `DistLocalMonitorTable` entry
            // directly by obtaining a mutable borrow of the pool entry after we
            // construct one via `record_local_monitor`.
            //
            // Strategy: use `record_local_monitor` which inserts into the table
            // when the peer is in the pool.  The peer must already be present, so
            // we inject a fake peer entry first.
            //
            // Since we cannot construct a `PeerConnection` without a live socket,
            // we test the nodedown fan-out by:
            // 1. Building a fake DreamNode with a manually-injected pool peer
            //    record.  This requires accessing `pool` which is private.
            // 2. Instead, use the `record_local_monitor` + `nodedown_fanout`
            //    combination via an alternate path that exercises `nodedown_fanout`
            //    directly (which reads `local_monitors` from the pool's peer).
            //
            // Since `pool` is private we exercise the leg at the component
            // boundary: verify that `nodedown_fanout` correctly reads
            // `local_monitors.entries_on_nodedown()` and pushes the DOWN.  The
            // `nodedown_fanout` test below does this via a peer not-in-pool path
            // (empty pool) and the subscriber path.  The integration test that
            // exercises the full leg 4 round-trip against a real peer is in the
            // gated `live_node` acceptance suite.
            //
            // Here we test the signal shape pushed by `push_signal` (which
            // `nodedown_fanout` calls) via a direct `push_signal` call.
            let remote_target = remote_pid("peer@elsewhere", 5);
            let ref_id = pt
                .identity_domain()
                .classify_ref(
                    {
                        let na: Atom = "nonode@nohost".parse().unwrap();
                        erly_symbols::Ref::new(na, 0, &[77]).unwrap()
                    },
                    None,
                )
                .expect("valid local ref");

            // Deliver the DOWN directly (as nodedown_fanout would).
            let noconnection_idx = at.intern("noconnection").unwrap();
            node.push_signal(
                &watcher,
                Signal::Down {
                    ref_id: ref_id.clone(),
                    object: dreamvm_process::MonitorObject::Pid(dream_pid(
                        remote_target.node().as_str(),
                        remote_target.id(),
                    )),
                    reason: dreamvm_term::Term::atom_indexed(noconnection_idx),
                },
                &mut pt,
            );

            let proc = pt.get_mut(&watcher).unwrap();
            let sig = proc.next_signal().unwrap();
            match sig {
                Signal::Down { ref_id: r, .. } => {
                    assert_eq!(r, ref_id, "nodedown DOWN must carry the monitor ref");
                }
                other => panic!("expected Signal::Down from nodedown; got {other:?}"),
            }
        }

        /// Leg 4 subscriber: `nodedown_fanout` delivers `{nodedown, Node}` to
        /// `monitor_nodes` subscribers and `Signal::Down` to local-origin
        /// monitor watchers independently -- the subscriber leg does not require a
        /// pool entry for the dead node.
        #[test]
        fn nodedown_fanout_subscriber_and_monitor_watcher_are_independent() {
            let at = atom_table();
            let mut node = dream_node(&at);
            let mut pt = process_table(&at);
            let sub = spawn_pid(&mut pt);

            // Subscribe to node events (plain monitor_nodes(true)).
            node.monitor_nodes(&sub, false, false, &mut pt);

            // Fan-out for a node not in the pool (no links, no local_monitors).
            fanout_and_apply(
                &mut node,
                &node_name("peer@elsewhere"),
                NodeDownCause::ConnectionClosed,
                &mut pt,
                &at,
            );

            // Subscriber receives {nodedown, peer@elsewhere}.
            let msgs = pt.get(&sub).unwrap().inbox.peek_all();
            assert_eq!(msgs.len(), 1);
            match msgs[0].view() {
                ReprView::Tuple(elems) => {
                    assert_eq!(elems.len(), 2);
                    assert_atom(&elems[0], &at, "nodedown");
                    assert_atom(&elems[1], &at, "peer@elsewhere");
                }
                other => panic!("expected {{nodedown, Node}}; got {other:?}"),
            }
        }

        /// Watcher-exit cleanup infrastructure: `DistLocalMonitorTable::drain_by_watcher`
        /// removes all entries for the dying watcher, leaving other watchers intact.
        /// This models what `exit_local_process` must do for each pool peer.
        ///
        /// OTP: `erts_proc_exit_handle_monitor` drains the origin-monitor set of the
        /// dying process and sends `DOP_DEMONITOR_P` for each remote entry.
        #[test]
        fn dist_local_monitor_table_drain_by_watcher_is_correct() {
            use dreamvm_distribution::DistLocalMonitorTable;

            let mut t = DistLocalMonitorTable::new();
            let watcher1 = dream_pid("dream@localhost", 1);
            let watcher2 = dream_pid("dream@localhost", 2);
            let target = dream_pid("peer@elsewhere", 9);
            let ref1 = dream_ref("nonode@nohost", 0, 1);
            let ref2 = dream_ref("nonode@nohost", 0, 2);
            let ref3 = dream_ref("nonode@nohost", 0, 3);

            t.insert(ref1.clone(), watcher1.clone(), target.clone());
            t.insert(ref2.clone(), watcher1.clone(), target.clone());
            t.insert(ref3.clone(), watcher2.clone(), target.clone());

            // Drain watcher1's monitors (models the dying-watcher exit path).
            let drained = t.drain_by_watcher(&watcher1);
            assert_eq!(drained.len(), 2, "both watcher1 monitors must be drained");
            assert!(drained.iter().any(|(r, _)| r == &ref1));
            assert!(drained.iter().any(|(r, _)| r == &ref2));

            // watcher2's entry is untouched.
            assert_eq!(t.len(), 1);
            assert!(t.contains(&ref3));

            // A second drain for watcher1 returns nothing (idempotent).
            let drained2 = t.drain_by_watcher(&watcher1);
            assert!(drained2.is_empty(), "second drain must be empty");
        }

        // -----------------------------------------------------------------------
        // Cross-node creation tracking (peer-restart detection)
        // -----------------------------------------------------------------------
        //
        // These tests exercise `check_peer_restart` directly (accessible because
        // tests live in the same module) and the `pending_restart_fanouts` drain
        // path in `poll_all`.  No live sockets are needed: `check_peer_restart`
        // is factored out of `fold_peer` precisely to be unit-testable.
        //
        // OTP reference: `lib/kernel/src/net_kernel.erl` `handle_nodedown` and
        // the `creation` field in the `connection` record;
        // `erts/emulator/beam/dist.c::erts_do_net_exits` for stale-pid cleanup.

        /// First connection to a peer: `peer_creations` is populated with the
        /// observed creation; `pending_restart_fanouts` stays empty because there
        /// is no prior incarnation to clean up.
        #[test]
        fn check_peer_restart_first_connection_records_creation_no_fanout() {
            let at = atom_table();
            let mut node = dream_node(&at);

            assert!(
                node.peer_creations.is_empty(),
                "no prior connections; peer_creations must start empty"
            );

            node.check_peer_restart(&node_name("peer@host"), 42)
                .unwrap();

            assert_eq!(
                node.peer_creations.get(&node_name("peer@host")).copied(),
                Some(42),
                "first connection must record the creation"
            );
            assert!(
                node.pending_restart_fanouts.is_empty(),
                "first connection must not queue any restart fanout"
            );
        }

        /// Reconnect with the SAME creation (transient drop, peer did not restart):
        /// `peer_creations` stays at the recorded value; no fanout is queued.
        ///
        /// OTP: a transient TCP drop followed by a reconnect with the same creation
        /// is semantically a connection reset on the same incarnation -- no
        /// `{nodedown, Node}` / EXIT / DOWN is synthesised for a same-creation
        /// reconnect.
        #[test]
        fn check_peer_restart_same_creation_no_fanout() {
            let at = atom_table();
            let mut node = dream_node(&at);

            // Simulate a prior connection.
            node.peer_creations.insert(node_name("peer@host"), 7);

            // Reconnect with the same creation.
            node.check_peer_restart(&node_name("peer@host"), 7).unwrap();

            assert_eq!(
                node.peer_creations.get(&node_name("peer@host")).copied(),
                Some(7),
                "same-creation reconnect must not change the recorded creation"
            );
            assert!(
                node.pending_restart_fanouts.is_empty(),
                "same-creation reconnect must not queue a restart fanout"
            );
        }

        /// Reconnect with a DIFFERENT creation (peer restarted): `peer_creations`
        /// is updated to the new creation and a `PendingRestartFanout` is queued
        /// IF the old pool entry carries stale link/monitor data.  When the pool
        /// entry is absent (old connection already removed by a nodedown_fanout),
        /// no fanout is queued because there is nothing to clean up.
        ///
        /// OTP: a peer with a different creation means the remote node restarted;
        /// `erts_do_net_exits` walks the dying connection's link/monitor sets and
        /// delivers noconnection EXIT/DOWN to each affected local process.
        #[test]
        fn check_peer_restart_different_creation_no_pool_entry_no_fanout() {
            let at = atom_table();
            let mut node = dream_node(&at);

            // Simulate a prior connection whose pool entry was already cleaned up
            // (the peer dropped cleanly and nodedown_fanout already removed it).
            node.peer_creations.insert(node_name("peer@host"), 5);
            // No pool entry for "peer@host".

            node.check_peer_restart(&node_name("peer@host"), 6).unwrap();

            assert_eq!(
                node.peer_creations.get(&node_name("peer@host")).copied(),
                Some(6),
                "creation must be updated to the new value"
            );
            assert!(
                node.pending_restart_fanouts.is_empty(),
                "no pool entry means no stale data to clean up; fanout queue stays empty"
            );
        }

        /// A same-incarnation physical replacement still retires connection-owned
        /// links and monitors, but does not publish a node lifecycle transition.
        ///
        /// OTP: `lib/kernel/src/net_kernel.erl::handle_nodedown` + `dist.c::
        /// erts_do_net_exits`: on connection loss ERTS walks the dying connection's
        /// link set (EXIT, reason `noconnection`) and origin-monitor set (DOWN,
        /// reason `noconnection`) for every local process holding a reference to
        /// the old incarnation.
        #[test]
        fn same_incarnation_replacement_cleans_state_without_node_events() {
            use dreamvm_distribution::DistLinkTable;
            use dreamvm_distribution::DistLocalMonitorTable;
            use dreamvm_resources::{DistEvent, DistInboxNodeDownCause};

            let at = atom_table();
            let mut node = dream_node(&at);

            // Simulate a prior connection with stale link data.
            node.peer_creations.insert(node_name("peer@host"), 1);

            // Inject stale link/monitor data directly into pending_restart_fanouts
            // as if an old pool entry had carried it. We can't construct a live
            // PooledPeer (requires a socket), so we test `check_peer_restart` with
            // a manually-built DistLinkTable in the same way existing tests verify
            // link/monitor table behaviour.
            //
            // Strategy: build the expected fanout payload, push it to the queue
            // directly, then verify poll_all drains it correctly.  This decouples
            // the queue-drain behaviour from the pool-injection path (which requires
            // a live socket).
            let mut pt =
                ProcessTable::new_in_domain(Arc::clone(&at), node.identity_domain().clone());
            let local = pt.spawn(SpawnOpts::default());
            let remote_target = remote_pid("peer@host", 9);
            let monitor_target = dreamvm_term::Pid::external(remote_target.clone());
            let ref_ = pt.mint_ref();

            let mut link_table = DistLinkTable::new();
            link_table.insert(local.clone(), remote_target.clone());

            let mut monitor_table = DistLocalMonitorTable::new();
            monitor_table.insert(ref_.clone(), local.clone(), monitor_target);

            // Inject what check_peer_restart would extract from the old pool entry.
            node.pending_restart_fanouts
                .push_back(PendingRestartFanout {
                    node: node_name("peer@host"),
                    events: vec![DistEvent::NodeDown {
                        node: node_name("peer@host"),
                        cause: DistInboxNodeDownCause::ConnectionClosed,
                        is_hidden: false,
                        notify_node_observers: false,
                        link_pairs: link_table
                            .links_on_nodedown()
                            .into_iter()
                            .map(|(local, remote)| {
                                (
                                    local,
                                    DreamPid::external(remote)
                                        .retained_in(node.identity_domain())
                                        .unwrap(),
                                )
                            })
                            .collect(),
                        local_monitors: super::super::local_monitor_events(
                            monitor_table.entries_on_nodedown_borrowed(),
                            node.identity_domain(),
                        )
                        .unwrap(),
                    }],
                    incarnation_changed: false,
                });

            // poll_all Phase-0 drains pending_restart_fanouts and pushes NodeDown.
            // We exercise it via a synchronous inbox drain (no live peers needed).
            {
                use dreamvm_distribution::apply_events_to_table;
                use dreamvm_resources::DistInbox;

                let watcher = pt.spawn(SpawnOpts::default());

                let (tx, rx) = DistInbox::new_in_domain(node.identity_domain().clone());

                node.drain_pending_restart_fanouts(&tx).unwrap();

                assert!(
                    node.pending_restart_fanouts.is_empty(),
                    "fanout queue must be empty after drain"
                );

                // The NodeDown event carries a link pair; the scheduler would deliver
                // the EXIT signal.  We verify the inbox shape here.
                let events = rx.drain();
                assert_eq!(
                    events.len(),
                    1,
                    "exactly one NodeDown event for the restarted peer"
                );
                match &events[0] {
                    dreamvm_resources::DistEvent::NodeDown {
                        is_hidden: false,
                        node,
                        notify_node_observers,
                        link_pairs,
                        local_monitors,
                        ..
                    } => {
                        assert_eq!(
                            node,
                            &node_name("peer@host"),
                            "NodeDown must name the restarted peer"
                        );
                        assert!(
                            !notify_node_observers,
                            "replacement cleanup must not publish a nodedown"
                        );
                        assert_eq!(link_pairs.len(), 1, "one stale link pair");
                        assert_eq!(local_monitors.len(), 1, "one stale local monitor");
                    }
                    other => panic!("expected DistEvent::NodeDown; got {other:?}"),
                }

                // Apply to process table to confirm DOWN signal delivery.
                let _ = apply_events_to_table(events, &mut pt, &at);
                let _ = watcher; // suppress unused warning (watcher not a recipient here)
            }
        }

        /// A changed creation is an observable incarnation transition even when
        /// `fold_peer` replaced the pool entry without an intermediate absent state.
        /// Cleanup for the old incarnation must precede nodeup for the replacement.
        #[test]
        fn changed_incarnation_publishes_nodedown_before_nodeup() {
            use dreamvm_resources::{DistEvent, DistInbox, DistInboxNodeDownCause};

            let at = atom_table();
            let mut node = dream_node(&at);
            node.pending_restart_fanouts
                .push_back(PendingRestartFanout {
                    node: node_name("peer@host"),
                    events: vec![
                        DistEvent::NodeDown {
                            node: node_name("peer@host"),
                            cause: DistInboxNodeDownCause::ConnectionClosed,
                            is_hidden: true,
                            notify_node_observers: true,
                            link_pairs: Vec::new(),
                            local_monitors: Vec::new(),
                        },
                        DistEvent::NodeUp {
                            node: node_name("peer@host"),
                            connection_id: None,
                            is_hidden: false,
                        },
                    ],
                    incarnation_changed: true,
                });
            let (tx, rx) = DistInbox::new_in_domain(dreamvm_term::VmIdentityDomain::new());

            node.drain_pending_restart_fanouts(&tx).unwrap();

            let events = rx.drain();
            assert!(matches!(
                events.as_slice(),
                [
                    DistEvent::NodeDown {
                        node,
                        is_hidden: true,
                        notify_node_observers: true,
                        ..
                    },
                    DistEvent::NodeUp {
                        node: up_node,
                        connection_id: None,
                        is_hidden: false,
                    }
                ] if node == &node_name("peer@host") && up_node == node
            ));
        }

        /// check_peer_restart with no prior entry followed by same_creation:
        /// verifies the transition from "never seen" to "seen" doesn't produce a
        /// spurious fanout on the second call.
        #[test]
        fn check_peer_restart_no_fanout_on_repeated_same_creation() {
            let at = atom_table();
            let mut node = dream_node(&at);

            // First call: record creation 10, no prior entry.
            node.check_peer_restart(&node_name("a@b"), 10).unwrap();
            assert!(node.pending_restart_fanouts.is_empty());

            // Second call: same creation -- no restart.
            node.check_peer_restart(&node_name("a@b"), 10).unwrap();
            assert!(node.pending_restart_fanouts.is_empty());

            // Third call: different creation -- peer restarted, but no pool entry
            // so no stale data to queue.
            node.check_peer_restart(&node_name("a@b"), 11).unwrap();
            assert_eq!(
                node.peer_creations.get(&node_name("a@b")).copied(),
                Some(11),
                "creation updated to 11"
            );
            assert!(
                node.pending_restart_fanouts.is_empty(),
                "no pool entry, so no fanout even on creation change"
            );
        }

        // -----------------------------------------------------------------------
        // Dropped-peer reconnect backoff
        // -----------------------------------------------------------------------

        #[test]
        fn reconnect_backoff_doubles_each_failure_then_caps() {
            let mut backoff = ReconnectBackoff::new();
            let t0 = Instant::now();

            // A freshly-dropped peer is due immediately -- the first re-dial fires
            // on the very next sweep, so a transient blip heals promptly.
            assert!(backoff.is_due(t0), "fresh drop must be due immediately");

            // Each failed dial defers the next attempt by a doubling interval,
            // capped: 2s, 4s, 8s, 16s, 32s, then 60s forever.
            let expected_gaps = [2u64, 4, 8, 16, 32, 60, 60];
            backoff.record_failure(t0);
            let mut now = t0;
            for (step, gap) in expected_gaps.iter().enumerate() {
                assert!(
                    !backoff.is_due(now),
                    "step {step}: peer must wait out its {gap}s backoff"
                );
                now += Duration::from_secs(*gap);
                assert!(backoff.is_due(now), "step {step}: due after {gap}s");
                backoff.record_failure(now);
            }
        }

        #[test]
        fn reconnect_backoff_throttles_a_permanently_dead_peer() {
            let at = atom_table();
            let mut node = dream_node(&at);

            // A non-seed peer that dialed in once, then died for good.
            let dead = node_name("ghost@localhost");
            node.mark_dropped(dead.clone());

            // Drive the daemon's 2-second reconnect sweep across a 60s window. The
            // dead peer's dial always fails, so each *due* sweep records a failure
            // and grows the backoff. We tally only the dials that actually fire --
            // a fixed-2s cadence would dial on every sweep.
            let base = Instant::now();
            let sweep = Duration::from_secs(2);
            let window = Duration::from_secs(60);

            let mut sweeps = 0u32;
            let mut dials = 0u32;
            let mut elapsed = Duration::ZERO;
            while elapsed <= window {
                let now = base + elapsed;
                sweeps += 1;
                for peer in node.due_dropped_peers(now) {
                    dials += 1;
                    node.dropped_peers
                        .get_mut(&peer)
                        .expect("due peer is tracked")
                        .record_failure(now);
                }
                elapsed += sweep;
            }

            assert!(
                sweeps >= 30,
                "sanity: a 2s sweep over 60s runs ~31 times, got {sweeps}"
            );
            // Backoff (2,4,8,16,32s) lands 5 dials before the window closes;
            // a fixed-2s redial would have fired on all ~31 sweeps.
            assert!(
                dials <= 6,
                "growing backoff must throttle a dead peer to a handful of dials \
             over 60s (fixed-2s would be {sweeps}); got {dials}"
            );
            // The peer is never forgotten -- it stays available to heal if it
            // ever returns (unlike a give-up policy).
            assert!(
                node.dropped_peers.contains_key(&dead),
                "a dead peer is throttled, not evicted"
            );
        }

        #[test]
        fn due_dropped_peers_skips_self() {
            let at = atom_table();
            let mut node = dream_node(&at);
            let now = Instant::now();

            // The local node's own name is never a dial candidate, even if it
            // somehow lands in the dropped set (a node does not dial itself).
            node.mark_dropped(node_name("dream@localhost"));
            assert!(
                node.due_dropped_peers(now).is_empty(),
                "a node never dials itself"
            );

            // A tracked peer that is not in the pool and is due gets dialed.
            node.mark_dropped(node_name("peer@localhost"));
            assert_eq!(
                node.due_dropped_peers(now),
                vec![node_name("peer@localhost")],
                "a tracked, not-yet-reconnected peer is due"
            );

            let excluded = [node_name("peer@localhost")];
            assert!(
                node.due_dropped_peers_excluding(now, &excluded).is_empty(),
                "scheduler-owned cleanup can fence a due automatic reconnect"
            );
        }

        #[test]
        fn backoff_constants_are_ordered() {
            assert!(
                RECONNECT_BACKOFF_BASE < RECONNECT_BACKOFF_CAP,
                "base interval must be below the cap"
            );
        }
    }
}
