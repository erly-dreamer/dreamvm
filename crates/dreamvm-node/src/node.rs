//! `DreamNode` -- the per-node coordinator.
//!
//! Owns the per-peer connection pool (one `DistClient` per peer at v0.3) and
//! the signal/message routing seam between the dist layer and the DREAM
//! process model.
//!
//! # Architecture
//!
//! ```text
//!   erly-node-tokio::Node           -- peer lifecycle (connect/disconnect)
//!          |
//!   dreamvm-node::DreamNode         -- THIS CRATE (coordinator)
//!     - HashMap<String, DistClient> -- one client per peer at v0.3
//!     - push_signal                 -- typed signal -> SignalQueue
//!     - exit_local_process          -- local exit -> reverse DOP_EXIT /
//!                                       DOP_MONITOR_P_EXIT to remote peers
//!     - poll_all                    -- drive receive loop across all peers
//!          |
//!   dreamvm-distribution::DistClient -- per-peer handshake + codec + routing
//!          |
//!   dreamvm-process::ProcessTable   -- push_signal, send (mailbox), the
//!                                      registered-name table that resolves
//!                                      REG_SEND (shared with the BIF surface)
//! ```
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
//! `DreamNode` does not expose `Box<DistMessage>` parameters in its public
//! API. The `DistMessage` type comes from `erly-erldist-tokio`, which is a
//! dep of `dreamvm-distribution` but not a direct dep of `dreamvm-node`.
//! Routing of raw dist messages is handled internally by `DistClient::poll_all`
//! (which calls `dreamvm_distribution::router::route_message` for each event).
//! `DreamNode`'s own surface adds:
//!
//! - `push_signal`: push a typed `Signal` directly (used by the coordinator
//!   when it synthesises signals, e.g., node-down signals for all linked local
//!   processes when a peer disconnects -- deferred to v0.4).
//! - `exit_local_process`: run the local exit sequence and drive the reverse
//!   `DOP_EXIT` / `DOP_MONITOR_P_EXIT` to remote peers.
//!
//! v0.5 will add `route_signal` and `route_message` for multi-peer fan-out.
//!
//! # v0.3 single-peer constraint
//!
//! The pool stores at most one `DistClient` per peer (a `HashMap`). At v0.3
//! DREAM connects to a single peer node. The pool API is designed so v0.5
//! can replace the single-entry map with a real weighted pool without changing
//! any call sites.
//!
//! # OTP citations
//!
//! - Node coordinate objects: `erts/emulator/beam/erl_node_tables.c`.
//! - REG_SEND routing: `erts/emulator/beam/dist.c case DOP_REG_SEND`.
//! - SEND routing: `dist.c:2530-2545`.
//! - Reverse exit on local death: `erts_proc_sig_send_dist_link_exit` /
//!   `erts_proc_sig_send_dist_monitor_down`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::DistError;
use dreamvm_distribution::client::DistClient;
use dreamvm_distribution::server::DistServer;
use dreamvm_distribution::term_conv::dream_to_etf;
use dreamvm_process::signal_queue::Signal;
use dreamvm_process::{ExitReason, ProcessTable};
use dreamvm_term::{Pid as DreamPid, Term};
use erly_erldist_tokio::DistListener;
use erly_symbols::{NodeName, Pid as ErlPid};

use crate::error::NodeCoordError;

/// The per-DREAM-node coordinator.
///
/// `DreamNode` is the top-level object that owns the node identity (name,
/// cookie) and the per-peer `DistClient` pool. It routes incoming distribution
/// signals and messages to the appropriate local process and encodes outbound
/// sends.
///
/// # Visible-node mode (v0.5 C2)
///
/// `DreamNode::listen` makes the node a *discoverable* BEAM node: it constructs
/// a [`DistServer`] acceptor, binds a TCP listener, and registers the node name
/// with EPMD (`ALIVE2_REQ`). The returned EPMD registration is held inside the
/// `DistListener`, which the coordinator stores for the node's lifetime -- so
/// `DreamNode` (the L9 lifecycle owner) is what keeps DREAM registered.
/// `with_visibility(true)` advertises `DFLAG_PUBLISHED`, so peers list DREAM in
/// `nodes/0` and `net_adm:ping` succeeds. The accept *loop* (continuously
/// accepting peers into the pool) is C3; C2 ships `accept_one` for driving a
/// single inbound handshake.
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
    /// Per-peer connection pool.
    ///
    /// Keyed by the peer's node name string. At v0.3 there is at most one
    /// entry (single-peer constraint; multi-peer pool is v0.5).
    clients: HashMap<String, DistClient>,
    /// The inbound acceptor, present once `listen` has bound a listener.
    ///
    /// Holds the accepted-peer connections and runs the receiver-side handshake.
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

        // Validate the identity by constructing a throwaway DistClient.
        // This also confirms the cookie is a valid string and the name parses.
        let _ = DistClient::with_epmd(local_name, cookie, Arc::clone(&atom_table), epmd_addr)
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
            clients: HashMap::new(),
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
    // Visible-node mode: EPMD registration + inbound acceptor (v0.5 C2)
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
    /// Calling `listen` again replaces any existing listener (the old EPMD
    /// registration is dropped, deregistering it first).
    ///
    /// # OTP citation
    ///
    /// EPMD registration: `lib/kernel/src/erl_epmd.erl:438` (`?EPMD_ALIVE2_REQ`).
    /// Acceptor loop shape: `lib/kernel/src/inet_tcp_dist.erl`.
    pub async fn listen(&mut self, listen_addr: SocketAddr) -> Result<u16, NodeCoordError> {
        let server = DistServer::with_epmd(
            self.local_name.as_str(),
            &self.cookie,
            Arc::clone(&self.atom_table),
            self.published,
            self.epmd_addr,
        )?;
        let listener = server.bind(listen_addr).await?;
        let port = listener.epmd_registered_port();
        // Replace any prior listener: dropping the old `DistListener` closes its
        // EPMD registration socket, deregistering the previous registration.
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

    /// Accept and complete the handshake for one inbound connection.
    ///
    /// Drives a single acceptor handshake to completion against the bound
    /// listener, recording the accepted peer in the acceptor's connection set.
    /// Returns the peer's node-name key on success.
    ///
    /// The continuous accept *loop* (folding accepted peers into the unified
    /// cluster pool alongside the outbound `DistClient` connections) is C3; C2
    /// ships this single-accept primitive so the round-trip can be tested and so
    /// C3 has a building block to loop over.
    ///
    /// Returns `Err(NoListener)` if `listen` has not been called.
    pub async fn accept_one(&mut self) -> Result<String, NodeCoordError> {
        let (acceptor, listener) = match (&mut self.acceptor, &mut self.listener) {
            (Some(a), Some(l)) => (a, l),
            _ => return Err(NodeCoordError::NotListening),
        };
        acceptor.accept_one(listener).await.map_err(Into::into)
    }

    /// Poll all accepted inbound connections for incoming messages and route them.
    ///
    /// Complements [`DreamNode::poll_all`] (which polls outbound `DistClient`
    /// peers): this drives the acceptor's accepted peers through the same
    /// `router::route_message` path. Returns the number of messages routed; `0`
    /// if the node is not listening.
    pub async fn poll_accepted(
        &mut self,
        proc_table: &mut ProcessTable,
    ) -> Result<usize, NodeCoordError> {
        match &mut self.acceptor {
            Some(acceptor) => acceptor.poll_all(proc_table).await.map_err(Into::into),
            None => Ok(0),
        }
    }

    /// Stop listening: drop the bound listener and its EPMD registration.
    ///
    /// Dropping the held `DistListener` closes the registration socket, which
    /// EPMD treats as deregistration -- the node disappears from `port_please` /
    /// `nodes/0`. Accepted inbound connections are dropped with the acceptor.
    /// No-op if the node was not listening.
    pub fn stop_listening(&mut self) {
        self.listener = None;
        self.acceptor = None;
    }

    // -----------------------------------------------------------------------
    // Peer connection management
    // -----------------------------------------------------------------------

    /// Connect to the named peer node.
    ///
    /// Performs:
    /// 1. EPMD `port_please` lookup via the `DistClient`.
    /// 2. TCP connect + dist handshake.
    /// 3. Stores the client in the pool for subsequent sends and polls.
    ///
    /// If a connection to this peer already exists it is replaced (old socket
    /// closed). This matches OTP's reconnect semantics: a new connection
    /// supersedes a stale one.
    ///
    /// # OTP citation
    ///
    /// `lib/kernel/src/dist_util.erl::handshake_we_started/1` -- initiator
    /// side of the dist handshake.
    pub async fn connect(
        &mut self,
        peer_node: &str,
        proc_table: &mut ProcessTable,
    ) -> Result<(), NodeCoordError> {
        // Build a fresh DistClient for this local identity.  Use the stored
        // `epmd_addr` so a custom EPMD address supplied via `with_epmd` is
        // honoured here (rather than silently falling back to the default).
        let mut client = DistClient::with_epmd(
            self.local_name.as_str(),
            &self.cookie,
            Arc::clone(&self.atom_table),
            self.epmd_addr,
        )
        .map_err(|e| NodeCoordError::ConnectFailed {
            peer: peer_node.to_owned(),
            reason: e.to_string(),
        })?;

        client
            .connect(peer_node, proc_table)
            .await
            .map_err(|e| NodeCoordError::ConnectFailed {
                peer: peer_node.to_owned(),
                reason: e.to_string(),
            })?;

        self.clients.insert(peer_node.to_owned(), client);
        Ok(())
    }

    /// Returns `true` if there is an active connection to the given peer.
    pub fn is_connected(&self, peer_node: &str) -> bool {
        self.clients
            .get(peer_node)
            .is_some_and(|c| c.is_connected(peer_node))
    }

    /// Number of active peer connections.
    pub fn connection_count(&self) -> usize {
        self.clients.len()
    }

    /// Gracefully close the connection to the named peer.
    ///
    /// No-op if no connection to `peer_node` exists.
    pub async fn disconnect(&mut self, peer_node: &str) {
        if let Some(client) = self.clients.get_mut(peer_node) {
            client.disconnect(peer_node).await;
        }
        self.clients.remove(peer_node);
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
        let peer = to.node().as_str().to_owned();
        let client = self
            .clients
            .get_mut(&peer)
            .ok_or_else(|| NodeCoordError::NoConnection { peer: peer.clone() })?;

        client.send(to, msg, from).await.map_err(Into::into)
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
    /// both the exit path (via `ProcessTable`) and the `DistClient` pool.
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

        // Distribution half: notify each peer that linked to / monitored the
        // dying process, then drop the per-connection entries.
        for client in self.clients.values_mut() {
            client.notify_local_exit(pid, &reason_etf).await?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Poll (drive receive loop)
    // -----------------------------------------------------------------------

    /// Poll all peer connections for incoming distribution messages and route them.
    ///
    /// Calls `DistClient::poll_all` on each active client and routes the
    /// resulting events via `dreamvm_distribution::router::route_message`.
    /// Returns the total number of messages/signals routed across all connections.
    ///
    /// Closed connections are removed from the pool. Auto-reconnect is
    /// deferred to v0.4.
    pub async fn poll_all(
        &mut self,
        proc_table: &mut ProcessTable,
    ) -> Result<usize, NodeCoordError> {
        let mut total = 0usize;
        let mut to_remove: Vec<String> = Vec::new();

        for (peer, client) in &mut self.clients {
            match client.poll_all(proc_table).await {
                Ok(n) => total += n,
                Err(DistError::Connection(_)) => {
                    // Connection closed or errored -- remove and defer reconnect to v0.4.
                    to_remove.push(peer.clone());
                }
                Err(e) => return Err(e.into()),
            }
        }

        for peer in to_remove {
            self.clients.remove(&peer);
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
}
