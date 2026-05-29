//! Distribution server: inbound acceptor + handshake-as-receiver (v0.5 C1).
//!
//! `DistServer` is the symmetric half of [`crate::client::DistClient`]. Where
//! the client *dials out* and runs the initiator side of the handshake, the
//! server *binds a listener* and runs the acceptor side of the handshake for an
//! incoming connection. Both produce the same established
//! [`DistConnection`](erly_erldist_tokio::DistConnection), so an accepted peer
//! reuses the existing inbound control-message path
//! (`router::route_message`) verbatim -- there is no acceptor-specific routing.
//!
//! # Scope boundary (what C1 is and is not)
//!
//! C1 is the *acceptor + receiver-handshake* only:
//!
//! - `DistServer::bind` -> a [`DistListener`](erly_erldist_tokio::DistListenerNoEpmd)
//!   bound to a TCP port (no EPMD registration -- that is C2).
//! - `DistServer::accept_one` -> run one acceptor handshake to completion,
//!   producing a [`PeerConnection`] equivalent to `DistClient::connect`.
//! - `DistServer::poll_all` -> drive accepted peers through the same router as
//!   the client (shared via [`crate::client::poll_peer`]).
//!
//! C1 deliberately stops short of:
//!
//! - **EPMD registration** (the `ALIVE2_REQ` that makes DREAM resolvable by
//!   peers). That is C2. C1 binds via `bind_without_epmd` so the port is real
//!   but unregistered; C2 swaps in `bind` + `DFlag::Published`.
//! - **The accept loop / peer pool lifecycle** (spawning a task that loops on
//!   `accept_one` and folds new peers into a shared pool with the outbound
//!   connections, plus the reverse-exit hook on local process death). That is
//!   the node-side coordinator's job (C3 / `dreamvm-node`); putting it here
//!   would give a layer-8 wire crate an execution loop and upward deps. C1
//!   exposes the primitives (`bind`, `accept_one`, `poll_all`) the coordinator
//!   composes.
//!
//! # OTP citations
//!
//! - Acceptor handshake state machine: `lib/kernel/src/dist_util.erl:202`
//!   (`handshake_other_started/1`): `recv_name` (`:209`) -> `send_status` ok
//!   (`:324`) -> `send_challenge` (`:228`) -> `recv_challenge_reply`
//!   (`:236`, validates the reply digest against the cookie via `gen_digest`
//!   at `:467` / `:546`) -> `send_challenge_ack` (`:241`). erly's
//!   `run_acceptor_handshake` (`erly-erldist-tokio::listener`) drives exactly
//!   this sequence; cookie authentication is performed inside the handshake
//!   and a mismatch surfaces as `DistTokioError::AuthFailed`.
//! - Acceptor loop shape: `lib/kernel/src/inet_tcp_dist.erl` (the listen/accept
//!   driver the node coordinator mirrors in C3).
//! - Publish vs hidden flag: `dist_util.erl:148` (`make_this_flags`);
//!   `DFLAG_PUBLISHED` bit `0x01` in `erts/emulator/beam/dist.h`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_process::ProcessTable;
use erly_erldist_tokio::{
    AcceptOptions, DistConnection, DistListenerNoEpmd, HandshakeIdentity, HandshakeRole,
    bind_without_epmd,
};
use erly_symbols::NodeName;

use crate::client::{PeerConnection, default_dflags, poll_peer};
use crate::dist_link_table::{DistLinkTable, DistMonitorTable};
use crate::error::DistError;

/// DREAM's distribution acceptor (v0.5 C1).
///
/// Binds a TCP listener and runs the *receiver* side of the dist handshake for
/// each inbound connection, producing established peer connections that route
/// through the same machinery as outbound ones.
///
/// # Visibility
///
/// `published` selects visible (`DFLAG_PUBLISHED`) vs hidden mode. Hidden is the
/// safe default for C1 because the node is not yet EPMD-registered (a peer
/// cannot look it up to connect); C2 flips it to `true` together with the EPMD
/// `ALIVE2_REQ` so `erl -name` peers see DREAM in `nodes/0`.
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
/// // Hidden node, ephemeral port (0 -> OS-assigned).
/// let mut server = DistServer::new("dream@localhost", "secretcookie", Arc::clone(&atom_table))
///     .expect("valid node name");
/// let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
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
    /// Connections accepted by this server, keyed by peer node name string.
    ///
    /// Keyed the same way as `DistClient::connections` so a future unified pool
    /// (C3) can merge the two without a key-type mismatch.
    accepted: std::collections::HashMap<String, PeerConnection>,
}

impl DistServer {
    /// Construct a hidden-mode `DistServer`.
    ///
    /// `local_node` is the full node name (`name@host`); `cookie` is the shared
    /// dist secret. Hidden mode (`DFlag::Published` cleared) is the C1 default;
    /// use [`DistServer::with_visibility`] to advertise as a visible node (C2).
    ///
    /// Returns `Err` if `local_node` is not a syntactically valid node name.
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
    /// Visible mode advertises `DFLAG_PUBLISHED`; C2 calls this with `true`
    /// once EPMD registration makes the node resolvable.
    pub fn with_visibility(
        local_node: &str,
        cookie: &str,
        atom_table: Arc<AtomTable>,
        published: bool,
    ) -> Result<Self, DistError> {
        let node_name = NodeName::parse(local_node).map_err(|_| {
            DistError::Connection(erly_erldist_tokio::DistTokioError::PeerNotRegistered {
                name: local_node.to_string(),
            })
        })?;

        let identity = HandshakeIdentity::new(
            node_name,
            1, // creation=1 until EPMD assigns the real value at C2.
            HandshakeRole::Acceptor,
            default_dflags(published),
        );

        Ok(Self {
            identity,
            cookie: cookie.to_owned(),
            atom_table,
            accepted: std::collections::HashMap::new(),
        })
    }

    /// Bind a distribution listener on `listen_addr`.
    ///
    /// Pass port `0` to let the OS assign an ephemeral port; read it back with
    /// [`DistListenerNoEpmd::listen_port`]. The listener is **not** registered
    /// with EPMD -- C2 owns registration, which is what makes DREAM resolvable
    /// by name. C1 binds the socket so the acceptor handshake can run and so C2
    /// has a concrete port to register.
    ///
    /// # OTP citation
    ///
    /// The listen/accept driver mirrors `lib/kernel/src/inet_tcp_dist.erl`.
    pub async fn bind(&self, listen_addr: SocketAddr) -> Result<DistListenerNoEpmd, DistError> {
        let options = AcceptOptions::default();
        let listener =
            bind_without_epmd(&self.identity, &self.cookie, listen_addr, options).await?;
        Ok(listener)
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
    /// This accepts exactly one connection and returns -- the loop that
    /// repeatedly accepts and folds peers into the cluster pool is the node
    /// coordinator's responsibility (C3), not this wire crate's.
    pub async fn accept_one(
        &mut self,
        listener: &mut DistListenerNoEpmd,
    ) -> Result<String, DistError> {
        let conn = listener.accept().await?;
        Ok(self.register(conn))
    }

    /// Accept one inbound connection, waiting at most `timeout`.
    ///
    /// Returns `Ok(None)` if no connection arrived before `timeout` elapsed.
    pub async fn accept_one_with_timeout(
        &mut self,
        listener: &mut DistListenerNoEpmd,
        timeout: Duration,
    ) -> Result<Option<String>, DistError> {
        match listener.accept_with_timeout(timeout).await? {
            Some(conn) => Ok(Some(self.register(conn))),
            None => Ok(None),
        }
    }

    /// Wrap an established connection in a `PeerConnection` and record it,
    /// returning the peer's node-name key.
    fn register(&mut self, conn: DistConnection) -> String {
        let peer_creation = conn.peer().creation;
        let negotiated_flags = conn.negotiated_flags();
        let node_str = conn.peer().name.to_string();

        self.accepted.insert(
            node_str.clone(),
            PeerConnection {
                conn,
                peer_creation,
                negotiated_flags,
                dist_links: DistLinkTable::new(),
                dist_monitors: DistMonitorTable::new(),
            },
        );
        node_str
    }

    /// Poll all accepted connections for incoming messages and route them.
    ///
    /// Identical to `DistClient::poll_all` -- an accepted peer is just a
    /// `DistConnection`, so it drives the same `router::route_message` path via
    /// the shared [`poll_peer`] helper. Returns the number of messages routed.
    pub async fn poll_all(&mut self, proc_table: &mut ProcessTable) -> Result<usize, DistError> {
        let mut routed = 0usize;
        let mut closed_nodes: Vec<String> = Vec::new();

        let node_names: Vec<String> = self.accepted.keys().cloned().collect();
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
    pub fn is_connected(&self, node: &str) -> bool {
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
            "C1 default must be a hidden node (no DFLAG_PUBLISHED) until C2 wires EPMD"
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
}
