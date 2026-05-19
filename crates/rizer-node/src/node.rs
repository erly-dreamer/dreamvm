use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use rizer_erldist::{DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use rizer_erldist_blocking::{
    AcceptOptions, ConnectOptions, DistBlockingError, DistListener, DistListenerNoEpmd, bind,
    bind_without_epmd, connect, connect_at,
};
use rizer_symbols::{Atom, NodeName, Pid, Ref};

use crate::config::{NodeConfig, NodeMode};
use crate::error::NodeError;
use crate::events::{NodeDownReason, NodeEvent, PeerDirection};
use crate::identity::ProcessRegistry;
use crate::names::NamedProcessRegistry;
use crate::peers::{PeerEntry, PeerRegistry};

/// Listener abstraction holding either a real-EPMD or no-EPMD listener.
///
/// The no-EPMD variant exists solely for unit tests that cannot assume a
/// running EPMD daemon. Production code always uses the `Epmd` arm.
enum NodeListener {
    Epmd(DistListener),
    #[doc(hidden)]
    NoEpmd(DistListenerNoEpmd),
}

impl NodeListener {
    fn local_addr(&self) -> SocketAddr {
        match self {
            Self::Epmd(l) => l.local_addr(),
            Self::NoEpmd(l) => l.local_addr(),
        }
    }

    fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<rizer_erldist_blocking::DistConnection, DistBlockingError> {
        match self {
            Self::Epmd(l) => l.accept_with_timeout(timeout),
            Self::NoEpmd(l) => l.accept_with_timeout(timeout),
        }
    }
}

/// A Rust-side BEAM distribution node.
///
/// Owns the TCP listener, EPMD registration (via the held listener), the
/// process registry, named-process registry, and the peer registry. Drive
/// the node's lifecycle via [`Node::poll`].
///
/// See `docs/crates/rizer-node.md` for full scope and design notes.
pub struct Node {
    name: NodeName,
    creation: u32,
    dflags: DFlags,
    cookie: String,
    listener: NodeListener,
    peer_registry: PeerRegistry,
    process_registry: ProcessRegistry,
    named_processes: NamedProcessRegistry,
    pending_events: VecDeque<NodeEvent>,
}

impl Node {
    /// Start a listening dist node from `config`.
    ///
    /// Validates the config, binds the TCP listener, registers with EPMD, and
    /// returns a ready `Node`. The EPMD registration is kept alive by the
    /// internal listener; dropping the `Node` (via [`Node::shutdown`])
    /// deregisters it.
    pub fn start(config: NodeConfig) -> Result<Self, NodeError> {
        config.validate()?;
        let identity = make_handshake_identity(&config);
        let listener = bind(
            config.bind,
            identity,
            config.cookie.clone(),
            AcceptOptions::default(),
        )
        .map_err(map_bind_error)?;
        Self::from_parts(
            config.name,
            config.creation,
            mode_dflags(config.mode),
            config.cookie,
            NodeListener::Epmd(listener),
        )
    }

    /// Test helper: bind the TCP listener without EPMD registration.
    ///
    /// Use this in unit tests that need an acceptor without a running EPMD
    /// daemon. Production code always uses [`Node::start`].
    #[doc(hidden)]
    pub fn start_no_epmd(config: NodeConfig) -> Result<Self, NodeError> {
        config.validate()?;
        let identity = make_handshake_identity(&config);
        let listener = bind_without_epmd(
            config.bind,
            identity,
            config.cookie.clone(),
            AcceptOptions::default(),
        )
        .map_err(map_bind_error)?;
        Self::from_parts(
            config.name,
            config.creation,
            mode_dflags(config.mode),
            config.cookie,
            NodeListener::NoEpmd(listener),
        )
    }

    fn from_parts(
        name: NodeName,
        creation: u32,
        dflags: DFlags,
        cookie: String,
        listener: NodeListener,
    ) -> Result<Self, NodeError> {
        let node_atom = Atom::from_utf8(name.as_str().as_bytes())
            .expect("NodeName::parse already validated UTF-8");
        let process_registry = ProcessRegistry::new(node_atom, creation);
        Ok(Self {
            name,
            creation,
            dflags,
            cookie,
            listener,
            peer_registry: PeerRegistry::new(),
            process_registry,
            named_processes: NamedProcessRegistry::new(),
            pending_events: VecDeque::new(),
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
    pub fn local_pid(&mut self) -> Pid {
        self.process_registry.allocate_pid()
    }

    /// Allocate a fresh local reference from this node's process registry.
    pub fn local_ref(&mut self) -> Ref {
        self.process_registry.allocate_ref()
    }

    /// Register a name -> pid mapping.
    ///
    /// Fails with `NodeError::NameAlreadyRegistered` if the name is taken.
    pub fn register_name(&mut self, name: Atom, pid: Pid) -> Result<(), NodeError> {
        self.named_processes.register_name(name, pid)
    }

    /// Remove a name -> pid mapping.
    ///
    /// Fails with `NodeError::NameNotRegistered` if the name is absent.
    pub fn unregister_name(&mut self, name: Atom) -> Result<(), NodeError> {
        self.named_processes.unregister_name(name)
    }

    /// Look up the pid registered under `name`.
    pub fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.named_processes.whereis(name)
    }

    /// All currently-registered names, sorted alphabetically.
    pub fn registered_names(&self) -> Vec<Atom> {
        self.named_processes.registered_names()
    }

    /// All currently-connected peer names, sorted alphabetically.
    pub fn peers(&self) -> Vec<NodeName> {
        self.peer_registry.names_sorted()
    }

    /// Number of currently-connected peers.
    pub fn peer_count(&self) -> usize {
        self.peer_registry.len()
    }

    /// Drive the node for up to `timeout`.
    ///
    /// Drains pending TCP accepts, completing the dist handshake for each new
    /// inbound connection, and drives each established peer's tick loop to
    /// detect disconnections. Returns all events accumulated during this call.
    ///
    /// Handshake failures produce `NodeEvent::InboundHandshakeFailed` entries
    /// rather than propagating as errors; the node stays up.
    pub fn poll(&mut self, timeout: Duration) -> Vec<NodeEvent> {
        let deadline = Instant::now() + timeout;

        // Drain pending accepts within the overall budget.
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline - now;
            // Per-accept slice: 1 ms, or whatever remains if smaller.
            let slice = remaining.min(Duration::from_millis(1));

            match self.listener.accept_with_timeout(slice) {
                Ok(conn) => {
                    let peer_info = conn.peer().clone();
                    let negotiated = conn.negotiated_flags();
                    let entry = PeerEntry {
                        direction: PeerDirection::Inbound,
                        creation: peer_info.creation,
                        dflags: negotiated,
                        connection: conn,
                    };
                    let node_name = peer_info.name.clone();
                    self.peer_registry.insert(node_name.clone(), entry);
                    self.pending_events.push_back(NodeEvent::PeerConnected {
                        node: node_name,
                        direction: PeerDirection::Inbound,
                    });
                }
                Err(DistBlockingError::Timeout { .. }) => {
                    // No connection arrived in the slice; budget exhausted or
                    // nothing pending -- exit the accept loop.
                    break;
                }
                Err(DistBlockingError::TooManyPendingHandshakes { .. }) => {
                    // Backpressure on handshakes; skip this poll cycle.
                    break;
                }
                Err(e) => {
                    self.pending_events
                        .push_back(NodeEvent::InboundHandshakeFailed {
                            peer: None,
                            error: e.to_string(),
                        });
                    // Continue the loop; one failure does not halt the accept
                    // loop for this poll cycle.
                }
            }
        }

        // Drive each peer's tick to surface disconnection events.
        let peer_names: Vec<NodeName> = self.peer_registry.names_sorted();
        for name in peer_names {
            if let Some(entry) = self.peer_registry.get_mut(&name) {
                // Use a zero-duration poll to flush buffered events and check
                // the tick deadline without blocking.
                match entry.connection.poll(Duration::ZERO) {
                    Ok(_events) => {
                        // Inbound message dispatch is handled in a later chunk;
                        // discard events for now.
                    }
                    Err(DistBlockingError::PeerNotResponding) => {
                        self.pending_events.push_back(NodeEvent::PeerDisconnected {
                            node: name.clone(),
                            reason: NodeDownReason::PeerNotResponding,
                        });
                        self.peer_registry.remove(&name);
                    }
                    Err(e) => {
                        let reason_str = e.to_string();
                        self.pending_events.push_back(NodeEvent::PeerDisconnected {
                            node: name.clone(),
                            reason: NodeDownReason::Error(reason_str),
                        });
                        self.peer_registry.remove(&name);
                    }
                }
            }
        }

        self.pending_events.drain(..).collect()
    }

    /// Establish an outbound dist connection to `peer`.
    ///
    /// Looks up `peer` via EPMD, performs the full initiator handshake, and
    /// registers the connection in the peer registry. Returns a mutable
    /// reference to the stored connection.
    ///
    /// If `peer` is already connected, returns the existing connection without
    /// dialling again.
    ///
    /// Fails with `NodeError::ConnectFailed` if the handshake does not complete.
    pub fn connect(
        &mut self,
        peer: &NodeName,
    ) -> Result<&mut rizer_erldist_blocking::DistConnection, NodeError> {
        if self.peer_registry.contains(peer) {
            return Ok(&mut self
                .peer_registry
                .get_mut(peer)
                .expect("just checked contains")
                .connection);
        }

        let identity = HandshakeIdentity::new(
            self.name.clone(),
            self.creation,
            HandshakeRole::Initiator,
            self.dflags,
        );
        let conn =
            connect(&identity, peer, &self.cookie, &ConnectOptions::default()).map_err(|e| {
                NodeError::ConnectFailed {
                    node: peer.clone(),
                    reason: e.to_string(),
                }
            })?;

        let peer_info = conn.peer().clone();
        let negotiated = conn.negotiated_flags();
        let entry = PeerEntry {
            direction: PeerDirection::Outbound,
            creation: peer_info.creation,
            dflags: negotiated,
            connection: conn,
        };
        let node_name = peer.clone();
        self.peer_registry.insert(node_name.clone(), entry);
        self.pending_events.push_back(NodeEvent::PeerConnected {
            node: node_name.clone(),
            direction: PeerDirection::Outbound,
        });

        Ok(&mut self
            .peer_registry
            .get_mut(&node_name)
            .expect("just inserted")
            .connection)
    }

    /// Establish an outbound dist connection to `peer` at a known `addr`,
    /// bypassing EPMD.
    ///
    /// Identical to [`Node::connect`] except it skips the EPMD port lookup
    /// and dials `addr` directly. Intended for unit tests that wire a
    /// scripted dist harness without a running EPMD daemon.
    #[doc(hidden)]
    pub fn connect_at_addr(
        &mut self,
        peer: &NodeName,
        addr: SocketAddr,
    ) -> Result<&mut rizer_erldist_blocking::DistConnection, NodeError> {
        if self.peer_registry.contains(peer) {
            return Ok(&mut self
                .peer_registry
                .get_mut(peer)
                .expect("just checked contains")
                .connection);
        }

        let identity = HandshakeIdentity::new(
            self.name.clone(),
            self.creation,
            HandshakeRole::Initiator,
            self.dflags,
        );
        let conn = connect_at(
            addr,
            &identity,
            peer,
            &self.cookie,
            &ConnectOptions::default(),
        )
        .map_err(|e| NodeError::ConnectFailed {
            node: peer.clone(),
            reason: e.to_string(),
        })?;

        let peer_info = conn.peer().clone();
        let negotiated = conn.negotiated_flags();
        let entry = PeerEntry {
            direction: PeerDirection::Outbound,
            creation: peer_info.creation,
            dflags: negotiated,
            connection: conn,
        };
        let node_name = peer.clone();
        self.peer_registry.insert(node_name.clone(), entry);
        self.pending_events.push_back(NodeEvent::PeerConnected {
            node: node_name.clone(),
            direction: PeerDirection::Outbound,
        });

        Ok(&mut self
            .peer_registry
            .get_mut(&node_name)
            .expect("just inserted")
            .connection)
    }

    /// Disconnect from `peer`.
    ///
    /// Removes the peer's entry from the registry and drops the
    /// `DistConnection`, closing the TCP socket via `Drop`. Emits
    /// `NodeEvent::PeerDisconnected { reason: NodeDownReason::Closed }`.
    ///
    /// Returns `NodeError::PeerNotConnected` if `peer` is not present.
    pub fn disconnect(&mut self, peer: &NodeName) -> Result<(), NodeError> {
        match self.peer_registry.remove(peer) {
            Some(_entry) => {
                // `_entry` is dropped here, closing the connection.
                self.pending_events.push_back(NodeEvent::PeerDisconnected {
                    node: peer.clone(),
                    reason: NodeDownReason::Closed,
                });
                Ok(())
            }
            None => Err(NodeError::PeerNotConnected { node: peer.clone() }),
        }
    }

    /// Close the listener and drop all peer connections.
    ///
    /// Drops the `DistListener`, which deregisters from EPMD via the held
    /// `EpmdRegistration`. All connected peers are dropped, closing their
    /// TCP sockets.
    pub fn shutdown(self) -> Result<(), NodeError> {
        // All fields drop naturally: listener deregisters from EPMD;
        // peer_registry drops all DistConnections (each closes its socket).
        drop(self);
        Ok(())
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

fn mode_dflags(mode: NodeMode) -> DFlags {
    match mode {
        NodeMode::Hidden => DFlags::default().clear(DFlag::Published),
        NodeMode::Visible => DFlags::default(),
    }
}

fn map_bind_error(e: DistBlockingError) -> NodeError {
    match e {
        DistBlockingError::Bind { addr, source } => NodeError::BindFailed { addr, io: source },
        other => NodeError::HandshakeFailed {
            reason: other.to_string(),
        },
    }
}
