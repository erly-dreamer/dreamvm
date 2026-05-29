//! `DreamNode` -- the per-node coordinator.
//!
//! Owns the unified multi-peer cluster pool (inbound-accepted + outbound-dialed
//! peers, one entry per node name) and the signal/message routing seam between
//! the dist layer and the DREAM process model.
//!
//! # Architecture
//!
//! ```text
//!   dreamvm-node::DreamNode               -- THIS CRATE (L9 coordinator)
//!     - HashMap<String, PooledPeer>       -- the unified pool: inbound +
//!                                            outbound peers, keyed by node name,
//!                                            each tagged with its PeerDirection
//!     - DistServer + DistListener         -- the accept side (EPMD-registered)
//!     - DistClient (dialer)               -- the connect side (connect_peer)
//!     - accept_loop / accept_pending      -- fold accepted peers into the pool
//!     - poll_all                          -- drive ALL peers in one step
//!     - broadcast                         -- fan-out a term to every peer (D2)
//!     - push_signal / exit_local_process  -- signal seam + reverse DOP_EXIT
//!          |
//!   dreamvm-distribution::PeerConnection  -- per-peer handshake + codec + routing
//!          |
//!   dreamvm-process::ProcessTable         -- push_signal, send (mailbox), the
//!                                            registered-name table that resolves
//!                                            REG_SEND (shared with the BIF surface)
//! ```
//!
//! # The unified pool (v0.5 C3)
//!
//! C1 added the inbound acceptor (`DistServer`), C2 made the node
//! EPMD-discoverable, and both kept *separate* maps -- `DistServer::accepted`
//! for inbound peers and `DistClient::connections` for outbound ones, both
//! already keyed by node-name `String`. C3 collapses them into ONE pool the
//! coordinator owns: a `HashMap<String, PooledPeer>` where each entry holds the
//! established [`PeerConnection`] plus a [`PeerDirection`] attribute recording
//! whether DREAM dialed out or accepted the peer dialing in. Routing is
//! direction-blind (an accepted `DistConnection` and a dialed one drive the same
//! `router::route_message` path), so `poll_all` is one drive-all-peers step over
//! the merged pool; direction matters only for `nodes/0` semantics, diagnostics,
//! and the C4 nodedown seam.
//!
//! The accept *loop* lives here at L9, not in `dreamvm-distribution` (L8): the
//! coordinator owns execution, the wire crate stays a pure data/primitive layer
//! with no loop and no upward deps. `accept_loop` repeatedly calls the L8
//! single-accept primitive (`DistServer::accept_peer[_with_timeout]`) and folds
//! each result into the pool.
//!
//! # Registered names live in `dreamvm-process`
//!
//! The registered-name table (`erlang:register/2`, `whereis/1`, `unregister/1`,
//! `registered/0`) lives on `dreamvm-process::ProcessTable`, shared with the
//! BIF surface.  Inbound REG_SEND is resolved against that table directly by
//! `dreamvm_distribution::router::route_message` (the `DistMessage::RegSend`
//! arm calls `ProcessTable::whereis_name`).  `DreamNode` therefore does not
//! carry its own name table -- a second registry here would fork the
//! authoritative one and the wire path would never consult it.
//!
//! # Design note: DistMessage not exposed here
//!
//! `DreamNode` does not expose `Box<DistMessage>` parameters in its public API.
//! The `DistMessage` type comes from `erly-erldist-tokio`; routing of raw dist
//! messages is handled inside the L8 `PeerConnection::poll` (which calls
//! `dreamvm_distribution::router::route_message` for each event). `DreamNode`'s
//! own surface adds:
//!
//! - `push_signal`: push a typed `Signal` directly (used by the coordinator
//!   when it synthesises signals, e.g., node-down signals for all linked local
//!   processes when a peer disconnects -- C4).
//! - `exit_local_process`: run the local exit sequence and drive the reverse
//!   `DOP_EXIT` / `DOP_MONITOR_P_EXIT` to remote peers.
//! - `broadcast`: fan a DREAM `Term` out to every peer in the pool. The thin
//!   "for each peer, route" surface D2 (cross-node hot reload 2PC) consumes; C3
//!   ships the fan-out, not the 2PC.
//!
//! # OTP citations
//!
//! - Node coordinate objects: `erts/emulator/beam/erl_node_tables.c`.
//! - The connection set a node maintains + `nodes/0` / `nodes(connected)`
//!   enumeration: `lib/kernel/src/net_kernel.erl` (the `connections` ETS table;
//!   `nodes/1` filters by visible vs hidden `conn_type`).
//! - Continuous accept loop (acceptor per listening proto, accepting
//!   connections forever): `net_kernel` spawns the acceptor via
//!   `inet_tcp_dist:accept/1`; `lib/kernel/src/inet_tcp_dist.erl` `accept_loop/2`.
//! - REG_SEND routing: `erts/emulator/beam/dist.c case DOP_REG_SEND`.
//! - SEND routing: `dist.c:2530-2545`.
//! - Reverse exit on local death: `erts_proc_sig_send_dist_link_exit` /
//!   `erts_proc_sig_send_dist_monitor_down`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::client::DistClient;
use dreamvm_distribution::server::DistServer;
use dreamvm_distribution::term_conv::dream_to_etf;
use dreamvm_distribution::{DistError, PeerConnection};
use dreamvm_process::signal_queue::Signal;
use dreamvm_process::{ExitReason, ProcessTable};
use dreamvm_term::{Pid as DreamPid, Term};
use erly_erldist_tokio::DistListener;
use erly_symbols::{NodeName, Pid as ErlPid};

use crate::error::NodeCoordError;

/// How a peer entered the unified pool.
///
/// Direction is a per-peer attribute, not a routing distinction: an
/// inbound-accepted connection and an outbound-dialed one drive the identical
/// `router::route_message` inbound path, so `poll_all` / `broadcast` treat them
/// the same. Direction is retained for `nodes/0` diagnostics, for the C4
/// nodedown seam (a peer that *dialed us* vs one *we dialed* may want different
/// reconnect policy), and to make the pool's provenance legible.
///
/// # OTP citation
///
/// OTP records an analogous distinction in `net_kernel`'s connection state
/// (`lib/kernel/src/net_kernel.erl`: a connection's `type` is `normal`/`hidden`
/// and its setup is tracked as accepted-vs-initiated through the
/// `setup`/`accept` paths in `dist_util`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerDirection {
    /// DREAM dialed out to this peer (`connect`).
    Outbound,
    /// This peer dialed in and DREAM accepted it (`accept_*`).
    Inbound,
}

/// One peer in the unified cluster pool: its live connection + how it joined.
struct PooledPeer {
    /// The established distribution connection (handshake + codec + per-conn
    /// link/monitor tables). Direction-blind for routing.
    conn: PeerConnection,
    /// Whether DREAM dialed this peer (`Outbound`) or accepted it (`Inbound`).
    direction: PeerDirection,
}

/// The per-DREAM-node coordinator.
///
/// `DreamNode` is the top-level object that owns the node identity (name,
/// cookie) and the unified multi-peer cluster pool. It routes incoming
/// distribution signals and messages to the appropriate local process and
/// encodes outbound sends.
///
/// # Visible-node mode (v0.5 C2)
///
/// `DreamNode::listen` makes the node a *discoverable* BEAM node: it constructs
/// a [`DistServer`] acceptor, binds a TCP listener, and registers the node name
/// with EPMD (`ALIVE2_REQ`). The returned EPMD registration is held inside the
/// `DistListener`, which the coordinator stores for the node's lifetime -- so
/// `DreamNode` (the L9 lifecycle owner) is what keeps DREAM registered.
/// `with_visibility(true)` advertises `DFLAG_PUBLISHED`, so peers list DREAM in
/// `nodes/0` and `net_adm:ping` succeeds.
///
/// # Unified multi-peer pool (v0.5 C3)
///
/// Inbound-accepted peers (`accept_one` / `accept_loop`) and outbound-dialed
/// peers (`connect`) are folded into ONE pool keyed by node name, each tagged
/// with its [`PeerDirection`]. `poll_all` drives every peer in one step;
/// `nodes` / `nodes_connected` enumerate the pool (visible vs hidden per the
/// peer's negotiated `DFLAG_PUBLISHED`); `broadcast` fans a term out to all
/// peers (the D2 cross-node-hot-reload fan-out seam). The accept loop lives here
/// at L9 (the coordinator owns execution); `dreamvm-distribution` stays a pure
/// L8 wire crate exposing the single-accept primitive the loop iterates.
///
/// # Usage
///
/// ```rust,no_run
/// use std::sync::Arc;
/// use dreamvm_atom_table::AtomTable;
/// use dreamvm_process::ProcessTable;
/// use dreamvm_node::DreamNode;
///
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// let atom_table = Arc::new(AtomTable::default());
/// let mut node = DreamNode::start("dream@localhost", "secretcookie", Arc::clone(&atom_table))?;
/// let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));
///
/// // Connect to a peer.
/// node.connect("peer@localhost", &mut proc_table).await?;
///
/// // Poll for incoming messages and route them.
/// node.poll_all(&mut proc_table).await?;
/// # Ok(())
/// # }
/// ```
pub struct DreamNode {
    /// The local node name.
    local_name: NodeName,
    /// The shared authentication cookie.
    cookie: String,
    /// Shared atom table (shared with `ProcessTable` and `DistClient`).
    atom_table: Arc<AtomTable>,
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
    /// The unified multi-peer cluster pool (v0.5 C3).
    ///
    /// Keyed by the peer's node-name string. Holds BOTH inbound-accepted and
    /// outbound-dialed peers; each [`PooledPeer`] records its [`PeerDirection`].
    /// `poll_all`, `broadcast`, and `nodes` all operate over this single map.
    pool: HashMap<String, PooledPeer>,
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
    /// The bound distribution listener, present once `listen` has been called.
    ///
    /// This *owns* the live EPMD registration (an `EpmdRegistration` held inside
    /// `DistListener`). Keeping it in the coordinator for the node's lifetime is
    /// exactly what keeps DREAM registered with EPMD; dropping `DreamNode` (or
    /// calling `stop_listening`) deregisters the node. The coordinator is the L9
    /// lifecycle owner of this handle -- `dreamvm-distribution` only produces it.
    listener: Option<DistListener>,
}

impl DreamNode {
    /// Start the node coordinator with the given identity and cookie.
    ///
    /// Constructs the coordinator state. No network I/O happens here: the
    /// coordinator starts idle with no peer connections. Call `connect` to
    /// establish a peer connection.
    ///
    /// Returns `Err` if `local_name` is not a syntactically valid node name.
    ///
    /// # OTP citation
    ///
    /// `erts/emulator/beam/erl_node_tables.c::erts_find_or_insert_dist_node`:
    /// node identity is established once at VM startup; the name and cookie
    /// are fixed for the lifetime of the node.
    pub fn start(
        local_name: &str,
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
    pub fn with_epmd(
        local_name: &str,
        cookie: &str,
        atom_table: Arc<AtomTable>,
        epmd_addr: SocketAddr,
    ) -> Result<Self, NodeCoordError> {
        let node_name =
            NodeName::parse(local_name).map_err(|e| NodeCoordError::InvalidNodeName {
                name: local_name.to_owned(),
                reason: e.to_string(),
            })?;

        // The dialer carries the local identity for outbound `connect`; building
        // it also validates the cookie/name (a syntactically bad name is caught
        // here, not at first connect).
        let dialer = DistClient::with_epmd(local_name, cookie, Arc::clone(&atom_table), epmd_addr)
            .map_err(|e| NodeCoordError::InvalidNodeName {
                name: local_name.to_owned(),
                reason: e.to_string(),
            })?;

        Ok(Self {
            local_name: node_name,
            cookie: cookie.to_owned(),
            atom_table,
            epmd_addr,
            published: false,
            pool: HashMap::new(),
            dialer,
            acceptor: None,
            listener: None,
        })
    }

    /// Set whether this node advertises as visible (`DFLAG_PUBLISHED`).
    ///
    /// Visible mode (the C2 / Phoenix-clustered headline) lists the node in
    /// `nodes/0`; hidden mode keeps it to `nodes(connected)`. Must be set before
    /// `listen` for the choice to reach the acceptor handshake. Returns `self`
    /// for builder-style chaining.
    ///
    /// # OTP citation
    ///
    /// `lib/kernel/src/dist_util.erl:148-155` (`publish_flag`) and `:915`
    /// (`publish_type/1`): a node listed in `nodes/0` advertises
    /// `?DFLAG_PUBLISHED`.
    pub fn with_visibility(mut self, published: bool) -> Self {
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

    /// The local node name.
    pub fn local_name(&self) -> &NodeName {
        &self.local_name
    }

    /// Whether this node advertises as visible (`DFLAG_PUBLISHED`).
    pub fn is_published(&self) -> bool {
        self.published
    }

    // -----------------------------------------------------------------------
    // Visible-node mode: EPMD registration + accept loop (v0.5 C2 / C3)
    // -----------------------------------------------------------------------

    /// Bind a distribution listener on `listen_addr` and register with EPMD.
    ///
    /// This is what makes DREAM a *discoverable* node: it builds a [`DistServer`]
    /// acceptor for the local identity, binds a TCP listener (pass port `0` for
    /// an OS-assigned ephemeral port), and registers the node name with the EPMD
    /// daemon (`ALIVE2_REQ`). After this returns, a peer doing `port_please` for
    /// DREAM's name resolves the listen port; `net_adm:ping` and `nodes/0` work
    /// (the latter only in visible mode -- see [`DreamNode::with_visibility`]).
    ///
    /// The EPMD registration is held inside the bound `DistListener`, which the
    /// coordinator stores for the node's lifetime. `DreamNode` (L9) is therefore
    /// the registration's lifecycle owner: dropping the node, or calling
    /// [`DreamNode::stop_listening`], closes the registration socket and EPMD
    /// unregisters the node.
    ///
    /// Returns the actual port registered with EPMD.
    ///
    /// Calling `listen` again replaces any existing listener: the old
    /// `DistListener` (and its EPMD registration) is dropped *before* the new
    /// bind, so the previous registration is torn down first rather than racing
    /// the new one.
    ///
    /// # OTP citation
    ///
    /// EPMD registration: `lib/kernel/src/erl_epmd.erl:438` (`?EPMD_ALIVE2_REQ`).
    /// Acceptor loop shape: `lib/kernel/src/inet_tcp_dist.erl`.
    pub async fn listen(&mut self, listen_addr: SocketAddr) -> Result<u16, NodeCoordError> {
        // Tear down any prior listener + its EPMD registration before binding the
        // new one, so we never momentarily hold two registrations for the same
        // name. Dropping the old `DistListener` closes its registration socket.
        self.stop_listening();

        let server = DistServer::with_epmd(
            self.local_name.as_str(),
            &self.cookie,
            Arc::clone(&self.atom_table),
            self.published,
            self.epmd_addr,
        )?;
        let listener = server.bind(listen_addr).await?;
        let port = listener.epmd_registered_port();
        self.acceptor = Some(server);
        self.listener = Some(listener);
        Ok(port)
    }

    /// The port registered with EPMD, if the node is listening.
    pub fn listen_port(&self) -> Option<u16> {
        self.listener.as_ref().map(|l| l.epmd_registered_port())
    }

    /// Whether the node has a bound listener (and thus a live EPMD registration).
    pub fn is_listening(&self) -> bool {
        self.listener.is_some()
    }

    /// Accept and complete the handshake for one inbound connection, folding the
    /// accepted peer into the unified pool.
    ///
    /// Drives a single acceptor handshake to completion against the bound
    /// listener (the L8 `DistServer::accept_peer` primitive), then inserts the
    /// established [`PeerConnection`] into [`DreamNode::pool`] tagged
    /// [`PeerDirection::Inbound`]. Returns the peer's node-name key on success.
    ///
    /// This is the per-connection building block; [`DreamNode::accept_loop`]
    /// calls it in a loop to maintain the cluster pool continuously.
    ///
    /// Returns `Err(NotListening)` if `listen` has not been called.
    pub async fn accept_one(&mut self) -> Result<String, NodeCoordError> {
        let (acceptor, listener) = match (&mut self.acceptor, &mut self.listener) {
            (Some(a), Some(l)) => (a, l),
            _ => return Err(NodeCoordError::NotListening),
        };
        let (node, conn) = acceptor.accept_peer(listener).await?;
        self.pool.insert(
            node.clone(),
            PooledPeer {
                conn,
                direction: PeerDirection::Inbound,
            },
        );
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
    /// This is the C3 accept *loop*, and it lives at L9 by design: the
    /// coordinator owns execution, while `dreamvm-distribution` (L8) stays a pure
    /// wire crate that only exposes the single-accept primitive this loop
    /// iterates. A caller typically spawns this on its own task (or drives it
    /// interleaved with [`DreamNode::poll_all`] using a short `idle_timeout`) to
    /// keep the pool populated for the cluster's lifetime.
    ///
    /// # OTP citation
    ///
    /// `lib/kernel/src/inet_tcp_dist.erl` `accept_loop/2`: the acceptor process
    /// loops on `accept/1` and hands each accepted socket to the connection
    /// supervisor, exactly the shape mirrored here (accept -> fold into the
    /// connection set -> repeat).
    ///
    /// Returns `Err(NotListening)` if `listen` has not been called.
    pub async fn accept_loop(
        &mut self,
        max: Option<usize>,
        idle_timeout: Option<Duration>,
    ) -> Result<Vec<String>, NodeCoordError> {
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
                    self.pool.insert(
                        node.clone(),
                        PooledPeer {
                            conn,
                            direction: PeerDirection::Inbound,
                        },
                    );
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
    /// [`DreamNode::pool`], not the acceptor). No-op if the node was not
    /// listening.
    pub fn stop_listening(&mut self) {
        self.listener = None;
        self.acceptor = None;
    }

    // -----------------------------------------------------------------------
    // Peer connection management
    // -----------------------------------------------------------------------

    /// Connect to the named peer node, folding it into the unified pool.
    ///
    /// Performs:
    /// 1. EPMD `port_please` lookup + TCP connect + dist handshake (via the
    ///    coordinator's dialer, [`DistClient::connect_peer`]).
    /// 2. Inserts the established [`PeerConnection`] into [`DreamNode::pool`]
    ///    tagged [`PeerDirection::Outbound`] for subsequent sends and polls --
    ///    the same pool that holds inbound-accepted peers.
    ///
    /// If a connection to this peer already exists it is replaced (the old entry
    /// is dropped, closing its socket). This matches OTP's reconnect semantics: a
    /// new connection supersedes a stale one.
    ///
    /// # OTP citation
    ///
    /// `lib/kernel/src/dist_util.erl::handshake_we_started/1` -- initiator
    /// side of the dist handshake.
    pub async fn connect(
        &mut self,
        peer_node: &str,
        _proc_table: &mut ProcessTable,
    ) -> Result<(), NodeCoordError> {
        let conn = self.dialer.connect_peer(peer_node).await.map_err(|e| {
            NodeCoordError::ConnectFailed {
                peer: peer_node.to_owned(),
                reason: e.to_string(),
            }
        })?;

        self.pool.insert(
            peer_node.to_owned(),
            PooledPeer {
                conn,
                direction: PeerDirection::Outbound,
            },
        );
        Ok(())
    }

    /// Returns `true` if the pool holds a connection to the given peer.
    pub fn is_connected(&self, peer_node: &str) -> bool {
        self.pool.contains_key(peer_node)
    }

    /// How the named peer joined the pool, or `None` if it is not connected.
    pub fn peer_direction(&self, peer_node: &str) -> Option<PeerDirection> {
        self.pool.get(peer_node).map(|p| p.direction)
    }

    /// Number of peers in the pool (inbound + outbound).
    pub fn connection_count(&self) -> usize {
        self.pool.len()
    }

    /// Gracefully close the connection to the named peer and drop it from the
    /// pool.
    ///
    /// No-op if no connection to `peer_node` exists. Works regardless of the
    /// peer's [`PeerDirection`] -- the pool is unified.
    pub async fn disconnect(&mut self, peer_node: &str) {
        if let Some(peer) = self.pool.remove(peer_node) {
            let _ = peer.conn.conn.close().await;
        }
    }

    // -----------------------------------------------------------------------
    // Pool enumeration: nodes/0, nodes(connected) (v0.5 C3)
    // -----------------------------------------------------------------------

    /// All connected peer node names (`nodes/0` semantics): visible peers only.
    ///
    /// A peer counts as *visible* iff the handshake negotiated `DFLAG_PUBLISHED`
    /// (the published flag both sides advertised). Hidden peers are excluded,
    /// matching `erlang:nodes/0` / `erlang:nodes(visible)`.
    ///
    /// # OTP citation
    ///
    /// `lib/kernel/src/net_kernel.erl` (`nodes/1` filters the `connections` table
    /// by `conn_type`); `dist_util.erl:915` (`publish_type/1`: a peer is `normal`
    /// -- listed in `nodes/0` -- iff `?DFLAG_PUBLISHED` was negotiated, else
    /// `hidden`).
    pub fn nodes(&self) -> Vec<String> {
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

    /// All connected peer node names regardless of visibility
    /// (`nodes(connected)` semantics): visible + hidden.
    ///
    /// # OTP citation
    ///
    /// `lib/kernel/src/net_kernel.erl`: `nodes(connected)` returns every entry in
    /// the `connections` table, visible and hidden alike.
    pub fn nodes_connected(&self) -> Vec<String> {
        self.pool.keys().cloned().collect()
    }

    // -----------------------------------------------------------------------
    // Outbound
    // -----------------------------------------------------------------------

    /// Send a DREAM `Term` message to a remote `ErlPid`.
    ///
    /// Routes via the peer connection for the node that owns `to`. Returns
    /// `Err(NoConnection)` if DREAM is not connected to that peer.
    ///
    /// # Caller contract
    ///
    /// The `!` operator and `erlang:send/2` never raise on an unreachable
    /// peer in OTP (`dist.c:1685-1710`): the send is silently dropped and the
    /// term is returned.  The BIF adapter (`dreamvm-bif-erlang`) therefore
    /// absorbs `NoConnection` and returns the message.  `DreamNode::send`
    /// keeps the `Err` so callers that genuinely need to distinguish an
    /// unreachable peer (e.g. RPC initiators) can observe it.
    ///
    /// # OTP citation
    ///
    /// `erts/emulator/beam/dist.c:1685-1710` (`erts_dsig_send_msg`): selects
    /// `DOP_SEND_SENDER` when `DFLAG_SEND_SENDER` is negotiated, `DOP_SEND`
    /// otherwise.
    pub async fn send(
        &mut self,
        to: &ErlPid,
        msg: &Term,
        from: Option<&DreamPid>,
    ) -> Result<(), NodeCoordError> {
        let peer_name = to.node().as_str().to_owned();
        let atom_table = Arc::clone(&self.atom_table);
        let peer = self
            .pool
            .get_mut(&peer_name)
            .ok_or_else(|| NodeCoordError::NoConnection {
                peer: peer_name.clone(),
            })?;

        peer.conn
            .send_term(to, msg, from, &atom_table)
            .await
            .map_err(Into::into)
    }

    // -----------------------------------------------------------------------
    // Broadcast fan-out over the pool (v0.5 C3 -- D2 consumes this)
    // -----------------------------------------------------------------------

    /// Fan a DREAM `Term` out to a registered name on *every* peer in the pool.
    ///
    /// Sends `msg` as a REG_SEND-style message to the process registered as
    /// `to_name` on each connected peer (inbound and outbound alike). This is the
    /// thin "for each peer, route" surface the D2 cross-node hot-reload 2PC
    /// consumes -- the broadcast leg that delivers a control term to every node's
    /// coordinator. C3 ships the fan-out primitive only; the 2PC state machine
    /// (prepare / commit / abort) is D2's job and is NOT built here.
    ///
    /// Returns the number of peers the message was flushed to. A per-peer send
    /// failure aborts and surfaces the error (the caller decides whether a
    /// partial fan-out is recoverable); peers whose socket has closed are dropped
    /// from the pool first via the next [`DreamNode::poll_all`].
    ///
    /// # OTP citation
    ///
    /// Broadcast-to-all-connected is how `lib/kernel/src/net_kernel.erl` and
    /// `global` propagate cluster-wide state changes: walk the `connections`
    /// table and send to each. `pg` / `:erpc:multicall` are the higher-level
    /// shapes built atop exactly this "for each connected node, send" leg.
    pub async fn broadcast(
        &mut self,
        to_name: &str,
        msg: &Term,
        from: &DreamPid,
    ) -> Result<usize, NodeCoordError> {
        let atom_table = Arc::clone(&self.atom_table);
        let mut sent = 0usize;
        for peer in self.pool.values_mut() {
            peer.conn.send_reg(to_name, from, msg, &atom_table).await?;
            sent += 1;
        }
        Ok(sent)
    }

    // -----------------------------------------------------------------------
    // Incoming signal routing
    // -----------------------------------------------------------------------

    /// Push a typed signal directly onto the signal queue of a local PID.
    ///
    /// This is the low-level primitive for synthesised signals (e.g.,
    /// node-down signals for linked processes when a peer disconnects --
    /// that fan-out is a v0.4 concern).  At v0.3 it is used by the test
    /// suite to verify signal wakeup mechanics independently of the wire.
    ///
    /// Returns `true` if the signal was delivered; `false` if the PID is not
    /// in the local process table.
    ///
    /// # OTP citation
    ///
    /// `erl_proc_sig_queue.c::erts_proc_sig_send_*` family -- enqueue onto
    /// the signal queue and call `erts_proc_notify_new_sig`.
    pub fn push_signal(&self, to: &ErlPid, signal: Signal, proc_table: &mut ProcessTable) -> bool {
        if let Some(proc) = proc_table.get_mut(to) {
            proc.push_signal(signal);
            proc_table.pending_wakeups.push(to.clone());
            true
        } else {
            false
        }
    }

    // -----------------------------------------------------------------------
    // Local process exit -- reverse distribution signals
    // -----------------------------------------------------------------------

    /// Exit a local process and drive the reverse distribution signals.
    ///
    /// Runs the local exit sequence (`ProcessTable::exit_process`: link/monitor
    /// propagation to *local* processes, registered-name cleanup, removal from
    /// the table), then walks every peer connection so each remote peer that
    /// linked to or monitored the dying process receives the corresponding
    /// `DOP_EXIT` / `DOP_MONITOR_P_EXIT` and the connection-level entries are
    /// dropped.
    ///
    /// Layer-8 distribution has no visibility into the process exit lifecycle,
    /// so this reverse-send hook belongs in the node coordinator, which owns
    /// both the exit path (via `ProcessTable`) and the unified peer pool.
    ///
    /// # OTP citation
    ///
    /// `erl_process.c::erts_continue_exit_process` walks the link/monitor sets;
    /// `erts_proc_sig_send_dist_link_exit` and
    /// `erts_proc_sig_send_dist_monitor_down` emit the outbound `DOP_EXIT` /
    /// `DOP_MONITOR_P_EXIT` for the distribution half of those sets.
    pub async fn exit_local_process(
        &mut self,
        pid: &ErlPid,
        reason: ExitReason,
        proc_table: &mut ProcessTable,
    ) -> Result<(), NodeCoordError> {
        // Capture the reason as ETF before `exit_process` consumes it; the
        // reverse DOP_EXIT / DOP_MONITOR_P_EXIT carry the same reason term.
        let reason_term = reason.term_clone(&self.atom_table);
        let reason_etf = dream_to_etf(&reason_term, &self.atom_table)?;

        // Local half: link/monitor propagation to local processes, name
        // cleanup, removal from the table.
        proc_table.exit_process(pid, reason);

        // Distribution half: notify each pool peer that linked to / monitored
        // the dying process, then drop the per-connection entries.
        for peer in self.pool.values_mut() {
            peer.conn.notify_local_exit(pid, &reason_etf).await?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Poll (drive receive loop)
    // -----------------------------------------------------------------------

    /// Drive every peer in the unified pool: poll for incoming distribution
    /// messages and route them.
    ///
    /// One drive-all-peers step over the merged pool -- this is the C3 collapse
    /// of C2's separate `poll_all` (outbound) + `poll_accepted` (inbound) into a
    /// single call. Each [`PeerConnection`] is polled via the shared L8
    /// `PeerConnection::poll` (the same `router::route_message` path regardless
    /// of [`PeerDirection`]). Returns the total number of messages/signals routed
    /// across all peers.
    ///
    /// # C4 nodedown seam
    ///
    /// A peer whose `poll` returns `Ok(None)` (a `DistEvent::Closed` or fatal
    /// `BadFrame`) or a transport `DistError::Connection` is dropped from the
    /// pool here. That drop is exactly the hook C4 will extend: instead of
    /// silently removing the entry, C4 will fan `DOWN` / link-exit signals out to
    /// every local process linked to or monitoring a remote process on the
    /// departed peer (`erts_do_net_exits`). The collection-then-remove shape
    /// below is structured so C4 can intercept each `closed` node name and run
    /// the per-peer link/monitor cleanup before the entry is gone. Auto-reconnect
    /// is a separate later concern.
    pub async fn poll_all(
        &mut self,
        proc_table: &mut ProcessTable,
    ) -> Result<usize, NodeCoordError> {
        let atom_table = Arc::clone(&self.atom_table);
        let mut total = 0usize;
        // Node names whose connection closed this poll. C4 will consume this list
        // (per-peer link/monitor fan-out) before the entries are removed.
        let mut closed: Vec<String> = Vec::new();

        let node_names: Vec<String> = self.pool.keys().cloned().collect();
        for node in node_names {
            if let Some(peer) = self.pool.get_mut(&node) {
                match peer.conn.poll(proc_table, &atom_table).await {
                    Ok(Some(n)) => total += n,
                    // Clean close or fatal bad frame -> drop the peer (C4 seam).
                    Ok(None) => closed.push(node.clone()),
                    // Transport-level connection error -> drop and defer
                    // reconnect; any other error propagates.
                    Err(DistError::Connection(_)) => closed.push(node.clone()),
                    Err(e) => return Err(e.into()),
                }
            }
        }

        for node in closed {
            // C4 hook point: per-peer link/monitor nodedown fan-out goes here,
            // before the entry leaves the pool.
            self.pool.remove(&node);
        }

        Ok(total)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_process::{ExitReason, ProcessTable, SpawnOpts, signal_queue::Signal};
    use dreamvm_term::Repr;
    use erly_symbols::{Atom, Pid as ErlPid};

    use super::DreamNode;
    use crate::error::NodeCoordError;

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn atom_table() -> Arc<AtomTable> {
        Arc::new(AtomTable::default())
    }

    fn dream_node(at: &Arc<AtomTable>) -> DreamNode {
        DreamNode::start("dream@localhost", "testcookie", Arc::clone(at))
            .expect("DreamNode::start must succeed for a valid node name")
    }

    fn process_table(at: &Arc<AtomTable>) -> ProcessTable {
        ProcessTable::new(Arc::clone(at))
    }

    fn spawn_pid(table: &mut ProcessTable) -> ErlPid {
        table.spawn(SpawnOpts::default())
    }

    fn atom(s: &str) -> Atom {
        s.parse().expect("valid atom")
    }

    fn remote_pid(node: &str, id: u32) -> ErlPid {
        ErlPid::new(atom(node), id, 0, 0)
    }

    fn dream_pid(node: &str, id: u32) -> dreamvm_term::Pid {
        dreamvm_term::Pid::new(remote_pid(node, id))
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
    fn start_with_invalid_name_returns_error() {
        let at = atom_table();
        let err = DreamNode::start("not-a-valid-node-name-without-host", "cookie", at);
        assert!(matches!(err, Err(NodeCoordError::InvalidNodeName { .. })));
    }

    #[test]
    fn local_name_matches_construction_arg() {
        let at = atom_table();
        let node = DreamNode::start("mynode@myhost", "cookie", at).unwrap();
        assert_eq!(node.local_name().as_str(), "mynode@myhost");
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

        let ok = node.push_signal(&pid, Signal::Link { from }, &mut pt);
        assert!(ok, "push_signal must return true for a live pid");
        assert!(!pt.pending_wakeups.is_empty(), "wakeup must be recorded");
        assert_eq!(pt.pending_wakeups[0], pid);
    }

    #[test]
    fn push_signal_returns_false_for_dead_pid() {
        let at = atom_table();
        let node = dream_node(&at);
        let mut pt = process_table(&at);
        let dead = remote_pid("nonode@nohost", 42);
        let from = dream_pid("peer@localhost", 1);

        let ok = node.push_signal(&dead, Signal::Link { from }, &mut pt);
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
        let ref_id = {
            let node_atom: Atom = "nonode@nohost".parse().unwrap();
            erly_symbols::Ref::new(node_atom, 0, &[1]).expect("valid ref")
        };

        node.push_signal(
            &pid,
            Signal::Down {
                ref_id: ref_id.clone(),
                pid: monitored,
                reason: dreamvm_term::Term(Repr::Nil),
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
            ExitReason::Abnormal(dreamvm_term::Term(Repr::Nil)),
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
        assert!(!node.is_connected("peer@localhost"));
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
        let to = remote_pid("ghost@elsewhere", 7);
        let msg = dreamvm_term::Term(Repr::Int(1));

        let err = node.send(&to, &msg, None).await;
        match err {
            Err(NodeCoordError::NoConnection { peer }) => {
                assert_eq!(peer, "ghost@elsewhere");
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
        node.disconnect("never_connected@host").await;
        assert_eq!(node.connection_count(), 0);
    }

    // -----------------------------------------------------------------------
    // poll_all (no live peers: should return 0)
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn poll_all_with_no_connections_returns_zero() {
        let at = atom_table();
        let mut node = dream_node(&at);
        let mut pt = process_table(&at);
        let n = node
            .poll_all(&mut pt)
            .await
            .expect("poll_all must not error with no connections");
        assert_eq!(n, 0);
    }

    // -----------------------------------------------------------------------
    // Unified pool enumeration / accept loop (v0.5 C3) -- no live peers needed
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
        assert_eq!(node.peer_direction("ghost@nowhere"), None);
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

    /// `broadcast` over an empty pool sends to zero peers and is not an error
    /// (the fan-out leg D2 consumes degrades to a no-op with no peers).
    #[tokio::test]
    async fn broadcast_over_empty_pool_sends_to_zero_peers() {
        let at = atom_table();
        let mut node = dream_node(&at);
        let from = spawn_dream_pid();
        let msg = dreamvm_term::Term(Repr::Int(1));
        let sent = node
            .broadcast("some_name", &msg, &from)
            .await
            .expect("broadcast must not error over an empty pool");
        assert_eq!(sent, 0);
    }

    fn spawn_dream_pid() -> dreamvm_term::Pid {
        dream_pid("dream@localhost", 1)
    }
}
