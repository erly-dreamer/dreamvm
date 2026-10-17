//! Outbound Erlang distribution connections.
//!
//! [`DistClient`] resolves peers through EPMD or a supplied socket address,
//! performs the initiator side of the distribution handshake, and exposes the
//! established [`PeerConnection`] used to send and receive control messages.
//! The caller may use the client's simple stored-connection API or place
//! returned peers in the unified pool owned by `dreamvm-node`.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

// `DistEvent` from `erly_erldist_tokio` is the wire-level event (Message / Closed / Tick).

use dreamvm_term::{NodeIdentityReservation, VmIdentityIncarnationToken};

use erly_erldist_tls_tokio::{
    TlsConnectOptions, connect as tls_connect, connect_at as tls_connect_at,
};
use erly_erldist_tokio::{
    ConnectOptions, DFlag, DFlags, DynamicNameAdmission, HandshakeIdentity, HandshakeRole, connect,
    connect_at,
};
use erly_symbols::NodeName;

use crate::error::DistError;

use crate::tls_config::DistTlsConfig;
use crate::transport::DistTransport;

pub(crate) fn default_dflags(published: bool) -> DFlags {
    let mut bits = DFlag::BigCreation.bits()
        | DFlag::Mandatory25Digest.bits()
        | DFlag::V4Nc.bits()
        | DFlag::DistHdrAtomCache.bits()
        | DFlag::ExitPayload.bits()
        | DFlag::UnlinkId.bits()
        | DFlag::SendSender.bits()
        | DFlag::BigSeqTraceLabels.bits() // allow non-small seq_trace labels on the wire
        | DFlag::UnicodeIo.bits() // preserve modern encoded remote I/O requests
        | DFlag::Alias.bits() // DOP_ALIAS_SEND (op 33): cross-node alias delivery
        | DFlag::Spawn.bits() // DOP_SPAWN_REQUEST / DOP_SPAWN_REPLY
        | DFlag::DistMonitor.bits() // cross-node pid monitors
        | DFlag::DistMonitorName.bits() // registered-name cross-node monitors
        | DFlag::Fragments.bits() // send fragmentation and inbound reassembly
        | DFlag::AltactSig.bits(); // OTP-28+ unified signal (op 37)
    if published {
        bits |= DFlag::Published.bits();
    }
    DFlags::from_bits(bits)
}

use crate::peer_connection::PendingLocalIdentityReservation;
pub use crate::peer_connection::{
    GroupLeaderControlFailure, NodeDownCause, PeerConnection, PollOutcome, RouteEventsFailure,
    SelectedPreparedSendCommitFailure, SelectedPreparedSpawnReplyCommitFailure,
};

/// Late binding for the authentication cookie selected for a peer.
///
/// OTP's distribution driver asks `auth:get_cookie(Node)` immediately before every
/// handshake, so `erlang:set_cookie/{1,2}` takes effect on the *next*
/// connection without restarting distribution. A [`DistClient`] on its own
/// knows only the cookie it was constructed with; installing a resolver with
/// [`DistClient::with_cookie_resolver`] gives it the same late binding.
/// [`DistServer::with_cookie_resolver`](crate::server::DistServer::with_cookie_resolver)
/// resolves inbound cookies after the final peer name is known.
///
/// Returning `None` means "no opinion" and falls back to the construction
/// cookie, which is what a node whose cookie was never changed programmatically
/// always does.
pub trait DistCookieResolver: Send + Sync {
    /// The cookie to authenticate with for `peer_node`, or `None` to use the
    /// client or listener's construction cookie. A typed error rejects the
    /// handshake without substituting that construction cookie.
    ///
    /// The returned future owns its peer selection. An error rejects the
    /// handshake; cancellation follows the source owner's admitted-work contract.
    fn cookie_for(&self, peer_node: &NodeName) -> erly_erldist::AcceptCookieFuture;

    /// Whether resolving this source can await work on the owning BEAM VM.
    /// Runtime drivers must continue driving that VM during an outbound dial.
    fn requires_vm_progress(&self) -> bool {
        false
    }
}

/// DREAM's outbound Erlang distribution client.
///
/// Manages outbound connections to BEAM peers, routes incoming control
/// messages into the local process model, and encodes outbound SEND messages.
///
/// # Usage
///
/// ```rust,no_run
/// use dreamvm_distribution::client::DistClient;
/// use erly_symbols::NodeName;
///
/// # async fn example() {
/// let client = DistClient::new(
///     "dream@localhost",
///     "secretcookie",
/// ).expect("valid node name");
///
/// // Connect to a peer BEAM node.
/// let peer = NodeName::parse("peer@localhost").unwrap();
/// let _peer = client.connect_peer(&peer).await.unwrap();
/// # }
/// ```
pub struct DistClient {
    /// Local node identity used in the handshake.
    pub(crate) identity: HandshakeIdentity,
    /// The shared cookie for authentication, used whenever no
    /// [`cookie_resolver`](Self::with_cookie_resolver) is installed or the
    /// installed one has no opinion about the peer.
    cookie: String,
    /// Optional late binding for the outgoing cookie; see
    /// [`DistCookieResolver`].
    cookie_resolver: Option<Arc<dyn DistCookieResolver>>,
    /// EPMD daemon address (default: 127.0.0.1:4369).
    epmd_addr: SocketAddr,
    /// How long a peer may remain silent before the connection times out.
    pub(crate) net_ticktime: std::time::Duration,
    /// Tick divisor retained by each new transport for live ticktime changes.
    pub(crate) tick_intensity: u32,
    /// TLS material for node-to-node distribution. `None` selects plaintext;
    /// `Some` dials peers over TLS with mutual-TLS node
    /// auth, the `-proto_dist inet_tls` equivalent. Set via
    /// [`DistClient::with_tls`].
    tls: Option<DistTlsConfig>,
    /// The `+zdbbl` distribution buffer busy limit (bytes) stamped onto every
    /// [`PeerConnection`] this client dials. Sourced from the runtime
    /// `Environment::dist_buf_busy_limit`; default 1 MiB
    /// ([`DEFAULT_DIST_BUF_BUSY_LIMIT`]).
    dist_buf_busy_limit: u64,
    /// VM-owned wire-byte counters captured by every connection.
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
}

impl DistClient {
    /// Construct a new `DistClient`.
    ///
    /// `local_node` is the full node name (`name@host`); `cookie` is the shared
    /// secret for dist authentication.
    ///
    /// # Errors
    ///
    /// Returns `DistError::Connection` (wrapping
    /// `DistTokioError::PeerNotRegistered { name: local_node.to_string() }`)
    /// if `local_node` is not a syntactically valid `name@host` node name.
    /// This reuses the peer-not-registered wire variant to report a
    /// pre-dial syntax failure; no connection was attempted.
    pub fn new(local_node: &str, cookie: &str) -> Result<Self, DistError> {
        Self::with_epmd(local_node, cookie, SocketAddr::from(([127, 0, 0, 1], 4369)))
    }

    /// Construct a `DistClient` with a custom EPMD address.
    ///
    /// Useful in tests where EPMD runs on a non-standard port.
    ///
    /// # Errors
    ///
    /// Returns `DistError::Connection` (wrapping
    /// `DistTokioError::PeerNotRegistered { name: local_node.to_string() }`)
    /// if `local_node` is not a syntactically valid `name@host` node name.
    /// This reuses the peer-not-registered wire variant to report a
    /// pre-dial syntax failure; no connection was attempted.
    pub fn with_epmd(
        local_node: &str,
        cookie: &str,
        epmd_addr: SocketAddr,
    ) -> Result<Self, DistError> {
        let node_name = NodeName::parse(local_node).map_err(|_| {
            DistError::Connection(erly_erldist_tokio::DistTokioError::PeerNotRegistered {
                name: local_node.to_string(),
            })
        })?;

        let identity = HandshakeIdentity::new(
            node_name,
            1, // Placeholder for client-only mode; a registered node uses EPMD's creation.
            HandshakeRole::Initiator,
            default_dflags(false),
        );

        Ok(Self {
            identity,
            cookie: cookie.to_owned(),
            cookie_resolver: None,
            epmd_addr,
            net_ticktime: std::time::Duration::from_secs(60),
            tick_intensity: 4,
            tls: None,
            dist_buf_busy_limit: crate::dist_out_queue::DEFAULT_DIST_BUF_BUSY_LIMIT,
            io_accounting: Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        })
    }

    /// Construct a hidden client whose node name is assigned by its first peer.
    ///
    /// OTP uses this mode for `erl -remsh Node` when the caller did not provide
    /// `-name` or `-sname`: the initiator sends `undefined@HOST` with
    /// `DFLAG_NAME_ME`, does not listen or register with EPMD, and adopts the
    /// name and creation returned by the remote node. `host` is the local short
    /// hostname used in that host-only handshake identity.
    ///
    /// A bare client cannot publish a VM-wide identity safely. Its ordinary
    /// connect methods therefore reject dynamic mode before network I/O.
    /// The `dreamvm-node` coordinator owns the identity-incarnation token and
    /// the commit-before-routing sequence.
    ///
    /// # Errors
    ///
    /// Returns `DistError::Connection` (wrapping
    /// `DistTokioError::PeerNotRegistered`) if the synthesised
    /// `undefined@host` local node name is not syntactically valid (only
    /// possible if `host` itself contains characters `NodeName::parse`
    /// rejects, e.g. an embedded `@`).
    pub fn dynamic(host: &str, cookie: &str) -> Result<Self, DistError> {
        Self::dynamic_with_epmd(host, cookie, SocketAddr::from(([127, 0, 0, 1], 4369)))
    }

    /// Construct a dynamic-name client with a custom EPMD address.
    ///
    /// # Errors
    ///
    /// Returns `DistError::Connection` (wrapping
    /// `DistTokioError::PeerNotRegistered`) if the synthesised
    /// `undefined@host` local node name is not syntactically valid (only
    /// possible if `host` itself contains characters `NodeName::parse`
    /// rejects, e.g. an embedded `@`); propagated from the internal
    /// [`Self::with_epmd`] call.
    ///
    /// # Panics
    ///
    /// Never in practice: the `expect("with_epmd already validated the
    /// dynamic name")` re-parses the exact same `local_node` string that
    /// [`Self::with_epmd`] just parsed successfully two lines above (the
    /// call this function makes returns `Err` and short-circuits via `?`
    /// otherwise), and `NodeName::parse` is a pure function of its input, so
    /// the second parse cannot fail when the first one did not.
    pub fn dynamic_with_epmd(
        host: &str,
        cookie: &str,
        epmd_addr: SocketAddr,
    ) -> Result<Self, DistError> {
        let local_node = format!("undefined@{host}");
        let mut client = Self::with_epmd(&local_node, cookie, epmd_addr)?;
        client.identity = HandshakeIdentity::new(
            NodeName::parse(&local_node).expect("with_epmd already validated the dynamic name"),
            0,
            HandshakeRole::Initiator,
            default_dflags(false).set(DFlag::NameMe),
        );
        Ok(client)
    }

    /// Resolve the outgoing cookie per peer at dial time instead of pinning the
    /// construction cookie for the client's lifetime.
    ///
    /// This is what makes `erlang:set_cookie/{1,2}` observable on the wire: the
    /// node installs a resolver backed by its cookie store, and every
    /// subsequent handshake authenticates with the cookie currently configured
    /// for that peer. Without it, the cookie captured when distribution started
    /// is the only one the node can ever present.
    #[must_use]
    pub fn with_cookie_resolver(mut self, resolver: Arc<dyn DistCookieResolver>) -> Self {
        self.cookie_resolver = Some(resolver);
        self
    }

    /// The cookie to present to `peer_node`: the resolver's answer when one is
    /// installed and has an opinion, else the construction cookie.
    async fn cookie_for(
        &self,
        peer_node: &NodeName,
    ) -> Result<(std::borrow::Cow<'_, str>, std::time::Duration), DistError> {
        // Both transport constructors below use this original default handshake
        // duration. Selection consumes it before the wire handshake begins.
        let deadline = tokio::time::Instant::now() + ConnectOptions::default().handshake_timeout;
        let selected = match &self.cookie_resolver {
            Some(resolver) => tokio::time::timeout_at(deadline, resolver.cookie_for(peer_node))
                .await
                .map_err(|_| match &self.tls {
                    None => DistError::from(erly_erldist_tokio::DistTokioError::Timeout {
                        stage: erly_erldist_tokio::TimeoutStage::CookieResolution,
                    }),
                    Some(_) => {
                        DistError::from(erly_erldist_tls_tokio::TlsDistTokioError::Timeout {
                            stage: erly_erldist_tokio::TimeoutStage::CookieResolution,
                        })
                    }
                })??,
            None => None,
        };
        let cookie = match selected {
            Some(cookie) => std::borrow::Cow::Owned(cookie),
            None => std::borrow::Cow::Borrowed(self.cookie.as_str()),
        };
        Ok((
            cookie,
            deadline.saturating_duration_since(tokio::time::Instant::now()),
        ))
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

    /// Set the net tick time used by future outbound connections.
    ///
    /// The transport validates the duration when a connection is opened.
    #[must_use]
    pub fn with_net_ticktime(mut self, net_ticktime: std::time::Duration) -> Self {
        self.net_ticktime = net_ticktime;
        self
    }

    /// Select the tick divisor for future connections.
    ///
    /// The transport validates the divisor and tick interval when it opens.
    #[must_use]
    pub fn with_tick_intensity(mut self, tick_intensity: u32) -> Self {
        self.tick_intensity = tick_intensity;
        self
    }

    /// Apply the coordinator's admitted configuration to future outbound peers.
    ///
    /// The transport validates these values when each connection opens.
    pub fn set_tick_configuration(
        &mut self,
        net_ticktime: std::time::Duration,
        tick_intensity: u32,
    ) {
        self.net_ticktime = net_ticktime;
        self.tick_intensity = tick_intensity;
    }

    /// Set the `+zdbbl` distribution buffer busy limit (bytes) for connections
    /// this client dials from now on.
    pub fn set_dist_buf_busy_limit(&mut self, limit: u64) {
        self.dist_buf_busy_limit = limit;
    }

    /// Enable TLS for outbound distribution connections.
    ///
    /// After this, [`connect_peer`](Self::connect_peer)
    /// dials the peer over a TLS-wrapped socket (mutual-TLS node auth per the
    /// `DistTlsConfig` posture) instead of plaintext TCP. The transport selector
    /// is config-driven: a node configured with dist-TLS material calls this on
    /// its dialer so it dials out over TLS, paralleling the acceptor side
    /// (`DistServer::with_tls`). Builder-style; returns `self`.
    ///
    /// This mirrors OTP's `-proto_dist inet_tls`, which selects the TLS
    /// distribution module for both the listen and connect directions: the
    /// choice is node-wide, not per-peer.
    pub fn with_tls(mut self, tls: DistTlsConfig) -> Self {
        self.tls = Some(tls);
        self
    }

    /// Set whether outbound handshakes advertise `DFLAG_PUBLISHED`.
    ///
    /// A *visible* node advertises Published on both its acceptor and its
    /// initiator handshakes; the negotiated flag (the AND of both peers' bits) is
    /// what `nodes/0` keys on. The node coordinator calls this so its outbound
    /// dialer matches the node's configured visibility: otherwise a visible
    /// DREAM node would still dial out as hidden, and `nodes/0` would omit peers
    /// it dialed even when both sides are visible.
    ///
    /// A node's publish status is fixed for the node and applied to every
    /// handshake it runs, initiator or acceptor.
    pub fn set_visibility(&mut self, published: bool) {
        let node_name = self.identity.node_name.clone();
        let creation = self.identity.creation();
        self.identity = HandshakeIdentity::new(
            node_name,
            creation,
            HandshakeRole::Initiator,
            default_dflags(published),
        );
    }

    /// Update the local node creation advertised by future handshakes.
    ///
    /// The dialer is constructed with a placeholder creation (`1`) before the
    /// node registers with EPMD. Call this after `DreamNode::listen` obtains
    /// the EPMD-assigned creation (`DistListenerHandle::creation`) so that
    /// every `PeerConnection` produced by subsequent `connect_peer` calls
    /// advertises the correct incarnation counter.
    ///
    /// This also updates the advertised creation in the initiator handshake so
    /// the remote peer sees the correct incarnation counter in the DIST header.
    pub fn set_creation(&mut self, creation: u32) {
        let node_name = self.identity.node_name.clone();
        let published = self.identity.dflags.contains(DFlag::Published);
        self.identity = HandshakeIdentity::new(
            node_name,
            creation,
            HandshakeRole::Initiator,
            default_dflags(published),
        );
    }

    /// Adopt the identity a peer assigned during a dynamic-name handshake.
    ///
    /// The first `DFLAG_NAME_ME` connection names the local node. Later dials
    /// use that stable assigned identity instead of asking every peer for a new
    /// one. Node coordinators call this immediately after the naming handshake.
    #[doc(hidden)]
    pub fn adopt_dynamic_identity(&mut self, node_name: NodeName, creation: u32) {
        debug_assert!(self.identity.dflags.contains(DFlag::NameMe));
        self.identity = HandshakeIdentity::new(
            node_name,
            creation,
            HandshakeRole::Initiator,
            default_dflags(false),
        );
    }

    /// Whether this client is waiting for a peer to assign its local name.
    #[doc(hidden)]
    pub fn requests_dynamic_name(&self) -> bool {
        self.identity.dflags.contains(DFlag::NameMe)
    }

    pub(crate) fn dynamic_name_admission(
        &self,
    ) -> (
        Option<DynamicNameAdmission>,
        Option<PendingLocalIdentityReservation>,
    ) {
        if !self.requests_dynamic_name() {
            return (None, None);
        }

        let slot = Arc::new(Mutex::new(None));
        let callback_slot = Arc::clone(&slot);
        let admission: DynamicNameAdmission = Arc::new(move |node, creation| {
            if creation < 4 {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("dynamic node identity {node}/{creation} uses a reserved creation"),
                )));
            }
            let reservation = NodeIdentityReservation::exact(node.clone(), creation)
                .map_err(|error| Box::new(error) as Box<dyn std::error::Error + Send + Sync>)?;
            let mut pending = callback_slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if pending.is_some() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "the dynamic handshake proposed more than one local identity",
                )));
            }
            *pending = Some(reservation);
            Ok(())
        });
        (Some(admission), Some(slot))
    }

    fn assemble_connected_peer(
        &self,
        conn: DistTransport,
        pending: Option<PendingLocalIdentityReservation>,
    ) -> Result<PeerConnection, DistError> {
        let peer_creation = conn.peer_creation();
        let negotiated_flags = conn.negotiated_flags();
        // A NameMe initiator enters with `undefined@host` / creation 0 and
        // adopts both values from the peer's `named:` challenge response. The
        // handshaked transport is therefore authoritative even for the static
        // case (where it equals `self.identity`).
        let local_creation = conn.local_creation();
        let local_node = conn.local_node_name().as_str().parse().ok();
        let reservation = pending.and_then(|slot| {
            slot.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
        });
        if self.requests_dynamic_name() && reservation.is_none() {
            return Err(DistError::DynamicNameAdmissionMissing);
        }

        // A NameMe connection must not synthesize an external local dist port
        // before its retained reservation is committed. External construction
        // acquires the exact node/creation pair in the process-wide registry,
        // which would make the pending reservation lose its commit authority.
        let dist_port_node = if reservation.is_some() {
            None
        } else {
            local_node
        };

        Ok(PeerConnection::assemble(
            conn,
            peer_creation,
            local_creation,
            dist_port_node,
            negotiated_flags,
            self.dist_buf_busy_limit,
        )
        .with_pending_local_activation(reservation))
    }

    /// Dial the named remote node and return the established connection.
    ///
    /// Performs the EPMD `port_please` lookup and the initiator handshake. The
    /// node coordinator folds the returned peer into its unified multi-peer pool
    /// alongside inbound-accepted peers, so a single pool holds both directions.
    ///
    /// When TLS is configured ([`with_tls`](Self::with_tls)) the dial runs over
    /// a TLS-wrapped socket (mutual-TLS node auth); otherwise plaintext TCP. The
    /// returned [`PeerConnection`] is transport-blind: the coordinator drives a
    /// TLS peer and a plaintext peer identically.
    ///
    /// # Errors
    ///
    /// Returns `Err` if the EPMD lookup, TCP (or TLS) connect, or distribution
    /// handshake fails. A cookie mismatch surfaces as
    /// `DistError::Connection(DistTokioError::AuthFailed { .. })`; a TLS-side
    /// rejection (no peer cert, wrong CA, failed CN/SAN pin) surfaces as
    /// `DistError::Tls(..)`. A dynamic client returns
    /// [`DistError::DynamicNameAdoptionOwnerRequired`] before network I/O;
    /// use the VM-owning `DreamNode` coordinator for NameMe.
    pub async fn connect_peer(&self, peer_node: &NodeName) -> Result<PeerConnection, DistError> {
        if self.requests_dynamic_name() {
            return Err(DistError::DynamicNameAdoptionOwnerRequired);
        }
        self.connect_peer_inner(peer_node).await
    }

    /// Dial a peer while one VM coordinator owns dynamic-name adoption.
    ///
    /// The caller has already reserved an incarnation owner. The returned
    /// connection remains quarantined until
    /// [`PeerConnection::activate_pending_local_identity`] commits its retained
    /// exact identity with that owner; every routing primitive fails before
    /// that atomic activation.
    #[doc(hidden)]
    pub async fn connect_peer_for_adoption(
        &self,
        peer_node: &NodeName,
        _owner: &VmIdentityIncarnationToken,
    ) -> Result<PeerConnection, DistError> {
        self.connect_peer_inner(peer_node).await
    }

    async fn connect_peer_inner(&self, peer_node: &NodeName) -> Result<PeerConnection, DistError> {
        let (dynamic_name_admission, pending) = self.dynamic_name_admission();
        let (cookie, handshake_timeout) = self.cookie_for(peer_node).await?;
        let conn: DistTransport = match &self.tls {
            None => {
                let options = ConnectOptions {
                    handshake_timeout,
                    epmd_address: self.epmd_addr,
                    net_ticktime: self.net_ticktime,
                    tick_intensity: self.tick_intensity,
                    dynamic_name_admission: dynamic_name_admission.clone(),
                    ..ConnectOptions::default()
                };
                DistTransport::plain(
                    connect(&self.identity, peer_node, &cookie, &options).await?,
                    Arc::clone(&self.io_accounting),
                )
            }
            Some(tls) => {
                let options = TlsConnectOptions {
                    handshake_timeout,
                    epmd_address: self.epmd_addr,
                    net_ticktime: self.net_ticktime,
                    tick_intensity: self.tick_intensity,
                    tls: tls.build_client()?,
                    dynamic_name_admission: dynamic_name_admission.clone(),
                    ..TlsConnectOptions::default()
                };
                DistTransport::tls(
                    tls_connect(&self.identity, peer_node, &cookie, &options).await?,
                    Arc::clone(&self.io_accounting),
                )
            }
        };

        self.assemble_connected_peer(conn, pending)
    }

    /// Dial a remote node by connecting directly to a known address, bypassing EPMD.
    ///
    /// Like [`connect_peer`](Self::connect_peer) but skips the EPMD `port_please`
    /// lookup and connects directly to `peer_addr`. Used in `ERL_DIST_PORT` mode,
    /// where every node in the cluster listens on a fixed port: the caller
    /// constructs `peer_addr` as `peer_host:ERL_DIST_PORT` and dials directly.
    ///
    /// `ERL_DIST_PORT` is a DREAM extension, not an OTP env var (OTP 29 has
    /// none). OTP's own no-EPMD setup path runs a custom `-epmd_module` whose
    /// `address_please/3` (and, if it does not short-circuit the port,
    /// `port_please/2,3`) resolve the peer address from a convention instead of
    /// contacting EPMD. Dialing a precomputed `peer_host:port` directly is the
    /// Rust-native equivalent.
    ///
    /// # Errors
    ///
    /// Returns `Err` for the same handshake and transport failure modes as
    /// [`connect_peer`](Self::connect_peer), except EPMD is not consulted.
    /// Dynamic clients return
    /// [`DistError::DynamicNameAdoptionOwnerRequired`] before opening the
    /// supplied address.
    pub async fn connect_peer_at(
        &self,
        peer_node: &NodeName,
        peer_addr: SocketAddr,
    ) -> Result<PeerConnection, DistError> {
        if self.requests_dynamic_name() {
            return Err(DistError::DynamicNameAdoptionOwnerRequired);
        }
        self.connect_peer_at_inner(peer_node, peer_addr).await
    }

    /// Dial a direct address while one VM coordinator owns NameMe adoption.
    ///
    /// The returned connection is quarantined until its retained exact
    /// identity is atomically activated; see
    /// [`PeerConnection::activate_pending_local_identity`].
    #[doc(hidden)]
    pub async fn connect_peer_at_for_adoption(
        &self,
        peer_node: &NodeName,
        peer_addr: SocketAddr,
        _owner: &VmIdentityIncarnationToken,
    ) -> Result<PeerConnection, DistError> {
        self.connect_peer_at_inner(peer_node, peer_addr).await
    }

    async fn connect_peer_at_inner(
        &self,
        peer_node: &NodeName,
        peer_addr: SocketAddr,
    ) -> Result<PeerConnection, DistError> {
        let (dynamic_name_admission, pending) = self.dynamic_name_admission();
        let (cookie, handshake_timeout) = self.cookie_for(peer_node).await?;
        let options_no_epmd = ConnectOptions {
            handshake_timeout,
            epmd_address: self.epmd_addr,
            net_ticktime: self.net_ticktime,
            tick_intensity: self.tick_intensity,
            dynamic_name_admission: dynamic_name_admission.clone(),
            ..ConnectOptions::default()
        };

        let conn: DistTransport = match &self.tls {
            None => DistTransport::plain(
                connect_at(
                    peer_addr,
                    &self.identity,
                    peer_node,
                    &cookie,
                    &options_no_epmd,
                )
                .await?,
                Arc::clone(&self.io_accounting),
            ),
            Some(tls) => {
                let tls_options = TlsConnectOptions {
                    handshake_timeout,
                    epmd_address: self.epmd_addr,
                    net_ticktime: self.net_ticktime,
                    tick_intensity: self.tick_intensity,
                    tls: tls.build_client()?,
                    dynamic_name_admission: dynamic_name_admission.clone(),
                    ..TlsConnectOptions::default()
                };
                DistTransport::tls(
                    tls_connect_at(peer_addr, &self.identity, peer_node, &cookie, &tls_options)
                        .await
                        .map_err(DistError::from)?,
                    Arc::clone(&self.io_accounting),
                )
            }
        };

        self.assemble_connected_peer(conn, pending)
    }

    /// The local node's name.
    pub fn local_node_name(&self) -> &NodeName {
        &self.identity.node_name
    }

    /// The local creation advertised by this client.
    pub fn local_creation(&self) -> u32 {
        self.identity.creation()
    }
}
