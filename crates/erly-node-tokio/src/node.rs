//! The tokio async BEAM distribution node (`Node`).
//!
//! The node can run initiator-only (Mode A), accept inbound connections
//! without EPMD (Mode B), or register with EPMD and accept inbound peers
//! (Mode C). It drives every peer in a dedicated tokio task and exposes async
//! mailboxes per local pid.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::Notify;

use erly_anchor_tokio::AsyncAnchorClient;
use erly_app_runtime_tokio::AppRuntimeClient;
use erly_cluster_tokio::ClusterTokioClient;
use erly_code_tokio::CodeTokioClient;
use erly_cover_tokio::CoverTokioClient;
use erly_cprof_tokio::CprofTokioClient;
use erly_eprof_tokio::EprofTokioClient;
use erly_erldist::{DFlag, DFlags, HandshakeIdentity, HandshakeRole, MonitorTarget, PeerInfo};
use erly_erldist_tokio::{
    AcceptDecision, AcceptOptions, ConnectOptions, DistConnection, DistListener,
    DistListenerNoEpmd, bind, bind_without_epmd, connect, connect_at,
};
use erly_etf::Term;
use erly_file_tokio::FileTokioClient;
use erly_fprof_tokio::FprofTokioClient;
use erly_global_tokio::GlobalClient;
use erly_instrument_tokio::InstrumentTokioClient;
use erly_msacc_tokio::MsaccTokioClient;
use erly_net_kernel_tokio::NetKernelClient;
use erly_persistent_term_tokio::PersistentTermTokioClient;
use erly_pg_tokio::PgClient;
use erly_port_info_tokio::PortInfoTokioClient;
use erly_process_info_tokio::ProcessInfoTokioClient;
use erly_rpc::{LocalCaller, Rpc};
use erly_supervisor_tokio::SupervisorClient;
use erly_symbols::{Atom, NodeName, Pid, Ref};
use erly_sys_tokio::SysTokioClient;
use erly_system_info_tokio::SystemInfoTokioClient;
use erly_trace_tokio::TraceTokioClient;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time;

use crate::client_host::NodeClientAdapter;
use crate::config::{NodeConfig, NodeMode};
use crate::conn::{PeerConnError, run_peer_task};
use crate::core::{ClientRegistration, NodeCore, PeerSender, RegisterPeer, next_peer_token};
use crate::error::NodeError;
use crate::events::{NodeEvent, PeerDirection};
use crate::gen_call::GenCallEnvelope;
use crate::mailbox::{AsyncMailbox, MailboxEvent, MailboxOptions};
use erly_node_substrate::{LinkTarget, SendTarget};

// ---------------------------------------------------------------------------
// Node
// ---------------------------------------------------------------------------

/// A tokio async Rust-side BEAM distribution node.
///
/// `Node` is `Clone`: each clone refers to the same shared `NodeCore`. Clone
/// to share the node handle between tasks without `Arc`-wrapping at the call
/// site.
///
/// Drive loop: each peer runs in its own tokio task (spawned by
/// [`Node::connect_to`] or [`Node::connect_to_addr`]). The core mutex is held
/// briefly for routing and registration; it is NOT held while awaiting I/O.
#[derive(Clone)]
pub struct Node {
    /// Cached node name; authoritative copy lives in `NodeCore`.
    name: NodeName,
    /// Cached creation; mirrors `NodeCore`.
    creation: u32,
    /// Distribution flags for outbound handshakes.
    dflags: DFlags,
    /// Cookie for dist authentication.
    cookie: String,
    /// Net tick time threaded to `ConnectOptions`.
    net_ticktime: Duration,
    /// Maximum number of queued outbound messages per peer.
    outbound_queue_capacity: usize,
    /// EPMD socket address for outbound lookups.
    epmd_address: std::net::SocketAddr,
    /// Bound listener address for Mode B/C nodes.
    listen_addr: Option<SocketAddr>,
    /// Peers we have an outbound handshake in flight to.
    pending_outbounds: Arc<StdMutex<std::collections::HashMap<NodeName, usize>>>,
    /// Shared routing + registry state.
    core: Arc<Mutex<NodeCore>>,
    /// Wakes callers awaiting [`Node::pending_events_notified`] on push.
    events_notify: Arc<Notify>,
    /// Aborts the accept loop when the last `Node` clone drops.
    _accept_task: Option<Arc<AcceptTaskAbort>>,
}

impl std::fmt::Debug for Node {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Node")
            .field("name", &self.name)
            .field("creation", &self.creation)
            .finish_non_exhaustive()
    }
}

impl Node {
    /// Build a Mode-A node from `config`.
    ///
    /// No listener is bound; no EPMD registration happens. Use
    /// [`Node::connect_to`] to establish outbound connections.
    pub fn new(config: NodeConfig) -> Result<Self, NodeError> {
        config.validate()?;
        let dflags = mode_dflags(config.mode);
        let events_notify = Arc::new(Notify::new());
        let core = NodeCore::new(
            config.name.clone(),
            config.creation,
            config.mailbox_overflow_default,
            config.spawn_defer_timeout,
            Arc::clone(&events_notify),
        );
        Ok(Self {
            name: config.name,
            creation: config.creation,
            dflags,
            cookie: config.cookie,
            net_ticktime: config.net_ticktime,
            outbound_queue_capacity: config.outbound_queue_capacity,
            epmd_address: config.epmd_address,
            listen_addr: None,
            pending_outbounds: Arc::new(StdMutex::new(std::collections::HashMap::new())),
            core: Arc::new(Mutex::new(core)),
            events_notify,
            _accept_task: None,
        })
    }

    /// Start a Mode-C node: bind a dist listener, register with EPMD, and
    /// accept inbound peers in the background.
    pub async fn start(config: NodeConfig) -> Result<Self, NodeError> {
        Self::start_with_listener(config, true).await
    }

    /// Test helper: start a Mode-B node without EPMD registration.
    #[doc(hidden)]
    pub async fn start_no_epmd(config: NodeConfig) -> Result<Self, NodeError> {
        Self::start_with_listener(config, false).await
    }

    /// The fully-qualified node name.
    pub fn name(&self) -> &NodeName {
        &self.name
    }

    /// The creation counter.
    pub fn creation(&self) -> u32 {
        self.creation
    }

    /// Bound listener address for Mode B/C nodes.
    pub fn listen_addr(&self) -> Option<SocketAddr> {
        self.listen_addr
    }

    // -----------------------------------------------------------------------
    // Pid / ref allocation
    // -----------------------------------------------------------------------

    /// Allocate a fresh local pid.
    ///
    /// The pid is **unsubscribed**: no mailbox slot is created. Use
    /// [`subscribe`] to attach a mailbox before exercising APIs that
    /// require liveness (e.g. [`register_name`], which rejects a
    /// dead/unsubscribed pid per OTP `register/2`). For the common
    /// "spawn a process with a mailbox" use case, prefer [`spawn_local`]
    /// or [`spawn_local_named`], which atomically allocate the pid and
    /// attach the mailbox.
    ///
    /// [`subscribe`]: Self::subscribe
    /// [`register_name`]: Self::register_name
    /// [`spawn_local`]: Self::spawn_local
    /// [`spawn_local_named`]: Self::spawn_local_named
    pub async fn local_pid(&self) -> Pid {
        self.core.lock().await.local_pid()
    }

    /// Allocate a fresh local reference.
    pub async fn local_ref(&self) -> Ref {
        self.core.lock().await.local_ref()
    }

    // -----------------------------------------------------------------------
    // Pid liveness
    // -----------------------------------------------------------------------

    /// Whether `pid` was issued by this node (same node atom AND creation).
    ///
    /// Both the node atom AND the creation counter must match. A pid carrying
    /// this node's name but a different `creation` (a previous incarnation, or
    /// a different node instance that happens to share the same name@host) is
    /// NOT local; it must route via distribution. Matches OTP's
    /// `dec_is_this_node` check (`external.c:3107-3113`, used at
    /// `external.c:3159` in `dec_pid`).
    ///
    /// This is a read-only operation: it never mutates node state, so a
    /// cancelled (dropped) future leaves core state consistent.
    pub async fn is_local_pid(&self, pid: &Pid) -> bool {
        self.core.lock().await.is_local_pid(pid)
    }

    /// Whether `pid` refers to a live process from this node's perspective.
    ///
    /// This is erly's analog of OTP's `is_process_alive/1`. For a LOCAL pid
    /// (see [`is_local_pid`](Self::is_local_pid)), returns whether it
    /// currently has a subscribed mailbox. For a REMOTE pid, returns `true`:
    /// liveness is the owning node's responsibility. OTP's `global:where/1`
    /// returns remote pids without a liveness check
    /// (`global.erl:2070-2082`).
    ///
    /// NOTE: erly models a live local process as one with a subscribed
    /// mailbox. A local pid that was allocated (via
    /// [`local_pid`](Self::local_pid)) but never subscribed reads as not
    /// alive.
    ///
    /// This is a read-only operation: it never mutates node state, so a
    /// cancelled (dropped) future leaves core state consistent.
    pub async fn is_process_alive(&self, pid: &Pid) -> bool {
        self.core.lock().await.is_process_alive(pid)
    }

    // -----------------------------------------------------------------------
    // Name registry
    // -----------------------------------------------------------------------

    /// Register a name -> pid mapping.
    pub async fn register_name(&self, name: Atom, pid: Pid) -> Result<(), NodeError> {
        self.core.lock().await.register_name(name, pid)
    }

    /// Remove a name -> pid mapping.
    pub async fn unregister_name(&self, name: Atom) -> Result<(), NodeError> {
        self.core.lock().await.unregister_name(name)
    }

    /// Look up the pid registered under `name`.
    pub async fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.core.lock().await.whereis(name)
    }

    /// All currently-registered names, sorted alphabetically.
    pub async fn registered_names(&self) -> Vec<Atom> {
        self.core.lock().await.registered_names()
    }

    // -----------------------------------------------------------------------
    // Peer info
    // -----------------------------------------------------------------------

    /// All currently-connected peer names, sorted alphabetically.
    pub async fn peers(&self) -> Vec<NodeName> {
        self.core.lock().await.peers()
    }

    /// Number of currently-connected peers.
    pub async fn peer_count(&self) -> usize {
        self.core.lock().await.peer_count()
    }

    // -----------------------------------------------------------------------
    // Mailboxes
    // -----------------------------------------------------------------------

    /// Subscribe to messages for `pid` using the node's default overflow policy.
    ///
    /// # Errors
    ///
    /// - `NodeError::PidNotLocal`: `pid` does not belong to this node
    ///   (different node atom or stale incarnation; see [`is_local_pid`]).
    /// - `NodeError::AlreadySubscribed`: `pid` already has a live mailbox
    ///   slot. OTP fidelity: a process's mailbox lives once, from spawn to
    ///   death. Re-subscribing would orphan the prior `AsyncMailbox` handle.
    ///
    /// [`is_local_pid`]: Self::is_local_pid
    pub async fn subscribe(&self, pid: Pid) -> Result<AsyncMailbox, NodeError> {
        self.core.lock().await.subscribe(pid)
    }

    /// Subscribe to messages for `pid` with fully-specified `options`.
    ///
    /// # Errors
    ///
    /// - `NodeError::PidNotLocal`: `pid` does not belong to this node.
    /// - `NodeError::AlreadySubscribed`: `pid` already has a live mailbox slot.
    pub async fn subscribe_with_options(
        &self,
        pid: Pid,
        options: MailboxOptions,
    ) -> Result<AsyncMailbox, NodeError> {
        self.core.lock().await.subscribe_with_options(pid, options)
    }

    /// Allocate a local pid and subscribe its mailbox atomically.
    pub async fn spawn_local(&self, options: MailboxOptions) -> (Pid, AsyncMailbox) {
        self.core.lock().await.spawn_local(options)
    }

    /// Allocate a pid, subscribe a mailbox, and register it under `name` --
    /// atomically from the caller's perspective.
    pub async fn spawn_local_named(
        &self,
        name: Atom,
        options: MailboxOptions,
    ) -> Result<(Pid, AsyncMailbox), NodeError> {
        self.core.lock().await.spawn_local_named(name, options)
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    /// Send `message` to `target`.
    ///
    /// Remote targets are fire-and-forget when no peer is connected (matching
    /// OTP `!` semantics). A connected peer whose bounded outbound queue is
    /// full returns [`NodeError::OutboundQueueFull`] so the caller can yield
    /// and retry. `LocalName` returns `Err` if the name is not registered.
    pub async fn send(&self, target: SendTarget, message: Term) -> Result<(), NodeError> {
        self.core.lock().await.send(target, message)
    }

    // -----------------------------------------------------------------------
    // gen:call reply
    // -----------------------------------------------------------------------

    /// Reply to a decoded `'$gen_call'` envelope.
    ///
    /// Fire-and-forget when the caller is unreachable: no connected peer, or
    /// a `from_pid` whose node atom is not a valid node name, drops the reply
    /// and returns `Ok(())` (OTP `gen:reply/2`, `gen.erl:552-553`). A
    /// connected peer with a saturated outbound queue returns
    /// [`NodeError::OutboundQueueFull`].
    pub async fn reply_gen_call(
        &self,
        envelope: &GenCallEnvelope,
        reply: Term,
    ) -> Result<(), NodeError> {
        self.core.lock().await.reply_gen_call(envelope, reply)
    }

    // -----------------------------------------------------------------------
    // Monitor / demonitor / exit
    // -----------------------------------------------------------------------

    /// Establish a monitor from `from` to `target`.
    ///
    /// Allocates a fresh local reference. For a remote pid target, sends
    /// `DistMessage::MonitorP` to the peer if connected and records the monitor
    /// locally. `MonitorDown` events are fired when the remote process sends
    /// `MonitorPExit` / `PayloadMonitorPExit`, or when the peer node
    /// disconnects (reason `noconnection`). Queue saturation returns
    /// [`NodeError::OutboundQueueFull`] before local monitor state is recorded.
    ///
    /// For a local pid target, records the monitor locally; DOWN fires via
    /// [`Node::exit`] on that pid. For a local registered name, fires an
    /// immediate `noproc` DOWN if the name is unregistered.
    pub async fn monitor(&self, from: Pid, target: MonitorTarget) -> Result<Ref, NodeError> {
        self.core.lock().await.monitor(from, target)
    }

    /// Establish a monitor from `from` (a local pid) to the registered name
    /// `name` on the peer node `target_node`.
    ///
    /// Equivalent to `erlang:monitor(process, {Name, TargetNode})`. Sends
    /// `DistMessage::MonitorP` to `target_node` if currently connected. The
    /// target node is recorded alongside the monitor so a `DOWN` with reason
    /// `noconnection` and object `{Name, TargetNode}` fires to `from` when
    /// `target_node` disconnects.
    ///
    /// If `target_node` is not currently connected, the monitor is still
    /// recorded; a DOWN fires if that peer later connects and disconnects.
    pub async fn monitor_named(
        &self,
        from: Pid,
        name: Atom,
        target_node: NodeName,
    ) -> Result<Ref, NodeError> {
        self.core
            .lock()
            .await
            .monitor_named(from, name, target_node)
    }

    /// Remove a monitor by reference.
    ///
    /// Sends `DistMessage::DemonitorP` to the peer that owns the monitored
    /// process (if connected). Suppresses future `MonitorDown` for the given
    /// ref.
    pub async fn demonitor(&self, from: Pid, ref_: Ref) -> Result<(), NodeError> {
        self.core.lock().await.demonitor(from, ref_)
    }

    /// Send an exit signal to `to`.
    ///
    /// For a local subscribed pid: if `trap_exit = true`, delivers
    /// `MailboxEvent::Exit`; otherwise delivers `MailboxEvent::Killed` and
    /// fires `MonitorDown` to all watchers of that pid.
    ///
    /// For a remote pid: sends the EXIT2-family signal if the peer is
    /// connected -- `DistMessage::PayloadExit2` (op 26) when the peer
    /// negotiated `DFLAG_EXIT_PAYLOAD`, otherwise `DistMessage::Exit2`
    /// (op 8). Remote exits are silently dropped if no peer is live.
    pub async fn exit(&self, to: Pid, reason: Term) -> Result<(), NodeError> {
        self.core.lock().await.exit(to, reason)
    }

    /// Model OTP `erlang:exit/2` self-suicide semantics: a process calling
    /// `exit(self(), Reason)` while not trapping exits.
    ///
    /// Per OTP's "very old and *very strange* behaviour" (`bif.c:1748-1763`),
    /// this terminates the target even when `Reason` is `normal`. Use this
    /// only when modeling self-targeted `exit/2` from a Rust-hosted process;
    /// the regular [`Node::exit`] preserves the standard "normal is silently
    /// ignored for non-trapping receivers" semantics.
    ///
    /// A trapping `self_pid` still receives `{'EXIT', Self, Reason}` as a
    /// mailbox message and stays alive; the per-signal NORMAL_KILLS flag
    /// only applies on the non-trapping arm (`erl_proc_sig_queue.c:4758-4763`).
    ///
    /// `self_pid` must be a local pid. Returns [`NodeError::PidNotLocal`]
    /// otherwise. For exit signals from one process to another, use
    /// [`Node::exit`].
    pub async fn exit_self(&self, self_pid: Pid, reason: Term) -> Result<(), NodeError> {
        self.core.lock().await.exit_self(self_pid, reason)
    }

    /// Reply to a stashed inbound `SPAWN_REQUEST`, identified by its request ref.
    ///
    /// Dispatches the `SPAWN_REPLY` (accept with the spawned pid, or refuse) to
    /// the requesting peer and consumes the stashed reply context. Replying to
    /// an unknown ref (already replied, or never requested) is a no-op.
    pub async fn reply_spawn_request(
        &self,
        request_ref: &Ref,
        response: crate::spawn::SpawnResponse,
    ) -> Result<(), NodeError> {
        self.core
            .lock()
            .await
            .reply_spawn_request(request_ref, response)
    }

    /// Establish a link from `from` to `to`.
    ///
    /// For a remote `to` pid whose node is currently connected, sends
    /// `DistMessage::Link` to the peer. Records the link locally regardless,
    /// so nodedown EXIT fires even if the wire-send races a disconnect.
    /// Local targets must be pids issued by this node, including mailbox-less
    /// hosted process identities. Same-node pids that were never issued fail
    /// with `ProcessNotAlive`.
    pub async fn link(&self, from: Pid, to: LinkTarget) -> Result<(), NodeError> {
        self.core.lock().await.link(from, to)
    }

    /// Remove a link from `from` to `to`.
    ///
    /// For a remote target, generates an unlink-id and sends
    /// `DistMessage::UnlinkId` to the peer if connected, then removes the
    /// entry immediately (no ack-wait).
    pub async fn unlink(&self, from: Pid, to: LinkTarget) -> Result<(), NodeError> {
        self.core.lock().await.unlink(from, to)
    }

    /// Terminate a locally-spawned process, freeing all per-process resources.
    ///
    /// Unregisters any name the pid held, fires EXIT to links and DOWN to
    /// monitors with reason `normal`, drops outbound monitors the pid created,
    /// and unsubscribes the mailbox slot. Infallible and idempotent.
    pub async fn terminate_local(&self, pid: &Pid) {
        self.core.lock().await.terminate_local(pid)
    }

    /// Test seam: number of entries currently in the monitor registry.
    ///
    /// Lets tests assert that paths which should record nothing (e.g. an
    /// inbound `MonitorP` for an unresolvable name, mirroring OTP's
    /// noproc-and-record-nothing behaviour) do not leak entries.
    #[doc(hidden)]
    pub async fn _test_monitor_registry_len(&self) -> usize {
        self.core.lock().await.monitor_registry_len()
    }

    /// Test seam: number of currently-subscribed mailbox slots.
    ///
    /// Mirrors `erly-node-blocking::Node::_test_subscribed_pid_count`. Lets
    /// tests assert that paths which should NOT allocate a slot (e.g. a
    /// pre-validated `spawn_local_named` rejection) do not leak entries.
    #[doc(hidden)]
    pub async fn _test_subscribed_pid_count(&self) -> usize {
        self.core.lock().await.subscribed_pid_count()
    }

    /// Test seam: number of pids currently indexed in the
    /// `name_targeted_by_pid` reverse map.
    ///
    /// Lets tests assert that teardown paths (`demonitor`,
    /// `on_peer_disconnect`, `fire_monitor_down_for_pid`) do not leak
    /// reverse-index entries.
    #[doc(hidden)]
    pub async fn _test_name_targeted_by_pid_len(&self) -> usize {
        self.core.lock().await.name_targeted_by_pid_len()
    }

    /// Test seam: number of pids in the direct-monitor target index.
    #[doc(hidden)]
    pub async fn _test_pid_targeted_by_pid_len(&self) -> usize {
        self.core.lock().await.pid_targeted_by_pid_len()
    }

    /// Test seam: number of source pids in the outbound-monitor index.
    #[doc(hidden)]
    pub async fn _test_monitor_source_pid_len(&self) -> usize {
        self.core.lock().await.monitor_source_pid_len()
    }

    /// Test seam: number of distinct pids tracked by the link registry.
    ///
    /// Used to assert that inbound `DOP_LINK` to a dead local pid records
    /// nothing in the link registry (the count stays at baseline).
    #[doc(hidden)]
    pub async fn _test_link_tracked_pid_count(&self) -> usize {
        self.core.lock().await.link_tracked_pid_count()
    }

    /// Test seam: deliver a structured [`MailboxEvent`] directly to `pid`'s
    /// mailbox, bypassing the wire-decode path.
    ///
    /// `Node::send` for a local pid always enqueues `MailboxEvent::Message`;
    /// the structured `MailboxEvent::GenCall` and `MailboxEvent::SysCall`
    /// variants are only produced by the peer-side wire decoder in
    /// `conn.rs::route_pid_message`. Tests that want to exercise the host's
    /// structured-event routing without standing up a live peer use this
    /// seam to inject the variants the decoder would produce.
    ///
    /// Returns `true` if `pid` had a live mailbox subscription (the event was
    /// enqueued), `false` otherwise. Mirrors `MailboxManager::enqueue` which
    /// silently drops to match OTP `!` semantics.
    #[doc(hidden)]
    pub async fn _test_inject_mailbox_event(&self, pid: &Pid, event: MailboxEvent) -> bool {
        self.core.lock().await.test_inject_mailbox_event(pid, event)
    }

    /// Acquire a synchronous [`NodeSubstrate`](crate::NodeSubstrate) guard.
    ///
    /// Awaits the core lock and returns a [`crate::NodeSubstrateGuard`] that
    /// implements [`NodeSubstrate`](crate::NodeSubstrate) synchronously. The
    /// guard holds the lock for its lifetime; keep it short and drop it before
    /// awaiting other futures.
    pub async fn substrate(&self) -> crate::substrate_impl::NodeSubstrateGuard<'_> {
        crate::substrate_impl::NodeSubstrateGuard::new(self.core.lock().await)
    }

    // -----------------------------------------------------------------------
    // Pending events (polling + awaitable API)
    // -----------------------------------------------------------------------

    /// Drain and return any queued caller-facing events.
    pub async fn take_pending_events(&self) -> Vec<NodeEvent> {
        self.core.lock().await.take_pending_events()
    }

    /// Return a `Notified` future that resolves the next time a `NodeEvent` is
    /// enqueued.
    ///
    /// **Canonical wakeup-window pattern**: arm `notified()` *before*
    /// draining, so a push that arrives between the drain and the re-arm is
    /// never missed:
    ///
    /// ```ignore
    /// loop {
    ///     // Arm BEFORE drain so any push during or after the drain wakes us.
    ///     let notified = node.pending_events_notified();
    ///
    ///     // Drain whatever is already queued.
    ///     for ev in node.take_pending_events().await {
    ///         process(ev);
    ///     }
    ///
    ///     // select! wakes on a new event OR a mailbox message, no polling.
    ///     tokio::select! {
    ///         _ = notified => {}           // new NodeEvent ready
    ///         ev = mailbox.recv() => { ... }
    ///     }
    /// }
    /// ```
    ///
    /// A push that happens *before* `pending_events_notified()` is called is
    /// not lost: it is already in the queue and the `take_pending_events` drain
    /// above will pick it up. The `Notified` future fires only for pushes that
    /// occur *after* it is created. Because the future is armed first and the
    /// drain runs second, a push that lands between arm and drain still wakes
    /// the *next* iteration's `notified().await`.
    ///
    /// Multiple calls without an intervening `await` return separate futures;
    /// only the first `notify_one()` after arm resolves one of them.
    pub fn pending_events_notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.events_notify.notified()
    }

    // -----------------------------------------------------------------------
    // Outbound capture (Mode-A caller transport seam)
    // -----------------------------------------------------------------------

    /// Enable outbound capture on a Mode-A node.
    ///
    /// After this, a `Node::send` to a `SendTarget::RemotePid` / `RemoteName`
    /// that finds no live peer sender is queued as a [`CapturedSend`] instead of
    /// being dropped. A caller running its own distribution transport
    /// underneath this node (e.g. DREAM hosting a `erly-pg-host-tokio` `PgHost`)
    /// drains the queue with [`Node::drain_captured_outbound`] and re-emits each
    /// entry over its transport.
    ///
    /// Idempotent. Capture only intercepts the no-peer path, so it is inert on a
    /// Mode-B / Mode-C node with real peer connections: those sends route to the
    /// peer as before. See `outbound_capture.rs` for the rationale.
    ///
    /// [`CapturedSend`]: crate::CapturedSend
    pub async fn enable_outbound_capture(&self) {
        self.core.lock().await.enable_outbound_capture();
    }

    /// Drain every [`CapturedSend`] queued since the last drain.
    ///
    /// Returns an empty `Vec` when capture is disabled or nothing was captured.
    /// The caller typically calls this once per service cycle and re-emits
    /// each entry over its own transport.
    ///
    /// [`CapturedSend`]: crate::CapturedSend
    pub async fn drain_captured_outbound(&self) -> Vec<crate::CapturedSend> {
        self.core.lock().await.drain_captured_outbound()
    }

    // -----------------------------------------------------------------------
    // Outbound connect
    // -----------------------------------------------------------------------

    /// Connect to `peer` by EPMD lookup.
    ///
    /// Resolves the peer's TCP address via EPMD, performs the async dist
    /// handshake, registers the peer in `NodeCore`, and spawns a per-peer
    /// drive task on the current tokio runtime. Returns a handle to the peer.
    pub async fn connect_to(&self, peer: NodeName) -> Result<NodePeerHandle, NodeError> {
        let identity = self.handshake_identity();
        let opts = self.connect_options();
        let _guard = PendingOutboundGuard::insert(&self.pending_outbounds, peer.clone());
        let conn = connect(&identity, &peer, &self.cookie, &opts)
            .await
            .map_err(|e| NodeError::ConnectFailed {
                node: peer.clone(),
                source: Box::new(e),
            })?;

        self.register_and_spawn_peer(peer, conn).await
    }

    /// Connect to `peer` at an explicit socket address, bypassing EPMD.
    ///
    /// Useful for tests that do not have a running EPMD daemon.
    pub async fn connect_to_addr(
        &self,
        peer: NodeName,
        addr: std::net::SocketAddr,
    ) -> Result<NodePeerHandle, NodeError> {
        let identity = self.handshake_identity();
        let opts = self.connect_options();
        let _guard = PendingOutboundGuard::insert(&self.pending_outbounds, peer.clone());
        let conn = connect_at(addr, &identity, &peer, &self.cookie, &opts)
            .await
            .map_err(|e| NodeError::ConnectFailed {
                node: peer.clone(),
                source: Box::new(e),
            })?;

        self.register_and_spawn_peer(peer, conn).await
    }

    // -----------------------------------------------------------------------
    // Node-bound capability clients
    // -----------------------------------------------------------------------

    /// Start a Node-bound RPC state machine targeting a connected peer.
    pub async fn start_rpc(
        &self,
        peer: &NodeName,
    ) -> Result<(Rpc, NodeClientAdapter, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, _, mailbox) = self.start_client_parts(peer, true).await?;
        Ok((rpc, adapter, pid, mailbox))
    }

    /// Start a Node-bound async application-runtime client.
    pub async fn start_app_runtime_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(AppRuntimeClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            AppRuntimeClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async anchor client.
    pub async fn start_anchor_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(AsyncAnchorClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            AsyncAnchorClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async cluster client.
    pub async fn start_cluster_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(ClusterTokioClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            ClusterTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async code client.
    pub async fn start_code_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(CodeTokioClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            CodeTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async cover client.
    pub async fn start_cover_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(CoverTokioClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            CoverTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async cprof client.
    pub async fn start_cprof_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(CprofTokioClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            CprofTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async eprof client.
    pub async fn start_eprof_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(EprofTokioClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            EprofTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async file client.
    pub async fn start_file_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(FileTokioClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            FileTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async fprof client.
    pub async fn start_fprof_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(FprofTokioClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            FprofTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async global client.
    pub async fn start_global_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(GlobalClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            GlobalClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async instrument client.
    pub async fn start_instrument_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(InstrumentTokioClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            InstrumentTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async msacc client.
    pub async fn start_msacc_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(MsaccTokioClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            MsaccTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async net-kernel client.
    pub async fn start_net_kernel_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(NetKernelClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            NetKernelClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async persistent-term client.
    pub async fn start_persistent_term_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<
        (
            PersistentTermTokioClient<NodeClientAdapter>,
            Pid,
            AsyncMailbox,
        ),
        NodeError,
    > {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            PersistentTermTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async pg client.
    pub async fn start_pg_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(PgClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            PgClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async port-info client.
    pub async fn start_port_info_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(PortInfoTokioClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            PortInfoTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async process-info client.
    pub async fn start_process_info_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(ProcessInfoTokioClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            ProcessInfoTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async supervisor client.
    pub async fn start_supervisor_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(SupervisorClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            SupervisorClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async sys client.
    pub async fn start_sys_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(SysTokioClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            SysTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async system-info client.
    pub async fn start_system_info_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(SystemInfoTokioClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            SystemInfoTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound async trace client.
    pub async fn start_trace_tokio(
        &self,
        peer: &NodeName,
    ) -> Result<(TraceTokioClient<NodeClientAdapter>, Pid, AsyncMailbox), NodeError> {
        let (rpc, adapter, pid, peer_info, mailbox) = self.start_client_parts(peer, false).await?;
        Ok((
            TraceTokioClient::with_adapter(adapter, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    async fn start_client_parts(
        &self,
        peer: &NodeName,
        enable_spawn: bool,
    ) -> Result<(Rpc, NodeClientAdapter, Pid, PeerInfo, AsyncMailbox), NodeError> {
        let ClientRegistration {
            pid,
            peer_tx,
            events,
            dflags: negotiated_flags,
            peer_info,
            mailbox,
        } = self.core.lock().await.register_client_route(peer)?;
        let local = LocalCaller::try_from_raw(self.name.clone(), self.creation)
            .expect("Node creation is non-zero by construction");
        let rpc = Rpc::with_self_pid(
            local,
            enable_spawn && negotiated_flags.contains(DFlag::Spawn),
            pid.clone(),
        );
        let adapter = NodeClientAdapter::new(
            Arc::clone(&self.core),
            peer.clone(),
            pid.clone(),
            peer_tx,
            events,
            negotiated_flags,
        );
        Ok((rpc, adapter, pid, peer_info, mailbox))
    }

    fn connect_options(&self) -> ConnectOptions {
        ConnectOptions {
            epmd_address: self.epmd_address,
            net_ticktime: self.net_ticktime,
            ..ConnectOptions::default()
        }
    }

    fn handshake_identity(&self) -> HandshakeIdentity {
        HandshakeIdentity::new(
            self.name.clone(),
            self.creation,
            HandshakeRole::Initiator,
            self.dflags,
        )
    }

    async fn register_and_spawn_peer(
        &self,
        peer_name: NodeName,
        conn: DistConnection,
    ) -> Result<NodePeerHandle, NodeError> {
        let tx = register_and_spawn_peer(
            Arc::clone(&self.core),
            peer_name.clone(),
            conn,
            PeerDirection::Outbound,
            self.outbound_queue_capacity,
        )
        .await;

        Ok(NodePeerHandle { peer_name, tx })
    }

    async fn start_with_listener(
        config: NodeConfig,
        register_epmd: bool,
    ) -> Result<Self, NodeError> {
        config.validate()?;
        let dflags = mode_dflags(config.mode);
        let events_notify = Arc::new(Notify::new());
        let core = Arc::new(Mutex::new(NodeCore::new(
            config.name.clone(),
            config.creation,
            config.mailbox_overflow_default,
            config.spawn_defer_timeout,
            Arc::clone(&events_notify),
        )));
        let pending_outbounds = Arc::new(StdMutex::new(std::collections::HashMap::new()));
        let identity = HandshakeIdentity::new(
            config.name.clone(),
            config.creation,
            HandshakeRole::Acceptor,
            dflags,
        );
        let accept_options = AcceptOptions {
            epmd_address: config.epmd_address,
            net_ticktime: config.net_ticktime,
            ..AcceptOptions::default()
        };
        let listener = if register_epmd {
            let mut listener = bind(&identity, &config.cookie, config.bind, accept_options)
                .await
                .map_err(|source| NodeError::BindFailed {
                    addr: config.bind,
                    source: Box::new(source),
                })?;
            listener.set_accept_predicate(make_accept_predicate(
                config.name.clone(),
                Arc::clone(&pending_outbounds),
            ));
            AsyncNodeListener::Epmd(listener)
        } else {
            let mut listener =
                bind_without_epmd(&identity, &config.cookie, config.bind, accept_options)
                    .await
                    .map_err(|source| NodeError::BindFailed {
                        addr: config.bind,
                        source: Box::new(source),
                    })?;
            listener.set_accept_predicate(make_accept_predicate(
                config.name.clone(),
                Arc::clone(&pending_outbounds),
            ));
            AsyncNodeListener::NoEpmd(listener)
        };
        let listen_addr = listener.local_addr();
        let accept_task = spawn_accept_loop(
            listener,
            Arc::clone(&core),
            Arc::clone(&events_notify),
            config.outbound_queue_capacity,
        );

        Ok(Self {
            name: config.name,
            creation: config.creation,
            dflags,
            cookie: config.cookie,
            net_ticktime: config.net_ticktime,
            outbound_queue_capacity: config.outbound_queue_capacity,
            epmd_address: config.epmd_address,
            listen_addr: Some(listen_addr),
            pending_outbounds,
            core,
            events_notify,
            _accept_task: Some(Arc::new(AcceptTaskAbort { task: accept_task })),
        })
    }
}

// ---------------------------------------------------------------------------
// NodePeerHandle
// ---------------------------------------------------------------------------

/// Handle to a connected peer. Obtained from [`Node::connect_to`].
pub struct NodePeerHandle {
    /// The peer node name.
    pub peer_name: NodeName,
    tx: tokio::sync::mpsc::Sender<erly_erldist::DistMessage>,
}

impl NodePeerHandle {
    /// Send a raw `DistMessage` to this peer.
    ///
    /// Returns `Err` if the peer's drive task has exited or its bounded
    /// outbound queue is full. Yield before retrying a full queue.
    pub fn send_raw(&self, msg: erly_erldist::DistMessage) -> Result<(), PeerConnError> {
        match self.tx.try_send(msg) {
            Ok(()) => Ok(()),
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                Err(PeerConnError::OutboundQueueFull {
                    capacity: self.tx.max_capacity(),
                })
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => Err(PeerConnError::Closed),
        }
    }

    /// Whether the peer drive task is still running.
    pub fn is_connected(&self) -> bool {
        !self.tx.is_closed()
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn mode_dflags(mode: NodeMode) -> DFlags {
    let flags = DFlags::default();
    if mode == NodeMode::Visible {
        return flags.set(DFlag::Published);
    }
    flags
}

enum AsyncNodeListener {
    Epmd(DistListener),
    NoEpmd(DistListenerNoEpmd),
}

impl AsyncNodeListener {
    fn local_addr(&self) -> SocketAddr {
        match self {
            Self::Epmd(listener) => listener.local_addr(),
            Self::NoEpmd(listener) => listener.local_addr(),
        }
    }

    async fn accept_handshake(
        &mut self,
    ) -> Result<erly_erldist_tokio::AcceptedDistHandshake, erly_erldist_tokio::DistTokioError> {
        match self {
            Self::Epmd(listener) => listener.accept_handshake().await,
            Self::NoEpmd(listener) => listener.accept_handshake().await,
        }
    }
}

struct AcceptTaskAbort {
    task: JoinHandle<()>,
}

impl Drop for AcceptTaskAbort {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn spawn_accept_loop(
    mut listener: AsyncNodeListener,
    core: Arc<Mutex<NodeCore>>,
    events_notify: Arc<Notify>,
    outbound_queue_capacity: usize,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match listener.accept_handshake().await {
                Ok(handshake) => {
                    let core = Arc::downgrade(&core);
                    let notify = Arc::clone(&events_notify);
                    tokio::spawn(async move {
                        match handshake.complete().await {
                            Ok(conn) => {
                                let Some(core) = core.upgrade() else {
                                    return;
                                };
                                let peer_name = conn.peer().name.clone();
                                register_and_spawn_peer(
                                    core,
                                    peer_name,
                                    conn,
                                    PeerDirection::Inbound,
                                    outbound_queue_capacity,
                                )
                                .await;
                                // PeerConnected notify is fired inside register_peer
                                // via NodeCore::events_notify. No extra notify here.
                            }
                            Err(error) => {
                                let Some(core) = core.upgrade() else {
                                    return;
                                };
                                let peer = handshake_error_peer(&error);
                                {
                                    let mut core = core.lock().await;
                                    core.pending_events.push_back(
                                        NodeEvent::InboundHandshakeFailed {
                                            peer,
                                            error: Arc::new(error),
                                        },
                                    );
                                }
                                notify.notify_one();
                            }
                        }
                    });
                }
                Err(erly_erldist_tokio::DistTokioError::TooManyPendingHandshakes { .. }) => {
                    time::sleep(Duration::from_millis(10)).await;
                }
                Err(error) => {
                    {
                        let mut core = core.lock().await;
                        core.pending_events
                            .push_back(NodeEvent::InboundHandshakeFailed {
                                peer: None,
                                error: Arc::new(error),
                            });
                    }
                    events_notify.notify_one();
                    time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
    })
}

fn handshake_error_peer(error: &erly_erldist_tokio::DistTokioError) -> Option<NodeName> {
    match error {
        erly_erldist_tokio::DistTokioError::AcceptRefused { peer, .. } => peer.clone(),
        _ => None,
    }
}

async fn register_and_spawn_peer(
    core: Arc<Mutex<NodeCore>>,
    peer_name: NodeName,
    conn: DistConnection,
    direction: PeerDirection,
    outbound_queue_capacity: usize,
) -> tokio::sync::mpsc::Sender<erly_erldist::DistMessage> {
    let (tx, rx) = tokio::sync::mpsc::channel(outbound_queue_capacity);
    let token = next_peer_token();
    let live = Arc::new(AtomicBool::new(true));
    let peer_info = conn.peer().clone();
    let sender = PeerSender {
        token,
        tx: tx.clone(),
        live: Arc::clone(&live),
        task_abort: None,
        dflags: conn.negotiated_flags(),
        peer_info,
        direction,
    };

    {
        let mut core = core.lock().await;
        if let RegisterPeer::Existing(existing) = core.register_peer(peer_name.clone(), sender) {
            return existing;
        }
    }

    let task_core = Arc::downgrade(&core);
    let task_peer_name = peer_name.clone();
    let task_live = Arc::clone(&live);
    let task = tokio::spawn(async move {
        run_peer_task(task_peer_name, token, task_live, conn, rx, task_core).await;
    });
    let abort = task.abort_handle();
    {
        let mut core = core.lock().await;
        if !core.attach_peer_task(&peer_name, token, abort) {
            live.store(false, Ordering::Release);
            task.abort();
        }
    }

    tx
}

fn make_accept_predicate(
    my_name: NodeName,
    pending_outbounds: Arc<StdMutex<std::collections::HashMap<NodeName, usize>>>,
) -> Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync> {
    Box::new(move |peer: &NodeName| {
        let pending = pending_outbounds
            .lock()
            .expect("pending outbound registry mutex poisoned");
        if pending.get(peer).copied().unwrap_or(0) > 0 {
            if my_name > *peer {
                AcceptDecision::Refuse
            } else {
                AcceptDecision::AllowSimultaneous
            }
        } else {
            AcceptDecision::Accept
        }
    })
}

struct PendingOutboundGuard<'a> {
    set: &'a Arc<StdMutex<std::collections::HashMap<NodeName, usize>>>,
    peer: NodeName,
}

impl<'a> PendingOutboundGuard<'a> {
    fn insert(
        set: &'a Arc<StdMutex<std::collections::HashMap<NodeName, usize>>>,
        peer: NodeName,
    ) -> Self {
        if let Ok(mut guard) = set.lock() {
            *guard.entry(peer.clone()).or_insert(0) += 1;
        }
        Self { set, peer }
    }
}

impl Drop for PendingOutboundGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.set.lock()
            && let Some(count) = guard.get_mut(&self.peer)
        {
            *count -= 1;
            if *count == 0 {
                guard.remove(&self.peer);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::atomic::AtomicBool;

    use erly_erldist::AsyncAdapter;

    use super::*;

    fn raw_message() -> erly_erldist::DistMessage {
        let pid = Pid::new(Atom::known("peer@127.0.0.1"), 1, 0, 1);
        erly_erldist::DistMessage::GroupLeader {
            from: pid.clone(),
            to: pid,
        }
    }

    #[test]
    fn handshake_error_peer_extracts_accept_refused_peer() {
        let peer = NodeName::parse("peer@127.0.0.1").expect("valid peer");
        let error = erly_erldist_tokio::DistTokioError::AcceptRefused {
            peer: Some(peer.clone()),
            decision: AcceptDecision::Refuse,
        };

        assert_eq!(handshake_error_peer(&error), Some(peer));
    }

    #[test]
    fn peer_handle_reports_bounded_queue_saturation_and_recovers() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let handle = NodePeerHandle {
            peer_name: NodeName::parse("peer@127.0.0.1").expect("valid peer"),
            tx,
        };

        handle.send_raw(raw_message()).expect("fill queue");
        assert!(matches!(
            handle.send_raw(raw_message()),
            Err(PeerConnError::OutboundQueueFull { capacity: 1 })
        ));
        let _ = rx.try_recv().expect("drain first message");
        handle
            .send_raw(raw_message())
            .expect("send succeeds after capacity drains");
    }

    #[tokio::test]
    async fn node_bound_constructors_cover_every_owned_tokio_client() {
        let node = Node::new(NodeConfig {
            name: NodeName::parse("local@127.0.0.1").expect("local node"),
            cookie: "cookie".to_owned(),
            creation: 1,
            ..NodeConfig::default()
        })
        .expect("node");
        let peer = NodeName::parse("peer@127.0.0.1").expect("peer node");
        let (tx, _rx) = tokio::sync::mpsc::channel(64);
        node.core.lock().await.register_peer(
            peer.clone(),
            PeerSender {
                token: 1,
                tx,
                live: Arc::new(AtomicBool::new(true)),
                task_abort: None,
                dflags: DFlags::default(),
                peer_info: PeerInfo {
                    name: peer.clone(),
                    creation: 7,
                },
                direction: PeerDirection::Outbound,
            },
        );

        let mut pids = HashSet::new();
        let (rpc, adapter, pid, mut mailbox) = node.start_rpc(&peer).await.expect("rpc");
        assert_eq!(rpc.self_pid(), &pid);
        assert_eq!(mailbox.pid(), &pid);
        assert!(adapter.negotiated_flags().contains(DFlag::Spawn));
        assert!(pids.insert(pid.clone()));
        drop(adapter);
        assert!(!node.is_process_alive(&pid).await);
        assert!(mailbox.try_recv().is_err());

        macro_rules! check_client {
            ($method:ident) => {{
                let (client, pid, mut mailbox) =
                    node.$method(&peer).await.expect(stringify!($method));
                assert!(node.is_process_alive(&pid).await);
                assert_eq!(mailbox.pid(), &pid);
                assert!(pids.insert(pid.clone()), "every client gets a unique pid");
                let shutdown = client.close().await;
                assert!(shutdown.clean);
                assert!(!node.is_process_alive(&pid).await);
                assert!(mailbox.try_recv().is_err());
            }};
        }

        check_client!(start_app_runtime_tokio);
        check_client!(start_anchor_tokio);
        check_client!(start_code_tokio);
        check_client!(start_cover_tokio);
        check_client!(start_cprof_tokio);
        check_client!(start_eprof_tokio);
        check_client!(start_file_tokio);
        check_client!(start_fprof_tokio);
        check_client!(start_global_tokio);
        check_client!(start_instrument_tokio);
        check_client!(start_msacc_tokio);
        check_client!(start_net_kernel_tokio);
        check_client!(start_persistent_term_tokio);
        check_client!(start_pg_tokio);
        check_client!(start_port_info_tokio);
        check_client!(start_process_info_tokio);
        check_client!(start_supervisor_tokio);
        check_client!(start_sys_tokio);
        check_client!(start_system_info_tokio);
        check_client!(start_trace_tokio);

        let (client, pid, mut mailbox) = node
            .start_cluster_tokio(&peer)
            .await
            .expect("start_cluster_tokio");
        assert!(node.is_process_alive(&pid).await);
        assert_eq!(mailbox.pid(), &pid);
        assert!(pids.insert(pid.clone()), "every client gets a unique pid");
        client.close().await;
        assert!(!node.is_process_alive(&pid).await);
        assert!(mailbox.try_recv().is_err());
    }

    #[tokio::test]
    async fn node_bound_constructor_rejects_missing_peer() {
        let node = Node::new(NodeConfig {
            name: NodeName::parse("local@127.0.0.1").expect("local node"),
            cookie: "cookie".to_owned(),
            creation: 1,
            ..NodeConfig::default()
        })
        .expect("node");
        let peer = NodeName::parse("missing@127.0.0.1").expect("peer node");

        let error = match node.start_process_info_tokio(&peer).await {
            Err(error) => error,
            Ok(_) => panic!("missing peer should fail"),
        };
        assert!(matches!(error, NodeError::PeerNotConnected { node } if node == peer));
    }

    #[test]
    fn node_client_adapter_drop_waits_for_core_lock_outside_tokio() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let (node, adapter, pid, mut mailbox, _peer_rx) = runtime.block_on(async {
            let node = Node::new(NodeConfig {
                name: NodeName::parse("local@127.0.0.1").expect("local node"),
                cookie: "cookie".to_owned(),
                creation: 1,
                ..NodeConfig::default()
            })
            .expect("node");
            let peer = NodeName::parse("peer@127.0.0.1").expect("peer node");
            let (tx, peer_rx) = tokio::sync::mpsc::channel(64);
            node.core.lock().await.register_peer(
                peer.clone(),
                PeerSender {
                    token: 1,
                    tx,
                    live: Arc::new(AtomicBool::new(true)),
                    task_abort: None,
                    dflags: DFlags::default(),
                    peer_info: PeerInfo {
                        name: peer.clone(),
                        creation: 7,
                    },
                    direction: PeerDirection::Outbound,
                },
            );
            let (_, adapter, pid, mailbox) = node.start_rpc(&peer).await.expect("start rpc");
            (node, adapter, pid, mailbox, peer_rx)
        });
        drop(runtime);
        assert!(tokio::runtime::Handle::try_current().is_err());

        let core = Arc::clone(&node.core);
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let holder = std::thread::spawn(move || {
            let _guard = core.blocking_lock();
            locked_tx.send(()).expect("signal held core lock");
            std::thread::sleep(Duration::from_millis(50));
        });
        locked_rx.recv().expect("wait for held core lock");

        drop(adapter);
        holder.join().expect("core lock holder");

        assert!(!node.core.blocking_lock().is_process_alive(&pid));
        assert!(mailbox.try_recv().is_err());
    }
}
