//! Inbound Erlang distribution connections and EPMD registration.
//!
//! `DistServer` is the symmetric half of [`crate::client::DistClient`]. Where
//! the client *dials out* and runs the initiator side of the handshake, the
//! server *binds a listener* and runs the acceptor side of the handshake for an
//! incoming connection. Both produce the same [`PeerConnection`], so accepted
//! and outbound peers share one routing and lifecycle path.
//!
//! # Scope
//!
//! The server exposes the acceptor and receiver-handshake primitives needed to
//! run a visible node:
//!
//! - `DistServer::bind` produces a [`DistListener`](erly_erldist_tokio::DistListener)
//!   bound to a TCP port **and registered with EPMD** (the `ALIVE2_REQ` that
//!   makes DREAM resolvable by `net_adm:ping` / `nodes/0`). The `DistListener`
//!   *holds* the [`EpmdRegistration`](erly_epmd_tokio::EpmdRegistration) for its
//!   lifetime; dropping it unregisters the node from EPMD.
//! - `DistServer::accept_one` runs one acceptor handshake to completion,
//!   producing a [`PeerConnection`] equivalent to `DistClient::connect`.
//! - `DistServer::poll_all` drives accepted peers through the same router as
//!   the client.
//!
//! # Ownership
//!
//! erly's public `bind` returns a `DistListener` that *owns* the
//! `EpmdRegistration` internally; the registration stays alive exactly as long
//! as the `DistListener` is held, and `Drop` deregisters. The `DistListener` is
//! pure data plus a bound socket. Accepting is driven by the caller; this module
//! creates no background task. `dreamvm-node` holds the listener for the node's
//! lifetime and owns the accept loop, peer pool, reconnect policy, reverse-exit
//! handling, and shutdown order.
//!
//! # Handshake and EPMD registration
//!
//! The acceptor-side distribution handshake is the receiver sequence
//! `recv_name` -> `send_status` ok -> `send_challenge` -> validate the reply
//! digest against the cookie -> `send_challenge_ack`. erly's
//! `run_acceptor_handshake` drives exactly this sequence; cookie authentication
//! is performed inside the handshake and a mismatch surfaces as
//! `DistTokioError::AuthFailed`.
//!
//! EPMD registration (`ALIVE2_REQ`) is performed inside the public `bind`. The
//! daemon replies `ALIVE2_RESP` / `ALIVE2_X_RESP` carrying the assigned
//! creation. erly's `EpmdClient::register` speaks exactly this transaction and
//! holds the socket open; EPMD treats socket-close as deregistration.
//!
//! A node advertises `?DFLAG_PUBLISHED` unless it is hidden. A peer is
//! `normal` (listed in `nodes/0`) iff it set `?DFLAG_PUBLISHED`, otherwise
//! `hidden` and only in `nodes(connected)`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::ProcessTable;
use erly_erldist_tls_tokio::{
    TlsAcceptOptions, bind as tls_bind, bind_without_epmd as tls_bind_without_epmd,
};
use erly_erldist_tokio::{
    AcceptOptions, HandshakeIdentity, HandshakeRole, bind, bind_without_epmd,
};
use erly_symbols::NodeName;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::client::poll_peer;
use crate::client::{PeerConnection, default_dflags};
use crate::error::DistError;
use crate::tls_config::DistTlsConfig;
use crate::transport::{DistListenerHandle, DistTransport};

/// DREAM's distribution acceptor.
///
/// Binds a TCP listener, registers the node name with EPMD (`ALIVE2_REQ`), and
/// runs the *receiver* side of the dist handshake for each inbound connection,
/// producing established peer connections that route through the same machinery
/// as outbound ones.
///
/// # Visibility
///
/// `published` selects visible (`DFLAG_PUBLISHED`) vs hidden mode. Visible mode
/// (`with_visibility(true)`) combines with EPMD registration so `erl -name`
/// peers resolve DREAM via
/// `port_please` and list it in `nodes/0` (a `net_adm:ping` succeeds). Hidden
/// mode (`new`, the conservative default) still registers with EPMD, so the
/// node is discoverable, but advertises as hidden, appearing only in
/// `nodes(connected)`.
///
/// # Usage
///
/// ```rust,no_run
/// use std::sync::Arc;
/// use std::net::SocketAddr;
/// use dreamvm_atom_table::AtomTable;
/// use dreamvm_process::ProcessTable;
/// use dreamvm_distribution::server::DistServer;
///
/// # async fn example() {
/// let atom_table = Arc::new(AtomTable::default());
/// let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));
///
/// // Visible node, ephemeral port (0 -> OS-assigned), registered with the
/// // local EPMD daemon for the listener's lifetime.
/// let mut server =
///     DistServer::with_visibility("dream@localhost", "secretcookie", Arc::clone(&atom_table), true)
///         .expect("valid node name");
/// let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
/// // `listener` holds the EPMD registration; keep it alive for node lifetime.
/// let mut listener = server.bind(addr).await.unwrap();
///
/// // Accept one inbound peer and drive its inbound messages.
/// let _peer = server.accept_one(&mut listener).await.unwrap();
/// server.poll_all(&mut proc_table).await.unwrap();
/// # }
/// ```
pub struct DistServer {
    /// Local node identity used in the acceptor handshake (`Acceptor` role).
    identity: HandshakeIdentity,
    /// The shared cookie for authentication. erly validates the peer's
    /// challenge-reply digest against this on the receiver side.
    cookie: String,
    /// Shared atom table for ETF <-> DREAM term conversion.
    atom_table: Arc<AtomTable>,
    /// EPMD daemon address used by `bind` for the `ALIVE2_REQ` registration.
    ///
    /// Defaults to `127.0.0.1:4369` (the standard EPMD port). Override via
    /// [`DistServer::with_epmd`]: used by tests that run a private `epmd` on an
    /// ephemeral port, and by the node coordinator when a non-default EPMD
    /// address is configured.
    epmd_addr: SocketAddr,
    /// How long an accepted peer may remain silent before the connection times out.
    net_ticktime: std::time::Duration,
    /// Connections accepted by this server, keyed by peer node identity.
    ///
    /// Keyed the same way as `DistClient::connections` so a future unified pool
    /// can merge inbound and outbound peers without a key-type mismatch.
    accepted: std::collections::HashMap<NodeName, PeerConnection>,
    /// TLS material for the acceptor side. `None` selects plaintext;
    /// `Some` makes `bind` produce a TLS listener that requires the
    /// TLS handshake (mutual-TLS node auth) before the dist acceptor handshake.
    /// Set via [`DistServer::with_tls`].
    tls: Option<DistTlsConfig>,
    /// The `+zdbbl` distribution buffer busy limit (bytes) stamped onto every
    /// accepted [`PeerConnection`]. Sourced from the runtime
    /// `Environment::dist_buf_busy_limit`; default 1 MiB
    /// (`DEFAULT_DIST_BUF_BUSY_LIMIT`).
    dist_buf_busy_limit: u64,
    /// VM-owned wire-byte counters captured by accepted connections.
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
}

impl DistServer {
    /// Construct a hidden-mode `DistServer`.
    ///
    /// `local_node` is the full node name (`name@host`); `cookie` is the shared
    /// dist secret. Hidden mode (`DFlag::Published` cleared) is the conservative
    /// default; use [`DistServer::with_visibility`] to advertise as a visible
    /// node. Either way `bind` registers with EPMD, so the
    /// node is discoverable; the flag only controls `nodes/0` vs
    /// `nodes(connected)` membership.
    ///
    /// # Errors
    ///
    /// Returns `DistError::Connection` (wrapping
    /// `DistTokioError::PeerNotRegistered { name: local_node.to_string() }`)
    /// if `local_node` is not a syntactically valid `name@host` node name.
    /// This reuses the peer-not-registered wire variant to report a
    /// pre-bind syntax failure; no listener was created.
    pub fn new(
        local_node: &str,
        cookie: &str,
        atom_table: Arc<AtomTable>,
    ) -> Result<Self, DistError> {
        Self::with_visibility(local_node, cookie, atom_table, false)
    }

    /// Construct a `DistServer`, choosing visible (`published = true`) or
    /// hidden (`published = false`) mode.
    ///
    /// Visible mode advertises `DFLAG_PUBLISHED`, so a
    /// peer sees DREAM in `nodes/0` once `bind` performs the EPMD registration.
    /// The EPMD address defaults to `127.0.0.1:4369`; use [`DistServer::with_epmd`]
    /// to target a non-standard daemon.
    ///
    /// # Errors
    ///
    /// Returns `DistError::Connection` (wrapping
    /// `DistTokioError::PeerNotRegistered { name: local_node.to_string() }`)
    /// if `local_node` is not a syntactically valid `name@host` node name.
    /// This reuses the peer-not-registered wire variant to report a
    /// pre-bind syntax failure; no listener was created.
    pub fn with_visibility(
        local_node: &str,
        cookie: &str,
        atom_table: Arc<AtomTable>,
        published: bool,
    ) -> Result<Self, DistError> {
        Self::with_epmd(
            local_node,
            cookie,
            atom_table,
            published,
            SocketAddr::from(([127, 0, 0, 1], 4369)),
        )
    }

    /// Construct a `DistServer` with an explicit EPMD daemon address.
    ///
    /// `published` selects visible vs hidden mode; `epmd_addr` is the daemon
    /// `bind` registers against (useful in tests that run a private `epmd` on an
    /// ephemeral port, and for the node coordinator when EPMD is non-default).
    ///
    /// # Errors
    ///
    /// Returns `DistError::Connection` (wrapping
    /// `DistTokioError::PeerNotRegistered { name: local_node.to_string() }`)
    /// if `local_node` is not a syntactically valid `name@host` node name.
    /// This reuses the peer-not-registered wire variant to report a
    /// pre-bind syntax failure; no listener was created.
    pub fn with_epmd(
        local_node: &str,
        cookie: &str,
        atom_table: Arc<AtomTable>,
        published: bool,
        epmd_addr: SocketAddr,
    ) -> Result<Self, DistError> {
        let node_name = NodeName::parse(local_node).map_err(|_| {
            DistError::Connection(erly_erldist_tokio::DistTokioError::PeerNotRegistered {
                name: local_node.to_string(),
            })
        })?;

        let identity = HandshakeIdentity::new(
            node_name,
            // creation=1 is a pre-registration placeholder. EPMD assigns the
            // authoritative creation in the ALIVE2_X_RESP; erly's
            // `bind` adopts that assigned value into this identity *after*
            // registration (`HandshakeIdentity::set_creation`), so every accepted
            // connection advertises the EPMD-assigned creation rather than this
            // 1. The adopted value is readable via
            // `DistListenerHandle::creation()` for the node coordinator's
            // local-pid minting. This placeholder is only ever observable on a
            // bind path that never reaches EPMD (none in the visible-node
            // release). OTP analogue: `net_kernel:set_node(Node, Creation)` after
            // `erl_epmd:register_node/3` (lib/kernel/src/net_kernel.erl).
            1,
            HandshakeRole::Acceptor,
            default_dflags(published),
        );

        Ok(Self {
            identity,
            cookie: cookie.to_owned(),
            atom_table,
            epmd_addr,
            net_ticktime: std::time::Duration::from_secs(60),
            accepted: std::collections::HashMap::new(),
            tls: None,
            dist_buf_busy_limit: crate::dist_out_queue::DEFAULT_DIST_BUF_BUSY_LIMIT,
            io_accounting: Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        })
    }

    /// Use the supplied VM-owned socket-wire accounting handle.
    #[must_use]
    pub fn with_io_accounting(
        mut self,
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    ) -> Self {
        self.io_accounting = io_accounting;
        self
    }

    /// Set the net tick time used by future accepted connections.
    ///
    /// The transport validates the duration when the listener is bound.
    #[must_use]
    pub fn with_net_ticktime(mut self, net_ticktime: std::time::Duration) -> Self {
        self.net_ticktime = net_ticktime;
        self
    }

    /// Set the `+zdbbl` distribution buffer busy limit (bytes) for accepted
    /// connections. Also updates every already-accepted connection so a live
    /// `erlang:system_flag(dist_buf_busy_limit, N)` takes effect immediately.
    pub fn set_dist_buf_busy_limit(&mut self, limit: u64) {
        self.dist_buf_busy_limit = limit;
        for peer in self.accepted.values() {
            peer.set_dist_buf_busy_limit(limit);
        }
    }

    /// Enable TLS for the acceptor side.
    ///
    /// After this, [`bind`](Self::bind) produces a TLS listener: each inbound
    /// connection must complete the TLS handshake (presenting a CA-chaining
    /// certificate under `MutualAuth`) before the dist acceptor handshake runs.
    /// A peer with no / a wrong-CA cert is rejected at the TLS layer. The
    /// transport selector is node-wide and config-driven, paralleling the dialer
    /// (`DistClient::with_tls`). Builder-style; returns `self`.
    ///
    /// This mirrors OTP's `-proto_dist inet_tls`, which wraps the listen socket
    /// with `ssl:transport_accept` + `ssl:handshake`, enforcing `verify_peer` /
    /// `fail_if_no_peer_cert` before the acceptor handshake.
    pub fn with_tls(mut self, tls: DistTlsConfig) -> Self {
        self.tls = Some(tls);
        self
    }

    /// Bind a distribution listener on `listen_addr` and register with EPMD.
    ///
    /// Pass port `0` to let the OS assign an ephemeral port; read the registered
    /// port back with [`DistListenerHandle::epmd_registered_port`]. The listener
    /// registers the node name with the EPMD daemon (`ALIVE2_REQ`) at the
    /// server's configured `epmd_addr`, which is what makes DREAM resolvable by
    /// `port_please` / `net_adm:ping`.
    ///
    /// The returned [`DistListenerHandle`] holds the EPMD registration (an
    /// `EpmdRegistration` it owns internally) for its entire lifetime. The
    /// caller must keep the listener alive for as long as the node should
    /// be discoverable; dropping it closes the registration socket and EPMD
    /// unregisters the node. The lifecycle owner is the node coordinator
    /// (`dreamvm-node`); this wire crate only produces the handle.
    ///
    /// When TLS is configured ([`with_tls`](Self::with_tls)) the listener
    /// accepts TLS connections (mutual-TLS node auth); otherwise plaintext
    /// TCP. Both register with EPMD identically and yield transport-blind
    /// peers.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the TCP (or TLS) listen socket cannot be bound, EPMD
    /// registration fails, or (in TLS mode) the rustls configuration cannot be
    /// built from the configured PEM material.
    pub async fn bind(&self, listen_addr: SocketAddr) -> Result<DistListenerHandle, DistError> {
        match &self.tls {
            None => {
                let options = AcceptOptions {
                    epmd_address: self.epmd_addr,
                    net_ticktime: self.net_ticktime,
                    ..AcceptOptions::default()
                };
                let listener = bind(&self.identity, &self.cookie, listen_addr, options).await?;
                Ok(listener.into())
            }
            Some(tls) => {
                let options = TlsAcceptOptions {
                    epmd_address: self.epmd_addr,
                    net_ticktime: self.net_ticktime,
                    tls: tls.build_server()?,
                    ..TlsAcceptOptions::default()
                };
                let listener = tls_bind(&self.identity, &self.cookie, listen_addr, options).await?;
                Ok(listener.into())
            }
        }
    }

    /// Bind a distribution listener on `listen_addr` **without** EPMD registration.
    ///
    /// Used in `ERL_DIST_PORT` mode: the node binds the fixed port and accepts
    /// inbound connections directly, without registering with EPMD. Peers that
    /// also know the port can connect without an EPMD lookup; cluster discovery
    /// happens via DNS headless-service or a side-channel (not EPMD).
    ///
    /// The returned `DistListenerHandle` wraps a `DistListenerNoEpmd` (no
    /// `EpmdRegistration`), so dropping it closes only the bound socket; EPMD is
    /// not contacted.
    ///
    /// `ERL_DIST_PORT` is a DREAM extension, not an OTP env var (OTP 29 has
    /// none). OTP's own EPMD-less listen path is a custom `-epmd_module` whose
    /// `listen_port_please/2` returns a fixed port and whose `register_node/3`
    /// is a no-op. This no-EPMD bind is the Rust-native equivalent of that
    /// convention.
    ///
    /// # Errors
    ///
    /// Returns `Err` for the same bind and transport failure modes as
    /// [`bind`](Self::bind), except EPMD is not contacted.
    pub async fn bind_without_epmd(
        &self,
        listen_addr: SocketAddr,
    ) -> Result<DistListenerHandle, DistError> {
        match &self.tls {
            None => {
                let options = AcceptOptions {
                    // epmd_address is not used for bind_without_epmd but keep a
                    // coherent value in case AcceptOptions is inspected.
                    epmd_address: self.epmd_addr,
                    net_ticktime: self.net_ticktime,
                    ..AcceptOptions::default()
                };
                let listener =
                    bind_without_epmd(&self.identity, &self.cookie, listen_addr, options).await?;
                Ok(listener.into())
            }
            Some(tls) => {
                let options = TlsAcceptOptions {
                    epmd_address: self.epmd_addr,
                    net_ticktime: self.net_ticktime,
                    tls: tls.build_server()?,
                    ..TlsAcceptOptions::default()
                };
                let listener =
                    tls_bind_without_epmd(&self.identity, &self.cookie, listen_addr, options)
                        .await
                        .map_err(DistError::from)?;
                Ok(listener.into())
            }
        }
    }

    /// Accept and complete the handshake for one inbound connection.
    ///
    /// Runs the acceptor side of the dist handshake (`recv_name` ->
    /// `send_status` -> `send_challenge` -> validate the reply digest against
    /// the cookie -> `send_challenge_ack`). A peer presenting the wrong cookie
    /// fails the digest check inside erly and surfaces as
    /// `DistError::Connection(DistTokioError::AuthFailed { .. })`; no
    /// `PeerConnection` is recorded.
    ///
    /// On success the established `DistConnection` is wrapped in a
    /// [`PeerConnection`] (identical to what `DistClient::connect` stores) and
    /// registered under the peer's node name for subsequent
    /// [`DistServer::poll_all`] calls.
    ///
    /// This accepts exactly one connection and returns: the loop that
    /// repeatedly accepts and folds peers into the cluster pool is the node
    /// coordinator's responsibility, not this wire crate's.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the TLS handshake (when configured), the dist
    /// acceptor handshake, or cookie authentication fails. A wrong-cookie peer
    /// fails the digest check inside erly and surfaces as
    /// `DistError::Connection(DistTokioError::AuthFailed { .. })`; no
    /// `PeerConnection` is recorded.
    pub async fn accept_one(
        &mut self,
        listener: &mut DistListenerHandle,
    ) -> Result<NodeName, DistError> {
        let local_creation = listener.creation();
        let conn = listener
            .accept_with_io_accounting(Arc::clone(&self.io_accounting))
            .await?;
        Ok(self.register_with_creation(conn, local_creation))
    }

    /// Accept one inbound connection, waiting at most `timeout`.
    ///
    /// Returns `Ok(None)` if no connection arrived before `timeout` elapsed.
    ///
    /// # Errors
    ///
    /// Same failure modes as [`accept_one`](Self::accept_one).
    pub async fn accept_one_with_timeout(
        &mut self,
        listener: &mut DistListenerHandle,
        timeout: Duration,
    ) -> Result<Option<NodeName>, DistError> {
        let local_creation = listener.creation();
        match listener
            .accept_with_timeout_and_io_accounting(timeout, Arc::clone(&self.io_accounting))
            .await?
        {
            Some(conn) => Ok(Some(self.register_with_creation(conn, local_creation))),
            None => Ok(None),
        }
    }

    /// Accept and complete the handshake for one inbound connection, returning
    /// the established connection *without* storing it in this server's map.
    ///
    /// The connection-producing half of [`DistServer::accept_one`]: it runs the
    /// receiver-side handshake and hands back the `(node_name, PeerConnection)`
    /// pair. The node coordinator uses this to fold an inbound-accepted peer
    /// into its unified multi-peer pool alongside outbound-dialed peers, so a
    /// single pool holds both directions and one drive-all step polls them all.
    ///
    /// A bad-cookie peer fails the digest check inside erly and surfaces as
    /// `DistError::Connection(DistTokioError::AuthFailed { .. })`; nothing is
    /// returned and no peer is recorded anywhere.
    ///
    /// # Errors
    ///
    /// Same failure modes as [`accept_one`](Self::accept_one).
    pub async fn accept_peer(
        &mut self,
        listener: &mut DistListenerHandle,
    ) -> Result<(NodeName, PeerConnection), DistError> {
        // Use the listener's EPMD-assigned creation, not `self.identity.creation()`.
        // `bind` updates the creation inside erly's `HandshakeIdentity` but not the
        // `DistServer.identity` field (which retains the pre-registration placeholder
        // `1`). The authoritative creation for this incarnation is on the listener.
        let local_creation = listener.creation();
        let conn = listener
            .accept_with_io_accounting(Arc::clone(&self.io_accounting))
            .await?;
        Ok(self.build_peer(conn, local_creation))
    }

    /// Accept one inbound connection (returning the established `PeerConnection`),
    /// waiting at most `timeout`.
    ///
    /// Returns `Ok(None)` if no connection arrived before `timeout` elapsed. The
    /// timeout-bounded variant of [`DistServer::accept_peer`] the node accept
    /// loop uses so it can interleave accepting with polling existing peers.
    ///
    /// # Errors
    ///
    /// Same failure modes as [`accept_one`](Self::accept_one).
    pub async fn accept_peer_with_timeout(
        &mut self,
        listener: &mut DistListenerHandle,
        timeout: Duration,
    ) -> Result<Option<(NodeName, PeerConnection)>, DistError> {
        // Same rationale as `accept_peer`: listener.creation() is authoritative.
        let local_creation = listener.creation();
        match listener
            .accept_with_timeout_and_io_accounting(timeout, Arc::clone(&self.io_accounting))
            .await?
        {
            Some(conn) => Ok(Some(self.build_peer(conn, local_creation))),
            None => Ok(None),
        }
    }

    /// Build a `PeerConnection` from an established transport, returning the
    /// peer's node-name key alongside it. Transport-blind: an accepted TLS
    /// connection and a plaintext one produce the identical `PeerConnection`.
    ///
    /// `local_creation` is the EPMD-assigned creation for the local node's
    /// current incarnation (from `HandshakeIdentity::creation`); passed
    /// through to `PeerConnection` for stale-pid detection in
    /// `route_events_to_inbox`.
    fn build_peer(&self, conn: DistTransport, local_creation: u32) -> (NodeName, PeerConnection) {
        let peer_creation = conn.peer_creation();
        let negotiated_flags = conn.negotiated_flags();
        let node_str = conn.peer_name();

        (
            node_str,
            PeerConnection::assemble(
                conn,
                peer_creation,
                local_creation,
                // This node's current wire name. VM-bound inbound decode uses
                // the complete current node/creation to classify exact-current
                // identities as Internal; stale and foreign values remain
                // External.
                self.local_node_name().as_str().parse().ok(),
                negotiated_flags,
                self.dist_buf_busy_limit,
            ),
        )
    }

    /// Wrap an established connection in a `PeerConnection` and record it in this
    /// server's own `accepted` map, returning the peer's node-name key.
    ///
    /// `local_creation` must be sourced from `DistListenerHandle::creation()` (the
    /// EPMD-assigned creation for this incarnation), not from `self.identity.creation()`
    /// (which retains the pre-registration placeholder until the server is rebuilt).
    fn register_with_creation(&mut self, conn: DistTransport, local_creation: u32) -> NodeName {
        let (node_str, peer) = self.build_peer(conn, local_creation);
        self.accepted.insert(node_str.clone(), peer);
        node_str
    }

    /// Poll all accepted connections for incoming messages and route them.
    ///
    /// Identical to `DistClient::poll_all`: an accepted peer is just a
    /// `DistConnection`, so it drives the same retained collect/apply path via
    /// the shared polling helper. Returns the number of messages routed.
    ///
    /// # Errors
    ///
    /// Returns `Err` on the first peer whose poll or routing raised a typed
    /// transport error. A peer close is reported through the poll outcome, not
    /// as `Err`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn poll_all(&mut self, proc_table: &mut ProcessTable) -> Result<usize, DistError> {
        let mut routed = 0usize;
        let mut closed_nodes: Vec<NodeName> = Vec::new();

        let node_names: Vec<NodeName> = self.accepted.keys().cloned().collect();
        for node in node_names {
            if let Some(peer) = self.accepted.get_mut(&node) {
                match poll_peer(peer, proc_table, &self.atom_table).await? {
                    Some(n) => routed += n,
                    None => closed_nodes.push(node.clone()),
                }
            }
        }

        for node in closed_nodes {
            self.accepted.remove(&node);
        }

        Ok(routed)
    }

    /// Returns `true` if a connection has been accepted from the given node.
    pub fn is_connected(&self, node: &NodeName) -> bool {
        self.accepted.contains_key(node)
    }

    /// The number of accepted peer connections.
    pub fn connection_count(&self) -> usize {
        self.accepted.len()
    }

    /// The local node's name.
    pub fn local_node_name(&self) -> &NodeName {
        &self.identity.node_name
    }

    /// Whether this server advertises as a visible (published) node.
    pub fn is_published(&self) -> bool {
        self.identity
            .dflags
            .contains(erly_erldist_tokio::DFlag::Published)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_erldist_tokio::DFlag;

    #[test]
    fn new_defaults_to_hidden() {
        let atom_table = Arc::new(AtomTable::default());
        let server =
            DistServer::new("dream@localhost", "cookie", atom_table).expect("valid node name");
        assert!(
            !server.is_published(),
            "DistServer::new must default to a hidden node (no DFLAG_PUBLISHED); \
             visible mode is opt-in via with_visibility(true)"
        );
        assert_eq!(server.connection_count(), 0);
    }

    #[test]
    fn with_visibility_published_advertises_published_flag() {
        let atom_table = Arc::new(AtomTable::default());
        let server = DistServer::with_visibility("dream@localhost", "cookie", atom_table, true)
            .expect("valid node name");
        assert!(
            server.is_published(),
            "published = true must advertise DFLAG_PUBLISHED for visible-node mode"
        );
        // Acceptor identity still carries the mandatory OTP-26 flags.
        assert!(server.identity.dflags.contains(DFlag::V4Nc));
        assert!(server.identity.dflags.contains(DFlag::UnlinkId));
    }

    #[test]
    fn acceptor_uses_acceptor_role() {
        let atom_table = Arc::new(AtomTable::default());
        let server =
            DistServer::new("dream@localhost", "cookie", atom_table).expect("valid node name");
        assert_eq!(server.identity.role, HandshakeRole::Acceptor);
    }

    #[test]
    fn rejects_invalid_node_name() {
        let atom_table = Arc::new(AtomTable::default());
        let err = DistServer::new("not a node name", "cookie", atom_table);
        assert!(err.is_err(), "a malformed node name must be rejected");
    }

    #[test]
    fn with_epmd_threads_address_and_visibility() {
        let atom_table = Arc::new(AtomTable::default());
        let epmd: SocketAddr = "127.0.0.1:14369".parse().unwrap();
        let server =
            DistServer::with_epmd("dream@localhost", "cookie", atom_table, true, epmd).unwrap();
        assert_eq!(
            server.epmd_addr, epmd,
            "with_epmd must record the supplied EPMD daemon address for bind"
        );
        assert!(
            server.is_published(),
            "with_epmd(published = true) must advertise DFLAG_PUBLISHED"
        );
    }

    #[test]
    fn net_ticktime_builder_changes_future_connection_configuration() {
        let server = DistServer::new("dream@localhost", "cookie", Arc::new(AtomTable::default()))
            .expect("valid server identity");
        assert_eq!(server.net_ticktime, std::time::Duration::from_secs(60));

        let server = server.with_net_ticktime(std::time::Duration::from_secs(7));
        assert_eq!(server.net_ticktime, std::time::Duration::from_secs(7));
    }

    #[tokio::test]
    async fn standalone_server_releases_accepted_peer_identity_on_drop() {
        use dreamvm_term::NodeIdentityReservation;
        use erly_erldist_tokio::{ConnectOptions, DFlags, connect_at};

        const COOKIE: &str = "server-peer-lease";
        let server_name = NodeName::parse("lease-acceptor@127.0.0.1").unwrap();
        let client_name = NodeName::parse("lease-initiator@127.0.0.1").unwrap();
        let mut server =
            DistServer::new(server_name.as_str(), COOKIE, Arc::new(AtomTable::default())).unwrap();
        let mut listener = server
            .bind_without_epmd("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let address = SocketAddr::from(([127, 0, 0, 1], listener.epmd_registered_port()));
        let dial = tokio::spawn({
            let server_name = server_name.clone();
            let client_name = client_name.clone();
            async move {
                let identity = HandshakeIdentity::new(
                    client_name,
                    132,
                    HandshakeRole::Initiator,
                    DFlags::default(),
                );
                connect_at(
                    address,
                    &identity,
                    &server_name,
                    COOKIE,
                    &ConnectOptions::default(),
                )
                .await
                .unwrap()
            }
        });

        let accepted = server.accept_one(&mut listener).await.unwrap();
        let client_connection = dial.await.unwrap();
        assert_eq!(accepted, client_name);
        assert!(NodeIdentityReservation::exact(client_name.clone(), 132).is_err());

        drop(server);
        assert!(NodeIdentityReservation::exact(client_name, 132).is_ok());
        drop(client_connection);
    }
}
