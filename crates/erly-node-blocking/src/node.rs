use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use erly_app_runtime_blocking::AppRuntimeClient;
use erly_code_blocking::CodeClient;
use erly_cprof_blocking::CprofClient;
use erly_eprof_blocking::EprofClient;
use erly_erldist::{Adapter, PeerInfo};
use erly_erldist::{AltactTarget, MonitorTarget, SpawnReplyFlags, SpawnResult};
use erly_erldist::{DFlag, DFlags, DistEvent, DistMessage, HandshakeIdentity, HandshakeRole};
use erly_erldist_blocking::{
    AcceptDecision, AcceptOptions, ConnectOptions, DistBlockingError, DistListener,
    DistListenerNoEpmd, bind, bind_without_epmd, connect, connect_at,
};
use erly_erldist_tls_blocking::{
    TlsDistBlockingError, TlsDistConnection, TlsListener, connect as tls_connect_peer,
    connect_at as tls_connect_at,
};
use erly_etf::{BigInt, Sign, Term};
use erly_file_blocking::FileClient;
use erly_fprof_blocking::FprofClient;
use erly_global_blocking::GlobalClient;
use erly_instrument_blocking::InstrumentClient;
use erly_msacc_blocking::MsaccClient;
use erly_net_kernel_blocking::NetKernelClient;
use erly_pg_blocking::PgClient;
use erly_port_info_blocking::PortInfoClient;
use erly_process_info_blocking::ProcessInfoClient;
use erly_rpc::{LocalCaller, Rpc};
use erly_supervisor_blocking::SupervisorClient;
use erly_symbols::{Atom, NodeName, Pid, Ref};
use erly_sys_blocking::SysClient;
use erly_system_info_blocking::SystemInfoClient;
use erly_trace_blocking::TraceClient;

use crate::client_host::NodePeerHandle;
use crate::conn::{PeerConn, PeerConnError};

use crate::config::{NetKernelStrategy, NodeConfig, NodeMode};
use crate::error::NodeError;
use crate::events::{
    HandlerContext, HandlerKind, NetKernelQueryKind, NodeDownCause, NodeEvent, PeerDirection,
};
use crate::gen_call::{GenCallEnvelope, GenCallTag};
use crate::global::{GlobalHandler, GlobalPhase, GlobalPhaseKind, GlobalResponse, GlobalStrategy};
use crate::handler::invoke_handler;
use crate::identity::ProcessRegistry;
use crate::links::{LinkRegistry, MonitorRegistry};
use crate::mailbox::{
    EnqueueOutcome, Mailbox, MailboxEvent, MailboxManager, MailboxOptions, MailboxOverflowPolicy,
};
use crate::names::NamedProcessRegistry;
use crate::peers::{PeerEntry, PeerRegistry};
use crate::send_target::{LinkTarget, SendTarget};
use crate::spawn::{SpawnMfa, SpawnOpts, SpawnRequest, SpawnRequestHandle, SpawnResponse};
use crate::system::{SystemMessage, SystemMessageHandler, SystemMessageKind};
use erly_node_substrate::{
    MonitorDownTarget, SystemMessageEnvelope, classify_system_message,
    monitor_target_to_down_target, try_decode_system_message, try_strip_gen_cast,
};

/// Listener abstraction holding a plaintext or TLS dist listener.
///
/// - `Epmd` / `NoEpmd`: plaintext TCP. `NoEpmd` exists for unit tests that
///   cannot assume a running EPMD daemon; production always uses `Epmd`.
/// - `Tls`: TLS TCP. `TlsListener::bind` does not register with EPMD, so the
///   `Tls` variant carries an `Option<erly_epmd::blocking::EpmdRegistration>`
///   that keeps the registration alive. `None` is the no-EPMD test path;
///   `Some` is the production path (`Node::start_tls`).
///
/// Only one variant is ever active for a given node (OTP's `proto_dist` is
/// node-wide and homogeneous). The enum is not a mixed-transport multiplexer.
enum NodeListener {
    Epmd(DistListener),
    #[doc(hidden)]
    NoEpmd(DistListenerNoEpmd),
    /// TLS listener with an optional EPMD registration (None = no-EPMD test path).
    /// The `EpmdRegistration` is held only for its Drop impl (deregisters on listener drop).
    #[allow(dead_code)]
    Tls(TlsListener, Option<erly_epmd::blocking::EpmdRegistration>),
}

impl NodeListener {
    fn local_addr(&self) -> SocketAddr {
        match self {
            Self::Epmd(l) => l.local_addr(),
            Self::NoEpmd(l) => l.local_addr(),
            Self::Tls(l, _) => l.local_addr(),
        }
    }

    /// Whether this is a TLS listener. The TLS accept path has no
    /// pre-handshake predicate hook, so the simultaneous-connect tiebreak is
    /// applied post-accept (see `accept_pending`); the plaintext listeners
    /// apply it pre-handshake via `set_accept_predicate`.
    fn is_tls(&self) -> bool {
        matches!(self, Self::Tls(_, _))
    }

    /// Accept one inbound connection, blocking for at most `timeout`.
    ///
    /// Returns a [`PeerConn`] wrapping whichever transport this listener uses.
    ///
    /// For the TLS path: `TlsListener::accept` does not have a built-in
    /// accept-loop timeout; we replicate the plaintext approach by putting the
    /// underlying `TcpListener` into non-blocking mode, polling until a TCP
    /// connection arrives or the deadline passes, then switching back to
    /// blocking before calling `TlsListener::accept` (which drives the TLS +
    /// dist handshakes, with `TlsAcceptOptions::accept_timeout` as the
    /// handshake timeout). This keeps the hot-loop identical to the plaintext
    /// path.
    ///
    /// `TlsListener` has no pre-handshake predicate hook, so the
    /// simultaneous-connect tiebreak is applied post-accept in `accept_pending`
    /// (it consults `pending_outbounds` against the negotiated peer name and
    /// drops the just-accepted connection, emitting `InboundHandshakeFailed`,
    /// when our name is greater). The plaintext listeners apply the same
    /// tiebreak pre-handshake via `set_accept_predicate`.
    fn accept_with_timeout(&mut self, timeout: Duration) -> Result<PeerConn, NodeListenerError> {
        match self {
            Self::Epmd(l) => l
                .accept_with_timeout(timeout)
                .map(PeerConn::from_plain)
                .map_err(NodeListenerError::Plain),
            Self::NoEpmd(l) => l
                .accept_with_timeout(timeout)
                .map(PeerConn::from_plain)
                .map_err(NodeListenerError::Plain),
            Self::Tls(l, _) => accept_tls_with_timeout(l, timeout)
                .map(PeerConn::from_tls)
                .map_err(NodeListenerError::Tls),
        }
    }

    /// Install an accept predicate.
    ///
    /// For plaintext listeners the predicate runs inside the listener before
    /// the dist handshake (it can reject based on the peer's `send_name`).
    ///
    /// For the TLS variant the predicate is stored on `NodeListener` itself
    /// and applied post-accept (see `accept_with_timeout`). `TlsListener` has
    /// no pre-handshake predicate hook.
    fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    ) {
        match self {
            Self::Epmd(l) => l.set_accept_predicate(predicate),
            Self::NoEpmd(l) => l.set_accept_predicate(predicate),
            // TLS: TlsListener has no pre-handshake predicate hook, so the
            // predicate (the simultaneous-connect tiebreak this node installs)
            // CANNOT be applied here and is discarded. The tiebreak is instead
            // applied post-accept in `accept_pending`, which consults the same
            // `pending_outbounds` set and refuses the just-completed inbound
            // when our name is lexicographically greater.
            //
            // For any other caller: DO NOT rely on `set_accept_predicate` for a
            // TLS listener -- arbitrary post-accept predicates would require
            // restructuring the TLS accept path; see
            // docs/crates/dreamvm-core-actor.md.
            Self::Tls(_, _) => {
                let _ = predicate;
            }
        }
    }
}

/// Internal error type for `NodeListener::accept_with_timeout`.
///
/// Bridges the plaintext `DistBlockingError` and TLS `TlsDistBlockingError`
/// so `accept_pending` can pattern-match on the common timeout / too-many-
/// handshakes sentinels regardless of transport.
enum NodeListenerError {
    Plain(DistBlockingError),
    Tls(TlsDistBlockingError),
}

impl NodeListenerError {
    fn is_timeout(&self) -> bool {
        matches!(
            self,
            Self::Plain(DistBlockingError::Timeout { .. })
                | Self::Tls(TlsDistBlockingError::Timeout { .. })
        )
    }

    fn is_too_many_pending(&self) -> bool {
        matches!(
            self,
            Self::Plain(DistBlockingError::TooManyPendingHandshakes { .. })
        )
    }

    /// Unwrap the transport-bridging enum back into the concrete typed error
    /// for `NodeEvent::InboundHandshakeFailed`.
    ///
    /// The bridge exists only so `accept_pending` can pattern-match the
    /// timeout / too-many-handshakes sentinels across transports; it is
    /// private, so leaving it in the error chain would give a downcasting
    /// consumer an opaque layer to step over. Handing back the public
    /// `DistBlockingError` / `TlsDistBlockingError` makes
    /// `downcast_ref` work on the event's error directly.
    fn into_source(self) -> Arc<dyn std::error::Error + Send + Sync + 'static> {
        match self {
            Self::Plain(e) => Arc::new(e),
            Self::Tls(e) => Arc::new(e),
        }
    }
}

/// Accept one TLS connection, blocking for at most `timeout`.
///
/// Delegates to [`TlsListener::accept_with_timeout`], which was added to
/// `erly-erldist-tls-blocking` to expose the same non-blocking TCP poll loop
/// used by `DistListener::accept_with_timeout`. The node's 1 ms budget-slice
/// loop works identically for both transports.
fn accept_tls_with_timeout(
    listener: &mut TlsListener,
    timeout: Duration,
) -> Result<TlsDistConnection, TlsDistBlockingError> {
    listener.accept_with_timeout(timeout)
}

/// A Rust-side BEAM distribution node.
///
/// Owns the TCP listener, EPMD registration (via the held listener), and a
/// shared `NodeCore` (behind `Rc<RefCell<>>`) that holds the process
/// registry, named-process registry, the peer registry, the mailbox manager,
/// and the link and monitor registries. Drive the node's lifecycle via
/// [`Node::poll`].
///
/// The split between `Node` (listener / EPMD / lifecycle) and the shared
/// `NodeCore` (routing + registries) exists so that Node-hosted client
/// state machines (the `Node::start_<family>_blocking` constructors) can
/// share access to the routing machinery through an internal
/// [`NodePeerHandle`] without exclusively borrowing the whole `Node`. The
/// `Rc<RefCell<>>` makes `Node` `!Send`, matching BEAM's single-threaded-
/// per-node model.
pub struct Node {
    /// Cached for the [`Node::name`] accessor; the authoritative copy used by
    /// routing lives on [`NodeCore`]. Immutable after construction.
    name: NodeName,
    /// Cached for the [`Node::creation`] accessor; mirrors [`NodeCore`].
    /// Immutable after construction.
    creation: u32,
    dflags: DFlags,
    cookie: String,
    listener: NodeListener,
    epmd_opts: erly_epmd::blocking::ConnectOptions,
    /// Operator-configured net tick time, used when building `ConnectOptions`
    /// and `AcceptOptions` for each new connection. Mirrors `NodeConfig::net_ticktime`.
    net_ticktime: Duration,
    /// Peers we have an outbound handshake in flight to.
    ///
    /// Populated by [`Node::connect`] / [`Node::connect_at_addr`] before the
    /// blocking handshake starts, cleared after it returns (success or
    /// failure). Shared with the listener's accept predicate so that an
    /// inbound arrival for a peer we are dialling triggers the OTP
    /// simultaneous-connect tiebreak rather than a blind "second arrival
    /// displaces first."
    ///
    /// The OTP behaviour being modelled lives in `net_kernel.erl:1500-1542`.
    pending_outbounds: Arc<Mutex<HashSet<NodeName>>>,
    /// TLS outbound connect configuration. `Some` when the node uses TLS
    /// distribution; `None` for plaintext. Held behind `Arc` because
    /// `TlsConnectOptions` contains `Arc<dyn ...>` fields and is not `Clone`.
    /// All `connect` / `connect_at_addr` calls share the same config via the
    /// `Arc`. See [`NodeConfig::tls_connect`].
    tls_connect: Option<Arc<erly_erldist_tls_blocking::TlsConnectOptions>>,
    /// Auto-refuse timeout from `NodeConfig::spawn_defer_timeout`. `None`
    /// preserves the historic "hang the peer" behaviour (no auto-refuse).
    spawn_defer_timeout: Option<Duration>,
    /// Wall-clock deadline for the next spawn-defer sweep. Only present when
    /// `spawn_defer_timeout` is `Some`. The sweep iterates
    /// `pending_spawn_requests` at most once per `timeout/4` to avoid
    /// burning CPU on every tight-loop poll cycle.
    next_spawn_defer_sweep: Option<Instant>,
    /// Shared routing + registry state. Held behind `Rc<RefCell<>>` so a
    /// Node-hosted client adapter can drive the same routing target as
    /// [`Node::poll`] without a `&mut Node` borrow spanning the client's
    /// lifetime. Single-threaded: each `borrow_mut` is a discrete scope that
    /// never spans a blocking socket call.
    core: Rc<RefCell<NodeCore>>,
}

/// Shared routing and registry state for a [`Node`].
///
/// Holds everything the dist-event router and the public message-passing API
/// touch: the process / named / peer registries, the mailbox manager, the
/// link and monitor registries, and the installed handlers. Both
/// [`Node::poll`] and a Node-hosted client's adapter drive this core; the
/// split keeps the caller-facing `Node` API ergonomic while letting an
/// internal handle share access.
pub(crate) struct NodeCore {
    name: NodeName,
    name_atom: Atom,
    creation: u32,
    mode: NodeMode,
    peer_registry: PeerRegistry,
    process_registry: ProcessRegistry,
    named_processes: NamedProcessRegistry,
    pending_events: VecDeque<NodeEvent>,
    mailbox_manager: MailboxManager,
    mailbox_overflow_default: MailboxOverflowPolicy,
    link_registry: LinkRegistry,
    monitor_registry: MonitorRegistry,
    /// Inbound `SPAWN_REQUEST`s the node has surfaced as
    /// [`NodeEvent::SpawnRequest`] and is awaiting a reply for, keyed by request
    /// ref. `reply_spawn_request` consumes the entry to dispatch the
    /// `SPAWN_REPLY`. There is no synchronous spawn handler; every request is
    /// surfaced to the caller's event loop.
    pending_spawn_requests: HashMap<Ref, SpawnRequestHandle>,
    global_strategy: GlobalStrategy,
    net_kernel_strategy: NetKernelStrategy,
    system_message_handler: Option<Arc<dyn SystemMessageHandler>>,
}

/// The synthetic `Closed` event a hosted client's poll returns when its peer
/// connection is gone or has failed. The `Rpc` turns any `Closed` into
/// `Status::Unknown` (NodeDown) regardless of the reason payload; the precise
/// cause is reported on the Node's caller-facing `PeerDisconnected` event.
fn client_closed() -> DistEvent {
    DistEvent::Closed {
        reason: erly_erldist::NodeDownReason::ConnectionClosed,
    }
}

impl Node {
    /// Start a listening dist node from `config`.
    ///
    /// Validates the config, binds the TCP listener, registers with EPMD, and
    /// returns a ready `Node`. The EPMD registration is kept alive by the
    /// internal listener; dropping the `Node` (via [`Node::shutdown`])
    /// deregisters it.
    ///
    /// When `config.tls` is `Some`, a TLS listener is bound instead of a
    /// plaintext listener. All inbound connections use TLS; the node registers
    /// with EPMD exactly as in the plaintext path (OTP's `proto_dist` is
    /// node-wide and homogeneous). The design uses an enum-over-generics
    /// listener (plaintext or TLS) and performs EPMD registration on the Node
    /// side when TLS is enabled, so the registration lifetime matches the
    /// listener's.
    pub fn start(mut config: NodeConfig) -> Result<Self, NodeError> {
        config.validate()?;
        let identity = make_handshake_identity(&config);
        if let Some(tls_opts) = config.tls.take() {
            // TLS path: TlsListener::bind does not register with EPMD; the
            // node registers itself here so the registration lifetime matches
            // the listener's. See erly-erldist-blocking::bind (listener.rs)
            // for the plaintext equivalent.
            let listener =
                TlsListener::bind(config.bind, identity, config.cookie.clone(), tls_opts).map_err(
                    |e| NodeError::BindFailed {
                        addr: config.bind,
                        source: Box::new(e),
                    },
                )?;
            let actual_port = listener.local_addr().port();
            let req = erly_epmd::blocking::RegisterRequest::new(
                config.name.name().to_owned(),
                actual_port,
            );
            let epmd_reg = erly_epmd::blocking::register(&req, &config.epmd).map_err(|e| {
                NodeError::BindFailed {
                    addr: config.bind,
                    source: Box::new(e),
                }
            })?;
            Self::from_parts(config, NodeListener::Tls(listener, Some(epmd_reg)))
        } else {
            let accept_opts = AcceptOptions {
                epmd: config.epmd.clone(),
                tick: erly_erldist_blocking::TickConfig {
                    net_ticktime: config.net_ticktime,
                    ..erly_erldist_blocking::TickConfig::default()
                },
                ..AcceptOptions::default()
            };
            let listener = bind(config.bind, identity, config.cookie.clone(), accept_opts)
                .map_err(map_bind_error)?;
            Self::from_parts(config, NodeListener::Epmd(listener))
        }
    }

    /// Test helper: bind the TCP listener without EPMD registration.
    ///
    /// Use this in unit tests that need an acceptor without a running EPMD
    /// daemon. Production code always uses [`Node::start`].
    ///
    /// When `config.tls` is `Some`, a TLS listener is bound without EPMD
    /// registration (the `None` arm of the `Tls` variant). Tests use
    /// [`connect_at`][erly_erldist_tls_blocking::connect_at] to bypass EPMD
    /// lookup and connect directly by address.
    #[doc(hidden)]
    pub fn start_no_epmd(mut config: NodeConfig) -> Result<Self, NodeError> {
        config.validate()?;
        let identity = make_handshake_identity(&config);
        if let Some(tls_opts) = config.tls.take() {
            let listener =
                TlsListener::bind(config.bind, identity, config.cookie.clone(), tls_opts).map_err(
                    |e| NodeError::BindFailed {
                        addr: config.bind,
                        source: Box::new(e),
                    },
                )?;
            // No EPMD registration in the test path.
            Self::from_parts(config, NodeListener::Tls(listener, None))
        } else {
            let listener = bind_without_epmd(
                config.bind,
                identity,
                config.cookie.clone(),
                AcceptOptions {
                    tick: erly_erldist_blocking::TickConfig {
                        net_ticktime: config.net_ticktime,
                        ..erly_erldist_blocking::TickConfig::default()
                    },
                    ..AcceptOptions::default()
                },
            )
            .map_err(map_bind_error)?;
            Self::from_parts(config, NodeListener::NoEpmd(listener))
        }
    }

    fn from_parts(config: NodeConfig, mut listener: NodeListener) -> Result<Self, NodeError> {
        let dflags = mode_dflags(config.mode);
        let node_atom = Atom::from_utf8(config.name.as_str().as_bytes())
            .expect("NodeName::parse already validated UTF-8");
        let process_registry = ProcessRegistry::new(node_atom.clone(), config.creation);
        let pending_outbounds: Arc<Mutex<HashSet<NodeName>>> = Arc::new(Mutex::new(HashSet::new()));
        listener.set_accept_predicate(make_accept_predicate(
            config.name.clone(),
            Arc::clone(&pending_outbounds),
        ));
        let core = NodeCore {
            name: config.name.clone(),
            name_atom: node_atom.clone(),
            creation: config.creation,
            mode: config.mode,
            peer_registry: PeerRegistry::new(),
            process_registry,
            named_processes: NamedProcessRegistry::new(),
            pending_events: VecDeque::new(),
            mailbox_manager: MailboxManager::new(),
            mailbox_overflow_default: config.mailbox_overflow_default,
            link_registry: LinkRegistry::new(),
            monitor_registry: MonitorRegistry::new(),
            pending_spawn_requests: HashMap::new(),
            global_strategy: config.global_strategy,
            net_kernel_strategy: config.net_kernel_strategy,
            system_message_handler: config.system_message_handler.map(Arc::from),
        };
        Ok(Self {
            name: config.name,
            creation: config.creation,
            dflags,
            cookie: config.cookie,
            listener,
            epmd_opts: config.epmd,
            net_ticktime: config.net_ticktime,
            pending_outbounds,
            tls_connect: config.tls_connect.map(Arc::new),
            spawn_defer_timeout: config.spawn_defer_timeout,
            next_spawn_defer_sweep: None,
            core: Rc::new(RefCell::new(core)),
        })
    }

    /// The fully-qualified node name.
    pub fn name(&self) -> &NodeName {
        &self.name
    }

    /// The creation counter for this node instance.
    pub fn creation(&self) -> u32 {
        self.creation
    }

    /// The bound TCP address, including the OS-assigned port when port 0 was
    /// requested.
    pub fn listen_addr(&self) -> SocketAddr {
        self.listener.local_addr()
    }

    /// Allocate a fresh local pid from this node's process registry.
    ///
    /// The pid is **unsubscribed** -- no mailbox slot is created. Use
    /// [`subscribe`] to attach a mailbox before exercising APIs that
    /// require liveness (e.g. [`register_name`], which now rejects a
    /// dead/unsubscribed pid per OTP `register/2`). For the common
    /// "spawn a process with a mailbox" use case, prefer
    /// [`spawn_local`] or [`spawn_local_named`], which atomically
    /// allocate the pid and attach the mailbox.
    ///
    /// [`subscribe`]: Self::subscribe
    /// [`register_name`]: Self::register_name
    /// [`spawn_local`]: Self::spawn_local
    /// [`spawn_local_named`]: Self::spawn_local_named
    pub fn local_pid(&mut self) -> Pid {
        self.core.borrow_mut().local_pid()
    }

    /// Allocate a fresh local reference from this node's process registry.
    pub fn local_ref(&mut self) -> Ref {
        self.core.borrow_mut().local_ref()
    }

    /// Register a name -> pid mapping.
    ///
    /// Fails with `NodeError::NameAlreadyRegistered` if the name is taken.
    pub fn register_name(&mut self, name: Atom, pid: Pid) -> Result<(), NodeError> {
        self.core.borrow_mut().register_name(name, pid)
    }

    /// Remove a name -> pid mapping.
    ///
    /// Fails with `NodeError::NameNotRegistered` if the name is absent.
    pub fn unregister_name(&mut self, name: Atom) -> Result<(), NodeError> {
        self.core.borrow_mut().unregister_name(name)
    }

    /// Look up the pid registered under `name`.
    pub fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.core.borrow().whereis(name)
    }

    /// All currently-registered names, sorted alphabetically.
    pub fn registered_names(&self) -> Vec<Atom> {
        self.core.borrow().registered_names()
    }

    /// All currently-connected peer names, sorted alphabetically.
    pub fn peers(&self) -> Vec<NodeName> {
        self.core.borrow().peers()
    }

    /// Number of currently-connected peers.
    pub fn peer_count(&self) -> usize {
        self.core.borrow().peer_count()
    }

    // -----------------------------------------------------------------------
    // Pid identity and liveness
    // -----------------------------------------------------------------------

    /// Whether `pid` was issued by THIS node incarnation.
    ///
    /// Both the node atom AND the creation counter must match. A pid carrying
    /// this node's name but a different `creation` (a previous incarnation, or
    /// a different node instance that happens to share the same name@host) is
    /// NOT local -- it must route via distribution.
    ///
    /// This is a read-only operation: it never mutates node state.
    pub fn is_local_pid(&self, pid: &Pid) -> bool {
        self.core.borrow().is_local_pid(pid)
    }

    /// Whether `pid` refers to a live process from this node's perspective.
    ///
    /// This is erly's analog of OTP's `is_process_alive/1`. For a LOCAL pid
    /// (see [`is_local_pid`](Self::is_local_pid)), returns whether it currently has a subscribed
    /// mailbox. For a REMOTE pid, returns `true`: liveness is the owning
    /// node's responsibility. OTP's `global:where/1` returns remote pids
    /// without a liveness check (`global.erl:2070-2082`).
    ///
    /// NOTE: erly models a live local process as one with a subscribed
    /// mailbox. A local pid that was allocated (via [`local_pid`](Self::local_pid)) but never
    /// subscribed reads as not alive.
    ///
    /// This is a read-only operation: it never mutates node state.
    pub fn is_process_alive(&self, pid: &Pid) -> bool {
        self.core.borrow().is_process_alive(pid)
    }

    // -----------------------------------------------------------------------
    // Mailbox subscribe
    // -----------------------------------------------------------------------

    /// Subscribe to messages for `pid`, using the node's default overflow policy.
    ///
    /// # Errors
    ///
    /// - `NodeError::PidNotLocal` -- `pid` does not belong to this node
    ///   (different node atom or stale incarnation; see [`is_local_pid`]).
    /// - `NodeError::AlreadySubscribed` -- `pid` already has a live mailbox
    ///   slot. OTP fidelity: a process's mailbox lives once, from spawn to
    ///   death. Re-subscribing would orphan the prior `Mailbox` handle.
    ///
    /// [`is_local_pid`]: Self::is_local_pid
    pub fn subscribe(&mut self, pid: Pid) -> Result<Mailbox, NodeError> {
        self.core.borrow_mut().subscribe(pid)
    }

    /// Subscribe to messages for `pid` with a specific overflow `policy`.
    ///
    /// # Errors
    ///
    /// - `NodeError::PidNotLocal` -- `pid` does not belong to this node.
    /// - `NodeError::AlreadySubscribed` -- `pid` already has a live mailbox slot.
    pub fn subscribe_with_policy(
        &mut self,
        pid: Pid,
        policy: MailboxOverflowPolicy,
    ) -> Result<Mailbox, NodeError> {
        self.core.borrow_mut().subscribe_with_policy(pid, policy)
    }

    /// Subscribe to messages for `pid` with fully-specified `options`.
    ///
    /// # Errors
    ///
    /// - `NodeError::PidNotLocal` -- `pid` does not belong to this node.
    /// - `NodeError::AlreadySubscribed` -- `pid` already has a live mailbox slot.
    pub fn subscribe_with_options(
        &mut self,
        pid: Pid,
        options: MailboxOptions,
    ) -> Result<Mailbox, NodeError> {
        self.core.borrow_mut().subscribe_with_options(pid, options)
    }

    /// Allocate a local pid and subscribe its mailbox with `options`.
    ///
    /// The unnamed counterpart of [`spawn_local_named`](Self::spawn_local_named):
    /// it allocates a fresh local pid (always local by construction) and
    /// subscribes a mailbox for it, but does not register a name. It therefore
    /// cannot fail -- `NodeError::NameAlreadyRegistered` is the only failure
    /// `spawn_local_named` adds -- and returns the `(Pid, Mailbox)` tuple
    /// directly. This is the operation the `NodeSubstrate::spawn_local` trait
    /// method maps onto.
    pub fn spawn_local(&mut self, options: MailboxOptions) -> (Pid, Mailbox) {
        let pid = self.local_pid();
        // The pid was just allocated by this node, so it is local by
        // construction AND freshly allocated (never previously subscribed):
        // neither `PidNotLocal` nor `AlreadySubscribed` can occur here.
        let mailbox = self
            .subscribe_with_options(pid.clone(), options)
            .expect("freshly allocated local pid is always local and never already subscribed");
        (pid, mailbox)
    }

    /// Allocate a local pid, subscribe its mailbox, and register it under
    /// `name` -- atomically from the caller's perspective.
    ///
    /// The three operations happen in a single `&mut self` borrow with no gap
    /// between allocation and registration, so no peer can race a
    /// `gen_server:call` to the name before the mailbox is live.
    ///
    /// Fails with `NodeError::NameAlreadyRegistered` if the name is taken.
    ///
    /// # Use by host crates
    ///
    /// `erly-genserver-blocking::spawn_genserver` and
    /// `erly-supervisor-host-blocking::start_child` use this to establish
    /// the pid + mailbox + name in one step before returning to the caller.
    pub fn spawn_local_named(
        &mut self,
        name: Atom,
        options: MailboxOptions,
    ) -> Result<(Pid, Mailbox), NodeError> {
        self.core.borrow_mut().spawn_local_named(name, options)
    }

    /// Terminate a process this node spawned locally, freeing its per-process
    /// resources: unregister any name it held, fire exit signals to linked
    /// pids and DOWN to monitoring processes, demonitor what it monitored, and
    /// unsubscribe its mailbox slot.
    ///
    /// This is the teardown counterpart to [`Self::spawn_local_named`]. A host
    /// crate that spawns a process and then fails to bring it fully up -- e.g.
    /// `erly-genserver-blocking::spawn_genserver` when `G::init` returns `Err`
    /// -- calls this so the mailbox slot does not leak. It mirrors OTP, where a
    /// failed `gen_server:init_it/6` unregisters the name and exits the process
    /// (`gen_server.erl:2249-2272`), and process exit frees the mailbox.
    ///
    /// A no-op for a pid this node never subscribed (foreign or already torn
    /// down): the underlying registries tolerate absent entries.
    pub fn terminate_local(&mut self, pid: &Pid) {
        self.core.borrow_mut().terminate_local(pid);
    }

    // -----------------------------------------------------------------------
    // Send
    // -----------------------------------------------------------------------

    /// Send `message` to `target`.
    ///
    /// Fire-and-forget semantics matching OTP's `!`: disconnected peers and
    /// dead local pids silently drop the message and return `Ok(())`. The one
    /// exception is `SendTarget::LocalName` when the name is not registered,
    /// which returns `Err(NodeError::NameNotRegistered)`.
    ///
    /// For a remote pid the wire op tracks the peer's negotiated flags:
    /// `DistMessage::SendSender` (`DOP_SEND_SENDER`, op 22) when the peer set
    /// `DFLAG_SEND_SENDER`, otherwise the legacy `DistMessage::Send`.
    pub fn send(&mut self, target: SendTarget, message: Term) -> Result<(), NodeError> {
        self.core.borrow_mut().send(target, message)
    }

    // -----------------------------------------------------------------------
    // gen:call reply
    // -----------------------------------------------------------------------

    /// Reply to a decoded `'$gen_call'` envelope.
    ///
    /// Routes via `AliasSend` for the OTP 24+ alias path or `Send` with the
    /// bare monitor ref wrapped in a 2-tuple for the legacy path. On the
    /// legacy path the send honours `DFLAG_SEND_SENDER`, emitting
    /// `SendSender` (op 22) when the peer negotiated it.
    pub fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: Term,
    ) -> Result<(), NodeError> {
        self.core.borrow_mut().reply_gen_call(envelope, reply)
    }

    /// Reply to a stashed inbound `SPAWN_REQUEST`, identified by its request ref.
    ///
    /// Dispatches the `SPAWN_REPLY` (accept with the spawned pid, or refuse) to
    /// the requesting peer and consumes the stashed reply context. Replying to
    /// an unknown ref (already replied, or never requested) is a no-op. Replies
    /// to a [`NodeEvent::SpawnRequest`] surfaced from a previous `poll`.
    pub fn reply_spawn_request(
        &mut self,
        request_ref: &Ref,
        response: SpawnResponse,
    ) -> Result<(), NodeError> {
        self.core
            .borrow_mut()
            .reply_spawn_request(request_ref, response)
    }

    // -----------------------------------------------------------------------
    // Links
    // -----------------------------------------------------------------------

    /// Establish a link from `from` to `to`.
    ///
    /// For local-to-remote links, sends `DistMessage::Link` to the peer and
    /// records in the link registry. For local-to-local links, the target must
    /// be a pid issued by this node, including mailbox-less hosted process
    /// identities. Same-node pids that were never issued fail with
    /// `ProcessNotAlive`.
    pub fn link(&mut self, from: Pid, to: LinkTarget) -> Result<(), NodeError> {
        self.core.borrow_mut().link(from, to)
    }

    /// Remove a link from `from` to `to`.
    ///
    /// For remote targets, sends `DistMessage::UnlinkId` to the peer and
    /// removes from the registry immediately (v0.1: no ack wait).
    pub fn unlink(&mut self, from: Pid, to: LinkTarget) -> Result<(), NodeError> {
        self.core.borrow_mut().unlink(from, to)
    }

    // -----------------------------------------------------------------------
    // Monitors
    // -----------------------------------------------------------------------

    /// Establish a monitor from `from` to `target`.
    ///
    /// Allocates a fresh local reference, sends `DistMessage::MonitorP` if the
    /// target is on a peer, records in the monitor registry, and returns the
    /// reference.
    ///
    /// For monitoring a registered name on a remote peer node use
    /// [`Node::monitor_named`] so the target node is recorded and the monitor
    /// can fire DOWN with reason `noconnection` when that peer disconnects.
    pub fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, NodeError> {
        self.core.borrow_mut().monitor(from, target)
    }

    /// Establish a monitor from `from` to the registered name `name` on the
    /// peer node `target_node`.
    ///
    /// Equivalent to `erlang:monitor(process, {Name, TargetNode})`. Sends
    /// `DistMessage::MonitorP` to `target_node` if it is currently connected,
    /// records the monitor with the target node so `on_peer_disconnect` can
    /// fire `DOWN noconnection` when `target_node` disconnects.
    ///
    /// If `target_node` is not currently connected, the monitor is recorded
    /// locally; a `DOWN noconnection` will fire if `target_node` later connects
    /// and disconnects, but a DOWN for "node was already not connected" is not
    /// generated automatically at registration time (fire-and-check is the
    /// caller's responsibility).
    pub fn monitor_named(
        &mut self,
        from: Pid,
        name: erly_symbols::Atom,
        target_node: erly_symbols::NodeName,
    ) -> Result<Ref, NodeError> {
        self.core
            .borrow_mut()
            .monitor_named(from, name, target_node)
    }

    /// Remove a monitor.
    ///
    /// Sends `DistMessage::DemonitorP` if the target was on a peer.
    pub fn demonitor(&mut self, from: Pid, ref_: Ref) -> Result<(), NodeError> {
        self.core.borrow_mut().demonitor(from, ref_)
    }

    // -----------------------------------------------------------------------
    // Exit signal
    // -----------------------------------------------------------------------

    /// Send an exit signal to `to`.
    ///
    /// For a local subscribed pid: if `trap_exit = true`, deliver as
    /// `MailboxEvent::Exit`; otherwise dead-letter the subscription and
    /// propagate EXIT to all linked peers.
    ///
    /// For a remote pid: sends the EXIT2 signal -- `DistMessage::PayloadExit2`
    /// when the peer negotiated `DFLAG_EXIT_PAYLOAD`, otherwise the legacy
    /// `DistMessage::Exit2`.
    pub fn exit(&mut self, to: Pid, reason: Term) -> Result<(), NodeError> {
        self.core.borrow_mut().exit(to, reason)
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
    /// mailbox message and stays alive -- the per-signal NORMAL_KILLS flag
    /// only applies on the non-trapping arm (`erl_proc_sig_queue.c:4758-4763`).
    ///
    /// `self_pid` must be a local pid (the substrate's idea of the caller
    /// exiting itself). Returns [`NodeError::PidNotLocal`] otherwise.
    /// For exit signals from one process to another, use [`Node::exit`].
    pub fn exit_self(&mut self, self_pid: Pid, reason: Term) -> Result<(), NodeError> {
        self.core.borrow_mut().exit_self(self_pid, reason)
    }
}

impl NodeCore {
    /// Allocate a fresh local pid from the process registry.
    pub(crate) fn local_pid(&mut self) -> Pid {
        self.process_registry.allocate_pid()
    }

    /// Allocate a fresh local reference from the process registry.
    pub(crate) fn local_ref(&mut self) -> Ref {
        self.process_registry.allocate_ref()
    }

    /// Allocate a fresh local pid and its mailbox for a Node-hosted client.
    ///
    /// Composite over the process registry (allocate a pid) and the mailbox
    /// manager (create its slot), so it lives on `NodeCore` rather than on
    /// `ProcessRegistry` alone. Used by the `Node::start_<family>_blocking`
    /// constructors; the returned `Mailbox` is the caller's `recv` handle.
    pub(crate) fn allocate_client_pid(&mut self) -> (Pid, Mailbox) {
        let pid = self.process_registry.allocate_pid();
        let options = MailboxOptions {
            policy: self.mailbox_overflow_default.clone(),
            trap_exit: false,
        };
        let (_, mailbox) = self.mailbox_manager.subscribe(pid.clone(), options);
        (pid, mailbox)
    }

    /// Allocate a fresh local pid, subscribe a mailbox for it, and register it
    /// under `name` -- all in a single `&mut self` call with no gap between
    /// allocation and registration.
    ///
    /// This is the "spawn-and-register-atomic" primitive that host crates
    /// (`erly-genserver-blocking`, `erly-supervisor-host-blocking`) need so that
    /// no peer can race a `gen_server:call` to the named pid before the mailbox
    /// is live. On a single-threaded `Node` (`!Send`, `Rc<RefCell<NodeCore>>`)
    /// the three steps are already sequentially consistent; the method exists to
    /// make the intent explicit and to keep the interface minimal.
    ///
    /// Fails with `NodeError::InvalidName` if `name` is `undefined` (OTP's "no
    /// name" sentinel; matches `register/2` in `register.c::erts_register_name`)
    /// or with `NodeError::NameAlreadyRegistered` if the name is taken. Both
    /// checks happen *before* allocation so a rejected call does not leak a
    /// pid + mailbox slot. The locality and liveness rules `register_name`
    /// enforces are vacuous here -- a freshly allocated local pid satisfies
    /// them by construction.
    pub(crate) fn spawn_local_named(
        &mut self,
        name: Atom,
        options: MailboxOptions,
    ) -> Result<(Pid, Mailbox), NodeError> {
        if name.as_str() == "undefined" {
            return Err(NodeError::InvalidName);
        }
        if let Some(current) = self.named_processes.whereis(&name) {
            return Err(NodeError::NameAlreadyRegistered { name, current });
        }
        let pid = self.process_registry.allocate_pid();
        let (_, mailbox) = self.mailbox_manager.subscribe(pid.clone(), options);
        self.named_processes.register_name(name, pid.clone())?;
        Ok((pid, mailbox))
    }

    pub(crate) fn register_name(&mut self, name: Atom, pid: Pid) -> Result<(), NodeError> {
        // OTP `erlang:register/2` (`register.c::erts_register_name`) rejects
        // with `badarg` for: `undefined` as the name (it is OTP's "no name"
        // sentinel that `whereis/1` returns to signal absence); a non-local
        // pid; a dead pid (no live process); or a pid that already holds
        // another name. Enforce all four in OTP order before delegating to
        // the registry's name-collision check.
        if name.as_str() == "undefined" {
            return Err(NodeError::InvalidName);
        }
        if !self.is_local_pid(&pid) {
            return Err(NodeError::PidNotLocal { pid });
        }
        if !self.is_process_alive(&pid) {
            return Err(NodeError::ProcessNotAlive { pid });
        }
        if let Some(existing) = self.named_processes.find_name_for_pid(&pid) {
            return Err(NodeError::PidAlreadyRegistered { pid, existing });
        }
        self.named_processes.register_name(name, pid)
    }

    pub(crate) fn unregister_name(&mut self, name: Atom) -> Result<(), NodeError> {
        self.named_processes.unregister_name(name)
    }

    pub(crate) fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.named_processes.whereis(name)
    }

    pub(crate) fn registered_names(&self) -> Vec<Atom> {
        self.named_processes.registered_names()
    }

    pub(crate) fn peers(&self) -> Vec<NodeName> {
        self.peer_registry.names_sorted()
    }

    pub(crate) fn peer_count(&self) -> usize {
        self.peer_registry.len()
    }

    pub(crate) fn subscribe(&mut self, pid: Pid) -> Result<Mailbox, NodeError> {
        if !self.is_local_pid(&pid) {
            return Err(NodeError::PidNotLocal { pid });
        }
        if self.mailbox_manager.is_subscribed(&pid) {
            return Err(NodeError::AlreadySubscribed { pid });
        }
        let policy = self.mailbox_overflow_default.clone();
        let options = MailboxOptions {
            policy,
            trap_exit: false,
        };
        let (_, handle) = self.mailbox_manager.subscribe(pid, options);
        Ok(handle)
    }

    pub(crate) fn subscribe_with_policy(
        &mut self,
        pid: Pid,
        policy: MailboxOverflowPolicy,
    ) -> Result<Mailbox, NodeError> {
        if !self.is_local_pid(&pid) {
            return Err(NodeError::PidNotLocal { pid });
        }
        if self.mailbox_manager.is_subscribed(&pid) {
            return Err(NodeError::AlreadySubscribed { pid });
        }
        let options = MailboxOptions {
            policy,
            trap_exit: false,
        };
        let (_, handle) = self.mailbox_manager.subscribe(pid, options);
        Ok(handle)
    }

    pub(crate) fn subscribe_with_options(
        &mut self,
        pid: Pid,
        options: MailboxOptions,
    ) -> Result<Mailbox, NodeError> {
        if !self.is_local_pid(&pid) {
            return Err(NodeError::PidNotLocal { pid });
        }
        if self.mailbox_manager.is_subscribed(&pid) {
            return Err(NodeError::AlreadySubscribed { pid });
        }
        let (_, handle) = self.mailbox_manager.subscribe(pid, options);
        Ok(handle)
    }

    pub(crate) fn send(&mut self, target: SendTarget, message: Term) -> Result<(), NodeError> {
        match target {
            SendTarget::LocalPid(pid) => {
                // Push to mailbox if subscribed; silently drop if not.
                let _ = self
                    .mailbox_manager
                    .enqueue(&pid, MailboxEvent::Message(message), None);
                Ok(())
            }
            SendTarget::LocalName(name) => {
                let pid = self
                    .named_processes
                    .whereis(&name)
                    .ok_or(NodeError::NameNotRegistered { name })?;
                let _ = self
                    .mailbox_manager
                    .enqueue(&pid, MailboxEvent::Message(message), None);
                Ok(())
            }
            SendTarget::RemotePid(pid) => {
                if let Some(entry) = self.peer_registry.get_mut_by_atom(pid.node()) {
                    // Mirror OTP `erts_dsig_send_msg` (dist.c:1683-1691): when
                    // the peer negotiated `DFLAG_SEND_SENDER`, emit
                    // `DOP_SEND_SENDER` (op 22) carrying the real sender pid;
                    // otherwise the legacy `DOP_SEND` whose sender slot is the
                    // empty-atom cookie (`am_Empty`). This is a node-level send
                    // with no owning process, so the sender is the node's own
                    // synthetic pid -- the same `from` the sibling RegSend /
                    // AliasSend arms already declare for node-originated sends.
                    let msg = if entry.dflags.contains(DFlag::SendSender) {
                        let from = self.process_registry.peek_or_synthetic_pid();
                        DistMessage::SendSender {
                            from,
                            to: pid,
                            message,
                            trace_token: None,
                        }
                    } else {
                        DistMessage::Send {
                            to: pid,
                            message,
                            trace_token: None,
                        }
                    };
                    let _ = entry.connection.send(msg);
                }
                // If no peer or no node name: silently drop per Send semantics.
                Ok(())
            }
            SendTarget::RemoteName { node, name } => {
                if let Some(entry) = self.peer_registry.get_mut(&node) {
                    let self_pid = self.process_registry.peek_or_synthetic_pid();
                    let msg = DistMessage::RegSend {
                        from: self_pid,
                        to_name: name,
                        message,
                        trace_token: None,
                    };
                    let _ = entry.connection.send(msg);
                }
                // If no peer: silently drop.
                Ok(())
            }
            SendTarget::AliasRef {
                peer_node,
                alias_ref,
            } => {
                if let Some(entry) = self.peer_registry.get_mut(&peer_node) {
                    let self_pid = self.process_registry.peek_or_synthetic_pid();
                    let msg = DistMessage::AliasSend {
                        from: self_pid,
                        alias: alias_ref,
                        message,
                        trace_token: None,
                    };
                    let _ = entry.connection.send(msg);
                }
                // If no peer: silently drop.
                Ok(())
            }
        }
    }

    pub(crate) fn reply_gen_call(
        &mut self,
        envelope: &GenCallEnvelope,
        reply: Term,
    ) -> Result<(), NodeError> {
        match &envelope.tag {
            GenCallTag::Mref(mref) => {
                // Legacy path: Send { to: from_pid, message: {mref, reply} }
                let reply_msg = Term::Tuple(vec![Term::Reference(mref.clone()), reply]);
                if let Some(entry) = self.peer_registry.get_mut_by_atom(envelope.from_pid.node()) {
                    // The Mref reply is a normal message send, so it honours
                    // `DFLAG_SEND_SENDER` just like `send` above (OTP
                    // erts_dsig_send_msg, dist.c:1683-1691). The sender is the
                    // node's own synthetic pid, matching the AliasSend arm's
                    // `from`.
                    let msg = if entry.dflags.contains(DFlag::SendSender) {
                        let from = self.process_registry.peek_or_synthetic_pid();
                        DistMessage::SendSender {
                            from,
                            to: envelope.from_pid.clone(),
                            message: reply_msg,
                            trace_token: None,
                        }
                    } else {
                        DistMessage::Send {
                            to: envelope.from_pid.clone(),
                            message: reply_msg,
                            trace_token: None,
                        }
                    };
                    entry
                        .connection
                        .send(msg)
                        .map_err(|e| NodeError::DispatchFailed { reason: e })?;
                }
                Ok(())
            }
            GenCallTag::Alias {
                alias_ref,
                reply_tag,
            } => {
                // Alias path: route by the nested alias ref and echo the
                // complete received tag. The latter differs for
                // gen_server:multi_call/4.
                let reply_msg = Term::Tuple(vec![reply_tag.clone(), reply]);
                if let Some(entry) = self.peer_registry.get_mut_by_atom(envelope.from_pid.node()) {
                    let self_pid = self.process_registry.peek_or_synthetic_pid();
                    let msg = DistMessage::AliasSend {
                        from: self_pid,
                        alias: alias_ref.clone(),
                        message: reply_msg,
                        trace_token: None,
                    };
                    entry
                        .connection
                        .send(msg)
                        .map_err(|e| NodeError::DispatchFailed { reason: e })?;
                }
                Ok(())
            }
        }
    }

    pub(crate) fn link(&mut self, from: Pid, to: LinkTarget) -> Result<(), NodeError> {
        match to {
            LinkTarget::LocalPid(to_pid) => {
                if !self.is_local_pid(&to_pid) {
                    return Err(NodeError::PidNotLocal { pid: to_pid });
                }
                if !self.process_registry.has_allocated_pid(&to_pid) {
                    return Err(NodeError::ProcessNotAlive { pid: to_pid });
                }
                self.link_registry.add(from, to_pid);
                Ok(())
            }
            LinkTarget::RemotePid(to_pid) => {
                if let Some(entry) = self.peer_registry.get_mut_by_atom(to_pid.node()) {
                    let msg = DistMessage::Link {
                        from: from.clone(),
                        to: to_pid.clone(),
                    };
                    entry
                        .connection
                        .send(msg)
                        .map_err(|e| NodeError::DispatchFailed { reason: e })?;
                } else if NodeName::parse(to_pid.node().as_str()).is_err() {
                    return Err(NodeError::PidNotLocal {
                        pid: to_pid.clone(),
                    });
                }
                // Record symmetrically even if peer is absent so we track intent.
                self.link_registry.add(from, to_pid);
                Ok(())
            }
        }
    }

    pub(crate) fn unlink(&mut self, from: Pid, to: LinkTarget) -> Result<(), NodeError> {
        match to {
            LinkTarget::LocalPid(to_pid) => {
                self.link_registry.remove(&from, &to_pid);
                Ok(())
            }
            LinkTarget::RemotePid(to_pid) => {
                let connected = self.peer_registry.contains_atom(to_pid.node());
                if !connected && NodeName::parse(to_pid.node().as_str()).is_err() {
                    return Err(NodeError::PidNotLocal {
                        pid: to_pid.clone(),
                    });
                }
                let id = self.process_registry.next_unlink_id();
                if connected && let Some(entry) = self.peer_registry.get_mut_by_atom(to_pid.node())
                {
                    let msg = DistMessage::UnlinkId {
                        id,
                        from: from.clone(),
                        to: to_pid.clone(),
                    };
                    let _ = entry.connection.send(msg);
                }
                self.link_registry.remove(&from, &to_pid);
                Ok(())
            }
        }
    }

    // -----------------------------------------------------------------------
    // Monitors
    // -----------------------------------------------------------------------

    /// Establish a monitor from `from` to `target`.
    ///
    /// Allocates a fresh local reference, sends `DistMessage::MonitorP` if the
    /// target is on a peer, records in the monitor registry, and returns the
    /// reference.
    ///
    /// Both target shapes fire an immediate `noproc` DOWN and record nothing
    /// when the target does not exist -- a dead or never-known local pid, or
    /// an unregistered name. OTP's `monitor/2` BIF (`bif.c`, the `monitor`
    /// static function) reaches both through the same `local_process:` label:
    /// it creates the monitor, then tries to install it at the target with
    /// `erts_proc_sig_send_monitor`, and when that fails calls
    /// `erts_proc_sig_send_monitor_down(NULL, id, &mdp->u.target, am_noproc)`.
    /// The named form falls into that label via `erts_whereis_name_to_id`
    /// returning `undefined`, which is not an internal pid. OTP's own
    /// origin-side entry is torn down when the caller processes the DOWN, so
    /// "record nothing" is the same observable end state.
    ///
    /// A pid carrying this node's name with a *different* creation -- one
    /// issued by a previous incarnation of this node -- takes the same
    /// immediate-`noproc` path. OTP reaches it through a separate branch
    /// (`bif.c:802-816`: an external pid whose dist entry is
    /// `erts_this_dist_entry`), and the observable result is identical.
    pub(crate) fn monitor(&mut self, from: Pid, target: MonitorTarget) -> Result<Ref, NodeError> {
        let ref_ = self.process_registry.allocate_ref();
        match target {
            MonitorTarget::Pid(to_pid) => {
                if self.is_local_pid(&to_pid) {
                    // A local pid this node has no trace of is dead (or never
                    // existed): no exit can ever reach `fire_monitor_down_*`
                    // for it, so recording the monitor would strand one
                    // permanently unfireable row and hang any caller awaiting
                    // the DOWN. `knows_local_pid` -- not `is_process_alive` --
                    // is the process-table analogue here: it also counts pids
                    // known only through links or monitors (a host-spawned pid
                    // accepted for a SPAWN_REQUEST carries no mailbox but is a
                    // real process), so a live one never gets a fabricated
                    // `noproc`.
                    if !self.knows_local_pid(&to_pid) {
                        self.fire_local_monitor_down(
                            &from,
                            ref_.clone(),
                            MonitorTarget::Pid(to_pid),
                            None,
                            Term::Atom(Atom::known("noproc")),
                        );
                        return Ok(ref_);
                    }
                    // Live local pid: record only, no dist message needed.
                } else if to_pid.node() == &self.name_atom {
                    // This node's name, a different creation: a pid from a
                    // previous incarnation of this node. OTP sees an external
                    // pid whose dist entry is `erts_this_dist_entry` and fires
                    // `noproc` on the spot without any wire traffic
                    // (`bif.c:802-816`). Erly must special-case it too: the
                    // remote branch below would find nothing (our own name is
                    // never in `peer_registry`), send no MONITOR_P, and still
                    // record a row that nothing can ever fire.
                    self.fire_local_monitor_down(
                        &from,
                        ref_.clone(),
                        MonitorTarget::Pid(to_pid),
                        None,
                        Term::Atom(Atom::known("noproc")),
                    );
                    return Ok(ref_);
                } else if !self.peer_registry.contains_atom(to_pid.node()) {
                    // Not connected, and nothing here connects on demand.
                    // Recording the monitor would strand a row nothing can
                    // fire: `on_peer_disconnect` is the only thing that turns
                    // a remote monitor into `noconnection`, and no disconnect
                    // can arrive for a peer that never connected. OTP fires it
                    // on the spot -- `bif.c`'s `remote_process:` label runs
                    // `erts_dsig_prepare`, and on `ERTS_DSIG_PREP_NOT_ALIVE` /
                    // `ERTS_DSIG_PREP_NOT_CONNECTED` calls
                    // `erts_monitor_set_dead_dist` then
                    // `erts_proc_sig_send_monitor_down(..., am_noconnection)`.
                    self.fire_local_monitor_down(
                        &from,
                        ref_.clone(),
                        MonitorTarget::Pid(to_pid),
                        None,
                        Term::Atom(Atom::known("noconnection")),
                    );
                    return Ok(ref_);
                } else if let Some(entry) = self.peer_registry.get_mut_by_atom(to_pid.node()) {
                    let msg = DistMessage::MonitorP {
                        from: from.clone(),
                        to: MonitorTarget::Pid(to_pid.clone()),
                        ref_: ref_.clone(),
                    };
                    entry
                        .connection
                        .send(msg)
                        .map_err(|e| NodeError::DispatchFailed { reason: e })?;
                }
                self.monitor_registry
                    .add(ref_.clone(), from, MonitorTarget::Pid(to_pid));
            }
            MonitorTarget::Name(name) => {
                // `MonitorTarget::Name` on this entry point is always a LOCAL
                // registered name (remote-named monitoring is the off-trait
                // `monitor_named` path). OTP `bif.c` (the `monitor/2` BIF):
                // resolve the name to the target pid at monitor-creation time;
                // if unregistered, fire an immediate `noproc` DOWN to the
                // caller and record nothing. If registered, index the monitor
                // by the resolved pid so a subsequent exit on that pid fires
                // DOWN -- and the DOWN object carries `{Name, node()}`, not
                // the resolved pid, because the monitor is conceptually on the
                // name (`erl_bif_info.c:1810-1814`).
                if let Some(resolved) = self.named_processes.whereis(&name) {
                    self.monitor_registry
                        .add_name_targeted(ref_.clone(), from, name, resolved);
                } else {
                    self.fire_local_monitor_down(
                        &from,
                        ref_.clone(),
                        MonitorTarget::Name(name),
                        None,
                        Term::Atom(Atom::known("noproc")),
                    );
                }
            }
        }
        Ok(ref_)
    }

    /// Deliver a monitor `DOWN` into a local watcher's mailbox.
    ///
    /// The `Object` in the DOWN is built by
    /// [`monitor_target_to_down_target`], so a `Pid` target reports the bare
    /// pid and a `Name` target reports `{Name, node()}` -- the same shape the
    /// resolved-then-exited path produces, keeping the immediate-`noproc`
    /// case in lockstep with it.
    ///
    /// A watcher with no subscribed mailbox drops the DOWN. That matches
    /// OTP's "send the DOWN to the caller's mailbox": a process with no live
    /// mailbox can observe nothing.
    ///
    /// `target_node` is `Some(peer)` for an outbound named-remote monitor,
    /// where the DOWN object is `{Name, Peer}`; `None` when the name lives on
    /// this node and the object uses the local sysname.
    fn fire_local_monitor_down(
        &mut self,
        from: &Pid,
        ref_: Ref,
        target: MonitorTarget,
        target_node: Option<&NodeName>,
        reason: Term,
    ) {
        if !self.mailbox_manager.is_subscribed(from) {
            return;
        }
        let node = target_node.unwrap_or(&self.name);
        let target = monitor_target_to_down_target(&target, node);
        let event = MailboxEvent::MonitorDown {
            ref_,
            target,
            reason,
        };
        let _ = self.mailbox_manager.enqueue(from, event, None);
    }

    /// Establish a monitor from `from` (a local pid) to the registered name
    /// `name` on the peer node `target_node`.
    ///
    /// Sends `MonitorP` to `target_node` if connected, records the monitor with
    /// the target node in `named_target_node` so `on_peer_disconnect` can fire
    /// `DOWN noconnection` when `target_node` disconnects.
    pub(crate) fn monitor_named(
        &mut self,
        from: Pid,
        name: erly_symbols::Atom,
        target_node: NodeName,
    ) -> Result<Ref, NodeError> {
        let ref_ = self.process_registry.allocate_ref();
        let Some(entry) = self.peer_registry.get_mut(&target_node) else {
            // Same reasoning as the remote-pid arm of `monitor`: an
            // unconnected peer can never produce the disconnect that would
            // fire this row, and OTP's `{Name, Node}` form reaches the same
            // `remote_process:` label, so it answers `noconnection` here too.
            self.fire_local_monitor_down(
                &from,
                ref_.clone(),
                MonitorTarget::Name(name),
                Some(&target_node),
                Term::Atom(Atom::known("noconnection")),
            );
            return Ok(ref_);
        };
        let msg = DistMessage::MonitorP {
            from: from.clone(),
            to: MonitorTarget::Name(name.clone()),
            ref_: ref_.clone(),
        };
        entry
            .connection
            .send(msg)
            .map_err(|e| NodeError::DispatchFailed { reason: e })?;
        self.monitor_registry
            .add_named_on_node(ref_.clone(), from, name, target_node);
        Ok(ref_)
    }

    /// Tear down the monitor `ref_` held by `from`.
    ///
    /// OTP sends `DOP_DEMONITOR_P` whether the monitor targeted a remote pid or
    /// a registered name on a remote node (`bif.c:520-585` covers both
    /// `is_external_pid` and `is_node_name_atom` under
    /// `ERTS_MON_TYPE_DIST_PROC`; for a name target the `watched` field carries
    /// the name atom -- `ERTS_ML_FLG_NAME`). The wire shape is
    /// `{DOP_DEMONITOR_P, watcher, watched, ref}` (`dist.c:1551-1567`). Mirror
    /// both cases:
    ///
    /// - `MonitorTarget::Pid`: the remote node is the pid's node.
    /// - `MonitorTarget::Name`: the remote node is the one recorded by
    ///   `monitor_named` in `named_target_node`; the name is the `watched`
    ///   entity.
    ///
    /// The remote node must be read from `named_target_node` *before* the
    /// `remove` call, which clears that side-map.
    pub(crate) fn demonitor(&mut self, from: Pid, ref_: Ref) -> Result<(), NodeError> {
        let named_node = self.monitor_registry.named_target_node(&ref_).cloned();
        if let Some(entry) = self.monitor_registry.remove(&ref_) {
            let peer_entry = match &entry.target {
                MonitorTarget::Pid(to_pid) => self.peer_registry.get_mut_by_atom(to_pid.node()),
                MonitorTarget::Name(_) => named_node
                    .as_ref()
                    .and_then(|node| self.peer_registry.get_mut(node)),
            };
            if let Some(peer_entry) = peer_entry {
                let msg = DistMessage::DemonitorP {
                    from,
                    to: entry.target,
                    ref_,
                };
                let _ = peer_entry.connection.send(msg);
            }
        }
        Ok(())
    }

    pub(crate) fn exit(&mut self, to: Pid, reason: Term) -> Result<(), NodeError> {
        if self.is_local_pid(&to) {
            self.dispatch_exit_to_local(&to, None, reason, false);
        } else if let Some(entry) = self.peer_registry.get_mut_by_atom(to.node()) {
            let synthetic_from = self.process_registry.peek_or_synthetic_pid();
            // Mirror `propagate_exit_from_kill` (and OTP `erts_dsig_send_exit2`,
            // dist.c:1786-1802): send the payload variant `DOP_PAYLOAD_EXIT2`
            // (op 26) when the peer negotiated `DFLAG_EXIT_PAYLOAD`, otherwise
            // the legacy `DOP_EXIT2` (op 8). This is the EXIT2 family (exit/2
            // explicit signal), distinct from the EXIT family used on the
            // link-broken path.
            let msg = if entry.dflags.contains(DFlag::ExitPayload) {
                DistMessage::PayloadExit2 {
                    from: synthetic_from,
                    to,
                    reason,
                    trace_token: None,
                }
            } else {
                DistMessage::Exit2 {
                    from: synthetic_from,
                    to,
                    reason,
                    trace_token: None,
                }
            };
            entry
                .connection
                .send(msg)
                .map_err(|e| NodeError::DispatchFailed { reason: e })?;
        }
        Ok(())
    }

    /// Model OTP `erlang:exit/2` self-suicide for a local pid.
    ///
    /// Sets the per-signal `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag that OTP
    /// attaches in `bif.c:1748-1763`'s `exit2_suicide` clause: when a process
    /// calls `exit(self(), Reason)` while not trapping exits, the signal
    /// terminates the process even if `Reason` is `normal`. The OTP source
    /// itself calls this out as "very old and *very strange* behaviour".
    ///
    /// A trapping pid still receives `{'EXIT', Self, Reason}` as a mailbox
    /// message and stays alive -- the flag only applies on the non-trapping
    /// arm (`erl_proc_sig_queue.c:4758-4763` ignores `normal` ONLY when the
    /// flag is unset). For exit signals from one process to another, use
    /// [`NodeCore::exit`]: it preserves the default "normal is silently
    /// ignored for non-trapping receivers" semantics.
    pub(crate) fn exit_self(&mut self, self_pid: Pid, reason: Term) -> Result<(), NodeError> {
        if !self.is_local_pid(&self_pid) {
            return Err(NodeError::PidNotLocal { pid: self_pid });
        }
        self.dispatch_exit_to_local(&self_pid, Some(self_pid.clone()), reason, true);
        Ok(())
    }

    /// Drain pending accepts on `listener` into the peer registry.
    ///
    /// The blocking `accept_with_timeout` call must not happen while a cell
    /// borrow is held, so [`Node::poll`] owns the listener and hands each
    /// completed connection here under a fresh `borrow_mut`. Returns once the
    /// deadline is reached or no connection is pending.
    fn accept_pending(
        &mut self,
        listener: &mut NodeListener,
        pending_outbounds: &Arc<Mutex<HashSet<NodeName>>>,
        deadline: Instant,
    ) {
        let is_tls = listener.is_tls();
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline - now;
            let slice = remaining.min(Duration::from_millis(1));

            match listener.accept_with_timeout(slice) {
                Ok(conn) => {
                    let peer_info = conn.peer().clone();
                    let negotiated = conn.negotiated_flags();
                    let node_name = peer_info.name.clone();

                    // TLS simultaneous-connect tiebreak (OTP
                    // net_kernel.erl:1500-1542). The plaintext listeners apply
                    // this pre-handshake via the accept predicate, but the TLS
                    // listener has no such hook, so we apply it post-accept:
                    // when we have an outbound handshake in flight to this peer
                    // AND our name is lexicographically greater, OTP refuses the
                    // inbound (`nok_pending`). The TLS handshake has already
                    // completed, so we refuse by dropping the just-accepted
                    // connection and surfacing `InboundHandshakeFailed` rather
                    // than displacing the outbound owner. The `my_name <= peer`
                    // case (OTP `ok_pending`) falls through to the normal
                    // displace-and-insert path below.
                    if is_tls {
                        let refuse = {
                            let pending = match pending_outbounds.lock() {
                                Ok(g) => g,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                            pending.contains(&node_name) && self.name > node_name
                        };
                        if refuse {
                            self.pending_events
                                .push_back(NodeEvent::InboundHandshakeFailed {
                                    peer: Some(node_name.clone()),
                                    error: Arc::new(std::io::Error::other(
                                        "simultaneous-connect tiebreak: refused \
                                         inbound (our name is greater)",
                                    )),
                                });
                            // Drop `conn` (the just-accepted TLS connection)
                            // without inserting it.
                            continue;
                        }
                    }

                    let entry = PeerEntry {
                        dflags: negotiated,
                        connection: conn,
                    };
                    // If the registry already has an entry for this peer name,
                    // clean it up before inserting the new one. Without this,
                    // the old PeerEntry is silently dropped (TCP closes), no
                    // PeerDisconnected event fires, and any monitors targeting
                    // pids on that peer are abandoned.
                    //
                    // OTP's ordered-cleanup guarantee: net_kernel.erl:1544-1549
                    // and dist_util.erl:237-240, 373-381 ensure the old
                    // connection is fully torn down before the new one becomes
                    // active. We replicate the observable effect here.
                    if self.peer_registry.contains(&node_name) {
                        self.pending_events.push_back(NodeEvent::PeerDisconnected {
                            node: node_name.clone(),
                            reason: NodeDownCause::Closed,
                        });
                        self.on_peer_disconnect(&node_name);
                    }
                    self.peer_registry.insert(node_name.clone(), entry);
                    self.pending_events.push_back(NodeEvent::PeerConnected {
                        node: node_name,
                        direction: PeerDirection::Inbound,
                    });
                }
                Err(e) if e.is_timeout() => {
                    break;
                }
                Err(e) if e.is_too_many_pending() => {
                    break;
                }
                Err(e) => {
                    self.pending_events
                        .push_back(NodeEvent::InboundHandshakeFailed {
                            peer: None,
                            error: e.into_source(),
                        });
                }
            }
        }
    }

    /// The set of peers to drive this poll, after applying backpressure.
    ///
    /// Returns the sorted peer names, having pushed any
    /// `MailboxBackpressureReleased` events and skipped peers that remain
    /// paused. Called under a `borrow_mut` that ends before any socket read.
    fn pollable_peers(&mut self) -> Vec<NodeName> {
        let mut pollable = self.peer_registry.names_sorted();
        pollable.retain(|name| {
            if self.mailbox_manager.is_paused_for_peer(name) {
                if self.mailbox_manager.check_backpressure_release(name) {
                    self.pending_events
                        .push_back(NodeEvent::MailboxBackpressureReleased { peer: name.clone() });
                } else {
                    return false;
                }
            }
            true
        });
        pollable
    }

    /// Read `peer`'s socket once and route any events into this core.
    ///
    /// The socket read is a discrete `borrow_mut` scope in [`Node::poll`]; the
    /// result is matched and `route_dist_event` is called under the same
    /// borrow (the read and routing both touch only `NodeCore` state, so they
    /// share one scope here -- the borrow never spans the listener accept).
    fn poll_peer(&mut self, name: &NodeName) {
        use std::sync::Arc;
        enum PollResult {
            Events(Vec<DistEvent>),
            PeerNotResponding,
            Error(Arc<dyn std::error::Error + Send + Sync + 'static>),
            NoPeer,
        }
        let poll_result = if let Some(entry) = self.peer_registry.get_mut(name) {
            // A small but non-zero timeout (1 ms) lets the driver do a
            // real socket read and detect TCP close / EOF. Duration::ZERO
            // causes the driver to skip the read entirely, leaving
            // connection errors and peer-initiated closes undetected until
            // the tick-based dead-peer timeout fires (~60s by default).
            match entry.connection.poll(Duration::from_millis(1)) {
                Ok(events) => PollResult::Events(events),
                Err(e) if e.is_peer_not_responding() => PollResult::PeerNotResponding,
                // Preserve the typed PeerConnError rather than stringifying it
                // so callers can downcast the Arc via NodeDownCause::Error.
                Err(e) => PollResult::Error(Arc::new(e)),
            }
        } else {
            PollResult::NoPeer
        };

        match poll_result {
            PollResult::Events(events) => {
                for ev in events {
                    self.route_dist_event(name, ev);
                }
            }
            PollResult::PeerNotResponding => {
                self.pending_events.push_back(NodeEvent::PeerDisconnected {
                    node: name.clone(),
                    reason: NodeDownCause::PeerNotResponding,
                });
                self.peer_registry.remove(name);
                self.on_peer_disconnect(name);
            }
            PollResult::Error(source) => {
                self.pending_events.push_back(NodeEvent::PeerDisconnected {
                    node: name.clone(),
                    reason: NodeDownCause::Error(source),
                });
                self.peer_registry.remove(name);
                self.on_peer_disconnect(name);
            }
            PollResult::NoPeer => {}
        }
    }

    /// Drain and return the queued caller-facing events.
    fn take_pending_events(&mut self) -> Vec<NodeEvent> {
        self.pending_events.drain(..).collect()
    }

    // -----------------------------------------------------------------------
    // Node-hosted client support (ADR 0025 `Node::start_X` / `NodePeerHandle`)
    // -----------------------------------------------------------------------

    /// Send one message on `peer`'s connection on behalf of a hosted client.
    ///
    /// Fire-and-forget if the peer is gone (matching `Node::send` semantics):
    /// the client's next [`Self::poll_peer_for_client`] surfaces the
    /// disconnect as a `Closed` event, which the client's `Rpc` turns into
    /// `Status::Unknown` (NodeDown).
    pub(crate) fn send_to_peer(
        &mut self,
        peer: &NodeName,
        msg: DistMessage,
    ) -> Result<(), PeerConnError> {
        match self.peer_registry.get_mut(peer) {
            Some(entry) => entry.connection.send(msg),
            None => Ok(()),
        }
    }

    /// Poll `peer` once on behalf of a hosted client whose pid is `self_pid`.
    ///
    /// Returns only the events the client's `Rpc` should claim -- its RPC
    /// replies. Every other inbound event is dispatched into the Node's normal
    /// routing via [`Self::route_dist_event`] (so the Node's own mailbox /
    /// link / monitor / handler traffic is never lost while a client RPC
    /// drives). On disconnect the Node's peer cleanup runs and a synthetic
    /// `Closed` is returned so the client's drive loop sees NodeDown.
    pub(crate) fn poll_peer_for_client(
        &mut self,
        peer: &NodeName,
        self_pid: &Pid,
        timeout: Duration,
    ) -> Vec<DistEvent> {
        let events = match self.peer_registry.get_mut(peer) {
            Some(entry) => match entry.connection.poll(timeout) {
                Ok(events) => events,
                Err(e) if e.is_peer_not_responding() => {
                    self.peer_down_cleanup(peer, NodeDownCause::PeerNotResponding);
                    return vec![client_closed()];
                }
                Err(e) => {
                    // Preserve the typed PeerConnError rather than stringifying.
                    self.peer_down_cleanup(peer, NodeDownCause::Error(std::sync::Arc::new(e)));
                    return vec![client_closed()];
                }
            },
            // Peer already gone: the client sees NodeDown on the next poll.
            None => return vec![client_closed()],
        };

        let mut for_client = Vec::new();
        for ev in events {
            match &ev {
                DistEvent::Message(m) if Self::is_rpc_reply(m, self_pid, &|_| true) => {
                    for_client.push(ev)
                }
                // A disconnect is terminal: clean up the Node (mapping the wire
                // reason onto the event reason faithfully, ADR 0026) and
                // surface the original `Closed` to the client's drive loop
                // (-> Rpc Status::Unknown), preserving its reason payload.
                DistEvent::Closed { reason } => {
                    self.peer_down_cleanup(peer, reason.clone().into());
                    for_client.push(ev);
                }
                DistEvent::BadFrame { .. } => {
                    self.peer_down_cleanup(peer, NodeDownCause::Closed);
                    for_client.push(client_closed());
                }
                // Everything else (peer-side IO and other sends to self_pid,
                // monitors on self_pid, sends to other pids, RegSend, links,
                // ticks) belongs to the Node, not this client's Rpc.
                _ => self.route_dist_event(peer, ev),
            }
        }
        for_client
    }

    /// Tear down a peer that went down under a hosted client's poll: emit the
    /// caller-facing `PeerDisconnected` event and run the disconnect cleanup.
    /// Mirrors the disconnect handling in [`Self::poll_peer`].
    fn peer_down_cleanup(&mut self, peer: &NodeName, reason: NodeDownCause) {
        self.pending_events.push_back(NodeEvent::PeerDisconnected {
            node: peer.clone(),
            reason,
        });
        self.peer_registry.remove(peer);
        self.on_peer_disconnect(peer);
    }

    /// Tear down a hosted client's pid when its `NodePeerHandle` is dropped.
    /// Called from `NodePeerHandle`'s `Drop`.
    ///
    /// A dropped handle means the hosted process terminates. In OTP a process
    /// exit fires exit signals to linked processes and DOWN to monitoring
    /// processes -- local and remote alike -- and sends a demonitor to the
    /// targets of the monitors the dying process itself held
    /// (`erl_process.c:13551-13980`, `erts_proc_exit_*`). Mirror that with
    /// reason `normal` (a clean handle drop is a graceful termination):
    ///
    /// 1. `propagate_exit_from_kill` fires EXIT to linked pids and DOWN to the
    ///    processes monitoring this pid (delivering wire EXIT / MONITOR_P_EXIT
    ///    to remote peers while the connection is still up), and removes the
    ///    link entries and the monitors targeting this pid.
    /// 2. Drop the outbound monitors this pid created, sending DEMONITOR_P to
    ///    the remote target for both pid-target and named-remote monitors
    ///    (per `demonitor`).
    /// 3. Unsubscribe the mailbox slot.
    ///
    /// Without steps 1-2 the link and monitor registries accumulated stale
    /// entries that could mis-fire if the pid were later reused, and remote
    /// peers never learned the process was gone.
    pub(crate) fn unregister_client_pid(&mut self, pid: &Pid) {
        // Unregister any name the pid held first: the OTP-fidelity
        // `register_name` check enforces "registered pid is alive
        // (subscribed)", so leaving a registered-name -> dead-pid
        // mapping would violate that invariant for any caller that
        // walks `whereis` afterwards. `terminate_local` already does
        // this before calling here; the `client_host` teardown path
        // reaches us directly and would otherwise leak the mapping.
        self.named_processes.unregister_pid(pid);
        let normal = Term::Atom(Atom::known("normal"));
        self.propagate_exit_from_kill(pid, normal);
        for ref_ in self.monitor_registry.refs_for_source_pid(pid) {
            let _ = self.demonitor(pid.clone(), ref_);
        }
        self.mailbox_manager.unsubscribe(pid);
    }

    /// Terminate a process THIS node spawned locally: unregister any name it
    /// held, then run the full per-process teardown via
    /// [`Self::unregister_client_pid`] (exit signals, demonitors, mailbox
    /// unsubscribe).
    ///
    /// This mirrors OTP's process-exit cleanup. `gen_server:init_it/6`
    /// (`gen_server.erl:2249-2272`) unregisters the name BEFORE exiting on every
    /// init-failure path, then `exit(Reason)` frees the mailbox and all
    /// per-process resources. The name unregistration is ordered first so a
    /// parent can immediately re-register without `already_started`; we keep
    /// that order.
    pub(crate) fn terminate_local(&mut self, pid: &Pid) {
        self.named_processes.unregister_pid(pid);
        self.unregister_client_pid(pid);
    }

    /// Number of currently-subscribed mailbox slots. Test observability for the
    /// teardown paths; not part of the production surface.
    pub(crate) fn subscribed_pid_count(&self) -> usize {
        self.mailbox_manager.all_pids().len()
    }

    /// Whether an inbound message is an RPC reply for the hosted client whose
    /// pid is `self_pid` (return it to the client's `Rpc`), vs Node traffic to
    /// route normally.
    ///
    /// Only the RPC-reply carriers qualify:
    ///
    /// - `AliasSend { alias }`: OTP 24-27 alias path (op 33). Checked against
    ///   `alias_outstanding(alias)` so only an alias registered by an in-flight
    ///   call is routed to the client. When no outstanding alias matches, the
    ///   message is not an RPC reply and falls through to normal routing.
    /// - `AltactSigSend(Alias, is_exit=false)`: OTP 28+ alias path (op 37),
    ///   same alias check.
    /// - `SpawnReply` / `MonitorPExit` / `PayloadMonitorPExit` addressed to
    ///   `self_pid`: erpc worker reply / exit.
    ///
    /// An ALTACT exit signal is not a reply. Everything else -- including
    /// `Send` / `MonitorP` to `self_pid` (peer-side IO and real monitors, which
    /// belong to the Node's mailbox / monitor machinery) -- routes to the Node.
    ///
    /// `alias_outstanding`: predicate supplied by the caller to check whether a
    /// given alias `Ref` has an outstanding RPC call registered against it.
    /// `Rpc::has_pending_alias` satisfies this. When the caller cannot access
    /// `Rpc` (e.g. the `NodePeerHandle` Adapter impl, where the hosted
    /// client's `Rpc` is owned by the caller that holds the adapter and is
    /// therefore unreachable from inside `adapter.poll`), pass `|_| true`.
    ///
    /// The `|_| true` path is safe today for two reasons that compound:
    /// erly-node-blocking has no alias-minting API, so no inbound `AliasSend` carries
    /// an alias the Node itself owns; and the hosted client's `Rpc::on_event`
    /// drops any `AliasSend` whose alias is not in its `alias_index` via
    /// `correlate_alias_reply`'s lookup (returns `None`, no caller-side
    /// effect).
    pub(crate) fn is_rpc_reply(
        m: &DistMessage,
        self_pid: &Pid,
        alias_outstanding: &dyn Fn(&Ref) -> bool,
    ) -> bool {
        match m {
            DistMessage::AltactSigSend {
                to: AltactTarget::Alias(alias),
                is_exit: false,
                ..
            } => alias_outstanding(alias),
            DistMessage::AliasSend { alias, .. } => alias_outstanding(alias),
            DistMessage::SpawnReply { to, .. }
            | DistMessage::MonitorPExit { to, .. }
            | DistMessage::PayloadMonitorPExit { to, .. } => to == self_pid,
            _ => false,
        }
    }

    /// Insert an established outbound connection into the peer registry.
    ///
    /// Split out of [`Node::connect`] / [`Node::connect_at_addr`] so the
    /// blocking handshake runs without a `core` borrow held; the registry
    /// mutation then happens under a fresh `borrow_mut`.
    fn insert_outbound_peer(&mut self, peer: NodeName, conn: PeerConn) {
        let negotiated = conn.negotiated_flags();
        let entry = PeerEntry {
            dflags: negotiated,
            connection: conn,
        };
        self.peer_registry.insert(peer.clone(), entry);
        self.pending_events.push_back(NodeEvent::PeerConnected {
            node: peer,
            direction: PeerDirection::Outbound,
        });
    }
}

impl Node {
    // -----------------------------------------------------------------------
    // Poll
    // -----------------------------------------------------------------------

    /// Drive the node for up to `timeout`.
    ///
    /// Drains pending TCP accepts, completing the dist handshake for each new
    /// inbound connection, drives each established peer's tick loop to detect
    /// disconnections, routes inbound messages to mailboxes, and drains
    /// deferred replies.
    ///
    /// Borrow discipline: the blocking listener accept and per-peer socket
    /// reads must never run while a `self.core` borrow is held. Each step
    /// below takes a fresh `borrow_mut` scope; the listener (owned by `Node`,
    /// not the core) is passed by `&mut` into the accept helper, and the
    /// per-peer reads loop over a name list snapshotted under its own borrow.
    pub fn poll(&mut self, timeout: Duration) -> Vec<NodeEvent> {
        let deadline = Instant::now() + timeout;

        // Drain pending accepts within the overall budget. The listener lives
        // on `Node`; the accept blocks, so we never hold a core borrow across
        // it -- the helper re-borrows internally only to mutate the registry.
        {
            let mut core = self.core.borrow_mut();
            core.accept_pending(&mut self.listener, &self.pending_outbounds, deadline);
        }

        // Snapshot the pollable peer set, then read each peer's socket in its
        // own borrow scope so the blocking read never spans a held borrow.
        let pollable = self.core.borrow_mut().pollable_peers();
        for name in pollable {
            self.core.borrow_mut().poll_peer(&name);
        }

        // Sweep stale spawn requests if a timeout is configured and the cached
        // sweep deadline has elapsed. The sweep deadline is set to timeout/4
        // so a tight poll loop (~1 ms slices) does not iterate the stash on
        // every call. The `max(1 ms)` floor prevents a zero or very short
        // timeout from firing on every poll invocation.
        if let Some(defer_timeout) = self.spawn_defer_timeout {
            let now = Instant::now();
            let sweep_due = match self.next_spawn_defer_sweep {
                None => true,
                Some(next) => now >= next,
            };
            if sweep_due {
                self.core
                    .borrow_mut()
                    .sweep_stale_spawn_requests(defer_timeout);
                let sweep_interval = (defer_timeout / 4).max(Duration::from_millis(1));
                self.next_spawn_defer_sweep = Some(now + sweep_interval);
            }
        }

        self.core.borrow_mut().take_pending_events()
    }

    // -----------------------------------------------------------------------
    // Connect / disconnect
    // -----------------------------------------------------------------------

    /// Establish an outbound dist connection to `peer`.
    ///
    /// Uses TLS when `NodeConfig::tls_connect` is set; plaintext otherwise.
    /// OTP's `proto_dist` is node-wide and homogeneous -- nodes that accept
    /// TLS inbound connections should also set `tls_connect` for outbound.
    ///
    /// Returns `Ok(())` once the peer is connected (or was already connected).
    pub fn connect(&mut self, peer: &NodeName) -> Result<(), NodeError> {
        if self.core.borrow().peer_registry.contains(peer) {
            return Ok(());
        }

        let identity = HandshakeIdentity::new(
            self.name.clone(),
            self.creation,
            HandshakeRole::Initiator,
            self.dflags,
        );
        // Register pending outbound for the simultaneous-connect tiebreak;
        // RAII guard clears it on any return path. The blocking handshake runs
        // with no core borrow held; we re-borrow only to insert.
        let _guard = PendingOutboundGuard::insert(&self.pending_outbounds, peer.clone());

        if let Some(ref tls_opts) = self.tls_connect {
            // TLS outbound path. The TlsConnectOptions (including tick and cert
            // config) is shared via Arc; callers set tick to match net_ticktime
            // at NodeConfig construction time.
            let conn = tls_connect_peer(&identity, peer, &self.cookie, tls_opts).map_err(|e| {
                NodeError::ConnectFailed {
                    node: peer.clone(),
                    source: Box::new(e),
                }
            })?;
            self.core
                .borrow_mut()
                .insert_outbound_peer(peer.clone(), PeerConn::from_tls(conn));
        } else {
            let conn_opts = ConnectOptions {
                epmd: self.epmd_opts.clone(),
                tick: erly_erldist_blocking::TickConfig {
                    net_ticktime: self.net_ticktime,
                    ..erly_erldist_blocking::TickConfig::default()
                },
                ..ConnectOptions::default()
            };
            let conn = connect(&identity, peer, &self.cookie, &conn_opts).map_err(|e| {
                NodeError::ConnectFailed {
                    node: peer.clone(),
                    source: Box::new(e),
                }
            })?;
            self.core
                .borrow_mut()
                .insert_outbound_peer(peer.clone(), PeerConn::from_plain(conn));
        }
        Ok(())
    }

    /// Establish an outbound dist connection to `peer` at a known `addr`,
    /// bypassing EPMD.
    ///
    /// Uses TLS when `NodeConfig::tls_connect` is set; plaintext otherwise.
    /// See [`Node::connect`] for the transport-selection note.
    ///
    /// Returns `Ok(())` once connected; see [`Node::connect`] for the return-
    /// type note.
    #[doc(hidden)]
    pub fn connect_at_addr(&mut self, peer: &NodeName, addr: SocketAddr) -> Result<(), NodeError> {
        if self.core.borrow().peer_registry.contains(peer) {
            return Ok(());
        }

        let identity = HandshakeIdentity::new(
            self.name.clone(),
            self.creation,
            HandshakeRole::Initiator,
            self.dflags,
        );
        let _guard = PendingOutboundGuard::insert(&self.pending_outbounds, peer.clone());

        if let Some(ref tls_opts) = self.tls_connect {
            let conn =
                tls_connect_at(addr, &identity, peer, &self.cookie, tls_opts).map_err(|e| {
                    NodeError::ConnectFailed {
                        node: peer.clone(),
                        source: Box::new(e),
                    }
                })?;
            self.core
                .borrow_mut()
                .insert_outbound_peer(peer.clone(), PeerConn::from_tls(conn));
        } else {
            let conn = connect_at(
                addr,
                &identity,
                peer,
                &self.cookie,
                &ConnectOptions {
                    tick: erly_erldist_blocking::TickConfig {
                        net_ticktime: self.net_ticktime,
                        ..erly_erldist_blocking::TickConfig::default()
                    },
                    ..ConnectOptions::default()
                },
            )
            .map_err(|e| NodeError::ConnectFailed {
                node: peer.clone(),
                source: Box::new(e),
            })?;
            self.core
                .borrow_mut()
                .insert_outbound_peer(peer.clone(), PeerConn::from_plain(conn));
        }
        Ok(())
    }

    /// Test seam: mark `peer` as having an outbound handshake in flight,
    /// without actually calling `connect`.
    ///
    /// Lets tests exercise the simultaneous-connect tiebreak path on the
    /// listener side deterministically. Production code populates the
    /// pending set transparently via [`Node::connect`] /
    /// [`Node::connect_at_addr`].
    #[doc(hidden)]
    pub fn _test_mark_outbound_pending(&mut self, peer: NodeName) {
        if let Ok(mut g) = self.pending_outbounds.lock() {
            g.insert(peer);
        }
    }

    /// Test seam: clear the outbound-pending marker for `peer`.
    #[doc(hidden)]
    pub fn _test_clear_outbound_pending(&mut self, peer: &NodeName) {
        if let Ok(mut g) = self.pending_outbounds.lock() {
            g.remove(peer);
        }
    }

    /// Test seam: call `NodeCore::build_process_info_reply` for `pid` and `item_arg`.
    ///
    /// Exercises the same code path as the RPC-intercepted process_info handler
    /// without requiring a real peer connection.
    #[doc(hidden)]
    pub fn _test_process_info_reply(&self, pid: &Pid, item_arg: &Term) -> Term {
        self.core.borrow().build_process_info_reply(pid, item_arg)
    }

    /// Test seam: number of stashed inbound `SPAWN_REQUEST`s awaiting a reply.
    #[doc(hidden)]
    pub fn _test_pending_spawn_count(&self) -> usize {
        self.core.borrow().pending_spawn_requests.len()
    }

    /// Test seam: number of currently-subscribed mailbox slots.
    ///
    /// Lets tests assert that a teardown path (e.g. `terminate_local` on a
    /// failed gen_server init) frees the mailbox slot rather than leaking it.
    #[doc(hidden)]
    pub fn _test_subscribed_pid_count(&self) -> usize {
        self.core.borrow().subscribed_pid_count()
    }

    /// Test seam: number of entries currently in the monitor registry.
    ///
    /// Lets tests assert that paths which should record nothing (e.g. an
    /// inbound `MonitorP` for an unresolvable name, mirroring OTP's
    /// noproc-and-record-nothing behaviour) do not leak entries.
    #[doc(hidden)]
    pub fn _test_monitor_registry_len(&self) -> usize {
        self.core.borrow().monitor_registry.all_refs().len()
    }

    /// Disconnect from `peer`.
    pub fn disconnect(&mut self, peer: &NodeName) -> Result<(), NodeError> {
        self.core.borrow_mut().disconnect(peer)
    }

    /// Start a Node-bound RPC client targeting `peer`.
    ///
    /// Allocates a real local pid + mailbox from this Node and binds a fresh
    /// [`Rpc`] to that pid via [`Rpc::with_self_pid`], so the wire
    /// `from` / `group_leader` is a registered identity: peer-side
    /// `process_info` sees a live pid and IO routing uses a real local pid as
    /// the sender. Returns the `Rpc`, a [`NodePeerHandle`] that shares this
    /// Node's connection to `peer`, the allocated [`Pid`], and its [`Mailbox`].
    ///
    /// Drive RPCs with `erly_rpc_blocking::drive(&mut handle, &mut rpc, ..)`:
    /// the handle reads `peer`'s socket, returns this client's replies, and
    /// routes all other inbound (the Node's own mailbox / link / monitor /
    /// handler traffic) into the Node. Peer-side IO sent to the client's pid
    /// lands in the returned `Mailbox`. Dropping the handle releases the pid.
    ///
    /// Replies must be alias-based (`rpc:call` / `gen_server:call` / `erpc`);
    /// the legacy `rpc:server_call`'s bare-`Send` reply is not supported
    /// Node-hosted (it routes to the mailbox).
    ///
    /// `spawn_negotiated` must reflect whether the peer negotiated
    /// `DFLAG_SPAWN` (required for the erpc entry points).
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_rpc(
        &mut self,
        peer: &NodeName,
        spawn_negotiated: bool,
    ) -> Result<(Rpc, NodePeerHandle, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, _peer_info) =
            self.start_client_parts(peer, spawn_negotiated)?;
        Ok((rpc, handle, pid, mailbox))
    }

    /// Start a Node-bound `erly-app-runtime-blocking` client targeting `peer`.
    /// Wraps the `Rpc` + [`NodePeerHandle`] in [`AppRuntimeClient`] via its
    /// `with_adapter` entry point. `application` BIFs use the rex
    /// `gen_server:call` path (no spawn negotiation), matching
    /// `AppRuntimeClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_app_runtime_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(AppRuntimeClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            AppRuntimeClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-code-blocking` client targeting `peer`. Wraps
    /// the `Rpc` + [`NodePeerHandle`] in [`CodeClient`] via its
    /// `with_adapter` entry point. `code` BIFs use the rex `gen_server:call`
    /// path (no spawn negotiation), matching `CodeClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_code_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(CodeClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            CodeClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-cprof-blocking` client targeting `peer`. Wraps
    /// the `Rpc` + [`NodePeerHandle`] in [`CprofClient`] via its
    /// `with_adapter` entry point. `cprof` BIFs use the rex `gen_server:call`
    /// path (no spawn negotiation), matching `CprofClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_cprof_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(CprofClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            CprofClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-eprof-blocking` client targeting `peer`. Wraps
    /// the `Rpc` + [`NodePeerHandle`] in [`EprofClient`] via its
    /// `with_adapter` entry point. `eprof` BIFs use the rex `gen_server:call`
    /// path (no spawn negotiation), matching `EprofClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_eprof_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(EprofClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            EprofClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-file-blocking` client targeting `peer`. Wraps
    /// the `Rpc` + [`NodePeerHandle`] in [`FileClient`] via its
    /// `with_adapter` entry point. `file` BIFs use the rex `gen_server:call`
    /// path (no spawn negotiation), matching `FileClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_file_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(FileClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            FileClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-fprof-blocking` client targeting `peer`. Wraps
    /// the `Rpc` + [`NodePeerHandle`] in [`FprofClient`] via its
    /// `with_adapter` entry point. `fprof` BIFs use the rex `gen_server:call`
    /// path (no spawn negotiation), matching `FprofClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_fprof_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(FprofClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            FprofClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-global-blocking` client targeting `peer`. Wraps
    /// the `Rpc` + [`NodePeerHandle`] in [`GlobalClient`] via its
    /// `with_adapter` entry point. `global` BIFs use the rex `gen_server:call`
    /// path (no spawn negotiation), matching `GlobalClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_global_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(GlobalClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            GlobalClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-instrument-blocking` client targeting `peer`.
    /// Wraps the `Rpc` + [`NodePeerHandle`] in [`InstrumentClient`] via its
    /// `with_adapter` entry point. `instrument` BIFs use the rex
    /// `gen_server:call` path (no spawn negotiation), matching
    /// `InstrumentClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_instrument_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(InstrumentClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            InstrumentClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-msacc-blocking` client targeting `peer`. Wraps
    /// the `Rpc` + [`NodePeerHandle`] in [`MsaccClient`] via its
    /// `with_adapter` entry point. `msacc` BIFs use the rex `gen_server:call`
    /// path (no spawn negotiation), matching `MsaccClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_msacc_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(MsaccClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            MsaccClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-net-kernel-blocking` client targeting `peer`.
    /// Wraps the `Rpc` + [`NodePeerHandle`] in [`NetKernelClient`] via its
    /// `with_adapter` entry point. `net_kernel` BIFs use the rex
    /// `gen_server:call` path (no spawn negotiation), matching
    /// `NetKernelClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_net_kernel_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(NetKernelClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            NetKernelClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-pg-blocking` client targeting `peer`. Wraps
    /// the `Rpc` + [`NodePeerHandle`] in [`PgClient`] via its
    /// `with_adapter` entry point. `pg` BIFs use the rex `gen_server:call`
    /// path (no spawn negotiation), matching `PgClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_pg_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(PgClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((PgClient::with_adapter(handle, rpc, peer_info), pid, mailbox))
    }

    /// Start a Node-bound `erly-port-info-blocking` client targeting `peer`.
    /// Wraps the `Rpc` + [`NodePeerHandle`] in [`PortInfoClient`] via its
    /// `with_adapter` entry point. `port_info` BIFs use the rex
    /// `gen_server:call` path (no spawn negotiation), matching
    /// `PortInfoClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_port_info_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(PortInfoClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            PortInfoClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-process-info-blocking` client targeting `peer`.
    ///
    /// Like [`Node::start_rpc`] but wraps the `Rpc` + [`NodePeerHandle`] in the
    /// family's typed client via its `with_adapter` entry point, so the
    /// caller calls `ProcessInfoClient::info(..)` directly. `process_info`
    /// uses the rex `gen_server:call` path (no spawn negotiation), matching
    /// `ProcessInfoClient::connect`. The same constructor shape hosts every
    /// other `-blocking` BIF family on the Node.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_process_info_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(ProcessInfoClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            ProcessInfoClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-supervisor-blocking` client targeting `peer`.
    /// Wraps the `Rpc` + [`NodePeerHandle`] in [`SupervisorClient`] via its
    /// `with_adapter` entry point. `supervisor` BIFs use the rex
    /// `gen_server:call` path (no spawn negotiation), matching
    /// `SupervisorClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_supervisor_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(SupervisorClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            SupervisorClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-sys-blocking` client targeting `peer`. Wraps
    /// the `Rpc` + [`NodePeerHandle`] in [`SysClient`] via its
    /// `with_adapter` entry point. `sys` BIFs use the rex `gen_server:call`
    /// path (no spawn negotiation), matching `SysClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_sys_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(SysClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            SysClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-system-info-blocking` client targeting `peer`.
    /// Wraps the `Rpc` + [`NodePeerHandle`] in [`SystemInfoClient`] via its
    /// `with_adapter` entry point. `system_info` BIFs use the rex
    /// `gen_server:call` path (no spawn negotiation), matching
    /// `SystemInfoClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_system_info_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(SystemInfoClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            SystemInfoClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Start a Node-bound `erly-trace-blocking` client targeting `peer`. Wraps
    /// the `Rpc` + [`NodePeerHandle`] in [`TraceClient`] via its
    /// `with_adapter` entry point. `trace` BIFs use the rex `gen_server:call`
    /// path (no spawn negotiation), matching `TraceClient::connect`.
    ///
    /// Returns [`NodeError::PeerNotConnected`] if `peer` has no live
    /// connection.
    pub fn start_trace_blocking(
        &mut self,
        peer: &NodeName,
    ) -> Result<(TraceClient<NodePeerHandle>, Pid, Mailbox), NodeError> {
        let (rpc, handle, pid, mailbox, peer_info) = self.start_client_parts(peer, false)?;
        Ok((
            TraceClient::with_adapter(handle, rpc, peer_info),
            pid,
            mailbox,
        ))
    }

    /// Shared Node-bound construction for `start_rpc` /
    /// `start_<family>_blocking`: validates the peer is connected, allocates a
    /// real local pid + mailbox, binds a fresh [`Rpc`] to that pid via
    /// [`Rpc::with_self_pid`], and builds a [`NodePeerHandle`] sharing this
    /// Node's connection. Returns the peer's [`PeerInfo`] too (the
    /// `-blocking` families' `with_adapter` takes it).
    fn start_client_parts(
        &mut self,
        peer: &NodeName,
        spawn_negotiated: bool,
    ) -> Result<(Rpc, NodePeerHandle, Pid, Mailbox, PeerInfo), NodeError> {
        let (pid, mailbox, peer_info, negotiated_flags) = {
            let mut core = self.core.borrow_mut();
            let (peer_info, negotiated_flags) = match core.peer_registry.get_mut(peer) {
                Some(entry) => (entry.connection.peer().clone(), entry.dflags),
                None => return Err(NodeError::PeerNotConnected { node: peer.clone() }),
            };
            let (pid, mailbox) = core.allocate_client_pid();
            (pid, mailbox, peer_info, negotiated_flags)
        };
        let local = LocalCaller::try_from_raw(self.name.clone(), self.creation)
            .expect("Node creation is non-zero by construction");
        let rpc = Rpc::with_self_pid(local, spawn_negotiated, pid.clone());
        let handle = NodePeerHandle::new(
            Rc::clone(&self.core),
            peer.clone(),
            pid.clone(),
            negotiated_flags,
        );
        Ok((rpc, handle, pid, mailbox, peer_info))
    }

    /// Close the listener and drop all peer connections.
    pub fn shutdown(self) -> Result<(), NodeError> {
        drop(self);
        Ok(())
    }
}

impl NodeCore {
    pub(crate) fn disconnect(&mut self, peer: &NodeName) -> Result<(), NodeError> {
        match self.peer_registry.remove(peer) {
            Some(_entry) => {
                self.pending_events.push_back(NodeEvent::PeerDisconnected {
                    node: peer.clone(),
                    reason: NodeDownCause::Closed,
                });
                // Clean up links and monitors targeting pids on the disconnected
                // peer so EXIT / DOWN noconnection signals fire, matching every
                // other disconnect path (poll_peer, peer_down_cleanup,
                // dispatch_global GlobalAction::Disconnect).
                // Reference: OTP net_kernel.erl:2125-2147 (`do_disconnect` ->
                // `exit(Ctrlr, disconnect)` triggers `handle_exit` ->
                // `nodedown` -> `up_nodedown`).
                self.on_peer_disconnect(peer);
                Ok(())
            }
            None => Err(NodeError::PeerNotConnected { node: peer.clone() }),
        }
    }

    // -----------------------------------------------------------------------
    // Internal: routing and dispatch helpers
    // -----------------------------------------------------------------------

    pub(crate) fn route_dist_event(&mut self, from_peer: &NodeName, event: DistEvent) {
        // Route DistEvent::Closed (peer EOF / dead-peer timeout / decode
        // failure) into peer_down_cleanup so links and monitors fire and the
        // peer is removed from the registry. Previously this arm fell through
        // the `let DistEvent::Message(msg) = event else { return; }` guard and
        // was silently dropped, meaning a clean peer-side close never produced
        // a PeerDisconnected event from the poll_peer -> route_dist_event path.
        //
        // Reference: erly-erldist Connection emits Closed inside the Ok(events)
        // list at most once per connection lifetime (connection.rs comment on
        // DistEvent::Closed).
        if let DistEvent::Closed { reason } = event {
            self.peer_down_cleanup(from_peer, reason.into());
            return;
        }

        let DistEvent::Message(msg) = event else {
            return;
        };

        match *msg {
            DistMessage::SpawnRequest {
                request_id,
                from,
                group_leader,
                module,
                function,
                arity,
                arg_list,
                options,
                trace_token,
            } => {
                self.dispatch_spawn_request(
                    from_peer,
                    request_id,
                    from,
                    group_leader,
                    module,
                    function,
                    arity,
                    arg_list,
                    options,
                    trace_token,
                );
            }
            DistMessage::Send { to, message, .. } => {
                self.dispatch_send_message(from_peer, to, message);
            }
            DistMessage::SendSender { to, message, .. } => {
                self.dispatch_send_message(from_peer, to, message);
            }
            DistMessage::RegSend {
                from,
                to_name,
                message,
                ..
            } => {
                self.dispatch_reg_send(from_peer, from, to_name, message);
            }
            DistMessage::Link { from, to } => {
                // Peer established a link from `from` (remote) to `to` (local).
                //
                // OTP-faithful: if `to` is not alive, reply with an immediate
                // EXIT(noproc) back to the linking pid and record nothing.
                // dist.c:2244-2271 (DOP_LINK handler): when
                // `erts_proc_sig_send_link` fails (process not found),
                // `erts_dsig_send_exit(&ctx, to, from, am_noproc)` is sent.
                // The control shape is `from` = dead local pid (to),
                // `to` = the remote linking pid (from), `reason` = noproc.
                // `erts_dsig_send_exit` (dist.c:1771-1784) is dflag-aware like
                // the rest of the EXIT family: DOP_PAYLOAD_EXIT (op 24, reason
                // on the message payload) when the peer negotiated
                // DFLAG_EXIT_PAYLOAD, otherwise plain DOP_EXIT (op 3).
                if self.is_local_pid(&to) && !self.mailbox_manager.is_subscribed(&to) {
                    // `to` is a dead local pid. Send EXIT(noproc) to the linker.
                    let noproc = Term::Atom(Atom::known("noproc"));
                    if let Some(entry) = self.peer_registry.get_mut(from_peer) {
                        let exit_msg = if entry.dflags.contains(DFlag::ExitPayload) {
                            DistMessage::PayloadExit {
                                from: to,
                                to: from,
                                reason: noproc,
                                trace_token: None,
                            }
                        } else {
                            DistMessage::Exit {
                                from: to,
                                to: from,
                                reason: noproc,
                                trace_token: None,
                            }
                        };
                        let _ = entry.connection.send(exit_msg);
                    }
                    // Record nothing: link_registry stays clean.
                } else {
                    self.link_registry.add(from, to);
                }
            }
            DistMessage::UnlinkId { id, from, to } => {
                // Remove the link and send back the ack.
                self.link_registry.remove(&from, &to);
                if let Some(entry) = self.peer_registry.get_mut(from_peer) {
                    let ack = DistMessage::UnlinkIdAck {
                        id,
                        from: to,
                        to: from,
                    };
                    let _ = entry.connection.send(ack);
                }
            }
            DistMessage::UnlinkIdAck { from, to, .. } => {
                // Ack received; link already removed on our side when we sent UnlinkId.
                // Nothing more to do.
                let _ = (from, to);
            }
            DistMessage::MonitorP { from, to, ref_ } => {
                // Peer is monitoring one of our local pids or names.
                match to {
                    MonitorTarget::Name(name) => {
                        // OTP resolves the name to a local pid at monitor
                        // creation (dist.c:2369, erts_whereis_name_to_id) and
                        // records the monitor on that pid, so `monitored_by`
                        // finds it and a DOWN fires when the resolved pid dies.
                        // The name is kept for the DOWN object {Name, Node}.
                        if let Some(resolved) = self.named_processes.whereis(&name) {
                            self.monitor_registry
                                .add_name_targeted(ref_, from, name, resolved);
                        }
                        // Unresolvable name: OTP replies noproc immediately
                        // and records nothing (dist.c:2405-2408); we mirror
                        // the "record nothing" half. The peer-side noproc
                        // wire-reply itself is a separate deferred item.
                        // Recording a `MonitorTarget::Name` entry with no
                        // resolved pid (as we did historically) was
                        // unreachable for firing -- `by_target_pid` was
                        // never populated, so `monitored_by` never found
                        // it -- and just leaked memory per noproc-monitor
                        // request.
                    }
                    pid_target => {
                        self.monitor_registry.add(ref_, from, pid_target);
                    }
                }
            }
            DistMessage::DemonitorP { from, to, ref_ } => {
                self.monitor_registry.remove(&ref_);
                let _ = (from, to);
            }
            DistMessage::Exit {
                from, to, reason, ..
            } => {
                // Link-broken path: uniform OTP exit-signal rule applies
                // (erl_proc_sig_queue.c:4738-4769). NORMAL_KILLS is never set
                // on a wire-inbound signal (bif.c:1748-1763 only sets it for
                // local exit/2 self-suicide).
                self.dispatch_exit_to_local(&to, Some(from), reason, false);
            }
            DistMessage::Exit2 {
                from, to, reason, ..
            } => {
                // Explicit exit signal from a remote process: same uniform rule.
                self.dispatch_exit_to_local(&to, Some(from), reason, false);
            }
            DistMessage::PayloadExit {
                from, to, reason, ..
            } => {
                // Payload variant of the link-broken path.
                self.dispatch_exit_to_local(&to, Some(from), reason, false);
            }
            DistMessage::PayloadExit2 {
                from, to, reason, ..
            } => {
                // Payload variant of the explicit-exit path.
                self.dispatch_exit_to_local(&to, Some(from), reason, false);
            }
            DistMessage::MonitorPExit {
                from,
                to,
                ref_,
                reason,
            } => {
                // A process we were monitoring has exited. For a named
                // target, the Object in the DOWN message is `{Name, Node}`
                // where Node is the peer that sent us this dist message.
                if self.mailbox_manager.is_subscribed(&to) {
                    let target = monitor_target_to_down_target(&from, from_peer);
                    let event = MailboxEvent::MonitorDown {
                        ref_: ref_.clone(),
                        target,
                        reason,
                    };
                    self.push_to_mailbox(&to, event, from_peer);
                }
                self.monitor_registry.remove(&ref_);
            }
            DistMessage::PayloadMonitorPExit {
                from,
                to,
                ref_,
                reason,
            } => {
                if self.mailbox_manager.is_subscribed(&to) {
                    let target = monitor_target_to_down_target(&from, from_peer);
                    let event = MailboxEvent::MonitorDown {
                        ref_: ref_.clone(),
                        target,
                        reason,
                    };
                    self.push_to_mailbox(&to, event, from_peer);
                }
                self.monitor_registry.remove(&ref_);
            }
            DistMessage::GroupLeader { from, to } => {
                // erly-node-blocking does not maintain per-process group_leader state.
                // Surface as a typed NodeEvent so the caller can act on it.
                // OTP: dist.c:1832-1839 (encode), dist.c:2881 (ERTS_PSQ_GROUP_LEADER signal).
                self.pending_events
                    .push_back(NodeEvent::IncomingGroupLeader { from, to });
            }
            DistMessage::AliasSend { .. } => {
                // Inbound DOP_ALIAS_SEND (op 33, pre-OTP-28 alias path).
                // erly-node-blocking has no outbound alias-minting API (no analogue of
                // erlang:alias/0,1 on the Rust side) so no alias->pid registry
                // exists to route against. The rpc-reply carrier sub-case is
                // intercepted earlier by is_rpc_reply in poll_peer_for_client
                // and never reaches this arm. General-purpose inbound alias
                // routing is deferred: scope doc OQ-8 (lines 2360-2371) and
                // the opcode-coverage bullet (lines 247-257). Trigger:
                // caller surfaces who needs to mint outbound aliases for use
                // as reply-to targets.
            }
            DistMessage::SpawnReply { .. } => {
                // Inbound DOP_SPAWN_REPLY (ops 31/32).
                // erly-node-blocking is a spawn *receiver* only via poll_peer; it
                // never sends a DOP_SPAWN_REQUEST outbound on this path, so a
                // SpawnReply arriving here is unsolicited. The intended path
                // (reply to a spawn request that erly-node-blocking initiated) is
                // intercepted by is_rpc_reply in poll_peer_for_client and
                // never reaches route_dist_event.
            }
            DistMessage::AltactSigSend {
                from,
                to,
                is_exit,
                payload,
                ..
            } => {
                // Inbound DOP_ALTACT_SIG_SEND (op 37, OTP 28+).
                //
                // is_rpc_reply intercepts the alias-targeted non-exit sub-case
                // (RPC reply carrier) before this arm is reached.  What
                // arrives here is one of:
                //   - is_exit=false, Pid    -> deliver as message (Send path)
                //   - is_exit=false, Name   -> deliver as message (RegSend path)
                //   - is_exit=false, Alias  -> non-rpc alias; no alias registry
                //                             on the Rust side; silently drop
                //                             (same stance as inbound AliasSend)
                //   - is_exit=true,  Pid    -> deliver as exit signal (Exit2 path)
                //   - is_exit=true,  Name   -> look up pid, deliver exit if found
                //   - is_exit=true,  Alias  -> exit via alias; no alias registry;
                //                             silently drop
                //
                // OTP encode side: dist.c:1646 (emit), dist.h:182 (op 37),
                // dist.h:188-192 (flag bits PRIO/TOKEN/ALIAS/NAME/EXIT).
                match (is_exit, to) {
                    (false, AltactTarget::Pid(pid)) => {
                        self.dispatch_send_message(from_peer, pid, payload);
                    }
                    (false, AltactTarget::Name(name)) => {
                        self.dispatch_reg_send(from_peer, from, name, payload);
                    }
                    (true, AltactTarget::Pid(pid)) => {
                        self.dispatch_exit_to_local(&pid, Some(from), payload, false);
                    }
                    (true, AltactTarget::Name(name)) => {
                        // Look up the registered pid, then deliver the exit.
                        if let Some(pid) = self.named_processes.whereis(&name) {
                            self.dispatch_exit_to_local(&pid, Some(from), payload, false);
                        }
                    }
                    // Alias targets (is_exit=true or the non-rpc is_exit=false
                    // that slipped past is_rpc_reply): no alias registry exists
                    // on the Rust side; silently drop matching the AliasSend arm.
                    // The catch-all also covers future AltactTarget variants that
                    // AltactTarget's #[non_exhaustive] attribute permits without a
                    // breaking change; they are dropped until explicit arms exist.
                    _ => {}
                }
            }
            // DistMessage is #[non_exhaustive]: future OTP opcodes decoded by
            // erly-erldist will surface here. Until explicit arms are added
            // they are silently dropped, matching the historic behaviour.
            _ => {}
        }
    }

    /// Deliver an inbound `Send`-targeted message to `pid`.
    ///
    /// Checks for well-known intercept shapes:
    /// - `{system, ...}`: delivered as `MailboxEvent::SysCall` when the target
    ///   pid has a subscribed mailbox; otherwise routed to the node-level
    ///   `SystemMessageHandler`.
    /// - `{'$gen_call', ...}`: delivered as `MailboxEvent::GenCall` when the
    ///   target pid has a subscribed mailbox; otherwise delivered as
    ///   `MailboxEvent::Message` (legacy behaviour for un-hosted pids).
    fn dispatch_send_message(&mut self, from_peer: &NodeName, to: Pid, message: Term) {
        // {system, ...}: prefer mailbox delivery for hosted pids.
        if let Some(env) = try_decode_system_message(&message) {
            if self.mailbox_manager.is_subscribed(&to) {
                let sys_msg = classify_system_message(env.request.clone());
                self.push_to_mailbox(
                    &to,
                    MailboxEvent::SysCall {
                        from_pid: env.from_pid,
                        tag: env.tag,
                        message: sys_msg,
                    },
                    from_peer,
                );
            } else {
                self.dispatch_system_message(from_peer, env);
            }
            return;
        }
        // {'$gen_call', ...}: enrich for hosted pids.
        if let Some(envelope) = GenCallEnvelope::try_from_term(&message)
            && self.mailbox_manager.is_subscribed(&to)
        {
            self.push_to_mailbox(&to, MailboxEvent::GenCall { envelope }, from_peer);
            return;
        }
        self.push_to_mailbox(&to, MailboxEvent::Message(message), from_peer);
    }

    /// Dispatch an inbound `REG_SEND` envelope. Intercepts well-known system
    /// names before routing to the named-process registry.
    ///
    /// For user-registered named processes that have an active mailbox
    /// subscription, gen_call and sys messages are delivered as enriched
    /// `MailboxEvent::GenCall` / `MailboxEvent::SysCall` variants rather than
    /// as raw `Message` or via the node-level handlers.
    fn dispatch_reg_send(&mut self, from_peer: &NodeName, from: Pid, to_name: Atom, message: Term) {
        let name_str = to_name.as_str();

        if name_str == "global_name_server" {
            self.dispatch_global(from_peer, message);
            return;
        }

        if name_str == "net_kernel" {
            self.dispatch_net_kernel(from_peer, from, message);
            return;
        }

        if name_str == "rex" {
            self.dispatch_rex(from_peer, from, message);
            return;
        }

        // Look up the named process first so we can decide whether to route
        // enriched events to its mailbox or fall back to the global handlers.
        let maybe_pid = self.named_processes.whereis(&to_name);

        // {system, ...}: prefer mailbox delivery for hosted named pids.
        if let Some(env) = try_decode_system_message(&message) {
            if let Some(ref pid) = maybe_pid
                && self.mailbox_manager.is_subscribed(pid)
            {
                let sys_msg = classify_system_message(env.request.clone());
                let pid = pid.clone();
                self.push_to_mailbox(
                    &pid,
                    MailboxEvent::SysCall {
                        from_pid: env.from_pid,
                        tag: env.tag,
                        message: sys_msg,
                    },
                    from_peer,
                );
                return;
            }
            self.dispatch_system_message(from_peer, env);
            return;
        }

        if let Some(pid) = maybe_pid {
            // {'$gen_call', ...}: enrich for hosted named pids.
            if let Some(envelope) = GenCallEnvelope::try_from_term(&message)
                && self.mailbox_manager.is_subscribed(&pid)
            {
                self.push_to_mailbox(&pid, MailboxEvent::GenCall { envelope }, from_peer);
                return;
            }
            self.enqueue_message_to_pid(&pid, message, from_peer);
        }
    }

    fn enqueue_message_to_pid(&mut self, pid: &Pid, message: Term, from_peer: &NodeName) {
        self.push_to_mailbox(pid, MailboxEvent::Message(message), from_peer);
    }

    fn push_to_mailbox(&mut self, pid: &Pid, event: MailboxEvent, from_peer: &NodeName) {
        match self.mailbox_manager.enqueue(pid, event, Some(from_peer)) {
            Some(EnqueueOutcome::BackpressureEngaged) => {
                self.pending_events
                    .push_back(NodeEvent::MailboxBackpressureEngaged {
                        peer: from_peer.clone(),
                        high_water_mailbox: pid.clone(),
                    });
            }
            Some(EnqueueOutcome::Killed) => {
                // Retrieve the reason from the now-dead slot.
                if let Some(arc) = self.mailbox_manager.slot_arc(pid) {
                    let reason = {
                        let slot = arc.lock().expect("mailbox slot lock poisoned");
                        slot.killed_reason.clone()
                    };
                    if let Some(reason) = reason {
                        self.pending_events
                            .push_back(NodeEvent::SubscriptionKilled {
                                pid: pid.clone(),
                                reason: reason.clone(),
                            });
                        self.propagate_exit_from_kill(pid, reason);
                    }
                }
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------
    // Spawn request dispatch
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn dispatch_spawn_request(
        &mut self,
        from_peer: &NodeName,
        request_id: Ref,
        from: Pid,
        group_leader: Pid,
        module: Atom,
        function: Atom,
        arity: u32,
        arg_list: Term,
        options: erly_erldist::SpawnOptList,
        trace_token: Option<Term>,
    ) {
        let opts = SpawnOpts::from_erldist_options(options);
        let link = opts.link;
        let monitor = opts.monitor;
        let request = SpawnRequest {
            from: from.clone(),
            ref_: request_id.clone(),
            group_leader,
            mfa: SpawnMfa {
                module,
                function,
                arity,
            },
            args: arg_list,
            opts,
            trace_token,
        };

        // Stash the reply context keyed by the request ref, then surface the
        // request to the caller's event loop. There is no synchronous spawn
        // handler: the caller decides accept / refuse / dispatch and replies
        // via `reply_spawn_request` (with `&mut Node`, from the drive loop).
        // Until it replies, the requesting peer's spawn monitor stays pending --
        // which is exactly OTP's behaviour for an unanswered spawn_request.
        self.pending_spawn_requests.insert(
            request_id.clone(),
            SpawnRequestHandle {
                peer: from_peer.clone(),
                request_id,
                to: from,
                link,
                monitor,
                stashed_at: Instant::now(),
            },
        );
        self.pending_events.push_back(NodeEvent::SpawnRequest {
            request: Box::new(request),
        });
    }

    /// Reply to a stashed inbound `SPAWN_REQUEST`, identified by its request ref.
    ///
    /// Dispatches the `SPAWN_REPLY` (accept with the spawned pid, or refuse) to
    /// the requesting peer and consumes the stashed reply context. Replying to
    /// an unknown ref (already replied, or never requested) is a no-op. The send
    /// is best-effort (a disconnected peer drops silently), so this is
    /// infallible; the `Result` matches the `NodeSubstrate::reply_spawn_request`
    /// signature.
    pub fn reply_spawn_request(
        &mut self,
        request_ref: &Ref,
        response: SpawnResponse,
    ) -> Result<(), NodeError> {
        if let Some(handle) = self.pending_spawn_requests.remove(request_ref) {
            self.send_spawn_reply(
                &handle.peer,
                &handle.to,
                handle.request_id,
                response,
                handle.link,
                handle.monitor,
            );
        }
        Ok(())
    }

    fn send_spawn_reply(
        &mut self,
        peer: &NodeName,
        to: &Pid,
        request_id: Ref,
        response: SpawnResponse,
        link_requested: bool,
        monitor_requested: bool,
    ) {
        let (result, flags) = match &response {
            SpawnResponse::Accepted { pid } => {
                // Record the accepted-spawn monitor: the requesting REMOTE pid
                // (`to`) becomes a monitor of the accepted local pid (`pid`),
                // keyed by the spawn request_id (which OTP's `spawn_request`
                // also uses as the monitor ref -- erpc.erl:305-310). When the
                // local pid exits, `propagate_exit_from_kill` fires a wire
                // MONITOR_P_EXIT to the peer, which is how `erpc:call/4` reads
                // its result from the `'DOWN'` reason (erpc.erl:310, 543-545).
                if monitor_requested {
                    self.monitor_registry.add(
                        request_id.clone(),
                        to.clone(),
                        MonitorTarget::Pid(pid.clone()),
                    );
                }
                // Record the accepted-spawn link. OTP establishes it on the
                // SPAWNING side, inside `erl_create_process` itself: the
                // inbound request's `link` option is parsed into `SPO_LINK`
                // (`erl_process.c:12256-12259`, `erts_parse_spawn_opts`), and
                // the `SPO_LINK` branch (`erl_process.c:13061-13069`) inserts
                // a `ERTS_LNK_TYPE_DIST_PROC` link between the new process and
                // `parent_id` -- the remote requester -- BEFORE the reply goes
                // out with `ERTS_DIST_SPAWN_FLAG_LINK` set
                // (`erl_process.c:13100-13106`). Link and monitor are
                // independent: `spawn_opt(N, M, F, A, [link, monitor])`
                // establishes both, and the requester then observes both an
                // EXIT signal and a DOWN. Without this the accepted pid is a
                // real process the node has no record of -- its exit never
                // reaches the requester, and `knows_local_pid` would report it
                // dead.
                if link_requested {
                    self.link_registry.add(to.clone(), pid.clone());
                }
                (
                    SpawnResult::Spawned(pid.clone()),
                    SpawnReplyFlags::from_raw(
                        (link_requested as u64) | ((monitor_requested as u64) << 1),
                    ),
                )
            }
            SpawnResponse::Refused { reason } => (
                SpawnResult::Error(reason.clone()),
                SpawnReplyFlags::from_raw(0),
            ),
        };
        if let Some(entry) = self.peer_registry.get_mut(peer) {
            let msg = DistMessage::SpawnReply {
                request_id,
                to: to.clone(),
                flags,
                result,
                trace_token: None,
            };
            let _ = entry.connection.send(msg);
        }
    }

    /// Sweep `pending_spawn_requests` and auto-refuse any entry older than
    /// `timeout`.
    ///
    /// Called from `Node::poll` when `spawn_defer_timeout` is `Some` and the
    /// cached `next_spawn_defer_sweep` deadline has elapsed.  The sweep uses
    /// `Instant::now()` as the reference so multiple stale entries are all
    /// handled in the same pass.
    ///
    /// Each stale entry is refused via the same `send_spawn_reply` path that
    /// `reply_spawn_request(Refused)` uses, so the wire shape is identical:
    /// `SPAWN_REPLY` with `SpawnResult::Error(system_limit)` and flags=0.
    pub(crate) fn sweep_stale_spawn_requests(&mut self, timeout: Duration) {
        let now = Instant::now();
        let stale_refs: Vec<Ref> = self
            .pending_spawn_requests
            .iter()
            .filter(|(_, h)| now.duration_since(h.stashed_at) >= timeout)
            .map(|(r, _)| r.clone())
            .collect();

        for ref_ in stale_refs {
            if let Some(handle) = self.pending_spawn_requests.remove(&ref_) {
                self.send_spawn_reply(
                    &handle.peer,
                    &handle.to,
                    handle.request_id,
                    SpawnResponse::refused_system_limit(),
                    handle.link,
                    handle.monitor,
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Global responder
    // -----------------------------------------------------------------------

    fn dispatch_global(&mut self, from_peer: &NodeName, message: Term) {
        // Strip the '$gen_cast' wrapper.
        let Ok(inner) = try_strip_gen_cast(message) else {
            return; // not a gen_cast; drop silently
        };

        // Decode the phase.
        let phase = match decode_global_phase(inner) {
            Some(p) => p,
            None => return, // unrecognised cast; drop silently
        };

        let phase_kind = global_phase_kind(&phase);

        // Emit observability event (always, including Hidden mode).
        self.pending_events.push_back(NodeEvent::GlobalProtocol {
            phase: Box::new(phase.clone()),
            from: from_peer.clone(),
        });

        // Hidden mode: silently drop without responding.
        if self.mode == NodeMode::Hidden {
            return;
        }

        // Dispatch per strategy. Temporarily replace strategy to satisfy borrow
        // checker while passing a reference to the Custom handler.
        let temp = std::mem::replace(&mut self.global_strategy, GlobalStrategy::Refuse);

        let action = match &temp {
            GlobalStrategy::Refuse => GlobalAction::Drop,
            GlobalStrategy::HonestStub => {
                if let GlobalPhase::InitConnect { ref version_tag } = phase {
                    // OTP 26+ peers expect {init_connect_ack, OurNode,
                    // HisTag, MyTag} before {in_sync, OurNode, true}.
                    // global.erl:1849-1855 (sender) and
                    // global.erl:1597-1612 (handler).
                    //
                    // The wire `version_tag` is `{Vsn, HisTag}` (els[1] of
                    // the init_connect tuple). Extract HisTag as the second
                    // element; fall back to the whole term for pre-26 peers
                    // that do not include a tag.
                    let his_tag = match version_tag {
                        Term::Tuple(els) if els.len() >= 2 => els[1].clone(),
                        other => other.clone(),
                    };
                    // MyTag: a fresh ref identifying this sync session.
                    // Allocated here so the borrow of `temp` is short-lived;
                    // stored in the action and used after strategy is restored.
                    let my_tag = Term::Reference(self.process_registry.allocate_ref());
                    GlobalAction::SendInitConnectAckThenInSync { his_tag, my_tag }
                } else {
                    GlobalAction::Drop
                }
            }
            GlobalStrategy::Custom(handler) => {
                let h: &dyn GlobalHandler = handler.as_ref();
                let context = HandlerContext::Global {
                    peer: from_peer.clone(),
                    phase_kind: phase_kind.clone(),
                };
                let (response, panic_payload) = invoke_handler(
                    HandlerKind::Global,
                    context,
                    GlobalResponse::Drop,
                    std::panic::AssertUnwindSafe(|| h.handle(phase.clone(), from_peer)),
                );
                if let Some(payload) = panic_payload {
                    GlobalAction::Panic {
                        phase_kind: phase_kind.clone(),
                        payload,
                    }
                } else {
                    match response {
                        // An `InSync` response on an `InitConnect` phase must
                        // emit the init_connect_ack BEFORE in_sync, exactly as
                        // the HonestStub branch does -- OTP 26+ peers track the
                        // connect session via the ack and may cancel the sync
                        // without it (global.erl:1849-1855). On any other phase
                        // (e.g. the peer's own in_sync), a bare in_sync is the
                        // correct reply.
                        GlobalResponse::InSync => {
                            if let GlobalPhase::InitConnect { ref version_tag } = phase {
                                let his_tag = match version_tag {
                                    Term::Tuple(els) if els.len() >= 2 => els[1].clone(),
                                    other => other.clone(),
                                };
                                let my_tag = Term::Reference(self.process_registry.allocate_ref());
                                GlobalAction::SendInitConnectAckThenInSync { his_tag, my_tag }
                            } else {
                                GlobalAction::SendInSync
                            }
                        }
                        GlobalResponse::Drop => GlobalAction::Drop,
                        GlobalResponse::Disconnect => GlobalAction::Disconnect,
                    }
                }
            }
        };

        // Restore strategy before any further self mutation.
        self.global_strategy = temp;

        match action {
            GlobalAction::Drop => {}
            GlobalAction::SendInSync => {
                self.send_global_in_sync(from_peer);
            }
            GlobalAction::SendInitConnectAckThenInSync { his_tag, my_tag } => {
                // Send ack first (global.erl:1852), then in_sync (global.erl:1302).
                self.send_global_init_connect_ack(from_peer, his_tag, my_tag);
                self.send_global_in_sync(from_peer);
            }
            GlobalAction::Disconnect => {
                self.peer_registry.remove(from_peer);
                self.on_peer_disconnect(from_peer);
                self.pending_events.push_back(NodeEvent::PeerDisconnected {
                    node: from_peer.clone(),
                    reason: NodeDownCause::Closed,
                });
            }
            GlobalAction::Panic {
                phase_kind,
                payload,
            } => {
                let ctx = HandlerContext::Global {
                    peer: from_peer.clone(),
                    phase_kind,
                };
                self.pending_events.push_back(NodeEvent::HandlerPanicked {
                    kind: HandlerKind::Global,
                    context: ctx,
                    payload,
                });
                // Panic default: Disconnect.
                self.peer_registry.remove(from_peer);
                self.on_peer_disconnect(from_peer);
                self.pending_events.push_back(NodeEvent::PeerDisconnected {
                    node: from_peer.clone(),
                    reason: NodeDownCause::Closed,
                });
            }
        }
    }

    /// Send `{init_connect_ack, OurNode, HisTag, MyTag}` as a plain message
    /// to `global_name_server` on `peer`.
    ///
    /// OTP 26+ peers expect this ack before the `in_sync` cast; without it
    /// the peer keeps us in `{pending, OurNode}` and may cancel the sync.
    /// Wire shape per `global.erl::gns_volatile_send/2` (sender) and
    /// `global.erl::handle_info({init_connect_ack, ...}, ...)` (receiver):
    /// the handler is `handle_info`, NOT `handle_cast`, so the message must
    /// be sent as a bare term -- wrapping it in `{$gen_cast, ...}` would
    /// land on `handle_cast`'s catch-all and the peer would log
    /// "global_name_server received an unexpected message" instead of
    /// matching the ack against its pending-connect state.
    ///
    /// `his_tag` = the `HisTag` term extracted from the peer's
    /// `{init_connect, {Vsn, HisTag}, ...}` message.
    /// `my_tag` = a fresh term identifying this sync session.
    fn send_global_init_connect_ack(&mut self, peer: &NodeName, his_tag: Term, my_tag: Term) {
        let our_node = Term::Atom(self.name_atom.clone());
        let ack_atom = Atom::known("init_connect_ack");
        let global_ns_atom = Atom::known("global_name_server");
        // Message: bare {init_connect_ack, OurNode, HisTag, MyTag} -- no
        // gen_cast envelope (OTP routes via handle_info).
        let message = Term::Tuple(vec![Term::Atom(ack_atom), our_node, his_tag, my_tag]);
        let self_pid = self.process_registry.peek_or_synthetic_pid();
        if let Some(entry) = self.peer_registry.get_mut(peer) {
            let msg = DistMessage::RegSend {
                from: self_pid,
                to_name: global_ns_atom,
                message,
                trace_token: None,
            };
            let _ = entry.connection.send(msg);
        }
    }

    /// Send `{in_sync, OurNode, true}` as a gen_cast to `global_name_server`
    /// on `peer`.
    fn send_global_in_sync(&mut self, peer: &NodeName) {
        let our_node = Term::Atom(self.name_atom.clone());
        let gen_cast_atom = Atom::known("$gen_cast");
        let in_sync_atom = Atom::known("in_sync");
        let global_ns_atom = Atom::known("global_name_server");
        let inner = Term::Tuple(vec![
            Term::Atom(in_sync_atom),
            our_node,
            Term::Atom(Atom::known("true")),
        ]);
        let message = Term::Tuple(vec![Term::Atom(gen_cast_atom), inner]);
        let self_pid = self.process_registry.peek_or_synthetic_pid();
        if let Some(entry) = self.peer_registry.get_mut(peer) {
            let msg = DistMessage::RegSend {
                from: self_pid,
                to_name: global_ns_atom,
                message,
                trace_token: None,
            };
            let _ = entry.connection.send(msg);
        }
    }

    // -----------------------------------------------------------------------
    // Net_kernel responder
    // -----------------------------------------------------------------------

    fn dispatch_net_kernel(&mut self, from_peer: &NodeName, _from: Pid, message: Term) {
        // Classify the query shape.
        let query = classify_net_kernel_query(&message);

        match &self.net_kernel_strategy {
            NetKernelStrategy::Minimal => {
                // Silently drop -- do not emit event.
            }
            NetKernelStrategy::Participate => {
                self.pending_events.push_back(NodeEvent::NetKernelQuery {
                    from: from_peer.clone(),
                    query: query.classify_kind(),
                });
                // Respond based on the query.
                match query {
                    NetKernelQuery::Nodes(gen_call_env) => {
                        let peers: Vec<Term> = self
                            .peer_registry
                            .names_sorted()
                            .into_iter()
                            .map(|n| {
                                Term::Atom(
                                    Atom::from_utf8(n.as_str().as_bytes())
                                        .expect("NodeName already validated UTF-8"),
                                )
                            })
                            .collect();
                        let reply = Term::List {
                            elements: peers,
                            tail: Box::new(Term::Nil),
                        };
                        let _ = self.reply_gen_call(&gen_call_env, reply);
                    }
                    NetKernelQuery::GetState(gen_call_env) => {
                        // OTP reply: #{started => Started, name_type => NameType,
                        //              name => Name, name_domain => NameDomain}
                        // (net_kernel.erl:1322-1343).
                        //
                        // erly-node-blocking is always started directly, not via
                        // net_sup, so `started = dynamic`. The node name is static
                        // (not a dynamic ERTS node-name), so `name_type = static`.
                        // `name_domain` is derived from the host part of our node
                        // name: FQDN (contains a dot) => longnames, bare hostname
                        // => shortnames. This matches OTP's `-name` / `-sname`
                        // convention (net_kernel.erl create_name/3, line 2405).
                        let name_str = self.name.as_str();
                        let name_atom = Atom::from_utf8(name_str.as_bytes())
                            .expect("NodeName already validated UTF-8");
                        let host_part = self.name.host();
                        let name_domain = if host_part.contains('.') {
                            "longnames"
                        } else {
                            "shortnames"
                        };
                        let a = |s: &str| {
                            Term::Atom(Atom::from_utf8(s.as_bytes()).expect("static atom literal"))
                        };
                        let reply = Term::Map(vec![
                            (a("started"), a("dynamic")),
                            (a("name_type"), a("static")),
                            (a("name"), Term::Atom(name_atom)),
                            (a("name_domain"), a(name_domain)),
                        ]);
                        let _ = self.reply_gen_call(&gen_call_env, reply);
                    }
                    NetKernelQuery::MonitorNodes { .. } | NetKernelQuery::Other(_) => {
                        // No meaningful response in v0.1.
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // REX responder (process_info and other RPC calls)
    // -----------------------------------------------------------------------

    fn dispatch_rex(&mut self, _from_peer: &NodeName, _from: Pid, message: Term) {
        // REX receives a '$gen_call' with a {call, M, F, Args, GL} request.
        let env = match GenCallEnvelope::try_from_term(&message) {
            Some(e) => e,
            None => return, // not a gen_call; drop
        };

        // Decode the request: {call, Module, Function, ArgList, GroupLeader}.
        let call = match try_decode_rpc_call(&env.request) {
            Some(c) => c,
            None => return, // not a recognised RPC call shape; drop
        };

        // `erlang:process_info/2` is the one MFA erly-node-blocking can answer
        // (it introspects its own registries). Every other MFA cannot be
        // executed -- erly-node-blocking does not run Erlang code -- so we must
        // NOT silently drop it: rex always replies (rpc.erl:173-204, replying
        // the result or `{badrpc, _}`), and a caller blocked in `rpc:call`
        // would otherwise hang until its timeout. Reply
        // `{badrpc, {'EXIT', {undef, [{M, F, Args, []}]}}}` -- the exact shape
        // a real node returns when the function is not loaded
        // (rpc.erl:306-323, `erpc:execute_call` on an undefined MFA) -- so the
        // caller fails fast with a faithful `undef`.
        if call.module.as_str() != "erlang"
            || call.function.as_str() != "process_info"
            || call.args.len() != 2
        {
            let _ = self.reply_gen_call(&env, undef_badrpc(&call));
            return;
        }

        let target_pid = match &call.args[0] {
            Term::Pid(p) => p.clone(),
            _ => {
                let _ = self.reply_gen_call(&env, Term::Atom(Atom::known("undefined")));
                return;
            }
        };
        let item_arg = call.args[1].clone();

        let result = self.build_process_info_reply(&target_pid, &item_arg);
        let _ = self.reply_gen_call(&env, result);
    }

    fn build_process_info_reply(&self, pid: &Pid, item_arg: &Term) -> Term {
        let undefined = Term::Atom(Atom::known("undefined"));

        // OTP returns `undefined` when the pid does not exist on this node
        // (erl_bif_info.c, `process_info_aux`). Erly's substrate has no
        // standalone "all local pids" registry; a pid is known if it has a
        // mailbox subscription OR appears in the link/monitor registries
        // (the latter catches host-spawned pids accepted for a SPAWN_REQUEST,
        // which are real OTP processes from the cluster's perspective but
        // never get a local mailbox slot).
        if !self.is_local_pid(pid) || !self.knows_local_pid(pid) {
            return undefined;
        }

        match item_arg {
            Term::List { elements, .. } => {
                // List form: return [{Key, Value}] with unsupported keys omitted.
                let mut result: Vec<Term> = Vec::new();
                for key_term in elements {
                    if let Term::Atom(key_atom) = key_term
                        && let Some(value) = self.process_info_value(pid, key_atom)
                    {
                        result.push(Term::Tuple(vec![Term::Atom(key_atom.clone()), value]));
                    }
                }
                Term::List {
                    elements: result,
                    tail: Box::new(Term::Nil),
                }
            }
            Term::Nil => {
                // Empty item list: return [].
                Term::List {
                    elements: vec![],
                    tail: Box::new(Term::Nil),
                }
            }
            Term::Atom(key_atom) => {
                // Single-item form: return {Key, Value} or undefined.
                //
                // Special case: `registered_name` on an unnamed process returns
                // bare `[]`, not `{registered_name, []}`.  This is OTP's
                // documented "strange behavior because of historical reasons"
                // (erlang.erl:8452-8454).
                match self.process_info_value(pid, key_atom) {
                    Some(value)
                        if key_atom.as_str() == "registered_name"
                            && matches!(&value, Term::List { elements, .. } if elements.is_empty()) =>
                    {
                        value
                    }
                    Some(value) => Term::Tuple(vec![Term::Atom(key_atom.clone()), value]),
                    None => undefined,
                }
            }
            _ => undefined,
        }
    }

    /// Return the `process_info` value for `key` for local subscribed `pid`.
    /// Returns `None` for unsupported keys (omitted from list form).
    fn process_info_value(&self, pid: &Pid, key: &Atom) -> Option<Term> {
        let empty_list = Term::List {
            elements: vec![],
            tail: Box::new(Term::Nil),
        };
        match key.as_str() {
            "registered_name" => {
                // Special: list form returns {registered_name, []} when not registered.
                Some(
                    self.named_processes
                        .find_name_for_pid(pid)
                        .map(Term::Atom)
                        .unwrap_or(empty_list),
                )
            }
            "links" => {
                let linked = self.link_registry.linked_to(pid);
                let terms: Vec<Term> = linked.into_iter().map(Term::Pid).collect();
                Some(Term::List {
                    elements: terms,
                    tail: Box::new(Term::Nil),
                })
            }
            "monitors" => {
                let refs = self.monitor_registry.refs_for_source_pid(pid);
                let terms: Vec<Term> = refs
                    .into_iter()
                    .filter_map(|r| {
                        let entry = self.monitor_registry.get(&r)?;
                        let process_atom = Atom::known("process");
                        // OTP returns {process, {RegName, Node}} for named
                        // monitors, where Node is where the name lives
                        // (erl_bif_info.c:1810-1814, erlang.erl:8584). For a
                        // remote named monitor (`monitor(process, {Name, Node})`,
                        // recorded via `monitor_named`) that node is the remote
                        // peer; for a local named monitor it is this node. The
                        // remote node, when present, is recorded in
                        // `named_target_node`; fall back to the local node.
                        let target_node = self.monitor_registry.named_target_node(&r);
                        let target_term = match (&entry.target, target_node) {
                            (erly_symbols::MonitorTarget::Pid(p), _) => Term::Pid(p.clone()),
                            (erly_symbols::MonitorTarget::Name(a), Some(node)) => {
                                Term::Tuple(vec![
                                    Term::Atom(a.clone()),
                                    Term::Atom(
                                        Atom::from_utf8(node.as_str().as_bytes())
                                            .expect("node name is valid UTF-8"),
                                    ),
                                ])
                            }
                            (erly_symbols::MonitorTarget::Name(a), None) => Term::Tuple(vec![
                                Term::Atom(a.clone()),
                                Term::Atom(self.name_atom.clone()),
                            ]),
                        };
                        Some(Term::Tuple(vec![Term::Atom(process_atom), target_term]))
                    })
                    .collect();
                Some(Term::List {
                    elements: terms,
                    tail: Box::new(Term::Nil),
                })
            }
            "monitored_by" => {
                let pids = self.monitor_registry.sources_for_target_pid(pid);
                let terms: Vec<Term> = pids.into_iter().map(Term::Pid).collect();
                Some(Term::List {
                    elements: terms,
                    tail: Box::new(Term::Nil),
                })
            }
            "message_queue_len" => {
                let len = if let Some(arc) = self.mailbox_manager.slot_arc(pid) {
                    arc.lock().expect("mailbox slot lock poisoned").queue.len()
                } else {
                    0
                };
                // `len` is `usize`; route through `u64_to_term` so a
                // queue larger than i32::MAX serialises as `BigInt`
                // rather than silently truncating to a small int.
                Some(u64_to_term(len as u64))
            }
            "status" => {
                let waiting = Atom::known("waiting");
                Some(Term::Atom(waiting))
            }
            "trap_exit" => {
                let trap = if let Some(arc) = self.mailbox_manager.slot_arc(pid) {
                    arc.lock().expect("mailbox slot lock poisoned").trap_exit
                } else {
                    false
                };
                let v = if trap {
                    Atom::known("true")
                } else {
                    Atom::known("false")
                };
                Some(Term::Atom(v))
            }
            "group_leader" => {
                // Pids allocated locally have the node's self pid as group_leader.
                let gl = self.process_registry.peek_or_synthetic_pid();
                Some(Term::Pid(gl))
            }
            "parent" => {
                // Locally-allocated pids: undefined.
                Some(Term::Atom(Atom::known("undefined")))
            }
            "initial_call" => {
                // For locally-allocated pids: {undefined, undefined, 0}.
                let undef = Atom::known("undefined");
                Some(Term::Tuple(vec![
                    Term::Atom(undef.clone()),
                    Term::Atom(undef),
                    Term::SmallInteger(0),
                ]))
            }
            "current_function" => Some(Term::Atom(Atom::known("undefined"))),
            _ => None,
        }
    }

    // -----------------------------------------------------------------------
    // System message handler
    // -----------------------------------------------------------------------

    fn dispatch_system_message(&mut self, _from_peer: &NodeName, env: SystemMessageEnvelope) {
        let msg = classify_system_message(env.request.clone());
        let msg_kind = system_message_kind(&msg);

        let Some(handler_arc) = self.system_message_handler.as_ref().map(Arc::clone) else {
            return; // No handler: drop silently.
        };

        let context = HandlerContext::SystemMessage {
            from_pid: env.from_pid.clone(),
            message_kind: msg_kind.clone(),
        };
        let from_pid = env.from_pid.clone();
        let (reply_opt, panic_payload) = invoke_handler(
            HandlerKind::SystemMessage,
            context,
            None,
            std::panic::AssertUnwindSafe(|| handler_arc.handle(from_pid, msg)),
        );

        if let Some(payload) = panic_payload {
            let ctx = HandlerContext::SystemMessage {
                from_pid: env.from_pid.clone(),
                message_kind: msg_kind,
            };
            self.pending_events.push_back(NodeEvent::HandlerPanicked {
                kind: HandlerKind::SystemMessage,
                context: ctx,
                payload,
            });
            // Panic default: drop silently.
        } else if let Some(reply) = reply_opt {
            let reply_env = GenCallEnvelope {
                from_pid: env.from_pid,
                tag: env.tag,
                request: env.request,
            };
            // `sys:handle_system_msg` forwards `do_cmd`'s per-command reply via
            // `gen:reply(From, Reply)` with NO extra wrapping (sys.erl:826-840,
            // do_cmd at sys.erl:830-953). Each command carries its own reply
            // shape: `suspend`/`resume`/`{terminate,_}` reply the bare atom
            // `ok`; `get_state`/`{replace_state,_}` reply `{ok, State}` (the
            // callback already wraps); `get_status` replies the raw status
            // term. The `{ok, Res}` match in `send_system_msg` (sys.erl:748-754)
            // is the wrap `gen:call` itself adds around every reply
            // (gen.erl:245-247), not a wrapper the responder sends. So forward
            // the handler's reply verbatim -- the handler owns the correct
            // per-command shape, exactly as `erly-genserver-blocking`'s
            // `SysReply` does.
            let _ = self.reply_gen_call(&reply_env, reply);
        }
    }

    /// Unified local exit-signal delivery for ALL callers.
    ///
    /// Implements the OTP rule from `erlang.erl exit_signal/2` docs
    /// (lines 2520-2534) and `erl_proc_sig_queue.c:4738-4769`:
    ///
    /// - `normal` to a NON-trapping process: silently ignored.
    ///   This applies regardless of whether the signal comes from a direct
    ///   `exit(Pid, normal)` call, an inbound peer Exit2, or link propagation.
    ///   The `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag is NOT set on any of
    ///   these plain exit signals, so the rule is uniform
    ///   (`erl_proc_sig_queue.c:4758-4762`).
    ///
    /// - `kill`: bypasses `trap_exit` unconditionally; the reason is rewritten
    ///   to `killed` before it propagates to monitors and links
    ///   (`erl_proc_sig_queue.c:4740, 4767-4768`).
    ///
    /// - Any other reason: non-trapping process is killed with that reason;
    ///   trapping process receives `{'EXIT', From, Reason}` as a mailbox
    ///   message and stays alive.
    ///
    /// `from` is `Some(pid)` for inbound peer signals (where the wire carries
    /// the real sender) and `None` for substrate-originated calls (where the
    /// trapping fallback uses `to` as the sender -- an already-subscribed pid
    /// without a wire sender falls back to the destination pid itself rather
    /// than synthesising a node-level pid, to preserve existing trapping
    /// semantics). The `None` branch never arises on the non-trapping path
    /// because `normal` returns early and the kill/other paths do not need a
    /// `from` for the kill event.
    ///
    /// `force_kill_on_normal` models the per-signal
    /// `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag (`erl_proc_sig_queue.c:1808-1810`,
    /// `4758-4763`). The flag is set ONLY by `exit/2` BIF self-suicide when the
    /// caller is not trapping exits (`bif.c:1748-1763`): a process calling
    /// `exit(self(), normal)` while `!F_TRAP_EXIT` terminates anyway -- the
    /// "very old and *very strange* behaviour" called out in the OTP source.
    /// All other plain exit signals (peer Exit2, link-broken, substrate
    /// `Node::exit`) leave the flag unset, so `normal`-to-non-trapping is
    /// ignored on those paths. Only [`NodeCore::exit_self`] passes `true`.
    ///
    /// A local pid with no mailbox slot is still a real process to the rest
    /// of the cluster (e.g. an erpc-hosted process spawned via SPAWN_REQUEST).
    /// For those, we skip the slot operations but still run monitor-down and
    /// link propagation -- except for `normal`, which is ignored at all layers
    /// unless `force_kill_on_normal` is set.
    fn dispatch_exit_to_local(
        &mut self,
        to: &Pid,
        from: Option<Pid>,
        reason: Term,
        force_kill_on_normal: bool,
    ) {
        let is_kill = matches!(&reason, Term::Atom(a) if a.as_str() == "kill");
        let is_normal = matches!(&reason, Term::Atom(a) if a.as_str() == "normal");

        // No-mailbox branch: still a real OTP process (erpc-spawn case), but we
        // can only run propagation, not slot operations.
        if !self.mailbox_manager.is_subscribed(to) {
            // `normal` is ignored unless the per-signal NORMAL_KILLS flag is
            // set (erl_proc_sig_queue.c:4758-4763); only exit/2 self-suicide
            // sets it (bif.c:1748-1763).
            if is_normal && !force_kill_on_normal {
                return;
            }
            let kill_reason = if is_kill {
                Term::Atom(Atom::known("killed"))
            } else {
                reason
            };
            self.propagate_exit_from_kill(to, kill_reason);
            return;
        }

        // Read trap_exit from the mailbox slot.
        let trap = if let Some(arc) = self.mailbox_manager.slot_arc(to) {
            let slot = arc.lock().expect("mailbox slot lock poisoned");
            slot.trap_exit
        } else {
            return;
        };

        // Trapping path: deliver as `{'EXIT', From, Reason}` -- UNLESS the
        // reason is `kill`, which bypasses trap_exit unconditionally
        // (erl_proc_sig_queue.c:4740).
        //
        // When `from` is None the signal is substrate-originated (e.g.
        // `Node::exit(Pid, Reason)` invoked by Rust-side code with no pid
        // identity of its own); use the node's synthetic self pid as the
        // sender. This mirrors the OTP wire encoding where a node-originated
        // Exit2 carries the node's self-process as `From` (and is what
        // `erly-node-tokio` does on the same path -- core.rs:1119).
        if trap && !is_kill {
            let from_pid = from.unwrap_or_else(|| self.process_registry.peek_or_synthetic_pid());
            let event = MailboxEvent::Exit {
                from: from_pid,
                reason,
            };
            let _ = self.mailbox_manager.enqueue(to, event, None);
            return;
        }

        // Non-trapping path (or kill overriding trap_exit).
        //
        // `normal` to a non-trapping process: silently ignored UNLESS the
        // per-signal `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS` flag is set
        // (`erl_proc_sig_queue.c:4758-4763`). That flag is set ONLY when a
        // process exits ITSELF via `exit/2` while not trapping exits
        // (`bif.c:1748-1763`'s `exit2_suicide` clause). Plain exit signals
        // (peer Exit2, link-broken, substrate `Node::exit` to another pid)
        // never set it. So link-broken-normal and substrate `exit(Pid, normal)`
        // both fall through here; only the dedicated `exit_self` entry passes
        // `force_kill_on_normal=true` to model the "very old and *very strange*
        // behaviour" the OTP source explicitly calls out.
        if is_normal && !force_kill_on_normal {
            return;
        }

        // Translate `kill` -> `killed` before propagating to monitors and links
        // (erl_proc_sig_queue.c:4767-4768).
        let kill_reason = if is_kill {
            Term::Atom(Atom::known("killed"))
        } else {
            reason
        };
        self.mailbox_manager.kill_slot(to, kill_reason.clone());
        self.pending_events
            .push_back(NodeEvent::SubscriptionKilled {
                pid: to.clone(),
                reason: kill_reason.clone(),
            });
        self.propagate_exit_from_kill(to, kill_reason);
    }

    /// After a subscription is killed, propagate EXIT to all linked pids and
    /// fire DOWN to all monitoring pids.
    fn propagate_exit_from_kill(&mut self, killed_pid: &Pid, reason: Term) {
        // Propagate EXIT to linked pids.
        let linked = self.link_registry.remove_pid(killed_pid);
        for other in &linked {
            if self.is_local_pid(other) {
                // Link-propagation path: the unified rule applies (normal is
                // ignored, kill → killed, other reasons kill). Link-broken
                // exits never set NORMAL_KILLS (only exit/2 self-suicide does,
                // bif.c:1748-1763).
                self.dispatch_exit_to_local(other, Some(killed_pid.clone()), reason.clone(), false);
            } else if let Some(entry) = self.peer_registry.get_mut_by_atom(other.node()) {
                // Mirror `send_remote_monitor_down` (line 3190+): send the
                // payload variant when the peer negotiated ExitPayload
                // (DOP_PAYLOAD_EXIT, op 24), otherwise plain Exit (op 3).
                let msg = if entry.dflags.contains(DFlag::ExitPayload) {
                    DistMessage::PayloadExit {
                        from: killed_pid.clone(),
                        to: other.clone(),
                        reason: reason.clone(),
                        trace_token: None,
                    }
                } else {
                    DistMessage::Exit {
                        from: killed_pid.clone(),
                        to: other.clone(),
                        reason: reason.clone(),
                        trace_token: None,
                    }
                };
                let _ = entry.connection.send(msg);
            }
        }

        // Fire DOWN to all monitors watching killed_pid.
        //
        // A LOCAL watcher receives a `MonitorDown` mailbox event. A REMOTE
        // watcher (e.g. an OTP `erpc:call/4` caller that issued a
        // monitoring spawn_request, or any peer that sent MONITOR_P) must
        // instead receive a wire MONITOR_P_EXIT / PAYLOAD_MONITOR_P_EXIT --
        // the payload variant when the peer negotiated `DFlag::ExitPayload`.
        // This mirrors `erly-node-tokio::send_remote_monitor_down`
        // (core.rs:781-808) and is how erpc reads its result from the
        // `'DOWN'` reason (erpc.erl:310, 543-545).
        let monitor_refs = self.monitor_registry.refs_for_target_pid(killed_pid);
        for ref_ in &monitor_refs {
            if let Some(entry) = self.monitor_registry.remove(ref_) {
                if self.is_local_pid(&entry.from) {
                    if self.mailbox_manager.is_subscribed(&entry.from) {
                        // For a name-target monitor the DOWN object is
                        // `{Name, Node}`, not the resolved pid (OTP
                        // `erl_bif_info.c:1810-1814` and erlang.erl monitor/2
                        // docs); for a pid-target monitor it is the pid.
                        // `monitor_target_to_down_target` handles both.
                        let target = monitor_target_to_down_target(&entry.target, &self.name);
                        let event = MailboxEvent::MonitorDown {
                            ref_: ref_.clone(),
                            target,
                            reason: reason.clone(),
                        };
                        let _ = self.mailbox_manager.enqueue(&entry.from, event, None);
                    }
                } else {
                    // The MONITOR_P_EXIT `watched` field carries the monitored
                    // entity: the pid for a pid-target monitor, the registered
                    // name for an inbound name-target monitor (dist.c:1496,
                    // erts_dsig_send_m_exit uses the monitor's stored entity).
                    self.send_remote_monitor_down(
                        entry.target,
                        entry.from,
                        ref_.clone(),
                        reason.clone(),
                    );
                }
            }
        }
    }

    /// Emit a wire MONITOR_P_EXIT (or PAYLOAD_MONITOR_P_EXIT when the peer
    /// negotiated `DFlag::ExitPayload`) to a remote watcher of an exited pid.
    ///
    /// `from` is the monitored entity -- `MonitorTarget::Pid` for the
    /// accepted-spawn / pid-monitor case, `MonitorTarget::Name` for an
    /// inbound name-target monitor; `to` is the remote watching pid and its
    /// node atom selects the peer connection; `ref_` is the monitor reference.
    /// Mirrors `erly-node-tokio::send_remote_monitor_down` (core.rs:781-808).
    fn send_remote_monitor_down(&mut self, from: MonitorTarget, to: Pid, ref_: Ref, reason: Term) {
        let Some(entry) = self.peer_registry.get_mut_by_atom(to.node()) else {
            return;
        };
        let msg = if entry.dflags.contains(DFlag::ExitPayload) {
            DistMessage::PayloadMonitorPExit {
                from,
                to,
                ref_,
                reason,
            }
        } else {
            DistMessage::MonitorPExit {
                from,
                to,
                ref_,
                reason,
            }
        };
        let _ = entry.connection.send(msg);
    }

    /// Clean up links and monitors when a peer node disconnects.
    fn on_peer_disconnect(&mut self, peer: &NodeName) {
        // Drop any stashed inbound SPAWN_REQUESTs from the disconnected peer that
        // were never answered. Their reply slot can no longer be dispatched (the
        // connection is gone), so retaining them would leak one `HashMap` entry
        // per unanswered request from a vanished peer. No reply is owed -- the
        // requester is gone -- and the trust model rules out a peer flooding us
        // with unanswered requests, so this is bounded cleanup, not a DoS guard.
        self.pending_spawn_requests
            .retain(|_, handle| handle.peer != *peer);

        // Find every local pid linked to a pid on the disconnected peer.
        //
        // We iterate the link_registry directly rather than scanning
        // mailbox subscriptions, because host-spawned local pids (accepted
        // for a SPAWN_REQUEST that carried `link`, whose link
        // `send_spawn_reply` records) appear in the link registry without
        // ever subscribing a mailbox -- scanning subscriptions alone would
        // skip their link cleanup and leak the noconnection exit signal
        // that their cluster-side counterparts expect.
        let down_reason = Atom::known("noconnection");
        let down_term = Term::Atom(down_reason);

        // Collect (local_pid, remote_linked_pid) pairs from the registry
        // before mutating it. The link_registry stores links symmetrically,
        // so we iterate keys, find ones on the disconnected peer (remote
        // side), and read their linked local counterparts.
        let pairs: Vec<(Pid, Pid)> = self
            .link_registry
            .all_pids()
            .filter(|p| p.node().as_str() == peer.as_str())
            .flat_map(|remote_pid| {
                self.link_registry
                    .linked_to(remote_pid)
                    .into_iter()
                    .filter(|local_pid| self.is_local_pid(local_pid))
                    .map(move |local_pid| (local_pid, remote_pid.clone()))
            })
            .collect();

        for (local_pid, linked_pid) in pairs {
            // Peer disconnect fires a link-broken exit signal; the reason
            // is `noconnection`, which is not `normal`, so the
            // non-trapping process is always killed here (no early return
            // for normal). Unified rule applies.
            self.dispatch_exit_to_local(
                &local_pid,
                Some(linked_pid.clone()),
                down_term.clone(),
                false,
            );
            self.link_registry.remove(&local_pid, &linked_pid);
        }

        // Fire DOWN for monitors targeting the disconnected peer.
        //
        // Two sub-cases:
        //
        // 1. Pid-target (MonitorTarget::Pid): our local `from` was monitoring a
        //    pid whose node == peer. Fire DOWN noconnection to `from`.
        //
        // 2. Named-remote (MonitorTarget::Name with recorded target_node):
        //    our local `from` was monitoring a registered name on the peer via
        //    `monitor_named`. The target node is stored in `named_target_node`;
        //    fire DOWN noconnection to `from` using the name atom as the target
        //    term (mirroring OTP's dist.c:390-406 orig_name_monitors path).
        //
        // 3. Inbound named (MonitorTarget::Name, from.node == peer): the peer
        //    had sent us a MonitorP targeting one of our local names. Clean up
        //    the entry silently -- the peer is disconnected, no DOWN is needed.
        let all_monitor_refs: Vec<Ref> = self.monitor_registry.all_refs();
        for ref_ in all_monitor_refs {
            let Some(entry) = self.monitor_registry.get(&ref_) else {
                continue;
            };

            match &entry.target {
                MonitorTarget::Pid(to_pid) => {
                    if to_pid.node().as_str() != peer.as_str() {
                        continue;
                    }
                    let from = entry.from.clone();
                    let target = MonitorDownTarget::Pid(to_pid.clone());
                    let _ = entry; // end borrow before remove
                    if self.monitor_registry.remove(&ref_).is_some()
                        && self.is_local_pid(&from)
                        && self.mailbox_manager.is_subscribed(&from)
                    {
                        let event = MailboxEvent::MonitorDown {
                            ref_: ref_.clone(),
                            target,
                            reason: down_term.clone(),
                        };
                        let _ = self.mailbox_manager.enqueue(&from, event, None);
                    }
                }

                MonitorTarget::Name(name) => {
                    // Named-remote outbound: our local pid monitors a name on
                    // the disconnected peer (recorded via monitor_named). Per
                    // OTP `erlang.erl:4546-4560`, the `Object` for a named
                    // monitor's DOWN is `{Name, Node}`.
                    if let Some(target_node) = self.monitor_registry.named_target_node(&ref_)
                        && target_node == peer
                    {
                        let from = entry.from.clone();
                        let target = MonitorDownTarget::Name {
                            name: name.clone(),
                            node: target_node.clone(),
                        };
                        let _ = entry;
                        if self.monitor_registry.remove(&ref_).is_some()
                            && self.is_local_pid(&from)
                            && self.mailbox_manager.is_subscribed(&from)
                        {
                            let event = MailboxEvent::MonitorDown {
                                ref_: ref_.clone(),
                                target,
                                reason: down_term.clone(),
                            };
                            let _ = self.mailbox_manager.enqueue(&from, event, None);
                        }
                    } else if entry.from.node().as_str() == peer.as_str() {
                        // Inbound named monitor: the peer's pid was monitoring
                        // our local name. Clean up silently -- no DOWN needed
                        // (the peer is already disconnected).
                        let _ = entry;
                        self.monitor_registry.remove(&ref_);
                    }
                }
            }
        }
    }

    /// Check whether `pid` was issued by this node (same node atom + creation).
    pub(crate) fn is_local_pid(&self, pid: &Pid) -> bool {
        pid.node() == &self.name_atom && pid.creation() == self.creation
    }

    /// Whether `pid` is locally known to this node, by any means.
    ///
    /// True iff `pid` has a mailbox subscription OR appears in the link or
    /// monitor registries. The substrate has no standalone "all allocated
    /// pids" tracker, so this is the union of every place a real OTP
    /// process leaves a trace: subscribed mailbox (the usual case), link
    /// (the accepted-spawn link `send_spawn_reply` records when the inbound
    /// SPAWN_REQUEST carried `link`, plus any ordinary `link/1`), or monitor
    /// (the accepted-spawn monitor recorded under the spawn `request_id`
    /// in `send_spawn_reply`). A host-spawned pid answering a SPAWN_REQUEST
    /// never subscribes a mailbox, so the latter two are what keep it from
    /// reading as dead.
    ///
    /// Caller must check `is_local_pid(pid)` first; this helper does NOT
    /// validate the node atom or creation.
    pub(crate) fn knows_local_pid(&self, pid: &Pid) -> bool {
        self.mailbox_manager.is_subscribed(pid)
            || self.link_registry.has_pid(pid)
            || self.monitor_registry.has_pid(pid)
    }

    /// Whether `pid` refers to a live process from this node's perspective.
    ///
    /// For a local pid (same node atom AND creation), returns whether it
    /// currently has a subscribed mailbox. For a remote pid, returns `true`:
    /// liveness of remote pids is the responsibility of the owning node.
    pub(crate) fn is_process_alive(&self, pid: &Pid) -> bool {
        if self.is_local_pid(pid) {
            self.mailbox_manager.is_subscribed(pid)
        } else {
            true
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_handshake_identity(config: &NodeConfig) -> HandshakeIdentity {
    let dflags = mode_dflags(config.mode);
    HandshakeIdentity::new(
        config.name.clone(),
        config.creation,
        HandshakeRole::Acceptor,
        dflags,
    )
}

/// Encode a `u64` as the minimal `Term` integer / BigInt.
fn u64_to_term(n: u64) -> Term {
    if n <= i32::MAX as u64 {
        return Term::Integer(n as i32);
    }
    let mut digits = n.to_le_bytes().to_vec();
    while digits.last() == Some(&0) {
        digits.pop();
    }
    Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits,
    })
}

fn mode_dflags(mode: NodeMode) -> DFlags {
    // `DFlags::default()` does NOT include `DFLAG_PUBLISHED`: OTP's
    // `DFLAG_DIST_DEFAULT` excludes it and `dist_util.erl::adjust_flags/1`
    // sets it conditionally via `publish_flag/1` based on the node's
    // hidden/published policy. The Visible mode is precisely that policy
    // decision -- set the flag here so the peer sees us as a published
    // node (and lists us in `erlang:nodes/0`). The Hidden clear is
    // defensive (default already lacks the flag) and stays for symmetry.
    match mode {
        NodeMode::Hidden => DFlags::default().clear(DFlag::Published),
        NodeMode::Visible => DFlags::default().set(DFlag::Published),
    }
}

/// Build the accept predicate that applies OTP's simultaneous-connect
/// tiebreak.
///
/// Returns:
/// - `Refuse` (wire `nok`) when we have an outbound handshake in flight
///   to the inbound peer AND our node name is lexicographically greater
///   than theirs.
/// - `AllowSimultaneous` (wire `ok_simultaneous`) when we have an
///   outbound handshake in flight AND our name is lexicographically
///   less than or equal to theirs.
/// - `Accept` (wire `ok`) in all other cases.
///
/// Reference: `lib/kernel/src/net_kernel.erl:1500-1542` -- the
/// `accept_pending` handler in OTP's net_kernel applies exactly this
/// `MyNode > Node andalso Pending == pending` test before deciding to
/// reject inbound (line 1511-1512, mapped to wire `nok` by
/// `dist_util.erl:341`) versus displace the outbound owner and reply
/// `ok_pending` (line 1525, mapped to wire `ok_simultaneous` by
/// `dist_util.erl:336`).
fn make_accept_predicate(
    my_name: NodeName,
    pending_outbounds: Arc<Mutex<HashSet<NodeName>>>,
) -> Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync> {
    Box::new(move |peer: &NodeName| {
        let pending = match pending_outbounds.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if pending.contains(peer) {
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

/// RAII guard that records a pending outbound and clears it on drop.
struct PendingOutboundGuard<'a> {
    set: &'a Arc<Mutex<HashSet<NodeName>>>,
    peer: NodeName,
}

impl<'a> PendingOutboundGuard<'a> {
    fn insert(set: &'a Arc<Mutex<HashSet<NodeName>>>, peer: NodeName) -> Self {
        if let Ok(mut g) = set.lock() {
            g.insert(peer.clone());
        }
        Self { set, peer }
    }
}

impl Drop for PendingOutboundGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut g) = self.set.lock() {
            g.remove(&self.peer);
        }
    }
}

fn map_bind_error(e: DistBlockingError) -> NodeError {
    match e {
        DistBlockingError::Bind { addr, source } => NodeError::BindFailed {
            addr,
            source: Box::new(source),
        },
        other => NodeError::HandshakeFailed { source: other },
    }
}

// ---------------------------------------------------------------------------
// Internal action type for the global dispatch state machine
// ---------------------------------------------------------------------------

enum GlobalAction {
    Drop,
    SendInSync,
    /// Send the OTP 26+ `init_connect_ack` before the `in_sync` cast.
    ///
    /// `his_tag` is the `HisTag` extracted from the peer's
    /// `{init_connect, {Vsn, HisTag}, ...}` message (position 1 of the
    /// inner `{Vsn, HisTag}` tuple, i.e. `version_tag[1]`).
    /// `my_tag` is a fresh term we generate to identify this session;
    /// the peer echoes it back in subsequent messages so we can correlate.
    SendInitConnectAckThenInSync {
        his_tag: Term,
        my_tag: Term,
    },
    Disconnect,
    Panic {
        phase_kind: GlobalPhaseKind,
        payload: String,
    },
}

// ---------------------------------------------------------------------------
// Internal net_kernel query classifier
// ---------------------------------------------------------------------------

enum NetKernelQuery {
    Nodes(GenCallEnvelope),
    // OTP: net_kernel:get_state/0 sends gen_server:call(net_kernel, get_state)
    // (net_kernel.erl:338), producing {'$gen_call', {Pid, Tag}, get_state} on
    // the wire. The handle_call clause at net_kernel.erl:1322 matches the bare
    // atom get_state (not a tuple).
    GetState(GenCallEnvelope),
    MonitorNodes { enabled: bool, options: Term },
    Other(Term),
}

impl NetKernelQuery {
    fn classify_kind(&self) -> NetKernelQueryKind {
        match self {
            Self::Nodes(_) => NetKernelQueryKind::Nodes,
            Self::GetState(_) => NetKernelQueryKind::GetState,
            Self::MonitorNodes { enabled, options } => NetKernelQueryKind::MonitorNodes {
                enabled: *enabled,
                options: options.clone(),
            },
            Self::Other(t) => NetKernelQueryKind::Other(t.clone()),
        }
    }
}

fn classify_net_kernel_query(message: &Term) -> NetKernelQuery {
    // Try to decode as a '$gen_call' first.
    if let Some(env) = GenCallEnvelope::try_from_term(message) {
        let req = &env.request;
        // {nodes} or {nodes, options}
        if let Term::Tuple(els) = req
            && !els.is_empty()
            && matches!(&els[0], Term::Atom(a) if a.as_str() == "nodes")
        {
            return NetKernelQuery::Nodes(env);
        }
        // get_state: bare atom (net_kernel.erl:338 -> gen_server:call(net_kernel,
        // get_state); handler at net_kernel.erl:1322 is handle_call(get_state, ...)).
        if matches!(req, Term::Atom(a) if a.as_str() == "get_state") {
            return NetKernelQuery::GetState(env);
        }
        // monitor_nodes: {monitor_nodes, Flag} or {monitor_nodes, Flag, Options}
        if let Term::Tuple(els) = req
            && els.len() >= 2
            && matches!(&els[0], Term::Atom(a) if a.as_str() == "monitor_nodes")
        {
            let enabled = matches!(&els[1], Term::Atom(a) if a.as_str() == "true");
            let options = els.get(2).cloned().unwrap_or(Term::Nil);
            return NetKernelQuery::MonitorNodes { enabled, options };
        }
        return NetKernelQuery::Other(message.clone());
    }
    NetKernelQuery::Other(message.clone())
}

// ---------------------------------------------------------------------------
// Internal: RPC call decoder for rex
// ---------------------------------------------------------------------------

struct RpcCall {
    module: Atom,
    function: Atom,
    args: Vec<Term>,
}

fn try_decode_rpc_call(request: &Term) -> Option<RpcCall> {
    // Two rex request shapes are reachable via `gen_server:call({rex, Node},
    // ...)`: `{call, M, F, A, GL}` from `rpc:call`'s pre-OTP-25 path /
    // direct callers, and `{block_call, M, F, A, GL}` from
    // `rpc:block_call/5` (`rpc.erl:201, 531-535, 565-575`). The peer-side
    // semantic distinction is "spawn a worker" vs "run synchronously on the
    // rex gen_server" -- a distinction that is invisible to us because we
    // are the responder, not the executor. Decoding both shapes the same way
    // is correct.
    let els = match request {
        Term::Tuple(e) if e.len() == 5 => e,
        _ => return None,
    };
    if !matches!(&els[0], Term::Atom(a) if a.as_str() == "call" || a.as_str() == "block_call") {
        return None;
    }
    let module = match &els[1] {
        Term::Atom(a) => a.clone(),
        _ => return None,
    };
    let function = match &els[2] {
        Term::Atom(a) => a.clone(),
        _ => return None,
    };
    // Args is a proper list of terms.
    let args = match &els[3] {
        Term::List { elements, .. } => elements.clone(),
        Term::Nil => vec![],
        _ => return None,
    };
    Some(RpcCall {
        module,
        function,
        args,
    })
}

/// Build the `{badrpc, {'EXIT', {undef, [{Module, Function, Args, []}]}}}`
/// reply for a rex `{call, ...}` whose MFA erly-node-blocking cannot execute.
///
/// This is the term a real OTP node returns when the requested function is
/// not loaded: `rpc:execute_call/3` (rpc.erl:306-323) wraps the `undef`
/// `error:` exception from `erpc:execute_call` into `{badrpc, {'EXIT', _}}`.
/// `undef`'s reason carries the `[{M, F, ArgsOrArity, Location}]` stack frame
/// (`erl_bif.c` / the loader); we use the actual argument list and an empty
/// location, the shape a caller expects.
fn undef_badrpc(call: &RpcCall) -> Term {
    let frame = Term::Tuple(vec![
        Term::Atom(call.module.clone()),
        Term::Atom(call.function.clone()),
        Term::List {
            elements: call.args.clone(),
            tail: Box::new(Term::Nil),
        },
        Term::Nil,
    ]);
    let undef = Term::Tuple(vec![
        Term::Atom(Atom::known("undef")),
        Term::List {
            elements: vec![frame],
            tail: Box::new(Term::Nil),
        },
    ]);
    let exit = Term::Tuple(vec![Term::Atom(Atom::known("EXIT")), undef]);
    Term::Tuple(vec![Term::Atom(Atom::known("badrpc")), exit])
}

// The system-message decoder functions (try_decode_system_message /
// classify_system_message) and SystemMessageEnvelope are shared via
// erly-node-substrate (imported at the top of this file) so both
// erly-node-blocking and erly-node-tokio use one copy.

fn system_message_kind(msg: &SystemMessage) -> SystemMessageKind {
    match msg {
        SystemMessage::GetState => SystemMessageKind::GetState,
        SystemMessage::GetStatus => SystemMessageKind::GetStatus,
        SystemMessage::Resume => SystemMessageKind::Resume,
        SystemMessage::Suspend => SystemMessageKind::Suspend,
        SystemMessage::Terminate { .. } => SystemMessageKind::Terminate,
        SystemMessage::ReplaceState(_) => SystemMessageKind::ReplaceState,
        SystemMessage::ChangeCode { .. } => SystemMessageKind::ChangeCode,
        SystemMessage::Debug(_) => SystemMessageKind::Debug,
        SystemMessage::Other(_) => SystemMessageKind::Other,
    }
}

// ---------------------------------------------------------------------------
// Internal: global protocol helpers
// ---------------------------------------------------------------------------

/// Decode a `global` protocol cast payload into a typed [`GlobalPhase`].
///
/// Consumes the term: the `exchange` and `resolved` phases carry the peer's
/// whole name registry as list fields, so every field moves out of the tuple
/// rather than being cloned.
fn decode_global_phase(inner: Term) -> Option<GlobalPhase> {
    // Read the tag and arity through a borrow first, so the shape is known
    // before anything moves out.
    let (tag, arity) = match &inner {
        Term::Tuple(els) => match els.first() {
            Some(Term::Atom(a)) => (a.clone(), els.len()),
            _ => return None,
        },
        _ => return None,
    };
    let mut els = erly_etf::into_tuple(inner, arity)
        .ok()?
        .into_iter()
        // The tag, already read above.
        .skip(1);
    match tag.as_str() {
        "init_connect" if arity >= 2 => Some(GlobalPhase::InitConnect {
            version_tag: els.next().expect("arity >= 2"),
        }),
        // Wire: {lock_is_set, Node, MyTag, LockId} (global.erl:1192).
        "lock_is_set" if arity >= 4 => {
            let node = els.next().expect("arity >= 4");
            let my_tag = els.next().expect("arity >= 4");
            let lock_id = els.next().expect("arity >= 4");
            Some(GlobalPhase::LockIsSet {
                node,
                my_tag,
                lock_id,
            })
        }
        "exchange" if arity >= 4 => {
            let name_list = global_list_field(els.next().expect("arity >= 4"));
            let name_ext_list = global_list_field(els.next().expect("arity >= 4"));
            let my_tag = els.next().expect("arity >= 4");
            Some(GlobalPhase::Exchange {
                name_list,
                name_ext_list,
                my_tag,
            })
        }
        // Wire: {resolved, Node, HisResolved, HisKnown, _Unused, Names_ext, MyTag}
        // (global.erl:1256).  els[4] is `_Unused` and is skipped.
        "resolved" if arity >= 7 => {
            let node = els.next().expect("arity >= 7");
            let his_resolved = els.next().expect("arity >= 7");
            let his_known = els.next().expect("arity >= 7");
            els.next().expect("arity >= 7"); // _Unused
            let names_ext = global_list_field(els.next().expect("arity >= 7"));
            let my_tag = els.next().expect("arity >= 7");
            Some(GlobalPhase::Resolved {
                node,
                his_resolved,
                his_known,
                names_ext,
                my_tag,
            })
        }
        "in_sync" if arity >= 3 => {
            els.next().expect("arity >= 3"); // Node
            let is_known =
                matches!(&els.next().expect("arity >= 3"), Term::Atom(a) if a.as_str() == "true");
            Some(GlobalPhase::InSync { is_known })
        }
        _ => None,
    }
}

/// Take the elements of a `global` list field without copying them.
///
/// `Nil` is the empty list; a `List` yields its elements (improper tails are
/// tolerated, matching what OTP peers actually put on the wire); anything
/// else is wrapped as a single-element list rather than dropped, so a
/// malformed field still reaches the handler intact.
fn global_list_field(mut term: Term) -> Vec<Term> {
    match &mut term {
        Term::Nil => vec![],
        Term::List { elements, .. } => std::mem::take(elements),
        _ => vec![term],
    }
}

fn global_phase_kind(phase: &GlobalPhase) -> GlobalPhaseKind {
    match phase {
        GlobalPhase::InitConnect { .. } => GlobalPhaseKind::InitConnect,
        GlobalPhase::LockIsSet { .. } => GlobalPhaseKind::LockIsSet,
        GlobalPhase::Exchange { .. } => GlobalPhaseKind::Exchange,
        GlobalPhase::Resolved { .. } => GlobalPhaseKind::Resolved,
        GlobalPhase::InSync { .. } => GlobalPhaseKind::InSync,
    }
}

#[cfg(test)]
mod client_split_tests {
    //! Unit coverage for the `NodeCore::is_rpc_reply` split classifier that
    //! `NodePeerHandle::poll` uses. Documents exactly which inbound
    //! messages a Node-hosted client's `Rpc` claims vs which route to the Node.
    use super::*;

    fn pid(id: u32) -> Pid {
        Pid::new(Atom::known("n@h"), id, 0, 4)
    }
    fn aref() -> Ref {
        Ref::new(Atom::known("n@h"), 4, &[1, 2, 3]).expect("test ref")
    }

    /// Convenience: accept all aliases (the NodePeerHandle adapter's default
    /// when it cannot inspect the Rpc's alias index).
    fn any_alias(_: &Ref) -> bool {
        true
    }

    /// Convenience: reject all aliases (simulates an Rpc with no outstanding calls).
    fn no_alias(_: &Ref) -> bool {
        false
    }

    #[test]
    fn alias_send_goes_to_client_when_alias_outstanding() {
        // AliasSend with a matching outstanding alias is an RPC reply.
        let r = aref();
        let m = DistMessage::AliasSend {
            from: pid(9),
            alias: r.clone(),
            message: Term::Nil,
            trace_token: None,
        };
        assert!(NodeCore::is_rpc_reply(&m, &pid(1), &|a| a == &r));
    }

    #[test]
    fn alias_send_not_rpc_reply_when_alias_not_outstanding() {
        // F-0008: AliasSend whose alias is NOT in the outstanding index must
        // return false so the message routes to the normal Node path rather than
        // being silently consumed by the Rpc layer.
        let r = aref();
        let other_ref = Ref::new(Atom::known("n@h"), 4, &[9, 9, 9]).expect("other ref");
        let m = DistMessage::AliasSend {
            from: pid(9),
            alias: other_ref,
            message: Term::Nil,
            trace_token: None,
        };
        // The outstanding set contains only `r`; `other_ref` is not in it.
        assert!(!NodeCore::is_rpc_reply(&m, &pid(1), &|a| a == &r));
    }

    #[test]
    fn alias_send_with_any_alias_predicate_always_goes_to_client() {
        // The NodePeerHandle adapter passes |_| true to preserve the previous
        // "accept all AliasSend" behaviour when Rpc is not accessible.
        let m = DistMessage::AliasSend {
            from: pid(9),
            alias: aref(),
            message: Term::Nil,
            trace_token: None,
        };
        assert!(NodeCore::is_rpc_reply(&m, &pid(1), &any_alias));
    }

    #[test]
    fn altact_alias_reply_goes_to_client_but_exit_does_not() {
        // Modern OTP-28+ peers deliver the alias reply via ALTACT_SIG_SEND.
        let r = aref();
        let reply = DistMessage::AltactSigSend {
            from: pid(9),
            to: AltactTarget::Alias(r.clone()),
            is_exit: false,
            prio: false,
            payload: Term::Nil,
            trace_token: None,
        };
        assert!(NodeCore::is_rpc_reply(&reply, &pid(1), &|a| a == &r));

        // Same alias, but not outstanding -> not an RPC reply.
        assert!(!NodeCore::is_rpc_reply(&reply, &pid(1), &no_alias));

        // An ALTACT exit signal is peer traffic, not an RPC reply.
        let exit = DistMessage::AltactSigSend {
            from: pid(9),
            to: AltactTarget::Alias(aref()),
            is_exit: true,
            prio: false,
            payload: Term::Atom(Atom::known("killed")),
            trace_token: None,
        };
        assert!(!NodeCore::is_rpc_reply(&exit, &pid(1), &any_alias));
    }

    #[test]
    fn spawn_and_monitor_exit_replies_filtered_by_target() {
        let me = pid(1);
        let mpx_me = DistMessage::MonitorPExit {
            from: MonitorTarget::Pid(pid(9)),
            to: me.clone(),
            ref_: aref(),
            reason: Term::Nil,
        };
        let mpx_other = DistMessage::MonitorPExit {
            from: MonitorTarget::Pid(pid(9)),
            to: pid(2),
            ref_: aref(),
            reason: Term::Nil,
        };
        assert!(NodeCore::is_rpc_reply(&mpx_me, &me, &any_alias));
        assert!(!NodeCore::is_rpc_reply(&mpx_other, &me, &any_alias));

        let pmx_me = DistMessage::PayloadMonitorPExit {
            from: MonitorTarget::Pid(pid(9)),
            to: me.clone(),
            ref_: aref(),
            reason: Term::Nil,
        };
        assert!(NodeCore::is_rpc_reply(&pmx_me, &me, &any_alias));
    }

    #[test]
    fn send_and_monitor_to_self_pid_route_to_node() {
        // Send-to-self_pid is peer-side IO (group_leader = self_pid) or another
        // message -> the Node's mailbox, NOT the Rpc (which would drop it).
        let me = pid(1);
        let send_me = DistMessage::Send {
            to: me.clone(),
            message: Term::Nil,
            trace_token: None,
        };
        assert!(!NodeCore::is_rpc_reply(&send_me, &me, &any_alias));

        // MonitorP-to-self_pid is a real monitor on a real pid -> the Node.
        let mon_me = DistMessage::MonitorP {
            from: pid(9),
            to: MonitorTarget::Pid(me.clone()),
            ref_: aref(),
        };
        assert!(!NodeCore::is_rpc_reply(&mon_me, &me, &any_alias));

        // RegSend (incoming named send / call) -> the Node.
        let reg = DistMessage::RegSend {
            from: pid(9),
            to_name: Atom::known("svc"),
            message: Term::Nil,
            trace_token: None,
        };
        assert!(!NodeCore::is_rpc_reply(&reg, &me, &any_alias));
    }
}

#[cfg(test)]
mod global_phase_decode_tests {
    //! Coverage for `decode_global_phase`: field mapping against OTP's wire
    //! shape (global.erl:1192 for lock_is_set; global.erl:1256 for resolved).
    use super::*;

    fn atom_term(s: &str) -> Term {
        Term::Atom(Atom::known(s))
    }

    fn make_tuple(els: Vec<Term>) -> Term {
        Term::Tuple(els)
    }

    /// F-0005: `lock_is_set` is a 4-element tuple
    /// `{lock_is_set, Node, MyTag, LockId}` (global.erl:1192).
    /// Before the fix: guard `>= 3`, `els[1]` -> lock_id (should be node),
    /// `els[3]` (LockId) dropped.
    #[test]
    fn lock_is_set_decodes_correct_fields() {
        // {lock_is_set, some_node, my_tag_val, lock_id_val}
        let inner = make_tuple(vec![
            atom_term("lock_is_set"),
            atom_term("some_node@host"),
            atom_term("my_tag_val"),
            atom_term("lock_id_val"),
        ]);
        let phase =
            decode_global_phase(inner).expect("should decode a 4-element lock_is_set tuple");
        match phase {
            GlobalPhase::LockIsSet {
                node,
                lock_id,
                my_tag,
            } => {
                assert_eq!(
                    node,
                    atom_term("some_node@host"),
                    "node field should be els[1]"
                );
                assert_eq!(my_tag, atom_term("my_tag_val"), "my_tag should be els[2]");
                assert_eq!(
                    lock_id,
                    atom_term("lock_id_val"),
                    "lock_id should be els[3]"
                );
            }
            other => panic!("expected LockIsSet, got {other:?}"),
        }
    }

    /// F-0005 boundary: a 3-element lock_is_set tuple must NOT decode
    /// (the 4th element is required per global.erl:1192).
    #[test]
    fn lock_is_set_three_elements_is_rejected() {
        let inner = make_tuple(vec![
            atom_term("lock_is_set"),
            atom_term("some_node@host"),
            atom_term("my_tag_val"),
            // LockId missing
        ]);
        assert!(
            decode_global_phase(inner).is_none(),
            "3-element lock_is_set should not decode"
        );
    }

    /// F-0006: `resolved` is a 7-element tuple
    /// `{resolved, Node, HisResolved, HisKnown, _Unused, Names_ext, MyTag}`
    /// (global.erl:1256).  Before the fix: guard `>= 5`, every field off by one.
    #[test]
    fn resolved_decodes_correct_fields() {
        // {resolved, node_val, his_resolved_val, his_known_val, unused, names_ext_val, my_tag_val}
        let names_ext_list = Term::List {
            elements: vec![atom_term("name_a")],
            tail: Box::new(Term::Nil),
        };
        let inner = make_tuple(vec![
            atom_term("resolved"),
            atom_term("node_val"),
            atom_term("his_resolved_val"),
            atom_term("his_known_val"),
            atom_term("unused"),
            names_ext_list.clone(),
            atom_term("my_tag_val"),
        ]);
        let phase = decode_global_phase(inner).expect("should decode a 7-element resolved tuple");
        match phase {
            GlobalPhase::Resolved {
                node,
                his_resolved,
                his_known,
                names_ext,
                my_tag,
            } => {
                assert_eq!(node, atom_term("node_val"), "node should be els[1]");
                assert_eq!(
                    his_resolved,
                    atom_term("his_resolved_val"),
                    "his_resolved should be els[2]"
                );
                assert_eq!(
                    his_known,
                    atom_term("his_known_val"),
                    "his_known should be els[3]"
                );
                // els[4] is _Unused, skipped
                assert_eq!(
                    names_ext,
                    vec![atom_term("name_a")],
                    "names_ext should be els[5]"
                );
                assert_eq!(my_tag, atom_term("my_tag_val"), "my_tag should be els[6]");
            }
            other => panic!("expected Resolved, got {other:?}"),
        }
    }

    /// F-0006 boundary: a 6-element resolved tuple must NOT decode
    /// (the 7th element MyTag is required).
    #[test]
    fn resolved_six_elements_is_rejected() {
        let inner = make_tuple(vec![
            atom_term("resolved"),
            atom_term("node_val"),
            atom_term("his_resolved_val"),
            atom_term("his_known_val"),
            atom_term("unused"),
            Term::Nil, // names_ext
                       // MyTag missing
        ]);
        assert!(
            decode_global_phase(inner).is_none(),
            "6-element resolved should not decode"
        );
    }
}
