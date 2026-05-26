//! Distribution client: initiator-only EPMD + dist handshake + connection lifecycle.
//!
//! `DistClient` is the primary entry point for v0.3 distribution.  It:
//!
//! 1. Resolves a peer node's port via EPMD (`erly-epmd-tokio`).
//! 2. Completes the initiator-side dist handshake via `erly-erldist-tokio`.
//! 3. Manages a `HashMap<NodeName, DistConnection>` -- one connection per
//!    peer at v0.3.
//! 4. Sends outbound messages (DREAM Term -> ETF Term -> SEND control message).
//! 5. Drives the receive loop: `DistEvent::Message` -> `router::route_message`.
//!
//! The multi-connection pool and `erly-rpc-tokio` integration are deferred to
//! C2 (`dreamvm-node`).
//!
//! # OTP citations
//!
//! - EPMD protocol: `lib/kernel/src/erl_epmd.erl`.
//! - Dist handshake initiator: `lib/kernel/src/dist_util.erl`.
//! - Mandatory OTP-26 flags: `erts/emulator/beam/erl_dflags.h` (`DFLAG_MANDATORY_25_DIGEST`,
//!   `DFLAG_BIG_CREATION`).
//! - Net-tick interval default (60 s): `lib/kernel/src/dist_util.erl:net_ticktime/0`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_process::ProcessTable;
use dreamvm_term::{Pid as DreamPid, Term};
use erly_erldist_tokio::{
    AsyncAdapter, ConnectOptions, DFlag, DFlags, DistConnection, DistEvent, DistMessage,
    HandshakeIdentity, HandshakeRole, connect,
};
use erly_symbols::{NodeName, Pid as ErlPid};

use crate::error::DistError;
use crate::router::{RouteOutcome, route_message};
use crate::term_conv::dream_to_etf;

/// Default OTP-26 mandatory flags advertised in the dist handshake.
///
/// OTP-26 mandates `DFLAG_BIG_CREATION` and `DFLAG_MANDATORY_25_DIGEST` in every
/// handshake.  We also advertise `DFLAG_DIST_HDR_ATOM_CACHE` (the atom-cache
/// distribution header) and `DFLAG_EXIT_PAYLOAD` (separate ETF payload for
/// EXIT signals) because they are negotiated automatically by `erly-erldist`.
///
/// OTP reference: `erts/emulator/beam/erl_dflags.h` `DFLAG_MANDATORY_25_DIGEST`
/// (bit `0x400000000`) and `DFLAG_BIG_CREATION` (bit `0x40000`).
fn default_dflags() -> DFlags {
    DFlags::from_bits(
        DFlag::BigCreation.bits()
            | DFlag::Mandatory25Digest.bits()
            | DFlag::DistHdrAtomCache.bits()
            | DFlag::ExitPayload.bits()
            | DFlag::UnlinkId.bits()
            | DFlag::SendSender.bits(),
    )
}

/// A live distribution connection to one peer node.
pub struct PeerConnection {
    /// The underlying async distribution connection from `erly-erldist-tokio`.
    pub conn: DistConnection,
    /// The peer's creation number, negotiated in the handshake.
    pub peer_creation: u32,
    /// The capability flags negotiated during the handshake.
    pub negotiated_flags: DFlags,
}

/// DREAM's initiator-only Erlang distribution client (v0.3).
///
/// Manages outbound connections to C BEAM nodes, routes incoming control
/// messages into the local process model, and encodes outbound SEND messages.
///
/// # Usage
///
/// ```rust,no_run
/// use std::sync::Arc;
/// use dreamvm_atom_table::AtomTable;
/// use dreamvm_process::ProcessTable;
/// use dreamvm_distribution::client::DistClient;
///
/// # async fn example() {
/// let atom_table = Arc::new(AtomTable::default());
/// let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));
/// let mut client = DistClient::new(
///     "dream@localhost",
///     "secretcookie",
///     Arc::clone(&atom_table),
/// ).expect("valid node name");
///
/// // Connect to a peer C BEAM node.
/// client.connect("peer@localhost", &mut proc_table).await.unwrap();
/// # }
/// ```
pub struct DistClient {
    /// Local node identity used in the handshake.
    identity: HandshakeIdentity,
    /// The shared cookie for authentication.
    cookie: String,
    /// Active connections, keyed by peer node name string.
    ///
    /// Keyed by the string form of the node name rather than `NodeName` because
    /// the lookup in `send` and `poll_all` uses a `String` obtained from
    /// `ErlPid::node().as_str()`. Switching to `NodeName` as the canonical key
    /// is a clean-up deferred to C2 when the full connection pool lands.
    connections: HashMap<String, PeerConnection>,
    /// Shared atom table for ETF <-> DREAM term conversion.
    atom_table: Arc<AtomTable>,
    /// EPMD daemon address (default: 127.0.0.1:4369).
    epmd_addr: SocketAddr,
}

impl DistClient {
    /// Construct a new `DistClient`.
    ///
    /// `local_node` is the full node name (`name@host`); `cookie` is the shared
    /// secret for dist authentication.  The `atom_table` is shared with the
    /// process table and scheduler.
    ///
    /// Returns `Err` if `local_node` is not a syntactically valid node name.
    pub fn new(
        local_node: &str,
        cookie: &str,
        atom_table: Arc<AtomTable>,
    ) -> Result<Self, DistError> {
        Self::with_epmd(
            local_node,
            cookie,
            atom_table,
            SocketAddr::from(([127, 0, 0, 1], 4369)),
        )
    }

    /// Construct a `DistClient` with a custom EPMD address.
    ///
    /// Useful in tests where EPMD runs on a non-standard port.
    pub fn with_epmd(
        local_node: &str,
        cookie: &str,
        atom_table: Arc<AtomTable>,
        epmd_addr: SocketAddr,
    ) -> Result<Self, DistError> {
        let node_name = NodeName::parse(local_node).map_err(|_| {
            DistError::Connection(erly_erldist_tokio::DistTokioError::PeerNotRegistered {
                name: local_node.to_string(),
            })
        })?;

        let identity = HandshakeIdentity::new(
            node_name,
            1, // creation=1 for client-only mode; EPMD assigns real creation at v0.5.
            HandshakeRole::Initiator,
            default_dflags(),
        );

        Ok(Self {
            identity,
            cookie: cookie.to_owned(),
            connections: HashMap::new(),
            atom_table,
            epmd_addr,
        })
    }

    /// Connect to the named remote node.
    ///
    /// Performs:
    /// 1. EPMD `port_please` lookup via `erly-epmd-tokio`.
    /// 2. TCP connect + dist handshake via `erly-erldist-tokio`.
    /// 3. Stores the connection in the registry for subsequent sends.
    ///
    /// If a connection already exists, it is replaced (the old socket is closed).
    ///
    /// # OTP citation
    ///
    /// The connect flow follows `lib/kernel/src/dist_util.erl:handshake_we_started/1`.
    pub async fn connect(
        &mut self,
        peer_node: &str,
        _proc_table: &mut ProcessTable,
    ) -> Result<(), DistError> {
        let peer_name = NodeName::parse(peer_node).map_err(|_| {
            DistError::Connection(erly_erldist_tokio::DistTokioError::PeerNotRegistered {
                name: peer_node.to_string(),
            })
        })?;

        let options = ConnectOptions {
            epmd_address: self.epmd_addr,
            ..ConnectOptions::default()
        };

        let conn = connect(&self.identity, &peer_name, &self.cookie, &options).await?;

        let peer_creation = conn.peer().creation;
        let negotiated_flags = conn.negotiated_flags();

        self.connections.insert(
            peer_node.to_owned(),
            PeerConnection {
                conn,
                peer_creation,
                negotiated_flags,
            },
        );

        Ok(())
    }

    /// Send a DREAM `Term` message to a remote pid.
    ///
    /// Encodes the `msg` to ETF, wraps it in a `DOP_SEND` (or `DOP_SEND_SENDER`)
    /// control message, and flushes it over the connection to the peer node that
    /// owns `to`.
    ///
    /// Returns `DistError::NoConnection` if there is no active connection to the
    /// peer node identified by `to.node`.
    ///
    /// # OTP citation
    ///
    /// `erts/emulator/beam/dist.c:1685-1710` (`erts_dsig_send_msg`):
    /// selects `DOP_SEND_SENDER` when `DFLAG_SEND_SENDER` is negotiated,
    /// `DOP_SEND` otherwise.
    pub async fn send(
        &mut self,
        to: &ErlPid,
        msg: &Term,
        from: Option<&DreamPid>,
    ) -> Result<(), DistError> {
        let node_str = to.node().as_str().to_owned();
        let etf_msg = dream_to_etf(msg, &self.atom_table)?;

        let peer = self
            .connections
            .get_mut(&node_str)
            .ok_or_else(|| DistError::NoConnection {
                node: node_str.clone(),
            })?;

        let dist_msg = if peer.negotiated_flags.contains(DFlag::SendSender)
            && let Some(from_pid) = from
        {
            DistMessage::SendSender {
                from: from_pid.inner().clone(),
                to: to.clone(),
                message: etf_msg,
                trace_token: None,
            }
        } else {
            DistMessage::Send {
                to: to.clone(),
                message: etf_msg,
                trace_token: None,
            }
        };

        peer.conn.send(dist_msg).await?;
        Ok(())
    }

    /// Poll all active connections for incoming messages and route them.
    ///
    /// Calls `DistConnection::poll()` on each active connection and processes
    /// any `DistEvent::Message` events via `router::route_message`.
    ///
    /// Returns the number of messages routed (useful for testing).
    ///
    /// # Note on connection closure
    ///
    /// When a `DistEvent::Closed` is received, the connection is removed from
    /// the registry.  Auto-reconnect is deferred to v0.4.
    pub async fn poll_all(&mut self, proc_table: &mut ProcessTable) -> Result<usize, DistError> {
        let mut routed = 0usize;
        let mut closed_nodes: Vec<String> = Vec::new();

        // Collect node names first to avoid borrowing issues.
        let node_names: Vec<String> = self.connections.keys().cloned().collect();

        for node in node_names {
            if let Some(peer) = self.connections.get_mut(&node) {
                let events = peer.conn.poll().await?;
                for event in events {
                    match event {
                        DistEvent::Message(msg) => {
                            let outcome = route_message(msg, proc_table, &self.atom_table);
                            match outcome {
                                RouteOutcome::Delivered { .. }
                                | RouteOutcome::SignalPushed { .. } => {
                                    routed += 1;
                                }
                                RouteOutcome::Dropped | RouteOutcome::Skipped { .. } => {}
                            }
                        }
                        DistEvent::Closed { .. } => {
                            closed_nodes.push(node.clone());
                        }
                        DistEvent::Tick => {} // handled by the codec internally
                        DistEvent::UnsupportedOp { op, .. } => {
                            // Log and continue; the connection stays open.
                            // tracing is not a workspace dep at v0.3; use eprintln!
                            // so deviations are visible per ADR 0008.
                            eprintln!(
                                "[dreamvm-distribution] UnsupportedOp from peer {}: op={:?}",
                                node, op
                            );
                        }
                        DistEvent::BadFrame { .. } => {
                            closed_nodes.push(node.clone());
                        }
                    }
                }
            }
        }

        for node in closed_nodes {
            self.connections.remove(&node);
        }

        Ok(routed)
    }

    /// Returns `true` if there is an active connection to the given node.
    pub fn is_connected(&self, node: &str) -> bool {
        self.connections.contains_key(node)
    }

    /// The number of active peer connections.
    pub fn connection_count(&self) -> usize {
        self.connections.len()
    }

    /// The local node's name.
    pub fn local_node_name(&self) -> &NodeName {
        &self.identity.node_name
    }

    /// Gracefully close the connection to the named peer.
    ///
    /// If no connection exists, this is a no-op.
    pub async fn disconnect(&mut self, peer_node: &str) {
        if let Some(peer) = self.connections.remove(peer_node) {
            let _ = peer.conn.close().await;
        }
    }
}
