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
    HandshakeIdentity, HandshakeRole, MonitorTarget, connect,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::{NodeName, Pid as ErlPid};

use crate::dist_link_table::{DistLinkTable, DistMonitorTable};
use crate::error::DistError;
use crate::router::{RouteOutcome, route_message};
use crate::term_conv::dream_to_etf;

/// Default OTP-26 mandatory flags advertised in the dist handshake.
///
/// OTP 26 made two flags mandatory beyond the OTP-25 set: `DFLAG_V4_NC`
/// (64-bit node containers -- pids/ports/refs with a full creation word) and
/// `DFLAG_UNLINK_ID` (the OTP-23 unlink protocol).  Both live in
/// `DFLAG_DIST_MANDATORY_26`.  An OTP 26+ peer rejects any initiator whose
/// advertised flags lack a mandatory bit (`dist.c:5175`:
/// `if (~flags & DFLAG_DIST_MANDATORY) ... goto badarg`), replying
/// `not_allowed`.  The pinned reference node is OTP 28.3, so `DFLAG_V4_NC`
/// is required for any handshake in the development environment.
///
/// We also advertise `DFLAG_DIST_HDR_ATOM_CACHE` (the atom-cache distribution
/// header), `DFLAG_EXIT_PAYLOAD` (separate ETF payload for EXIT signals), and
/// `DFLAG_SEND_SENDER` because they are negotiated automatically by
/// `erly-erldist`.
///
/// `published` controls whether `DFLAG_PUBLISHED` is advertised. A published
/// node is a *visible* node (`erl -name` / `-sname`); a node that omits it is
/// *hidden* (`erl -hidden`), excluded from `nodes/0` and the global name
/// registry. The initiator path leaves it off (a dialing client's own
/// visibility is established by its EPMD registration, not the connect flags),
/// and the acceptor defaults to hidden until C2 wires EPMD registration and
/// flips it on. OTP: `DFLAG_PUBLISHED` (bit `0x01`, `dist.h`); the
/// publish/hidden choice is `dist_util.erl:148` (`make_this_flags`).
///
/// OTP reference: `erts/emulator/beam/dist.h:66` `DFLAG_V4_NC`
/// (`((Uint64)0x4) << 32`, bit 34); `dist.h:92-98` `DFLAG_DIST_MANDATORY_26`
/// / `DFLAG_DIST_MANDATORY`; `dist.c:5175` (mandatory-flag rejection);
/// `DFLAG_MANDATORY_25_DIGEST` (bit `0x4000000`) and `DFLAG_BIG_CREATION`
/// (bit `0x40000`).
pub(crate) fn default_dflags(published: bool) -> DFlags {
    let mut bits = DFlag::BigCreation.bits()
        | DFlag::Mandatory25Digest.bits()
        | DFlag::V4Nc.bits()
        | DFlag::DistHdrAtomCache.bits()
        | DFlag::ExitPayload.bits()
        | DFlag::UnlinkId.bits()
        | DFlag::SendSender.bits();
    if published {
        bits |= DFlag::Published.bits();
    }
    DFlags::from_bits(bits)
}

/// Poll one peer connection for incoming events and route them.
///
/// Shared by [`DistClient::poll_all`] (outbound-initiated peers),
/// [`crate::server::DistServer::poll_all`] (inbound-accepted peers), and the
/// node coordinator's unified multi-peer pool (C3), which drives each
/// [`PeerConnection`] directly via [`PeerConnection::poll`]. An accepted
/// connection yields the same [`DistConnection`] as a dialed one, so the inbound
/// control-message path is identical regardless of which side opened the socket.
///
/// Returns `Ok(Some(routed))` for a live connection (number of messages
/// routed), or `Ok(None)` if the connection closed or hit a fatal bad frame and
/// should be dropped by the caller.
pub(crate) async fn poll_peer(
    peer: &mut PeerConnection,
    proc_table: &mut ProcessTable,
    atom_table: &Arc<AtomTable>,
) -> Result<Option<usize>, DistError> {
    let mut routed = 0usize;
    let events = peer.conn.poll().await?;
    for event in events {
        match event {
            DistEvent::Message(msg) => {
                // Record connection-level link/monitor state before routing, so
                // the node coordinator can drive the reverse DOP_EXIT /
                // DOP_MONITOR_P_EXIT when the local target later exits (F-0007 /
                // F-0008).  The local-side recording (links / monitors_in)
                // happens in the signal drain via route_message.
                match msg.as_ref() {
                    DistMessage::Link { from, to } => {
                        peer.dist_links.insert(to.clone(), from.clone());
                    }
                    DistMessage::UnlinkId { from, to, .. } => {
                        peer.dist_links.remove(to, from);
                    }
                    DistMessage::MonitorP {
                        from,
                        to: MonitorTarget::Pid(target),
                        ref_,
                    } => {
                        peer.dist_monitors
                            .insert(ref_.clone(), target.clone(), from.clone());
                    }
                    DistMessage::DemonitorP { ref_, .. } => {
                        peer.dist_monitors.remove(ref_);
                    }
                    _ => {}
                }
                let outcome = route_message(msg, proc_table, atom_table);
                match outcome {
                    RouteOutcome::Delivered { .. }
                    | RouteOutcome::SignalPushed { .. }
                    | RouteOutcome::MonitorRemoved { .. } => {
                        routed += 1;
                    }
                    RouteOutcome::SignalPushedWithReply { reply, .. }
                    | RouteOutcome::ReplyOnly { reply } => {
                        // E.g. UNLINK_ID_ACK, or a MONITOR_P_EXIT noproc reply:
                        // flush the reply back to the peer on the same
                        // connection.
                        peer.conn.send(*reply).await?;
                        routed += 1;
                    }
                    RouteOutcome::Dropped | RouteOutcome::Skipped { .. } => {}
                }
            }
            DistEvent::Closed { .. } => {
                return Ok(None);
            }
            DistEvent::Tick => {} // handled by the codec internally
            DistEvent::BadFrame { .. } => {
                // erly treats an unsupported/undecodable control op (e.g.
                // DOP_UNLINK, op 4) as a fatal protocol error surfaced here as
                // BadFrame; close the connection.
                return Ok(None);
            }
        }
    }
    Ok(Some(routed))
}

/// A live distribution connection to one peer node.
pub struct PeerConnection {
    /// The underlying async distribution connection from `erly-erldist-tokio`.
    pub conn: DistConnection,
    /// The peer's creation number, negotiated in the handshake.
    pub peer_creation: u32,
    /// The capability flags negotiated during the handshake.
    pub negotiated_flags: DFlags,
    /// Distribution-level link table for this connection: `(local_pid,
    /// remote_pid)` pairs that the node walks on local process exit to send
    /// the reverse `DOP_EXIT`.  Populated from inbound `LINK`; consumed by the
    /// node coordinator's exit path (see `DistLinkTable::links_to_notify`).
    pub dist_links: DistLinkTable,
    /// Distribution-level monitor table for this connection: `(ref, local_pid,
    /// remote_watcher)` for the reverse `DOP_MONITOR_P_EXIT` on local exit.
    /// Populated from inbound `MONITOR_P`; consumed by the node exit path.
    pub dist_monitors: DistMonitorTable,
}

impl PeerConnection {
    /// Poll this connection for incoming events and route them.
    ///
    /// The single-peer drive primitive that the node coordinator's unified
    /// multi-peer pool (C3) calls per peer. Returns `Ok(Some(routed))` for a
    /// live connection (number of messages routed), or `Ok(None)` if the
    /// connection closed or hit a fatal bad frame and should be dropped by the
    /// caller -- the seam C4's nodedown fan-out hooks (a `None` here is the
    /// `DistEvent::Closed`/`BadFrame` signal the pool acts on).
    ///
    /// Shares the exact inbound path with [`DistClient::poll_all`] and
    /// [`crate::server::DistServer::poll_all`] (via the private `poll_peer`
    /// helper), so direction (inbound-accepted vs outbound-dialed) is irrelevant
    /// to routing.
    pub async fn poll(
        &mut self,
        proc_table: &mut ProcessTable,
        atom_table: &Arc<AtomTable>,
    ) -> Result<Option<usize>, DistError> {
        poll_peer(self, proc_table, atom_table).await
    }

    /// Send a DREAM `Term` message to `to` over this connection.
    ///
    /// Encodes `msg` to ETF and wraps it in a `DOP_SEND_SENDER` when the peer
    /// negotiated `DFLAG_SEND_SENDER` and a `from` pid is supplied, otherwise a
    /// plain `DOP_SEND`. The single-peer outbound primitive the node pool routes
    /// through after resolving `to.node()` to this connection.
    ///
    /// # OTP citation
    ///
    /// `erts/emulator/beam/dist.c:1685-1710` (`erts_dsig_send_msg`): selects
    /// `DOP_SEND_SENDER` when `DFLAG_SEND_SENDER` is negotiated, `DOP_SEND`
    /// otherwise.
    pub async fn send_term(
        &mut self,
        to: &ErlPid,
        msg: &Term,
        from: Option<&DreamPid>,
        atom_table: &Arc<AtomTable>,
    ) -> Result<(), DistError> {
        let etf_msg = dream_to_etf(msg, atom_table)?;

        let dist_msg = if self.negotiated_flags.contains(DFlag::SendSender)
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

        self.conn.send(dist_msg).await?;
        Ok(())
    }

    /// Send a DREAM `Term` to a *registered name* on the peer (`DOP_REG_SEND`).
    ///
    /// The named-destination counterpart of [`PeerConnection::send_term`]: the
    /// message is addressed to the process registered as `to_name` on the peer
    /// node, not to a concrete pid. The node coordinator's `broadcast` fan-out
    /// (the D2 cross-node hot-reload seam) routes through this per peer.
    ///
    /// # OTP citation
    ///
    /// `erts/emulator/beam/dist.c` `DOP_REG_SEND` (`erts_dsig_send_reg_msg`):
    /// `{DOP_REG_SEND, From, Cookie, ToName}` control tuple + the ETF payload.
    pub async fn send_reg(
        &mut self,
        to_name: &str,
        from: &DreamPid,
        msg: &Term,
        atom_table: &Arc<AtomTable>,
    ) -> Result<(), DistError> {
        let etf_msg = dream_to_etf(msg, atom_table)?;
        let name_atom: erly_symbols::Atom = to_name.parse().map_err(|_| {
            DistError::Connection(erly_erldist_tokio::DistTokioError::PeerNotRegistered {
                name: to_name.to_string(),
            })
        })?;

        self.conn
            .send(DistMessage::RegSend {
                from: from.inner().clone(),
                to_name: name_atom,
                message: etf_msg,
                trace_token: None,
            })
            .await?;
        Ok(())
    }

    /// Drive the reverse distribution signals to this peer on local process exit.
    ///
    /// Walks this connection's link/monitor tables for entries referencing
    /// `local_pid`, flushes a `DOP_EXIT` per link and a `DOP_MONITOR_P_EXIT` per
    /// monitor (carrying the already-ETF-encoded `reason`), then drops the
    /// matching entries. The per-peer half of `DreamNode::exit_local_process`.
    ///
    /// # OTP citation
    ///
    /// `erts_proc_sig_send_dist_link_exit` (reverse `DOP_EXIT`) and
    /// `erts_proc_sig_send_dist_monitor_down` (reverse `DOP_MONITOR_P_EXIT`).
    pub async fn notify_local_exit(
        &mut self,
        local_pid: &ErlPid,
        reason: &EtfTerm,
    ) -> Result<(), DistError> {
        let exits = self.dist_links.links_to_notify(local_pid, reason.clone());
        let downs = self
            .dist_monitors
            .monitors_to_notify(local_pid, reason.clone());

        for msg in exits.into_iter().chain(downs) {
            self.conn.send(msg).await?;
        }

        self.dist_links.remove_local(local_pid);
        self.dist_monitors.remove_local(local_pid);
        Ok(())
    }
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
            default_dflags(false),
        );

        Ok(Self {
            identity,
            cookie: cookie.to_owned(),
            connections: HashMap::new(),
            atom_table,
            epmd_addr,
        })
    }

    /// Set whether outbound handshakes advertise `DFLAG_PUBLISHED`.
    ///
    /// A *visible* node advertises Published on both its acceptor and its
    /// initiator handshakes; the negotiated flag (the AND of both peers' bits) is
    /// what `nodes/0` keys on. The node coordinator calls this so its outbound
    /// dialer matches the node's configured visibility -- otherwise a visible
    /// DREAM node would still dial out as hidden, and `nodes/0` would omit peers
    /// it dialed even when both sides are visible.
    ///
    /// # OTP citation
    ///
    /// `lib/kernel/src/dist_util.erl:148` (`make_this_flags`): a node's publish
    /// status is fixed for the node and applied to every handshake it runs,
    /// initiator or acceptor.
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
        let peer = self.connect_peer(peer_node).await?;
        self.connections.insert(peer_node.to_owned(), peer);
        Ok(())
    }

    /// Dial the named remote node and return the established connection.
    ///
    /// The connection-producing half of [`DistClient::connect`]: it performs the
    /// EPMD lookup + initiator handshake and hands back the [`PeerConnection`]
    /// *without* storing it in this client's own map. The node coordinator (C3)
    /// uses this to fold an outbound peer into its unified multi-peer pool
    /// alongside inbound-accepted peers, so a single pool holds both directions.
    ///
    /// # OTP citation
    ///
    /// `lib/kernel/src/dist_util.erl:handshake_we_started/1`.
    pub async fn connect_peer(&self, peer_node: &str) -> Result<PeerConnection, DistError> {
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

        Ok(PeerConnection {
            conn,
            peer_creation,
            negotiated_flags,
            dist_links: DistLinkTable::new(),
            dist_monitors: DistMonitorTable::new(),
        })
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
        let atom_table = Arc::clone(&self.atom_table);

        let peer = self
            .connections
            .get_mut(&node_str)
            .ok_or_else(|| DistError::NoConnection {
                node: node_str.clone(),
            })?;

        peer.send_term(to, msg, from, &atom_table).await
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
                match poll_peer(peer, proc_table, &self.atom_table).await? {
                    Some(n) => routed += n,
                    None => closed_nodes.push(node.clone()),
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

    /// Drive the reverse distribution signals when a local process exits.
    ///
    /// When a local process that a remote peer linked to or monitored dies,
    /// OTP sends that peer a `DOP_EXIT` (for each link) and a
    /// `DOP_MONITOR_P_EXIT` (for each monitor), then drops the connection-level
    /// entries.  The per-connection link/monitor tables (`DistLinkTable` /
    /// `DistMonitorTable`) hold exactly the remote peers that must be told; this
    /// method walks every peer connection, flushes the resulting messages, and
    /// removes the matching entries.
    ///
    /// `reason` is the exit reason already converted to ETF by the caller (the
    /// node coordinator, which owns the `ExitReason` -> `Term` -> ETF path).
    ///
    /// # OTP citation
    ///
    /// `erts_proc_sig_send_dist_link_exit` (reverse `DOP_EXIT`) and
    /// `erts_proc_sig_send_dist_monitor_down` (reverse `DOP_MONITOR_P_EXIT`):
    /// the dist link/monitor tables drive the outbound signal on local death.
    pub async fn notify_local_exit(
        &mut self,
        local_pid: &ErlPid,
        reason: &EtfTerm,
    ) -> Result<(), DistError> {
        for peer in self.connections.values_mut() {
            peer.notify_local_exit(local_pid, reason).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The advertised handshake flags must include every bit OTP 26+ marks
    /// mandatory.  `DFLAG_DIST_MANDATORY = DFLAG_DIST_MANDATORY_25 |
    /// DFLAG_DIST_MANDATORY_26`; the OTP-26 additions are `DFLAG_V4_NC` and
    /// `DFLAG_UNLINK_ID`.  An OTP 26+ node rejects an initiator missing any
    /// mandatory bit (`dist.c:5175`).
    #[test]
    fn default_dflags_includes_otp26_mandatory_flags() {
        let flags = default_dflags(false);
        assert!(
            flags.contains(DFlag::V4Nc),
            "DFLAG_V4_NC is mandatory in OTP 26+; the pinned OTP 28.3 node \
             rejects an initiator that omits it"
        );
        assert!(
            flags.contains(DFlag::UnlinkId),
            "DFLAG_UNLINK_ID is mandatory in OTP 26+"
        );
        assert!(
            flags.contains(DFlag::BigCreation),
            "DFLAG_BIG_CREATION is mandatory (OTP 25 set)"
        );
    }

    /// The hidden default never advertises `DFLAG_PUBLISHED`; passing
    /// `published = true` (the visible-node mode C2 enables) adds exactly that
    /// bit and leaves the mandatory set intact.
    #[test]
    fn default_dflags_published_toggle() {
        let hidden = default_dflags(false);
        assert!(
            !hidden.contains(DFlag::Published),
            "hidden default must not advertise DFLAG_PUBLISHED"
        );
        let visible = default_dflags(true);
        assert!(
            visible.contains(DFlag::Published),
            "published = true must advertise DFLAG_PUBLISHED for visible-node mode"
        );
        assert!(
            visible.contains(DFlag::V4Nc) && visible.contains(DFlag::UnlinkId),
            "toggling Published must not drop the mandatory OTP-26 flags"
        );
    }
}
