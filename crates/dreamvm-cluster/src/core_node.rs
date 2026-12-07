#![forbid(unsafe_code)]

//! Streaming Erlang distribution coordinator (`core_node`).
//!
//! [`CoreDreamNode`] and [`CoreDistributionRuntime`] re-host DREAM's node
//! coordination onto:
//! - [`CoreDistPeer`] (`OutAtomCache`,
//!   `InAtomCache`, `64 KiB` `DFLAG_FRAGMENTS`, ordered `FairPeerTxQueue`, and direct
//!   `SignalEnvelope` routing into [`PidSlotDirectory`]),
//! - `erly_dist`'s 5-step OTP 29 distribution handshake (`Framing::Packet2` on
//!   TCP, `Framing::Packet4` on TLS) plus `net_ticktime` keepalive/timeout,
//! - [`EpmdLease`] and `erly_epmd::tokio::EpmdClient` for EPMD
//!   ownership, registration, and discovery,
//! - `net_kernel:monitor_nodes/1,2` and `erlang:monitor_node/2,3` notifications
//!   constructed in [`DetachedTerm`] (`InlineWords` / `ProcessSlab`).

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr};
#[cfg(feature = "tls")]
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};

use crate::core_dist::{
    CoreDistErr, CoreDistEvent, CoreDistPeer, CoreMonitorTarget, InboundSpawnSeqTrace,
    OutboundSpawnReplyMode, RemoteWireRef, SenderKey, core_dist_ctrl_opcode_probe,
    detached_slab_to_term,
};
use crate::topology::{
    DIST_HUB_META_TAG, DIST_HUB_ROUTE_TAG, HubRole, MAX_HUB_ROUTE_TTL, TopologyPolicy,
    decode_hub_membership_body, decode_hub_routed_body, decrement_hub_routed_body_ttl,
    encode_hub_membership_body, encode_hub_routed_body, hub_node_hash, select_hub_relay,
    select_worker_core_uplinks,
};
use dreamvm_core_actor::DetachedSeqTraceToken;
use dreamvm_core_actor::kernel::{
    DetachedTerm, PendingSpawn, PidSlotDirectory, ProcBinVec, ProcessSlab, SignalEnvelope,
    SlabCustody, SpawnMemOpts, SpawnTarget,
};
use dreamvm_core_actor::{MonitorEntry, NewProcess};
use dreamvm_core_heap::etf_wire::{
    DIST_HEADER_TAG, DetachedEtfSlab, EXT_KIND_PID, EtfDecodeErr, EtfDecodeOpts, EtfEncodeErr,
    MAX_ETF_BYTES, ScalarPair, VmIdentity, decode_etf_v131_to_detached,
};
use dreamvm_core_heap::origin_alloc::OriginAlloc;
use dreamvm_core_heap::region::{TurnRead, compute_flatmap_flags};
use dreamvm_core_word::{
    ATOM_BADARG, AtomTable, FLATMAP_FLAG_ALL_ATOMS, FLATMAP_FLAG_SORTED_CANON, HDR_EXTERNAL_ID,
    HDR_SUBTAG_MASK, HeaderSubtag, HeaderWord, NodeIdentityTable, NodeSlot, RawWord,
    SPACE_DETACHED, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use erly_dist::{
    AuthStage, CloseReason, DFlag, DFlags, DistError, Framing, Handshake, HandshakeEvent,
    HandshakeIdentity, HandshakeRole, MAX_HANDSHAKE_FRAME_LEN, NodeDownReason, PeerInfo,
};
use erly_epmd::tokio::{
    EpmdClient, EpmdRegistration, EpmdTokioError, NodeType, OUR_DIST_HIGH, OUR_DIST_LOW,
    PortResponse, Protocol, RegisterRequest,
};
use erly_symbols::NodeName;
#[cfg(feature = "tls")]
use rustls::pki_types::ServerName;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time;
#[cfg(feature = "tls")]
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};

use crate::{EpmdLease, EpmdStartError};

// ============================================================================
// Constants & Safety Bounds
// ============================================================================

/// Default OTP `net_ticktime` duration (`60s`).
pub const DEFAULT_NET_TICKTIME: Duration = Duration::from_secs(60);
/// Default OTP tick intensity divisor (`4` ticks per `net_ticktime`).
pub const DEFAULT_TICK_INTENSITY: u32 = 4;
/// Default static non-EPMD node creation (`>= 4` per OTP 23+ static creation rules).
pub const DEFAULT_STATIC_CREATION: u32 = 4;
/// Default TCP connect + EPMD lookup timeout.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Default 5-step OTP distribution handshake timeout.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum accepted distribution wire frame body (`64 MiB`, matching `MAX_ETF_BYTES`).
pub const MAX_WIRE_FRAME_BYTES: usize = MAX_ETF_BYTES;
/// Maximum concurrent in-flight inbound handshakes accepted per listener.
pub const MAX_CONCURRENT_HANDSHAKES: usize = 128;
/// Maximum `net_kernel:monitor_nodes` subscriptions retained per node.
pub const MAX_MONITOR_NODES_SUBS: usize = 65_536;
/// Bounded per-peer async command channel capacity.
pub const MAX_PEER_CMD_QUEUE: usize = 4096;
/// Maximum `CoreNodeEvent` queue depth retained for external inspection.
pub const MAX_RETAINED_NODE_EVENTS: usize = 4096;

// ============================================================================
// Hot Zero-`sret`, Zero-`panic_bounds_check` Wire Probes
// ============================================================================

/// Classifies the length-prefixed distribution wire frame header without panics or `sret` spills.
///
/// `lo` returns the declared 4-byte payload length. A declared length of zero
/// is the keepalive tick: `{lo: 0, hi: 1}` without reading any payload byte.
/// Otherwise `hi & 1 == 1` indicates the frame's first payload byte is a
/// recognized kind prefix (not that the whole frame body is present) and
/// `(hi >> 8) & 0xFF` returns that kind (`1` = `'p'`, `2` = `'D'`, `3` = `'E'`,
/// `4` = `'F'`, `5` = hub meta, `6` = hub route). With `lo > 0`, `hi == 0`
/// means the prefix byte is absent, and `hi & 1 == 0` with kind bits `255`
/// means the prefix byte is unrecognized.
#[inline(never)]
pub fn core_node_probe_wire_frame(frame_with_len: &[u8]) -> ScalarPair {
    let Some((len_bytes, rest)) = frame_with_len.split_first_chunk::<4>() else {
        return ScalarPair { lo: 0, hi: 0 };
    };
    let len = u32::from_be_bytes(*len_bytes) as u64;
    if len == 0 {
        return ScalarPair { lo: 0, hi: 1 };
    }
    let Some(&first) = rest.first() else {
        return ScalarPair { lo: len, hi: 0 };
    };
    let kind: u64 = if first == b'p' {
        1
    } else if first == 131 {
        match rest.get(1).copied() {
            Some(b'D') => 2,
            Some(b'E') => 3,
            Some(b'F') => 4,
            Some(DIST_HUB_META_TAG) => 5,
            Some(DIST_HUB_ROUTE_TAG) => 6,
            _ => 255,
        }
    } else {
        255
    };
    let valid = u64::from(kind != 255);
    ScalarPair {
        lo: len,
        hi: (kind << 8) | valid,
    }
}

/// Returns `true` while a connection's queued outbound bytes are below its
/// `max_tx_queue_bytes` watermark. This is only the byte condition: a send
/// also needs a free slot in the connection's command channel.
#[inline(never)]
pub fn core_node_can_admit_tx(queued_bytes: usize, max_bytes: usize) -> bool {
    queued_bytes < max_bytes
}

// ============================================================================
// Configuration, Errors, TLS, & QUIC Types
// ============================================================================

/// Peer certificate verification posture for TLS distribution (`inet_tls_dist`).
#[cfg(feature = "tls")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsVerifyMode {
    /// Both ends present certificates verified against `ca_pem`.
    MutualAuth,
    /// Initiator verifies the acceptor's certificate against `ca_pem`.
    ServerAuth,
}

/// TLS certificate, key, and trust-anchor configuration for [`CoreDreamNode`],
/// delegating PEM loading and default-on X.509 CN/SAN node-name pinning to
/// `erly_dist::tokio::tls`.
#[cfg(feature = "tls")]
#[derive(Debug, Clone)]
pub struct NodeTlsConfig {
    inner: erly_dist::tokio::tls::DistTlsConfig,
}

#[cfg(feature = "tls")]
impl NodeTlsConfig {
    /// Mutual-TLS distribution configuration from PEM file paths, with X.509
    /// CN/SAN node-name pinning enabled by default.
    #[must_use]
    pub fn mutual_auth(
        cert_pem: impl Into<PathBuf>,
        key_pem: impl Into<PathBuf>,
        ca_pem: impl Into<PathBuf>,
    ) -> Self {
        Self {
            inner: erly_dist::tokio::tls::DistTlsConfig::mutual_auth(cert_pem, key_pem, ca_pem),
        }
    }

    /// One-way server-auth TLS distribution configuration from PEM file paths,
    /// with X.509 CN/SAN node-name pinning enabled by default.
    #[must_use]
    pub fn server_auth(
        cert_pem: impl Into<PathBuf>,
        key_pem: impl Into<PathBuf>,
        ca_pem: impl Into<PathBuf>,
    ) -> Self {
        Self {
            inner: erly_dist::tokio::tls::DistTlsConfig::server_auth(cert_pem, key_pem, ca_pem),
        }
    }

    /// Enables or disables post-chain X.509 CN/SAN node-name pinning (default `true`).
    #[must_use]
    pub fn with_node_name_pin(mut self, enabled: bool) -> Self {
        self.inner = self.inner.with_node_name_pin(enabled);
        self
    }

    /// Returns whether X.509 CN/SAN node-name pinning is enabled.
    #[must_use]
    pub fn node_name_pin(&self) -> bool {
        self.inner.node_name_pin()
    }

    /// Returns the configured peer verification posture.
    #[must_use]
    pub fn mode(&self) -> TlsVerifyMode {
        match self.inner.mode() {
            erly_dist::tokio::tls::PeerVerifyMode::MutualAuth => TlsVerifyMode::MutualAuth,
            erly_dist::tokio::tls::PeerVerifyMode::ServerAuth => TlsVerifyMode::ServerAuth,
        }
    }

    /// Path to this node's certificate chain PEM file.
    #[must_use]
    pub fn cert_pem(&self) -> &Path {
        self.inner.cert_pem()
    }

    /// Path to this node's private key PEM file.
    #[must_use]
    pub fn key_pem(&self) -> &Path {
        self.inner.key_pem()
    }

    /// Path to the trust-anchor CA bundle PEM file.
    #[must_use]
    pub fn ca_pem(&self) -> &Path {
        self.inner.ca_pem()
    }

    /// Borrows the underlying `erly_dist::tokio::tls::DistTlsConfig`.
    #[must_use]
    pub fn as_dist_tls(&self) -> &erly_dist::tokio::tls::DistTlsConfig {
        &self.inner
    }

    fn build_client_config(
        &self,
        peer_node: NodeName,
    ) -> Result<Arc<rustls::ClientConfig>, DistNodeError> {
        self.inner
            .build_rustls_client_config(peer_node)
            .map_err(map_tls_config_err)
    }

    fn build_server_config(&self) -> Result<Arc<rustls::ServerConfig>, DistNodeError> {
        self.inner
            .build_rustls_server_config()
            .map_err(map_tls_config_err)
    }
}

#[cfg(feature = "tls")]
fn map_tls_config_err(err: erly_dist::tokio::tls::TlsDistTokioError) -> DistNodeError {
    match err {
        erly_dist::tokio::tls::TlsDistTokioError::TlsConfiguration(cfg_err) => {
            DistNodeError::TlsConfig(cfg_err)
        }
        other => DistNodeError::HandshakeFailed(other.to_string()),
    }
}

/// Multi-stream QUIC distribution transport statistics and tuning parameters.
#[cfg(feature = "quic")]
pub use erly_dist::tokio::quic::{QuicDistStats, QuicTransportTuning};

/// Multi-stream QUIC (`inet_quic_dist`) configuration for [`CoreDreamNode`],
/// combining [`NodeTlsConfig`] TLS 1.3 credentials and CN/SAN pinning with
/// [`QuicTransportTuning`] (`64` causal actor lanes plus `>= 256 KiB` ephemeral
/// bulk streams by default).
#[cfg(feature = "quic")]
#[derive(Debug, Clone)]
pub struct NodeQuicConfig {
    tls: NodeTlsConfig,
    tuning: QuicTransportTuning,
}

#[cfg(feature = "quic")]
impl NodeQuicConfig {
    /// Constructs a QUIC distribution configuration from `tls` with default
    /// multi-stream [`QuicTransportTuning`].
    #[must_use]
    pub fn new(tls: NodeTlsConfig) -> Self {
        Self {
            tls,
            tuning: QuicTransportTuning::default(),
        }
    }

    /// Mutual-TLS QUIC distribution configuration from PEM file paths.
    #[must_use]
    pub fn mutual_auth(
        cert_pem: impl Into<PathBuf>,
        key_pem: impl Into<PathBuf>,
        ca_pem: impl Into<PathBuf>,
    ) -> Self {
        Self::new(NodeTlsConfig::mutual_auth(cert_pem, key_pem, ca_pem))
    }

    /// One-way server-auth QUIC distribution configuration from PEM file paths.
    #[must_use]
    pub fn server_auth(
        cert_pem: impl Into<PathBuf>,
        key_pem: impl Into<PathBuf>,
        ca_pem: impl Into<PathBuf>,
    ) -> Self {
        Self::new(NodeTlsConfig::server_auth(cert_pem, key_pem, ca_pem))
    }

    /// Enables or disables X.509 CN/SAN node-name pinning (default `true`).
    #[must_use]
    pub fn with_node_name_pin(mut self, enabled: bool) -> Self {
        self.tls = self.tls.with_node_name_pin(enabled);
        self
    }

    /// Overrides the multi-stream [`QuicTransportTuning`] parameters.
    #[must_use]
    pub fn with_tuning(mut self, tuning: QuicTransportTuning) -> Self {
        self.tuning = tuning;
        self
    }

    /// Sets the number of persistent unidirectional causal actor lanes (`1..=256` power of two).
    #[must_use]
    pub fn with_causal_lanes(mut self, causal_lanes: usize) -> Self {
        self.tuning.causal_lanes = causal_lanes;
        self
    }

    /// Sets the payload byte threshold at or above which outbound messages offload
    /// onto short-lived Stream Class 2 ephemeral bulk streams.
    #[must_use]
    pub fn with_bulk_threshold_bytes(mut self, bulk_threshold_bytes: usize) -> Self {
        self.tuning.bulk_threshold_bytes = bulk_threshold_bytes;
        self
    }

    /// Borrows the TLS configuration.
    #[must_use]
    pub fn tls(&self) -> &NodeTlsConfig {
        &self.tls
    }

    /// Borrows the multi-stream QUIC transport tuning parameters.
    #[must_use]
    pub fn tuning(&self) -> &QuicTransportTuning {
        &self.tuning
    }
}

/// An error from connecting this VM to other Erlang nodes over the network.
///
/// It is returned while setting up the node's name and listener, accepting or
/// opening connections to other nodes, and sending messages to them.
#[derive(Debug, thiserror::Error)]
pub enum DistNodeError {
    /// Invalid node name or configuration parameter.
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    /// Listener was not started before `accept_one` or runtime launch.
    #[error("node is not listening")]
    NotListening,

    /// Listener was already started.
    #[error("node is already listening")]
    AlreadyListening,

    /// Peer is not currently connected.
    #[error("peer '{peer}' is not connected")]
    NotConnected {
        /// Target peer node name.
        peer: NodeName,
    },

    /// Peer's outbound queue is busy: its queued bytes reached
    /// `max_tx_queue_bytes`, or its command channel has no free slot.
    #[error("peer '{peer}' outbound queue full ({queued_bytes} bytes queued, limit {max_bytes})")]
    TxQueueFull {
        /// Target peer node name.
        peer: NodeName,
        /// Estimated queued bytes observed when the send was refused; below
        /// `max_bytes` when the command channel was the limit.
        queued_bytes: usize,
        /// Configured byte watermark.
        max_bytes: usize,
    },

    /// Peer I/O task command channel closed or full.
    #[error("peer '{peer}' command channel unavailable")]
    PeerChannelUnavailable {
        /// Target peer node name.
        peer: NodeName,
    },

    /// EPMD lookup or registration failed.
    #[error("EPMD error: {0}")]
    Epmd(#[from] EpmdTokioError),

    /// Embedded EPMD startup failed.
    #[error("embedded EPMD error: {0}")]
    EpmdStart(#[from] EpmdStartError),

    /// EPMD, or the configured [`CorePeerResolver`], has no address for the peer.
    #[error("peer '{peer}' has no registered distribution address")]
    PeerNotRegistered {
        /// Target peer node name.
        peer: NodeName,
    },

    /// The configured [`CorePeerResolver`] did not answer within the connect timeout.
    #[error("resolving the address of peer '{peer}' timed out")]
    PeerResolveTimeout {
        /// Target peer node name.
        peer: NodeName,
    },

    /// Host resolution failed for a peer address.
    #[error("failed to resolve host '{host}:{port}': {reason}")]
    ResolveFailed {
        /// Host string.
        host: String,
        /// Target port.
        port: u16,
        /// Underlying failure reason.
        reason: String,
    },

    /// TCP connect, accept, read, or write I/O error.
    #[error("socket I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// TLS certificate, key, or CA material could not be loaded, or rustls
    /// rejected the configuration built from it.
    #[cfg(feature = "tls")]
    #[error("TLS configuration error: {0}")]
    TlsConfig(#[from] erly_dist::tokio::tls::ConfigError),

    /// Distribution handshake authentication failure.
    #[error("handshake authentication failed at stage {stage:?}")]
    AuthFailed {
        /// Stage where authentication failed.
        stage: AuthStage,
    },

    /// Distribution handshake rejected due to missing mandatory capability flags.
    #[error("peer missing mandatory distribution flags: {missing:?}")]
    MissingMandatoryFlags {
        /// Missing flag bitmask.
        missing: DFlags,
    },

    /// Distribution handshake failed or timed out.
    #[error("distribution handshake failed: {0}")]
    HandshakeFailed(String),

    /// Distribution ETF / wire codec failure.
    #[error("core distribution error: {0}")]
    CoreDist(#[from] CoreDistErr),
}

impl DistNodeError {
    /// EPMD refused to register the node name, OTP's `{error, duplicate_name}`
    /// (`erl_epmd:wait_for_reg_reply/2`).
    #[must_use]
    pub fn is_duplicate_name(&self) -> bool {
        matches!(
            self,
            Self::Epmd(EpmdTokioError::RegistrationRejected { .. })
        )
    }
}

/// Where each handshake takes its cookie from (OTP's `auth:get_cookie(Node)`).
pub trait CoreCookieResolver: Send + Sync {
    /// The cookie for a handshake with `peer`; `Ok(None)` uses the node's cookie
    /// table, and an error fails the handshake.
    fn cookie_for(&self, peer: &NodeName) -> erly_dist::AcceptCookieFuture;
}

/// Where a dial to a peer connects, as the node's `epmd_module` answers it
/// (`address_please/3`, then `port_please/2` when only an address came back).
pub trait CorePeerResolver: Send + Sync {
    /// The peer's distribution address, or `None` when it cannot be resolved.
    fn address_of(
        &self,
        peer: &NodeName,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<SocketAddr>> + Send>>;
}

/// Direction in which a peer connection was established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorePeerDirection {
    /// Local node initiated the TCP/TLS connection.
    Outbound,
    /// Remote peer initiated the TCP/TLS connection.
    Inbound,
}

/// Filter argument matching Erlang's `nodes/0,1` BIF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeVisibility {
    /// Connected visible peers (`nodes()` / `nodes(visible)`).
    Visible,
    /// Connected hidden peers (`nodes(hidden)`).
    Hidden,
    /// All connected peers (`nodes(connected)`).
    Connected,
    /// Local node (`nodes(this)`).
    This,
    /// All known nodes: connected + previously seen + monitored (`nodes(known)`).
    Known,
}

/// Why a peer connection transitioned to down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreNodeDownCause {
    /// TCP/TLS socket closed or EOF.
    ConnectionClosed,
    /// Peer silent for `net_ticktime`.
    NetTickTimeout,
    /// Writing a keepalive tick failed.
    SendNetTickFailed,
    /// Peer sent an invalid/undecodable distribution frame.
    BadFrame,
    /// Local `disconnect_node/1` closed the connection.
    Disconnect,
    /// This node stopped being distributed (`net_kernel` terminated).
    NetKernelTerminated,
}

/// Resolves the process `erlang:system_logger/1` names, if one is running.
pub type SystemLoggerFn = Arc<dyn Fn() -> Option<RawWord> + Send + Sync>;

/// Told the node name and creation a peer assigned to a dynamic node.
pub type NameAssignedFn = Arc<dyn Fn(&NodeName, u32) + Send + Sync>;

/// Told the outbound monitor references a peer ended on its own, by a `DOWN`
/// from the target or by the connection going down. It returns those of them its
/// owner still tracked, and runs outside every lock of the node, so it may take
/// the owner's own locks.
pub type MonitorsRetiredFn = Arc<dyn Fn(&[u64]) -> Vec<u64> + Send + Sync>;

/// The `connection_id` OTP reports for the local node's own `nodeup`/`nodedown`
/// (`~((Uint32) 0)`, rendered `undefined`; `erts/emulator/beam/dist.c:5039`).
const LOCAL_NODE_CONNECTION_ID: u64 = u64::MAX;

impl CoreNodeDownCause {
    fn to_reason_atom(self) -> &'static str {
        match self {
            Self::ConnectionClosed | Self::BadFrame => "connection_closed",
            Self::NetTickTimeout => "net_tick_timeout",
            Self::SendNetTickFailed => "send_net_tick_failed",
            Self::Disconnect => "disconnect",
            Self::NetKernelTerminated => "net_kernel_terminated",
        }
    }

    fn to_node_down_reason(self) -> Option<NodeDownReason> {
        match self {
            Self::ConnectionClosed | Self::Disconnect => Some(NodeDownReason::ConnectionClosed),
            Self::NetTickTimeout => Some(NodeDownReason::NetTickTimeout),
            Self::SendNetTickFailed => Some(NodeDownReason::ConnectionClosed),
            Self::BadFrame | Self::NetKernelTerminated => None,
        }
    }
}

pub use dreamvm_core_actor::{CoreMonitorNodesOpts, CoreNodeTypeOpt};

/// Non-delivery coordinator events surfaced by peer tasks for runtime consumers.
#[derive(Debug)]
pub enum CoreNodeEvent {
    /// A peer completed handshake and entered the pool.
    NodeUp {
        /// Peer node name.
        peer: NodeName,
        /// Whether peer is visible (`DFlag::Published`).
        visible: bool,
        /// Assigned connection identifier.
        connection_id: u64,
    },
    /// A peer disconnected or timed out.
    NodeDown {
        /// Peer node name.
        peer: NodeName,
        /// Disconnect cause.
        cause: CoreNodeDownCause,
    },
    /// An inbound `DOP_SPAWN_REQUEST` arrived from `peer`.
    SpawnRequest {
        /// Peer node name.
        peer: NodeName,
        /// Request reference.
        request_ref: RemoteWireRef,
        /// Originating node slot.
        from_slot: NodeSlot,
        /// Originating packed `(serial << 32) | id`.
        from_id_serial: u64,
        /// Module atom ID.
        module_atom: u32,
        /// Function atom ID.
        function_atom: u32,
        /// Function arity.
        arity: u8,
        /// Parsed spawn options.
        opts: crate::core_dist::CoreSpawnOpts,
        /// Decoded argument list, boxed to keep this rare event small.
        arg_list: Box<DetachedTerm>,
        /// The requester's group leader.
        group_leader: DetachedTerm,
    },
    /// An outbound `DOP_UNLINK_ID` received its `DOP_UNLINK_ID_ACK`.
    UnlinkAck {
        /// Peer node name.
        peer: NodeName,
        /// Unlink identifier.
        unlink_id: u64,
        /// Local pid.
        local_pid: RawWord,
    },
}

/// Public distribution flags advertised by [`CoreDreamNode`].
#[must_use]
pub fn core_default_dflags(visible: bool) -> DFlags {
    // `DFlags::default()` includes DFLAG_DIST_DEFAULT | DFLAG_FRAGMENTS | DFLAG_V4_NC |
    // DFLAG_SPAWN | DFLAG_ALIAS | DFLAG_UNLINK_ID | DFLAG_MANDATORY_25_DIGEST |
    // DFLAG_DIST_HDR_ATOM_CACHE | DFLAG_ALTACT_SIG | DFLAG_EXIT_PAYLOAD | ...
    let mut flags = DFlags::default().clear(DFlag::NativeRecords);
    if visible {
        flags = flags.set(DFlag::Published);
    }
    flags
}

// ============================================================================
// Internal Shared Coordinator State & Handle
// ============================================================================

#[derive(Clone)]
struct CoreMonitorNodesSub {
    pid: RawWord,
    opts: CoreMonitorNodesOpts,
}

#[derive(Default)]
struct CoreSubscriberRegistry {
    monitor_nodes: Vec<CoreMonitorNodesSub>,
    monitor_node: BTreeMap<(u64, NodeName), usize>,
}

struct CoreCookieTable {
    default_cookie: String,
    per_peer: BTreeMap<NodeName, String>,
}

impl CoreCookieTable {
    fn new(default_cookie: String) -> Self {
        Self {
            default_cookie,
            per_peer: BTreeMap::new(),
        }
    }

    fn cookie_for(&self, peer: &NodeName) -> String {
        self.per_peer
            .get(peer)
            .cloned()
            .unwrap_or_else(|| self.default_cookie.clone())
    }
}

/// Handle to one live peer connection in [`CoreDreamNode`].
#[derive(Clone)]
pub struct CorePeerHandle {
    peer_name: NodeName,
    connection_id: u64,
    peer_slot: NodeSlot,
    peer_creation: u32,
    direction: CorePeerDirection,
    visible: bool,
    negotiated_dflags: DFlags,
    max_tx_queue_bytes: usize,
    wire_tx_bytes: Arc<AtomicUsize>,
    pending_cmd_bytes: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
    cmd_tx: mpsc::Sender<QueuedPeerCmd>,
    /// Processes suspended on this busy connection, resumed once it drains.
    busy_senders: Arc<Mutex<Vec<RawWord>>>,
    #[cfg(feature = "quic")]
    quic_stats: Option<Arc<RwLock<QuicDistStats>>>,
}

/// How a command counts against a connection's `max_tx_queue_bytes`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TxAdmission {
    /// Not counted (control traffic).
    Uncounted,
    /// Counted, and refused with `TxQueueFull` while the connection is busy.
    Refuse,
    /// Counted and queued even while busy: a BEAM sender suspends instead, as
    /// OTP queues the message and then suspends on `busy_dist_port`.
    Admit,
}

/// Which routed peer state a routed transmission works on.
#[derive(Clone, Copy)]
enum RoutedEntry {
    /// The peer's state, created when it has none (the hint names its slot).
    Ensure(Option<NodeSlot>),
    /// The peer's existing state while it holds relations of this exiting
    /// process; an evicted peer stays gone.
    ExitRelations(RawWord),
}

impl CorePeerHandle {
    /// Peer node name.
    #[must_use]
    pub fn peer_name(&self) -> &NodeName {
        &self.peer_name
    }

    /// Monotonic connection identifier.
    #[must_use]
    pub fn connection_id(&self) -> u64 {
        self.connection_id
    }

    /// Interned [`NodeSlot`] in [`NodeIdentityTable`].
    #[must_use]
    pub fn peer_slot(&self) -> NodeSlot {
        self.peer_slot
    }

    /// Peer's creation counter from the handshake.
    #[must_use]
    pub fn peer_creation(&self) -> u32 {
        self.peer_creation
    }

    /// Whether this connection was dialed outbound or accepted inbound.
    #[must_use]
    pub fn direction(&self) -> CorePeerDirection {
        self.direction
    }

    /// Whether the peer negotiated `DFlag::Published`.
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Negotiated `DFlags` bitmask.
    #[must_use]
    pub fn negotiated_dflags(&self) -> DFlags {
        self.negotiated_dflags
    }

    /// Current queued outbound bytes on this peer (both framed wire bytes and queued commands).
    #[must_use]
    pub fn tx_queued_bytes(&self) -> usize {
        self.wire_tx_bytes
            .load(Ordering::Acquire)
            .saturating_add(self.pending_cmd_bytes.load(Ordering::Acquire))
    }

    /// Returns `true` if the peer task has closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Multi-stream QUIC transport statistics snapshot when this peer is connected over QUIC.
    #[cfg(feature = "quic")]
    #[must_use]
    pub fn quic_stats(&self) -> Option<QuicDistStats> {
        self.quic_stats
            .as_ref()
            .map(|s| s.read().unwrap_or_else(|e| e.into_inner()).clone())
    }

    /// Whether senders must suspend: the queued bytes reached `max_tx_queue_bytes`
    /// or the command queue is full (`ERTS_DE_QFLG_BUSY`).
    fn is_busy(&self) -> bool {
        !self.closed.load(Ordering::Acquire)
            && (!core_node_can_admit_tx(self.tx_queued_bytes(), self.max_tx_queue_bytes)
                || self.cmd_tx.capacity() == 0)
    }

    /// Suspends `pid` on this connection if it is busy, returning whether it did.
    fn suspend_if_busy(&self, pid: RawWord) -> bool {
        if !self.is_busy() {
            return false;
        }
        let mut waiters = self.busy_senders.lock().unwrap_or_else(|e| e.into_inner());
        if !waiters.contains(&pid) {
            waiters.push(pid);
        }
        drop(waiters);
        // The connection may have drained between the check and the registration.
        if self.is_busy() {
            return true;
        }
        self.busy_senders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|&p| p != pid);
        false
    }

    fn enqueue_with(&self, cmd: CorePeerCmd, admission: TxAdmission) -> Result<(), DistNodeError> {
        let est_bytes = if admission == TxAdmission::Uncounted {
            0
        } else {
            estimate_cmd_bytes(&cmd)
        };
        let queued = self.reserve_tx_bytes(est_bytes, admission)?;
        self.cmd_tx
            .try_send(QueuedPeerCmd { est_bytes, cmd })
            .map_err(|err| {
                let closed = matches!(err, mpsc::error::TrySendError::Closed(_));
                self.refuse_reserved(est_bytes, queued, admission, closed)
            })
    }

    /// Adds `est_bytes` to the queued-byte tally, refusing it while busy for
    /// [`TxAdmission::Refuse`]. Returns the tally observed before the addition.
    fn reserve_tx_bytes(
        &self,
        est_bytes: usize,
        admission: TxAdmission,
    ) -> Result<usize, DistNodeError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(DistNodeError::NotConnected {
                peer: self.peer_name.clone(),
            });
        }
        let prev_pending = if est_bytes == 0 {
            self.pending_cmd_bytes.load(Ordering::Acquire)
        } else {
            self.pending_cmd_bytes
                .fetch_add(est_bytes, Ordering::AcqRel)
        };
        let queued = prev_pending.saturating_add(self.wire_tx_bytes.load(Ordering::Acquire));
        if admission == TxAdmission::Refuse
            && !core_node_can_admit_tx(queued, self.max_tx_queue_bytes)
        {
            self.release_tx_bytes(est_bytes);
            return Err(DistNodeError::TxQueueFull {
                peer: self.peer_name.clone(),
                queued_bytes: queued,
                max_bytes: self.max_tx_queue_bytes,
            });
        }
        Ok(queued)
    }

    fn release_tx_bytes(&self, est_bytes: usize) {
        if est_bytes > 0 {
            self.pending_cmd_bytes
                .fetch_sub(est_bytes, Ordering::AcqRel);
        }
    }

    /// Returns a reservation the command channel refused, with its error: closed,
    /// or full (busy for counted traffic).
    fn refuse_reserved(
        &self,
        est_bytes: usize,
        queued: usize,
        admission: TxAdmission,
        closed: bool,
    ) -> DistNodeError {
        self.release_tx_bytes(est_bytes);
        let peer = self.peer_name.clone();
        if closed {
            DistNodeError::NotConnected { peer }
        } else if admission == TxAdmission::Uncounted {
            DistNodeError::PeerChannelUnavailable { peer }
        } else {
            DistNodeError::TxQueueFull {
                peer,
                queued_bytes: queued,
                max_bytes: self.max_tx_queue_bytes,
            }
        }
    }

    async fn enqueue_pending_send(&self, cmd: CorePeerCmd) -> Result<(), DistNodeError> {
        let disconnected = || DistNodeError::NotConnected {
            peer: self.peer_name.clone(),
        };
        let permit = self.cmd_tx.reserve().await.map_err(|_| disconnected())?;
        if self.is_closed() {
            return Err(disconnected());
        }
        let est_bytes = estimate_cmd_bytes(&cmd);
        self.pending_cmd_bytes
            .fetch_add(est_bytes, Ordering::AcqRel);
        permit.send(QueuedPeerCmd { est_bytes, cmd });
        Ok(())
    }
}

/// Cloneable, multi-caller peer shutdown coordination signal.
///
/// Replaces a single-consumer `Option<oneshot::Sender>` so concurrent callers
/// (`close_peer_connection`, `shutdown_peer_entry`, `abort_peer_entry_silent`)
/// never race into an empty slot and prematurely `task.abort()` before the peer
/// task runs `on_nodedown` and wakes suspended `busy_senders`.
struct PeerShutdownSignal {
    request_notify: tokio::sync::Notify,
    cause: Mutex<Option<Option<CoreNodeDownCause>>>,
    done_notify: tokio::sync::Notify,
    finished: AtomicBool,
}

impl PeerShutdownSignal {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            request_notify: tokio::sync::Notify::new(),
            cause: Mutex::new(None),
            done_notify: tokio::sync::Notify::new(),
            finished: AtomicBool::new(false),
        })
    }

    fn request(&self, cause: Option<CoreNodeDownCause>) {
        {
            let mut guard = self.cause.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                *guard = Some(cause);
            }
        }
        self.request_notify.notify_waiters();
    }

    fn requested_cause(&self) -> Option<Option<CoreNodeDownCause>> {
        *self.cause.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn wait_requested(&self) -> Option<CoreNodeDownCause> {
        loop {
            let notified = self.request_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(cause) = self.requested_cause() {
                return cause;
            }
            notified.await;
        }
    }

    fn mark_finished(&self) {
        self.finished.store(true, Ordering::Release);
        self.done_notify.notify_waiters();
    }

    async fn wait_finished(&self) {
        loop {
            let notified = self.done_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.finished.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
}

struct PeerPoolEntry {
    handle: CorePeerHandle,
    shutdown: Option<Arc<PeerShutdownSignal>>,
    task: Option<JoinHandle<()>>,
}

pub(crate) struct QueuedPeerCmd {
    est_bytes: usize,
    cmd: CorePeerCmd,
}

#[cfg(test)]
impl QueuedPeerCmd {
    pub(crate) fn into_cmd(self) -> CorePeerCmd {
        self.cmd
    }
}

pub(crate) fn estimate_detached_term_bytes(term: &DetachedTerm) -> usize {
    match term {
        DetachedTerm::Immediate(_) => 16,
        DetachedTerm::InlineWords { len, .. } => {
            usize::from(*len).saturating_mul(8).saturating_add(16)
        }
        DetachedTerm::Slab(slab) => {
            let bin_bytes = slab
                .shared_bins
                .iter()
                .fold(0usize, |acc, b| acc.saturating_add(b.len()));
            slab.words
                .len()
                .saturating_mul(8)
                .saturating_add(bin_bytes)
                .saturating_add(32)
        }
    }
}

/// Estimates the bytes a queued command retains, counting every owned term,
/// for the `max_tx_queue_bytes` watermark. It is not an exact wire size.
pub(crate) fn estimate_cmd_bytes(cmd: &CorePeerCmd) -> usize {
    match cmd {
        CorePeerCmd::SendPid {
            payload,
            trace_token,
            ..
        }
        | CorePeerCmd::RegSend {
            payload,
            trace_token,
            ..
        } => {
            let tok_bytes = trace_token.as_ref().map_or(0, estimate_detached_term_bytes);
            estimate_detached_term_bytes(payload)
                .saturating_add(tok_bytes)
                .saturating_add(32)
        }
        CorePeerCmd::AliasSend {
            payload,
            trace_token,
            ..
        } => estimate_detached_term_bytes(payload)
            .saturating_add(trace_token.as_ref().map_or(0, estimate_detached_term_bytes))
            .saturating_add(48),
        CorePeerCmd::SpawnRequest {
            group_leader,
            opts_list,
            arg_list,
            reply_tag,
            monitor_tag,
            trace_token,
            ..
        } => {
            let tags = [reply_tag, monitor_tag, trace_token]
                .into_iter()
                .flatten()
                .fold(0usize, |acc, term| {
                    acc.saturating_add(estimate_detached_term_bytes(term))
                });
            estimate_detached_term_bytes(opts_list)
                .saturating_add(estimate_detached_term_bytes(arg_list))
                .saturating_add(estimate_detached_term_bytes(group_leader))
                .saturating_add(tags)
                .saturating_add(64)
        }
        CorePeerCmd::MonitorP(monitor) => monitor
            .tag
            .as_ref()
            .map_or(0, estimate_detached_term_bytes)
            .saturating_add(32),
        CorePeerCmd::Exit { reason, .. }
        | CorePeerCmd::Exit2 { reason, .. }
        | CorePeerCmd::AliasExit { reason, .. }
        | CorePeerCmd::NotifyLocalProcessExit { reason, .. }
        | CorePeerCmd::GroupLeader { leader: reason, .. } => {
            estimate_detached_term_bytes(reason).saturating_add(32)
        }
        CorePeerCmd::Link { .. }
        | CorePeerCmd::UnlinkId { .. }
        | CorePeerCmd::DemonitorP { .. }
        | CorePeerCmd::DemonitorRef { .. }
        | CorePeerCmd::SpawnReply { .. } => 32,
        CorePeerCmd::RawRoutedFrames { bodies, .. } => bodies.iter().fold(0usize, |acc, body| {
            acc.saturating_add(body.len()).saturating_add(16)
        }),
    }
}

pub(crate) enum CorePeerCmd {
    SendPid {
        from_local_pid: Option<RawWord>,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        payload: DetachedTerm,
        trace_token: Option<DetachedTerm>,
    },
    RegSend {
        from_local_pid: RawWord,
        to_name_atom: u32,
        payload: DetachedTerm,
        trace_token: Option<DetachedTerm>,
    },
    Link {
        from_local_pid: RawWord,
        to_slot: NodeSlot,
        remote_id_serial: u64,
    },
    UnlinkId {
        unlink_id: u64,
        from_local_pid: RawWord,
        to_slot: NodeSlot,
        remote_id_serial: u64,
    },
    MonitorP(QueuedMonitor),
    DemonitorP {
        watcher_local_pid: RawWord,
        target: CoreMonitorTarget,
        mon_ref_id: u64,
    },
    /// Ends the outbound monitor `mon_ref_id`, whatever target the peer recorded.
    DemonitorRef {
        watcher_local_pid: RawWord,
        mon_ref_id: u64,
    },
    Exit {
        from_local_pid: RawWord,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        reason: DetachedTerm,
    },
    Exit2 {
        from_local_pid: RawWord,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        reason: DetachedTerm,
    },
    GroupLeader {
        from_local_pid: RawWord,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        leader: DetachedTerm,
    },
    AliasSend {
        from_local_pid: RawWord,
        remote_alias_ref: RemoteWireRef,
        payload: DetachedTerm,
        trace_token: Option<DetachedTerm>,
    },
    AliasExit {
        from_local_pid: RawWord,
        remote_alias_ref: RemoteWireRef,
        reason: DetachedTerm,
    },
    #[allow(clippy::too_many_arguments)]
    SpawnRequest {
        req_ref_id: u64,
        from_local_pid: RawWord,
        group_leader: DetachedTerm,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
        opts_list: DetachedTerm,
        arg_list: DetachedTerm,
        reply_mode: OutboundSpawnReplyMode,
        reply_tag: Option<DetachedTerm>,
        monitor_tag: Option<DetachedTerm>,
        trace_token: Option<DetachedTerm>,
        /// Boxed to keep this large variant from growing.
        custody: Box<QueuedSpawn>,
    },
    SpawnReply {
        remote_req_ref: RemoteWireRef,
        to_slot: NodeSlot,
        to_id_serial: u64,
        flags: u64,
        result: Result<RawWord, u32>,
    },
    NotifyLocalProcessExit {
        local_pid: RawWord,
        reason: DetachedTerm,
        seq_token: Option<DetachedSeqTraceToken>,
    },
    /// Hub-routed frames queued as one command, so a batch is admitted, sent, or
    /// refused whole.
    RawRoutedFrames {
        sender: SenderKey,
        bodies: Vec<Vec<u8>>,
    },
}

/// The request has not yet been confirmed as admitted to its connection.
const REQUEST_QUEUED: u8 = 0;
/// The request is queued and the caller was told so: if it is lost, its owner
/// hears `noconnection`.
const REQUEST_ADMITTED: u8 = 1;
/// The peer holds the request's state, and a connection loss reports it.
const REQUEST_APPLIED: u8 = 2;
/// The request was lost before the caller was told it was admitted, or after.
const REQUEST_LOST: u8 = 3;

/// Moves a queued request's `state` from one of `from` to `to`, returning the
/// state it left.
fn transition_request(state: &AtomicU8, from: &[u8], to: u8) -> Result<u8, u8> {
    state.try_update(Ordering::AcqRel, Ordering::Acquire, |now| {
        from.contains(&now).then_some(to)
    })
}

/// The caller's confirmation that the queue took a request. It fails when the
/// request was already lost, which the caller reports as its own failure.
fn admit_request(state: &AtomicU8, peer: &NodeName) -> Result<(), DistNodeError> {
    match transition_request(state, &[REQUEST_QUEUED], REQUEST_ADMITTED) {
        Ok(_) | Err(REQUEST_APPLIED) => Ok(()),
        Err(_) => Err(DistNodeError::NotConnected { peer: peer.clone() }),
    }
}

/// A `DOP_MONITOR_P` waiting in a connection's command queue. The queue owns it
/// until the peer task registers it with the peer, so a request that never gets
/// there (the connection ended, the task was cancelled, the request would not
/// encode) is settled when it is dropped: its owner hears `noconnection` once and
/// stops tracking the monitor. A peer that holds the monitor reports it itself.
pub(crate) struct QueuedMonitor {
    shared: Weak<CoreSharedState>,
    peer: NodeName,
    watcher: RawWord,
    target: CoreMonitorTarget,
    mon_ref_id: u64,
    tag: Option<DetachedTerm>,
    state: Arc<AtomicU8>,
}

impl QueuedMonitor {
    fn new(
        shared: &Arc<CoreSharedState>,
        peer: &NodeName,
        (watcher, target, mon_ref_id): (RawWord, CoreMonitorTarget, u64),
        tag: Option<DetachedTerm>,
    ) -> (Self, Arc<AtomicU8>) {
        let state = Arc::new(AtomicU8::new(REQUEST_QUEUED));
        let monitor = Self {
            shared: Arc::downgrade(shared),
            peer: peer.clone(),
            watcher,
            target,
            mon_ref_id,
            tag,
            state: Arc::clone(&state),
        };
        (monitor, state)
    }

    /// Registers the monitor with `core_peer`. A request that fails to encode is
    /// settled as lost when `self` drops.
    fn apply(
        self,
        core_peer: &mut CoreDistPeer,
        atoms: &AtomTable,
        nodes: &NodeIdentityTable,
    ) -> Result<(), CoreDistErr> {
        core_peer.send_dop_monitor_p(
            self.watcher,
            self.target,
            self.mon_ref_id,
            self.tag.clone(),
            atoms,
            nodes,
        )?;
        let _ = transition_request(
            &self.state,
            &[REQUEST_QUEUED, REQUEST_ADMITTED],
            REQUEST_APPLIED,
        );
        Ok(())
    }
}

impl Drop for QueuedMonitor {
    fn drop(&mut self) {
        let lost = transition_request(
            &self.state,
            &[REQUEST_QUEUED, REQUEST_ADMITTED],
            REQUEST_LOST,
        );
        if lost != Ok(REQUEST_ADMITTED) {
            return;
        }
        let Some(shared) = self.shared.upgrade() else {
            return;
        };
        if !shared
            .notify_monitors_retired(&[self.mon_ref_id])
            .is_empty()
        {
            crate::core_dist::send_noconnection_down(
                &shared.dir,
                &shared.atoms,
                &self.peer,
                (self.watcher, self.target, self.mon_ref_id),
                self.tag.take(),
            );
        }
    }
}

/// A `DOP_SPAWN_REQUEST` waiting in a connection's command queue, with the same
/// custody as [`QueuedMonitor`]: until the peer task registers its reply policy,
/// a request that never gets there is settled when it is dropped. Its caller
/// hears `{spawn_reply, Ref, error, noconnection}` as its reply mode asks, and
/// the monitor row of a `spawn_monitor` request is retired. Once the peer holds
/// the policy, a connection loss reports it instead.
pub(crate) struct QueuedSpawn {
    shared: Weak<CoreSharedState>,
    peer: NodeName,
    req_ref_id: u64,
    watcher: RawWord,
    reply_mode: OutboundSpawnReplyMode,
    reply_tag: Option<DetachedTerm>,
    state: Arc<AtomicU8>,
}

impl QueuedSpawn {
    fn new(
        shared: &Arc<CoreSharedState>,
        peer: &NodeName,
        req_ref_id: u64,
        (watcher, reply_mode, reply_tag): (RawWord, OutboundSpawnReplyMode, Option<DetachedTerm>),
    ) -> (Self, Arc<AtomicU8>) {
        let state = Arc::new(AtomicU8::new(REQUEST_QUEUED));
        let custody = Self {
            shared: Arc::downgrade(shared),
            peer: peer.clone(),
            req_ref_id,
            watcher,
            reply_mode,
            reply_tag,
            state: Arc::clone(&state),
        };
        (custody, state)
    }

    /// The peer now holds the request's reply policy, and answers for it.
    fn applied(&self) {
        let _ = transition_request(
            &self.state,
            &[REQUEST_QUEUED, REQUEST_ADMITTED],
            REQUEST_APPLIED,
        );
    }
}

impl Drop for QueuedSpawn {
    fn drop(&mut self) {
        let lost = transition_request(
            &self.state,
            &[REQUEST_QUEUED, REQUEST_ADMITTED],
            REQUEST_LOST,
        );
        if lost != Ok(REQUEST_ADMITTED) {
            return;
        }
        let Some(shared) = self.shared.upgrade() else {
            return;
        };
        shared.notify_monitors_retired(&[self.req_ref_id]);
        crate::core_dist::send_noconnection_spawn_reply(
            &shared.dir,
            &shared.atoms,
            &self.peer,
            self.req_ref_id,
            (self.watcher, self.reply_mode, self.reply_tag.take()),
        );
    }
}

enum CoreStream {
    Plain(TcpStream),
    #[cfg(feature = "tls")]
    Tls(Box<TlsStream<TcpStream>>),
}

impl CoreStream {
    fn into_split(self) -> (CoreReadHalf, CoreWriteHalf) {
        match self {
            Self::Plain(tcp) => {
                let (rd, wr) = tcp.into_split();
                (CoreReadHalf::Plain(rd), CoreWriteHalf::Plain(wr))
            }
            #[cfg(feature = "tls")]
            Self::Tls(tls) => {
                let (rd, wr) = tokio::io::split(*tls);
                (
                    CoreReadHalf::Tls(Box::new(rd)),
                    CoreWriteHalf::Tls(Box::new(wr)),
                )
            }
        }
    }
}

enum CoreReadHalf {
    Plain(tokio::net::tcp::OwnedReadHalf),
    #[cfg(feature = "tls")]
    Tls(Box<tokio::io::ReadHalf<TlsStream<TcpStream>>>),
}

impl CoreReadHalf {
    async fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(rd) => rd.read(buf).await,
            #[cfg(feature = "tls")]
            Self::Tls(rd) => rd.read(buf).await,
        }
    }
}

enum CoreWriteHalf {
    Plain(tokio::net::tcp::OwnedWriteHalf),
    #[cfg(feature = "tls")]
    Tls(Box<tokio::io::WriteHalf<TlsStream<TcpStream>>>),
}

impl CoreWriteHalf {
    async fn write_some(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(wr) => wr.write(buf).await,
            #[cfg(feature = "tls")]
            Self::Tls(wr) => wr.write(buf).await,
        }
    }

    async fn write_vectored_some(
        &mut self,
        bufs: &[std::io::IoSlice<'_>],
    ) -> std::io::Result<usize> {
        match self {
            Self::Plain(wr) => wr.write_vectored(bufs).await,
            #[cfg(feature = "tls")]
            Self::Tls(wr) => wr.write_vectored(bufs).await,
        }
    }

    /// Best-effort close of a retiring connection: the peer is already down, so
    /// a failed or slow shutdown changes nothing and its outcome is ignored.
    async fn shutdown(&mut self) {
        const SHUTDOWN_DEADLINE: Duration = Duration::from_millis(500);
        let close = async {
            match self {
                Self::Plain(wr) => wr.shutdown().await,
                #[cfg(feature = "tls")]
                Self::Tls(wr) => wr.shutdown().await,
            }
        };
        let _ = time::timeout(SHUTDOWN_DEADLINE, close).await;
    }
}

#[derive(Default)]
struct HubMembershipState {
    epoch: u64,
    /// Authoritative `(epoch, direct_peers)` observed per `Core` node.
    core_views: BTreeMap<NodeName, (u64, BTreeSet<NodeName>)>,
    /// On a `Worker`: authoritative cluster member sets received per connected `Core` uplink.
    uplink_views: BTreeMap<NodeName, BTreeSet<NodeName>>,
}

/// A node's name and creation, always read and published together with whether
/// a peer is still to assign them (a dynamic node, `DFLAG_NAME_ME`).
#[derive(Clone)]
struct LocalIdentity {
    name: NodeName,
    creation: u32,
    /// Whether the node still waits for a peer to assign its name.
    awaiting_name: bool,
}

struct CoreSharedState {
    /// This node's name and creation, published together. A dynamic node
    /// (`DFLAG_NAME_ME`) holds `undefined@Host` with creation 0 until its first
    /// peer names it.
    identity: RwLock<LocalIdentity>,
    /// Configured cluster connection topology (`FullMesh` default or `HubTier`).
    topology: RwLock<TopologyPolicy>,
    /// `hub_tier` membership synchronization state.
    hub_state: Mutex<HubMembershipState>,
    /// Virtual per-peer distribution state machines for 2-hop routed `Worker <-> Worker` peers.
    routed_peers: Mutex<BTreeMap<NodeName, CoreDistPeer>>,
    /// Whether the node takes its name from its first peer.
    dynamic_name: AtomicBool,
    /// Told the name and creation a peer assigned to this dynamic node.
    name_assigned: std::sync::RwLock<Option<NameAssignedFn>>,
    /// Told which outbound monitors a peer ended, so an owner indexing them by
    /// reference can retire its rows.
    monitors_retired: std::sync::RwLock<Option<MonitorsRetiredFn>>,
    visible: AtomicBool,
    shutting_down: AtomicBool,
    atoms: Arc<AtomTable>,
    nodes: Arc<NodeIdentityTable>,
    dir: Arc<PidSlotDirectory>,
    cookies: RwLock<CoreCookieTable>,
    peers: Mutex<BTreeMap<NodeName, PeerPoolEntry>>,
    pending_outbound_dials: Mutex<BTreeMap<NodeName, u64>>,
    active_inbound_handshakes: Mutex<BTreeMap<NodeName, usize>>,
    /// One connection attempt per peer at a time: a caller that finds one in
    /// flight waits for it, as OTP callers wait on a pending dist entry.
    connect_attempts: Mutex<BTreeMap<NodeName, Arc<tokio::sync::Mutex<()>>>>,
    next_dial_id: AtomicU64,
    peer_admitted_notify: Notify,
    known_nodes: Mutex<BTreeSet<NodeName>>,
    subscribers: Mutex<CoreSubscriberRegistry>,
    events: Mutex<VecDeque<CoreNodeEvent>>,
    next_conn_id: AtomicU64,
    /// Live keepalive timing; every peer task follows its changes.
    tick_config: watch::Sender<TickConfig>,
    max_tx_queue_bytes: AtomicUsize,
    auto_spawn_beam_actors: AtomicBool,
    /// The VM's local-closure resolver, handed to every connection's encoder.
    local_funs: std::sync::RwLock<Option<dreamvm_core_heap::etf_wire::SharedLocalFunResolver>>,
    /// Snapshots the VM's global literal pool (`SPACE_LITERAL`) for inbound spawn owners.
    literals: std::sync::RwLock<
        Option<Arc<dyn Fn() -> dreamvm_core_heap::literal_pool::LiteralSnapshot + Send + Sync>>,
    >,
    export_stubs: std::sync::RwLock<Option<dreamvm_core_heap::etf_wire::SharedExportStubMaker>>,
    cookie_resolver: RwLock<Option<Arc<dyn CoreCookieResolver>>>,
    /// Resolves a dial's peer address in place of this node's own EPMD lookup.
    peer_resolver: RwLock<Option<Arc<dyn CorePeerResolver>>>,
    /// Resolves the VM's system logger (`erlang:system_logger/1`) for emulator reports.
    system_logger: std::sync::RwLock<Option<SystemLoggerFn>>,
    has_link_faults: AtomicBool,
    link_faults: Mutex<crate::link_fault::LinkFaultController>,
    /// Peers blocked by simulated network partitions (`LocalCluster::sever`/`partition`).
    blocked_peers: Mutex<HashSet<NodeName>>,
    /// Normalized `(low, high)` endpoint pairs whose hub-relayed frames are dropped.
    blocked_relay_pairs: Mutex<HashSet<(NodeName, NodeName)>>,
}

fn normalized_node_pair(a: &NodeName, b: &NodeName) -> (NodeName, NodeName) {
    if a <= b {
        (a.clone(), b.clone())
    } else {
        (b.clone(), a.clone())
    }
}

impl CoreSharedState {
    fn is_peer_blocked(&self, peer: &NodeName) -> bool {
        self.blocked_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(peer)
    }

    fn is_relay_pair_blocked(&self, a: &NodeName, b: &NodeName) -> bool {
        let key = normalized_node_pair(a, b);
        self.blocked_relay_pairs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&key)
    }
    fn local_name(&self) -> NodeName {
        self.local_identity().name
    }

    /// Reports the outbound monitors `peer` ended since the last report. Callers
    /// hold none of the node's locks: the listener takes its owner's.
    fn report_retired_monitors(&self, peer: &mut CoreDistPeer) {
        self.notify_monitors_retired(&peer.take_retired_monitors());
    }

    /// Tells the retirement listener `retired` and returns the references its
    /// owner still tracked. Without a listener nothing else tracks them, so all
    /// of them were still live.
    fn notify_monitors_retired(&self, retired: &[u64]) -> Vec<u64> {
        if retired.is_empty() {
            return Vec::new();
        }
        let listener = self
            .monitors_retired
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        listener.map_or_else(|| retired.to_vec(), |listener| listener(retired))
    }

    fn local_creation(&self) -> u32 {
        self.local_identity().creation
    }

    /// One coherent name and creation pair.
    fn local_identity(&self) -> LocalIdentity {
        self.identity
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_local_creation(&self, creation: u32) {
        self.identity
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .creation = creation;
    }

    /// Publishes a name and creation as one step.
    #[cfg(test)]
    fn assign_local_identity(&self, name: NodeName, creation: u32) {
        let mut identity = self.identity.write().unwrap_or_else(|e| e.into_inner());
        identity.name = name;
        identity.creation = creation;
    }

    /// Names this dynamic node as its first peer proposes, unless another peer
    /// already did. The name-assigned listener, when there is one, records it in
    /// the node table with the rest of the VM's identity; a node without one
    /// records it itself.
    fn name_dynamic_node(&self, name: NodeName, creation: u32) -> bool {
        let accept = self.claim_dynamic_identity(name.clone(), creation);
        if accept {
            self.record_identity(&name, creation);
        }
        accept
    }

    /// Records this node's name and creation in the node table, through the
    /// listener that owns the VM's identity when there is one, so that a node
    /// which has stopped cannot overwrite the identity of the VM it left.
    fn record_identity(&self, name: &NodeName, creation: u32) {
        let listener = self
            .name_assigned
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match listener {
            Some(listener) => listener(name, creation),
            None => self.nodes.set_local(name.as_str(), creation),
        }
    }

    /// Takes the name and creation a peer assigns to this dynamic node, ending its
    /// wait for one, as one step. Returns `false`, changing nothing, when another
    /// peer named the node first.
    fn claim_dynamic_identity(&self, name: NodeName, creation: u32) -> bool {
        let mut identity = self.identity.write().unwrap_or_else(|e| e.into_inner());
        let waiting = identity.awaiting_name;
        if waiting {
            *identity = LocalIdentity {
                name,
                creation,
                awaiting_name: false,
            };
        }
        waiting
    }

    fn is_visible(&self) -> bool {
        self.visible.load(Ordering::Acquire)
    }

    fn vm_identity(&self) -> VmIdentity {
        let local = self.local_identity();
        VmIdentity::new(&self.atoms, local.name.as_str(), local.creation)
    }

    fn scratch_owner(
        &self,
        young_cap: usize,
        old_cap: usize,
    ) -> dreamvm_core_heap::region::RegionOwner {
        // Run the provider after releasing the lock, so a slow snapshot never
        // holds back `set_literal_resolver`.
        let resolve = self
            .literals
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let lit = resolve.map_or_else(
            dreamvm_core_heap::literal_pool::LiteralSnapshot::empty,
            |resolve| resolve(),
        );
        dreamvm_core_heap::region::RegionOwner::with_literals(young_cap, old_cap, lit)
    }

    fn handshake_identity(&self, role: HandshakeRole) -> HandshakeIdentity {
        let mut dflags = core_default_dflags(self.is_visible());
        let local = self.local_identity();
        if local.awaiting_name {
            dflags = dflags.set(DFlag::NameMe);
        }
        HandshakeIdentity::new(local.name, local.creation, role, dflags)
    }

    fn push_node_event(&self, event: CoreNodeEvent) {
        let mut guard = self.events.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_RETAINED_NODE_EVENTS {
            guard.pop_front();
        }
        guard.push_back(event);
    }

    /// The cookie a handshake with `peer` authenticates with: the resolver's
    /// answer within `budget`, or the cookie table's.
    async fn handshake_cookie(
        &self,
        peer: &NodeName,
        budget: Duration,
    ) -> Result<String, erly_dist::CookieResolverError> {
        let resolver = self
            .cookie_resolver
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let selected = match resolver {
            Some(resolver) => time::timeout(budget, resolver.cookie_for(peer))
                .await
                .unwrap_or(Err(erly_dist::CookieResolverError::Unavailable))?,
            None => None,
        };
        Ok(selected.unwrap_or_else(|| {
            self.cookies
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .cookie_for(peer)
        }))
    }

    fn incoming_wins_simultaneous(
        &self,
        peer_node: &NodeName,
        incoming: CorePeerDirection,
    ) -> bool {
        let i_am_greater = self.local_name() > *peer_node;
        match incoming {
            CorePeerDirection::Outbound => i_am_greater,
            CorePeerDirection::Inbound => !i_am_greater,
        }
    }

    fn notify_nodeup(&self, peer_name: &NodeName, visible: bool, connection_id: u64) {
        let peer_atom = self.atoms.intern(peer_name.as_str());
        let subs = {
            let guard = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            guard.monitor_nodes.clone()
        };
        for sub in subs {
            if !sub.opts.node_type.admits(visible) {
                continue;
            }
            let payload = build_node_lifecycle_term(
                &self.atoms,
                "nodeup",
                peer_atom,
                visible,
                connection_id,
                None,
                sub.opts,
            );
            let _ = self.dir.send_signal(
                sub.pid,
                SignalEnvelope::Message {
                    from: RawWord::atom(peer_atom),
                    payload,
                },
            );
        }
    }

    /// `{nodedown, Node}` to `pid`, from `Node`.
    fn send_nodedown(&self, pid: RawWord, node: &NodeName) {
        let node_atom = self.atoms.intern(node.as_str());
        let payload = build_inline_two_tuple(self.atoms.intern("nodedown"), node_atom);
        let _ = self.dir.send_signal(
            pid,
            SignalEnvelope::Message {
                from: RawWord::atom(node_atom),
                payload,
            },
        );
    }

    /// Ends every `monitor_node` watch on `node` with its `{nodedown, Node}`.
    fn fire_node_watches(&self, node: &NodeName) {
        let targets: Vec<(RawWord, usize)> = self
            .subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .monitor_node
            .extract_if(.., |(_, n), _| n == node)
            .map(|((pid, _), count)| (RawWord(pid), count))
            .collect();
        for (pid, count) in targets {
            for _ in 0..count {
                self.send_nodedown(pid, node);
            }
        }
    }

    fn notify_nodedown(
        &self,
        peer_name: &NodeName,
        visible: bool,
        connection_id: u64,
        cause: CoreNodeDownCause,
    ) {
        let peer_atom = self.atoms.intern(peer_name.as_str());
        self.fire_node_watches(peer_name);
        let subs = self
            .subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .monitor_nodes
            .clone();

        for sub in subs {
            if !sub.opts.node_type.admits(visible) {
                continue;
            }
            let payload = build_node_lifecycle_term(
                &self.atoms,
                "nodedown",
                peer_atom,
                visible,
                connection_id,
                Some(cause),
                sub.opts,
            );
            let _ = self.dir.send_signal(
                sub.pid,
                SignalEnvelope::Message {
                    from: RawWord::atom(peer_atom),
                    payload,
                },
            );
        }
    }

    fn on_peer_task_exited(
        &self,
        peer_name: &NodeName,
        connection_id: u64,
        visible: bool,
        cause: Option<CoreNodeDownCause>,
    ) {
        let removed_matching = {
            let mut peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
            if peers
                .get(peer_name)
                .is_some_and(|e| e.handle.connection_id == connection_id)
            {
                peers.remove(peer_name);
                true
            } else {
                false
            }
        };
        if removed_matching && let Some(cause) = cause {
            self.notify_nodedown(peer_name, visible, connection_id, cause);
            self.push_node_event(CoreNodeEvent::NodeDown {
                peer: peer_name.clone(),
                cause,
            });
        }
        if removed_matching {
            self.on_hub_direct_peer_removed(peer_name);
        }
    }

    fn has_active_inbound(&self, peer: &NodeName) -> bool {
        self.active_inbound_handshakes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(peer)
    }

    fn should_accept_alive(&self, peer: &NodeName, dial_token: u64) -> bool {
        let peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        let pending = self
            .pending_outbound_dials
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let inbound = self
            .active_inbound_handshakes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let already_connected = peers.get(peer).is_some_and(|e| !e.handle.is_closed());
        let dial_still_pending = pending.get(peer) == Some(&dial_token);
        dial_still_pending && !already_connected && !inbound.contains_key(peer)
    }

    fn resolve_pending_peer(
        &self,
        peer: &NodeName,
        observed_connection_id: Option<u64>,
        observed_shutdown: Option<&PeerShutdownSignal>,
        incoming_creation: Option<u32>,
    ) -> Result<PendingPeerResolution, DistNodeError> {
        let mut peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        if observed_shutdown.is_some_and(|signal| {
            signal.requested_cause() == Some(Some(CoreNodeDownCause::Disconnect))
        }) {
            return Err(DistNodeError::HandshakeFailed(format!(
                "connection to '{peer}' was explicitly disconnected during pending handshake"
            )));
        }
        let Some(entry) = peers.get(peer) else {
            return Ok(PendingPeerResolution::None);
        };
        if Some(entry.handle.connection_id) != observed_connection_id {
            return Err(DistNodeError::HandshakeFailed(format!(
                "connection to '{peer}' changed during pending handshake"
            )));
        }
        let same_creation = incoming_creation == Some(entry.handle.peer_creation);
        if !entry.handle.is_closed() && same_creation {
            return Ok(PendingPeerResolution::LiveSameCreation(
                entry.shutdown.clone(),
            ));
        }
        Ok(peers
            .remove(peer)
            .map_or(PendingPeerResolution::None, PendingPeerResolution::Replace))
    }

    fn topology(&self) -> TopologyPolicy {
        self.topology
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn should_route_via_core(&self, peer: &NodeName) -> bool {
        self.topology()
            .should_route_via_core(&self.local_name(), peer)
    }

    fn connected_core_peers(&self) -> Vec<NodeName> {
        let policy = self.topology();
        let TopologyPolicy::HubTier { ref core_nodes, .. } = policy else {
            return Vec::new();
        };
        let guard = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<NodeName> = guard
            .iter()
            .filter(|(name, entry)| {
                !entry.handle.is_closed() && core_nodes.iter().any(|c| c == *name)
            })
            .map(|(name, _)| name.clone())
            .collect();
        out.sort();
        out
    }

    fn connected_peer_handles(&self) -> Vec<CorePeerHandle> {
        let guard = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .values()
            .filter(|e| !e.handle.is_closed())
            .map(|e| e.handle.clone())
            .collect()
    }

    fn cluster_members(&self) -> Vec<NodeName> {
        let local = self.local_name();
        let policy = self.topology();
        let direct_handles = self.connected_peer_handles();
        let mut set = BTreeSet::new();
        set.insert(local.clone());
        for h in &direct_handles {
            set.insert(h.peer_name.clone());
        }
        match policy {
            TopologyPolicy::FullMesh => {}
            TopologyPolicy::HubTier {
                role: HubRole::Core,
                ref core_nodes,
                ..
            } => {
                let live_cores: BTreeSet<NodeName> = core::iter::once(local.clone())
                    .chain(
                        direct_handles
                            .iter()
                            .map(|h| h.peer_name.clone())
                            .filter(|n| core_nodes.iter().any(|c| c == n)),
                    )
                    .collect();
                let hub = self.hub_state.lock().unwrap_or_else(|e| e.into_inner());
                for core_name in &live_cores {
                    if let Some((_, peers)) = hub.core_views.get(core_name) {
                        set.extend(peers.iter().cloned());
                    }
                }
            }
            TopologyPolicy::HubTier {
                role: HubRole::Worker,
                ref core_nodes,
                ..
            } => {
                let hub = self.hub_state.lock().unwrap_or_else(|e| e.into_inner());
                for h in &direct_handles {
                    if core_nodes.iter().any(|c| c == &h.peer_name)
                        && let Some(view) = hub.uplink_views.get(&h.peer_name)
                    {
                        set.extend(view.iter().cloned());
                    }
                }
            }
        }
        set.retain(|n| n == &local || !self.is_peer_blocked(n));
        set.into_iter().collect()
    }

    fn build_core_hub_snapshot(&self, bump_epoch: bool) -> Option<Vec<u8>> {
        let policy = self.topology();
        let TopologyPolicy::HubTier {
            role: HubRole::Core,
            ref core_nodes,
            ..
        } = policy
        else {
            return None;
        };
        let local = self.local_name();
        let direct_handles = self.connected_peer_handles();
        let direct_names: BTreeSet<NodeName> =
            direct_handles.iter().map(|h| h.peer_name.clone()).collect();

        let mut hub = self.hub_state.lock().unwrap_or_else(|e| e.into_inner());
        if bump_epoch || hub.epoch == 0 {
            hub.epoch = hub.epoch.saturating_add(1);
        }
        let epoch = hub.epoch;
        hub.core_views
            .insert(local.clone(), (epoch, direct_names.clone()));

        let live_cores: BTreeSet<NodeName> = core::iter::once(local.clone())
            .chain(
                direct_names
                    .iter()
                    .filter(|n| core_nodes.iter().any(|c| c == *n))
                    .cloned(),
            )
            .collect();
        let mut members_set: BTreeSet<NodeName> = live_cores.clone();
        let mut worker_owners: Vec<(NodeName, NodeName)> = Vec::new();
        for p in &direct_names {
            worker_owners.push((p.clone(), local.clone()));
        }
        for c in &live_cores {
            if let Some((_, c_peers)) = hub.core_views.get(c) {
                members_set.extend(c_peers.iter().cloned());
                if c != &local {
                    for p in c_peers {
                        if !core_nodes.iter().any(|cn| cn == p) {
                            worker_owners.push((p.clone(), c.clone()));
                        }
                    }
                }
            }
        }
        drop(hub);

        let members: Vec<NodeName> = members_set.into_iter().collect();
        encode_hub_membership_body(epoch, &members, &worker_owners)
    }

    fn sync_hub_membership_after_peer_change(&self) {
        let policy = self.topology();
        if !policy.is_hub_tier() {
            // Views and routes learned under an earlier `hub_tier` policy end
            // with it; re-entering the tier starts from fresh snapshots.
            {
                let mut hub = self.hub_state.lock().unwrap_or_else(|e| e.into_inner());
                hub.core_views.clear();
                hub.uplink_views.clear();
            }
            self.evict_unreachable_routed_peers();
            return;
        }
        if let Some(body) = self.build_core_hub_snapshot(true) {
            for h in self.connected_peer_handles() {
                let _ = self.enqueue_uncounted_or_close(
                    &h,
                    CorePeerCmd::RawRoutedFrames {
                        sender: SenderKey::Anonymous,
                        bodies: vec![body.clone()],
                    },
                );
            }
        }
        self.evict_unreachable_routed_peers();
    }

    fn on_hub_direct_peer_removed(&self, peer_name: &NodeName) {
        if !self.topology().is_hub_tier() {
            return;
        }
        {
            let mut hub = self.hub_state.lock().unwrap_or_else(|e| e.into_inner());
            hub.uplink_views.remove(peer_name);
        }
        self.sync_hub_membership_after_peer_change();
    }

    fn handle_inbound_hub_membership(&self, peer_name: &NodeName, body: &[u8]) -> bool {
        let Some(snap) = decode_hub_membership_body(body) else {
            return false;
        };
        let policy = self.topology();
        match policy {
            TopologyPolicy::FullMesh => true,
            TopologyPolicy::HubTier {
                role: HubRole::Core,
                ref core_nodes,
                ..
            } => {
                if !core_nodes.iter().any(|c| c == peer_name) {
                    return true;
                }
                let peer_direct: BTreeSet<NodeName> = snap
                    .worker_owners
                    .iter()
                    .filter(|(_, c)| c == peer_name)
                    .map(|(p, _)| p.clone())
                    .collect();
                let updated = {
                    let mut hub = self.hub_state.lock().unwrap_or_else(|e| e.into_inner());
                    let newer = hub
                        .core_views
                        .get(peer_name)
                        .is_none_or(|(old_ep, old_set)| {
                            snap.epoch > *old_ep
                                || (snap.epoch == *old_ep && *old_set != peer_direct)
                        });
                    if newer {
                        hub.core_views
                            .insert(peer_name.clone(), (snap.epoch, peer_direct));
                    }
                    newer
                };
                if updated && let Some(merged_body) = self.build_core_hub_snapshot(false) {
                    // Push updated cluster membership down to attached Worker spokes only (loop-free!).
                    for h in self.connected_peer_handles() {
                        if !core_nodes.iter().any(|c| c == &h.peer_name) {
                            let _ = self.enqueue_uncounted_or_close(
                                &h,
                                CorePeerCmd::RawRoutedFrames {
                                    sender: SenderKey::Anonymous,
                                    bodies: vec![merged_body.clone()],
                                },
                            );
                        }
                    }
                }
                self.evict_unreachable_routed_peers();
                true
            }
            TopologyPolicy::HubTier {
                role: HubRole::Worker,
                ref core_nodes,
                ..
            } => {
                if !core_nodes.iter().any(|c| c == peer_name) {
                    return true;
                }
                {
                    let mut hub = self.hub_state.lock().unwrap_or_else(|e| e.into_inner());
                    hub.uplink_views
                        .insert(peer_name.clone(), snap.members.into_iter().collect());
                }
                self.evict_unreachable_routed_peers();
                true
            }
        }
    }

    fn evict_unreachable_routed_peers(&self) {
        if self
            .routed_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
        {
            return;
        }
        let live: BTreeSet<NodeName> = self.cluster_members().into_iter().collect();
        let has_uplink = !self.connected_core_peers().is_empty();
        let evicted: Vec<(NodeName, CoreDistPeer)> = {
            let mut routed = self.routed_peers.lock().unwrap_or_else(|e| e.into_inner());
            let dead_keys: Vec<NodeName> = routed
                .keys()
                .filter(|k| !has_uplink || !live.contains(*k) || self.is_peer_blocked(k))
                .cloned()
                .collect();
            dead_keys
                .into_iter()
                .filter_map(|k| routed.remove(&k).map(|vp| (k, vp)))
                .collect()
        };
        for (dead_node, vpeer) in evicted {
            self.retire_routed_peer(&dead_node, vpeer);
        }
    }

    /// Ends an evicted routed peer's relations with `noconnection`. Runs
    /// outside the `routed_peers` lock.
    fn retire_routed_peer(&self, dead_node: &NodeName, mut vpeer: CoreDistPeer) {
        let _ = vpeer.on_nodedown(
            &self.dir,
            &self.atoms,
            Some(NodeDownReason::ConnectionClosed),
        );
        self.report_retired_monitors(&mut vpeer);
        self.fire_node_watches(dead_node);
    }

    /// Tears down the logical route to `dst`, so that everything it holds
    /// settles with `noconnection`, whichever relay carried it.
    fn tear_down_routed_peer(&self, dst: &NodeName) {
        let evicted = self
            .routed_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(dst);
        if let Some(vpeer) = evicted {
            self.retire_routed_peer(dst, vpeer);
        }
    }

    fn ensure_routed_peer_entry<'a>(
        &self,
        map: &'a mut BTreeMap<NodeName, CoreDistPeer>,
        peer: &NodeName,
        hint_slot: Option<NodeSlot>,
    ) -> &'a mut CoreDistPeer {
        let hinted = hint_slot.and_then(|s| {
            self.nodes
                .resolve(s)
                .filter(|(n, _)| n == peer.as_str())
                .map(|(_, cr)| (s, cr))
        });
        let entry = map.entry(peer.clone()).or_insert_with(|| {
            let creation = hinted.map_or(DEFAULT_STATIC_CREATION, |(_, cr)| cr);
            let mut vp = CoreDistPeer::new(
                self.vm_identity(),
                peer.as_str(),
                creation,
                core_default_dflags(true),
                &self.atoms,
                &self.nodes,
            );
            vp.disable_out_atom_cache = true;
            vp.framer.local_funs = self
                .local_funs
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            vp.export_stubs = self
                .export_stubs
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            vp
        });
        if let Some((slot, cr)) = hinted
            && entry.peer_creation != cr
        {
            entry.peer_creation = cr;
            entry.peer_slot = slot;
        }
        entry
    }

    fn route_inner_frames(
        &self,
        dst: &NodeName,
        sender_key_u64: u64,
        inner_frames: Vec<Vec<u8>>,
        admission: TxAdmission,
    ) -> Result<(), DistNodeError> {
        if inner_frames.is_empty() {
            return Ok(());
        }
        let (handle, sender) = self.routed_tx_target(dst, sender_key_u64)?;
        let cmd = self.routed_tx_command(dst, sender_key_u64, sender, &inner_frames)?;
        if admission == TxAdmission::Uncounted {
            self.enqueue_uncounted_or_close(&handle, cmd)
        } else {
            handle.enqueue_with(cmd, admission)
        }
    }

    fn routed_tx_target(
        &self,
        dst: &NodeName,
        sender_key_u64: u64,
    ) -> Result<(CorePeerHandle, SenderKey), DistNodeError> {
        if self.is_peer_blocked(dst) {
            return Err(DistNodeError::NotConnected { peer: dst.clone() });
        }
        let cores = self.connected_core_peers();
        let Some(relay_core) = select_hub_relay(sender_key_u64, dst, &cores) else {
            return Err(DistNodeError::NotConnected { peer: dst.clone() });
        };
        let handle = self
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(relay_core)
            .filter(|e| !e.handle.is_closed())
            .map(|e| e.handle.clone())
            .ok_or_else(|| DistNodeError::NotConnected { peer: dst.clone() })?;
        let sender = SenderKey::Routed {
            src_hash: hub_node_hash(self.local_name().as_str().as_bytes()),
            sender_key: sender_key_u64,
        };
        Ok((handle, sender))
    }

    fn routed_tx_command(
        &self,
        dst: &NodeName,
        sender_key_u64: u64,
        sender: SenderKey,
        inner_frames: &[Vec<u8>],
    ) -> Result<CorePeerCmd, DistNodeError> {
        let local = self.local_name();
        let bodies = inner_frames
            .iter()
            .map(|inner| {
                encode_hub_routed_body(
                    MAX_HUB_ROUTE_TTL,
                    local.as_str(),
                    self.local_creation(),
                    dst.as_str(),
                    sender_key_u64,
                    inner,
                )
                .ok_or(DistNodeError::CoreDist(CoreDistErr::Encode(
                    EtfEncodeErr::SystemLimit,
                )))
            })
            .collect::<Result<_, _>>()?;
        Ok(CorePeerCmd::RawRoutedFrames { sender, bodies })
    }

    fn with_routed_peer_tx<F>(
        &self,
        dst: &NodeName,
        hint_slot: Option<NodeSlot>,
        sender_key_u64: u64,
        admission: TxAdmission,
        f: F,
    ) -> Result<(), DistNodeError>
    where
        F: FnOnce(&mut CoreDistPeer) -> Result<(), CoreDistErr>,
    {
        self.routed_peer_tx(
            dst,
            RoutedEntry::Ensure(hint_slot),
            sender_key_u64,
            admission,
            f,
        )
    }

    fn routed_peer_tx<F>(
        &self,
        dst: &NodeName,
        entry: RoutedEntry,
        sender_key_u64: u64,
        admission: TxAdmission,
        f: F,
    ) -> Result<(), DistNodeError>
    where
        F: FnOnce(&mut CoreDistPeer) -> Result<(), CoreDistErr>,
    {
        // An exit with nothing to publish touches neither the peer nor the relay.
        if !self.routed_entry_ready(
            &self.routed_peers.lock().unwrap_or_else(|e| e.into_inner()),
            dst,
            entry,
        ) {
            return Ok(());
        }
        let (handle, sender) = self.routed_tx_target(dst, sender_key_u64)?;
        if handle.is_closed() {
            return Err(DistNodeError::NotConnected {
                peer: handle.peer_name.clone(),
            });
        }
        if admission == TxAdmission::Refuse {
            let queued = handle.tx_queued_bytes();
            if !core_node_can_admit_tx(queued, handle.max_tx_queue_bytes) {
                return Err(DistNodeError::TxQueueFull {
                    peer: handle.peer_name.clone(),
                    queued_bytes: queued,
                    max_bytes: handle.max_tx_queue_bytes,
                });
            }
        }

        let mut map = self.routed_peers.lock().unwrap_or_else(|e| e.into_inner());
        if !self.routed_entry_ready(&map, dst, entry) {
            return Ok(());
        }
        if handle.is_closed() {
            return Err(DistNodeError::NotConnected {
                peer: handle.peer_name.clone(),
            });
        }
        let queued = handle.tx_queued_bytes();
        if admission == TxAdmission::Refuse
            && !core_node_can_admit_tx(queued, handle.max_tx_queue_bytes)
        {
            return Err(DistNodeError::TxQueueFull {
                peer: handle.peer_name.clone(),
                queued_bytes: queued,
                max_bytes: handle.max_tx_queue_bytes,
            });
        }

        // Reserve a slot in the relay hop's `cmd_tx` BEFORE mutating the virtual
        // `CoreDistPeer`, and hold `routed_peers` through `permit.send(...)` so
        // frame encoding and channel enqueue are atomic and FIFO-ordered.
        let permit = match handle.cmd_tx.try_reserve() {
            Ok(permit) => permit,
            Err(mpsc::error::TrySendError::Closed(_)) => {
                return Err(DistNodeError::NotConnected {
                    peer: handle.peer_name.clone(),
                });
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                drop(map);
                if admission == TxAdmission::Uncounted {
                    self.close_peer_connection(&handle, CoreNodeDownCause::ConnectionClosed);
                    return Err(DistNodeError::PeerChannelUnavailable {
                        peer: handle.peer_name.clone(),
                    });
                }
                return Err(DistNodeError::TxQueueFull {
                    peer: handle.peer_name.clone(),
                    queued_bytes: queued,
                    max_bytes: handle.max_tx_queue_bytes,
                });
            }
        };

        let vp = match entry {
            RoutedEntry::Ensure(hint_slot) => {
                self.ensure_routed_peer_entry(&mut map, dst, hint_slot)
            }
            RoutedEntry::ExitRelations(_) => match map.get_mut(dst) {
                Some(vp) => vp,
                None => return Ok(()),
            },
        };
        f(vp)?;
        let mut frames = Vec::new();
        while let Some((_, body)) = vp.pop_next_wire_parts() {
            frames.push(body);
        }
        if frames.is_empty() {
            return Ok(());
        }
        let cmd = self.routed_tx_command(dst, sender_key_u64, sender, &frames)?;
        let est_bytes = if admission == TxAdmission::Uncounted {
            0
        } else {
            estimate_cmd_bytes(&cmd)
        };
        if est_bytes > 0 {
            handle
                .pending_cmd_bytes
                .fetch_add(est_bytes, Ordering::AcqRel);
        }
        permit.send(QueuedPeerCmd { est_bytes, cmd });
        Ok(())
    }

    /// Whether `entry` has a routed peer to work on: an exit needs the peer to
    /// exist, still holding relations of the dying process, so that an evicted
    /// peer is never revived by it.
    fn routed_entry_ready(
        &self,
        map: &BTreeMap<NodeName, CoreDistPeer>,
        dst: &NodeName,
        entry: RoutedEntry,
    ) -> bool {
        match entry {
            RoutedEntry::Ensure(_) => true,
            RoutedEntry::ExitRelations(pid) => {
                map.get(dst).is_some_and(|vp| vp.has_exit_relations(pid))
            }
        }
    }

    async fn with_routed_peer_tx_pending<F>(
        &self,
        dst: &NodeName,
        hint_slot: Option<NodeSlot>,
        sender_key_u64: u64,
        f: F,
    ) -> Result<(), DistNodeError>
    where
        F: FnOnce(&mut CoreDistPeer) -> Result<(), CoreDistErr>,
    {
        let (handle, sender) = self.routed_tx_target(dst, sender_key_u64)?;
        let disconnected = || DistNodeError::NotConnected {
            peer: handle.peer_name.clone(),
        };
        // Await capacity before locking `routed_peers` so task cancellation
        // while backpressured leaves the virtual `CoreDistPeer` untouched.
        let permit = handle.cmd_tx.reserve().await.map_err(|_| disconnected())?;
        let mut map = self.routed_peers.lock().unwrap_or_else(|e| e.into_inner());
        if handle.is_closed() {
            return Err(disconnected());
        }
        let vp = self.ensure_routed_peer_entry(&mut map, dst, hint_slot);
        f(vp)?;
        let mut frames = Vec::new();
        while let Some((_, body)) = vp.pop_next_wire_parts() {
            frames.push(body);
        }
        if frames.is_empty() {
            return Ok(());
        }
        let cmd = self.routed_tx_command(dst, sender_key_u64, sender, &frames)?;
        let est_bytes = estimate_cmd_bytes(&cmd);
        handle
            .pending_cmd_bytes
            .fetch_add(est_bytes, Ordering::AcqRel);
        permit.send(QueuedPeerCmd { est_bytes, cmd });
        Ok(())
    }

    fn forward_hub_routed_on_core(
        &self,
        from_peer: &NodeName,
        raw_body: &[u8],
    ) -> Result<(), CoreNodeDownCause> {
        let Some(env) = decode_hub_routed_body(raw_body) else {
            return Err(CoreNodeDownCause::BadFrame);
        };
        let policy = self.topology();
        if !policy.is_core_node(from_peer) && env.src_node != from_peer.as_str() {
            return Err(CoreNodeDownCause::BadFrame);
        }
        let Ok(dst_node) = NodeName::parse(env.dst_node) else {
            return Err(CoreNodeDownCause::BadFrame);
        };
        if self.is_peer_blocked(from_peer) || self.is_peer_blocked(&dst_node) {
            return Ok(());
        }
        if let Ok(src_node) = NodeName::parse(env.src_node)
            && (self.is_peer_blocked(&src_node) || self.is_relay_pair_blocked(&src_node, &dst_node))
        {
            return Ok(());
        }
        let Some(forwarded) = decrement_hub_routed_body_ttl(raw_body) else {
            return Ok(());
        };
        let src_hash = hub_node_hash(env.src_node.as_bytes());
        let sender = SenderKey::Routed {
            src_hash,
            sender_key: env.sender_key,
        };

        // 1. Direct attached destination (`Core -> Worker` or `Core -> Core`).
        let direct_dst = {
            let guard = self.peers.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .get(&dst_node)
                .filter(|e| !e.handle.is_closed())
                .map(|e| e.handle.clone())
        };
        if let Some(handle) = direct_dst {
            self.relay_routed_frame(&handle, sender, forwarded);
            return Ok(());
        }

        // 2. Multi-core hop (`Worker -> Core 1 -> Core 2 -> Worker`) when `worker_fanout_k < C`.
        let owner_cores: Vec<NodeName> = {
            let hub = self.hub_state.lock().unwrap_or_else(|e| e.into_inner());
            let peers = self.peers.lock().unwrap_or_else(|e| e.into_inner());
            hub.core_views
                .iter()
                .filter(|(core_name, (_, attached))| {
                    attached.contains(&dst_node)
                        && peers.get(*core_name).is_some_and(|e| !e.handle.is_closed())
                })
                .map(|(core_name, _)| core_name.clone())
                .collect()
        };
        if let Some(next_core) = select_hub_relay(env.sender_key, &dst_node, &owner_cores) {
            let next_handle = {
                let guard = self.peers.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .get(next_core)
                    .filter(|e| !e.handle.is_closed())
                    .map(|e| e.handle.clone())
            };
            if let Some(h) = next_handle {
                self.relay_routed_frame(&h, sender, forwarded);
            }
        }
        Ok(())
    }

    /// Relays a routed frame onto its next hop. A hop whose command queue is full
    /// is closed rather than skipped: a distribution channel delivers in order or
    /// breaks, and the break reaches links and monitors as a `nodedown`.
    fn relay_routed_frame(&self, hop: &CorePeerHandle, sender: SenderKey, body: Vec<u8>) {
        let cmd = CorePeerCmd::RawRoutedFrames {
            sender,
            bodies: vec![body],
        };
        let _ = self.enqueue_uncounted_or_close(hop, cmd);
    }

    /// Queues uncounted signal traffic (exits, replies, relayed frames), which has
    /// no sender to suspend. When the connection's command queue is full it is
    /// closed instead, so a signal is never lost while the stream carries on.
    fn enqueue_uncounted_or_close(
        &self,
        handle: &CorePeerHandle,
        cmd: CorePeerCmd,
    ) -> Result<(), DistNodeError> {
        let result = handle.enqueue_with(cmd, TxAdmission::Uncounted);
        if let Err(DistNodeError::PeerChannelUnavailable { .. }) = result {
            self.close_peer_connection(handle, CoreNodeDownCause::ConnectionClosed);
        }
        result
    }

    /// Closes `handle`'s connection from synchronous code. Later sends to it fail
    /// at once, and its task reports the `nodedown` with `cause` as it exits.
    fn close_peer_connection(&self, handle: &CorePeerHandle, cause: CoreNodeDownCause) {
        handle.closed.store(true, Ordering::Release);
        let shutdown = self
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&handle.peer_name)
            .filter(|entry| entry.handle.connection_id == handle.connection_id)
            .and_then(|entry| entry.shutdown.clone());
        if let Some(signal) = shutdown {
            signal.request(Some(cause));
        }
    }
}

// ============================================================================
// CoreDreamNode
// ============================================================================

/// Zero-AST Erlang distribution node coordinator (wrapped by `TestNode` in `dreamvm-test`).
pub struct CoreDreamNode {
    shared: Arc<CoreSharedState>,
    epmd_addr: SocketAddr,
    erl_dist_port: Option<u16>,
    #[cfg(feature = "tls")]
    tls: Option<NodeTlsConfig>,
    #[cfg(feature = "quic")]
    quic: Option<NodeQuicConfig>,
    connect_timeout: Duration,
    handshake_timeout: Duration,
    listener: RwLock<Option<Arc<TcpListener>>>,
    #[cfg(feature = "quic")]
    quic_listener:
        RwLock<Option<Arc<tokio::sync::Mutex<erly_dist::tokio::quic::QuicDistListenerNoEpmd>>>>,
    #[cfg(feature = "quic")]
    /// Reusable QUIC client endpoints, one per address family (`[IPv4, IPv6]`):
    /// an endpoint bound to one family cannot reach the other.
    quic_client_endpoint: Mutex<[Option<erly_dist::tokio::quic::QuicClientEndpoint>; 2]>,
    listen_addr: RwLock<Option<SocketAddr>>,
    epmd_reg: Mutex<Option<EpmdRegistration>>,
}

impl CoreDreamNode {
    /// Creates an idle [`CoreDreamNode`] bound to `atoms`, `nodes`, and `dir`.
    ///
    /// Performs no network I/O until [`listen`](Self::listen) or
    /// [`connect_node`](Self::connect_node) is called.
    ///
    /// # Errors
    /// Returns [`DistNodeError::InvalidConfig`] if `default_cookie` contains NUL bytes.
    pub fn start(
        local_name: NodeName,
        default_cookie: impl Into<String>,
        atoms: Arc<AtomTable>,
        nodes: Arc<NodeIdentityTable>,
        dir: Arc<PidSlotDirectory>,
    ) -> Result<Self, DistNodeError> {
        let cookie = default_cookie.into();
        if cookie.as_bytes().contains(&0) {
            return Err(DistNodeError::InvalidConfig(
                "cookie must not contain NUL bytes".to_owned(),
            ));
        }
        let dist_buf_busy_limit = dir.dist_buf_busy_limit();
        let shared = Arc::new(CoreSharedState {
            identity: RwLock::new(LocalIdentity {
                name: local_name,
                creation: DEFAULT_STATIC_CREATION,
                awaiting_name: false,
            }),
            topology: RwLock::new(TopologyPolicy::FullMesh),
            hub_state: Mutex::new(HubMembershipState::default()),
            routed_peers: Mutex::new(BTreeMap::new()),
            dynamic_name: AtomicBool::new(false),
            name_assigned: std::sync::RwLock::new(None),
            monitors_retired: std::sync::RwLock::new(None),
            visible: AtomicBool::new(true),
            shutting_down: AtomicBool::new(false),
            atoms,
            nodes,
            dir,
            cookies: RwLock::new(CoreCookieTable::new(cookie)),
            peers: Mutex::new(BTreeMap::new()),
            pending_outbound_dials: Mutex::new(BTreeMap::new()),
            active_inbound_handshakes: Mutex::new(BTreeMap::new()),
            connect_attempts: Mutex::new(BTreeMap::new()),
            next_dial_id: AtomicU64::new(1),
            peer_admitted_notify: Notify::new(),
            known_nodes: Mutex::new(BTreeSet::new()),
            subscribers: Mutex::new(CoreSubscriberRegistry::default()),
            events: Mutex::new(VecDeque::new()),
            next_conn_id: AtomicU64::new(1),
            tick_config: watch::Sender::new(TickConfig {
                net_ticktime: DEFAULT_NET_TICKTIME,
                tick_intensity: DEFAULT_TICK_INTENSITY,
            }),
            max_tx_queue_bytes: AtomicUsize::new(dist_buf_busy_limit),
            auto_spawn_beam_actors: AtomicBool::new(false),
            local_funs: std::sync::RwLock::new(None),
            literals: std::sync::RwLock::new(None),
            export_stubs: std::sync::RwLock::new(None),
            cookie_resolver: RwLock::new(None),
            peer_resolver: RwLock::new(None),
            system_logger: std::sync::RwLock::new(None),
            has_link_faults: AtomicBool::new(false),
            link_faults: Mutex::new(crate::link_fault::LinkFaultController::default()),
            blocked_peers: Mutex::new(HashSet::new()),
            blocked_relay_pairs: Mutex::new(HashSet::new()),
        });
        Ok(Self {
            shared,
            epmd_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 4369)),
            erl_dist_port: None,
            #[cfg(feature = "tls")]
            tls: None,
            #[cfg(feature = "quic")]
            quic: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            listener: RwLock::new(None),
            #[cfg(feature = "quic")]
            quic_listener: RwLock::new(None),
            #[cfg(feature = "quic")]
            quic_client_endpoint: Mutex::new([None, None]),
            listen_addr: RwLock::new(None),
            epmd_reg: Mutex::new(None),
        })
    }

    /// Configures a non-default EPMD daemon address.
    #[must_use]
    pub fn with_epmd(mut self, epmd_addr: SocketAddr) -> Self {
        self.epmd_addr = epmd_addr;
        self
    }

    /// Configures visible (`true`) or hidden (`false`) distribution mode.
    #[must_use]
    pub fn with_visibility(self, visible: bool) -> Self {
        self.shared.visible.store(visible, Ordering::Release);
        self
    }

    /// Returns whether this node advertises `DFlag::Published` (`visible`).
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.shared.is_visible()
    }

    /// Configures TLS distribution (`inet_tls_dist`) for both inbound and outbound links.
    #[cfg(feature = "tls")]
    #[must_use]
    pub fn with_tls(mut self, tls: NodeTlsConfig) -> Self {
        self.tls = Some(tls);
        self
    }

    /// Configures multi-stream QUIC distribution (`inet_quic_dist`) for both inbound
    /// and outbound links.
    #[cfg(feature = "quic")]
    #[must_use]
    pub fn with_quic(mut self, quic: NodeQuicConfig) -> Self {
        self.quic = Some(quic);
        self
    }

    /// Returns multi-stream QUIC transport statistics for `peer` when connected over QUIC.
    #[cfg(feature = "quic")]
    #[must_use]
    pub fn peer_quic_stats(&self, peer: &NodeName) -> Option<QuicDistStats> {
        self.peer_handle(peer).and_then(|h| h.quic_stats())
    }

    /// Configures `net_ticktime` (default `60s`).
    #[must_use]
    pub fn with_net_ticktime(self, net_ticktime: Duration) -> Self {
        self.set_net_ticktime(net_ticktime);
        self
    }

    /// Configures `tick_intensity` (default `4`), the number of keepalive ticks
    /// per `net_ticktime`. Values below `1` are raised to `1`.
    #[must_use]
    pub fn with_tick_intensity(self, tick_intensity: u32) -> Self {
        self.shared
            .tick_config
            .send_modify(|tick| tick.tick_intensity = tick_intensity.max(1));
        self
    }

    /// Configures bounded per-peer outbound backpressure (`max_tx_queue_bytes`,
    /// by default the directory's `dist_buf_busy_limit`). Values below `1024`
    /// bytes are raised to `1024`.
    #[must_use]
    pub fn with_max_tx_queue_bytes(self, max_bytes: usize) -> Self {
        self.shared
            .max_tx_queue_bytes
            .store(max_bytes.max(1024), Ordering::Release);
        self
    }

    /// Configures fixed-port EPMD bypass (`ERL_DIST_PORT` semantics).
    #[must_use]
    pub fn with_erl_dist_port(mut self, port: u16) -> Self {
        self.erl_dist_port = Some(port);
        self
    }

    /// Configures connect and handshake deadlines.
    #[must_use]
    pub fn with_timeouts(mut self, connect: Duration, handshake: Duration) -> Self {
        self.connect_timeout = connect;
        self.handshake_timeout = handshake;
        self
    }

    /// Configures the cluster [`TopologyPolicy`] (`full_mesh` default or `hub_tier`).
    #[must_use]
    pub fn with_topology(self, topology: TopologyPolicy) -> Self {
        self.set_topology(topology);
        self
    }

    /// Updates the cluster [`TopologyPolicy`] (`full_mesh` or `hub_tier`).
    pub fn set_topology(&self, topology: TopologyPolicy) {
        *self
            .shared
            .topology
            .write()
            .unwrap_or_else(|e| e.into_inner()) = topology;
        self.shared.sync_hub_membership_after_peer_change();
    }

    /// Returns the active [`TopologyPolicy`].
    #[must_use]
    pub fn topology(&self) -> TopologyPolicy {
        self.shared.topology()
    }

    /// Returns `true` when traffic to `peer` routes via a `Core` relay under `hub_tier`.
    #[must_use]
    pub fn should_route_via_core(&self, peer: &NodeName) -> bool {
        self.shared.should_route_via_core(peer)
    }

    /// Returns `true` when at least one declared `Core` uplink is currently connected.
    #[must_use]
    pub fn has_connected_core_uplink(&self) -> bool {
        !self.shared.connected_core_peers().is_empty()
    }

    /// Returns the full cluster membership view (`dreamvm_cluster:members/0`), including
    /// `hub_tier` edge `Worker`s reachable via `Core` relays without direct Worker sockets.
    #[must_use]
    pub fn cluster_members(&self) -> Vec<NodeName> {
        self.shared.cluster_members()
    }

    /// Deterministically selects up to `worker_fanout_k` `Core` uplinks for this `Worker` node.
    #[must_use]
    pub fn selected_core_uplinks(&self) -> Vec<NodeName> {
        match self.shared.topology() {
            TopologyPolicy::HubTier {
                role: HubRole::Worker,
                core_nodes,
                worker_fanout_k,
            } => select_worker_core_uplinks(&self.local_name(), &core_nodes, worker_fanout_k),
            TopologyPolicy::HubTier {
                role: HubRole::Core,
                core_nodes,
                ..
            } => core_nodes
                .into_iter()
                .filter(|c| c != &self.local_name())
                .collect(),
            TopologyPolicy::FullMesh => Vec::new(),
        }
    }

    /// Dials configured `hub_tier` uplinks (`<= worker_fanout_k` `Core` nodes on a `Worker`,
    /// or peer `Core` nodes on a `Core`), returning how many uplinks are connected.
    ///
    /// # Errors
    /// Returns the last [`DistNodeError`] if zero uplinks could be connected.
    pub async fn connect_topology_uplinks(&self) -> Result<usize, DistNodeError> {
        let targets = self.selected_core_uplinks();
        if targets.is_empty() {
            return Ok(0);
        }
        let mut connected = 0usize;
        let mut last_err = None;
        for core_peer in &targets {
            match self.connect_node(core_peer).await {
                Ok(true) => connected += 1,
                Ok(false) => {}
                Err(e) => last_err = Some(e),
            }
        }
        if connected == 0
            && let Some(err) = last_err
        {
            return Err(err);
        }
        Ok(connected)
    }

    /// Suspends `pid` on its direct or relay connection to `peer` while it is
    /// busy. The connection resumes it with `PollHome` once it drains or goes down.
    pub(crate) fn suspend_if_busy(&self, peer: &NodeName, pid: RawWord) -> bool {
        self.sender_tx_handle(peer, pid)
            .is_some_and(|handle| handle.suspend_if_busy(pid))
    }

    /// Whether the direct or relay connection from `pid` to `peer` is busy.
    pub(crate) fn is_busy(&self, peer: &NodeName, pid: RawWord) -> bool {
        self.sender_tx_handle(peer, pid)
            .is_some_and(|handle| handle.is_busy())
    }

    /// Registers a connection to `peer` whose command queue holds `capacity`
    /// commands and has no task applying them. Dropping the returned receiver ends
    /// the connection as a cancelled peer task does.
    #[cfg(test)]
    pub(crate) fn insert_test_peer(
        &self,
        peer: NodeName,
        capacity: usize,
    ) -> mpsc::Receiver<QueuedPeerCmd> {
        let (cmd_tx, cmd_rx) = mpsc::channel(capacity);
        let handle = CorePeerHandle {
            peer_name: peer.clone(),
            connection_id: 1,
            peer_slot: NodeSlot(1),
            peer_creation: 4,
            direction: CorePeerDirection::Outbound,
            visible: true,
            negotiated_dflags: DFlags::default(),
            max_tx_queue_bytes: usize::MAX,
            wire_tx_bytes: Arc::default(),
            pending_cmd_bytes: Arc::default(),
            closed: Arc::default(),
            cmd_tx,
            busy_senders: Arc::default(),
            #[cfg(feature = "quic")]
            quic_stats: None,
        };
        self.shared
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                peer,
                PeerPoolEntry {
                    handle,
                    shutdown: None,
                    task: None,
                },
            );
        cmd_rx
    }

    /// Has a peer name this dynamic node, as its handshake does.
    #[cfg(test)]
    pub(crate) fn name_dynamic_node_for_test(&self, name: NodeName, creation: u32) -> bool {
        self.shared.name_dynamic_node(name, creation)
    }

    /// Applies one queued command to `core_peer`, as the connection's task does.
    #[cfg(test)]
    pub(crate) fn apply_test_cmd(
        &self,
        core_peer: &mut CoreDistPeer,
        queued: QueuedPeerCmd,
    ) -> Result<(), CoreDistErr> {
        apply_peer_cmd(&self.shared, core_peer, queued.cmd)
    }

    #[cfg(test)]
    pub(crate) fn insert_busy_test_peer(&self, peer: NodeName) -> impl std::any::Any {
        let cmd_rx = self.insert_test_peer(peer.clone(), 1);
        self.peer_handle(&peer)
            .expect("the test peer is registered")
            .enqueue_with(
                CorePeerCmd::RawRoutedFrames {
                    sender: SenderKey::Anonymous,
                    bodies: vec![vec![]],
                },
                TxAdmission::Admit,
            )
            .expect("fill 1-slot test channel");
        cmd_rx
    }

    fn sender_tx_handle(&self, peer: &NodeName, pid: RawWord) -> Option<CorePeerHandle> {
        self.peer_handle(peer).or_else(|| {
            if !self.should_route_via_core(peer) {
                return None;
            }
            self.shared
                .routed_tx_target(peer, pid.0)
                .ok()
                .map(|(handle, _)| handle)
        })
    }

    /// Local node name.
    #[must_use]
    pub fn local_name(&self) -> NodeName {
        self.shared.local_name()
    }

    /// Makes this a dynamic node, as OTP's `net_kernel:start([undefined, ...])`
    /// does: hidden, with creation 0 and its node name `undefined@Host` until the
    /// first peer it connects to names it (`DFLAG_NAME_ME`). The host is the one
    /// this node was created with.
    #[must_use]
    pub fn with_dynamic_name(self) -> Self {
        self.shared.dynamic_name.store(true, Ordering::Release);
        {
            let mut identity = self
                .shared
                .identity
                .write()
                .unwrap_or_else(|e| e.into_inner());
            identity.creation = 0;
            identity.awaiting_name = true;
        }
        self.with_visibility(false)
    }

    /// Whether this dynamic node still waits for a peer to name it.
    #[must_use]
    pub fn awaits_dynamic_name(&self) -> bool {
        self.shared.local_identity().awaiting_name
    }

    /// Tells `listener` the name and creation a peer assigns to this dynamic
    /// node, before the naming connection carries any signal, and the identity
    /// a dial finds missing from the node table. The listener also records them
    /// in the node table, which the node does itself without one.
    pub fn set_name_assigned_listener(&self, listener: NameAssignedFn) {
        *self
            .shared
            .name_assigned
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(listener);
    }

    /// Tells `listener` which outbound monitor references peers end on their own
    /// (a `DOWN` from the target, or the connection going down). A reference the
    /// local side demonitors is not reported.
    pub fn set_monitors_retired_listener(&self, listener: MonitorsRetiredFn) {
        *self
            .shared
            .monitors_retired
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(listener);
    }

    /// Current node incarnation `creation`.
    #[must_use]
    pub fn creation(&self) -> u32 {
        self.shared.local_creation()
    }

    /// Current [`VmIdentity`] snapshot for zero-AST ETF encoding/decoding.
    #[must_use]
    pub fn vm_identity(&self) -> VmIdentity {
        self.shared.vm_identity()
    }

    /// Shared [`AtomTable`].
    #[must_use]
    pub fn atoms(&self) -> &Arc<AtomTable> {
        &self.shared.atoms
    }

    /// Shared [`NodeIdentityTable`].
    #[must_use]
    pub fn nodes_table(&self) -> &Arc<NodeIdentityTable> {
        &self.shared.nodes
    }

    /// Shared [`PidSlotDirectory`].
    #[must_use]
    pub fn dir(&self) -> &Arc<PidSlotDirectory> {
        &self.shared.dir
    }

    /// Updates the default cookie used for future handshakes.
    pub fn set_default_cookie(&self, cookie: impl Into<String>) {
        // Convert before locking: `Into` is caller code and must not run
        // under the credential lock.
        let cookie = cookie.into();
        self.shared
            .cookies
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .default_cookie = cookie;
    }

    /// Sets a per-peer cookie override for `peer`.
    pub fn set_peer_cookie(&self, peer: &NodeName, cookie: impl Into<String>) {
        let cookie = cookie.into();
        self.shared
            .cookies
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .per_peer
            .insert(peer.clone(), cookie);
    }

    /// Resolves the cookie configured for `peer`.
    #[must_use]
    pub fn cookie_for(&self, peer: &NodeName) -> String {
        self.shared
            .cookies
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .cookie_for(peer)
    }

    /// Returns the local node's default cookie.
    #[must_use]
    pub fn default_cookie(&self) -> String {
        self.shared
            .cookies
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .default_cookie
            .clone()
    }

    /// Returns the currently configured `net_ticktime`.
    #[must_use]
    pub fn net_ticktime(&self) -> Duration {
        self.shared.tick_config.borrow().net_ticktime
    }

    /// Lets the node send emulator reports, such as a refused inbound spawn, to the
    /// VM's system logger.
    pub fn set_system_logger(&self, resolver: SystemLoggerFn) {
        *self
            .shared
            .system_logger
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(resolver);
    }

    /// Tells `monitor_nodes` subscribers that this node became distributed:
    /// `{nodeup, ThisNode, Info}` as a visible node with an undefined connection id
    /// (`send_nodes_mon_msgs` in `erts/emulator/beam/dist.c:5039`).
    pub fn notify_local_nodeup(&self) {
        self.shared
            .notify_nodeup(&self.shared.local_name(), true, LOCAL_NODE_CONNECTION_ID);
    }

    /// Tells `monitor_nodes` subscribers that this node stopped being distributed,
    /// with reason `net_kernel_terminated` (`set_node_not_alive`, `dist.c:864`).
    pub fn notify_local_nodedown(&self) {
        self.shared.notify_nodedown(
            &self.shared.local_name(),
            true,
            LOCAL_NODE_CONNECTION_ID,
            CoreNodeDownCause::NetKernelTerminated,
        );
    }

    /// Lets connections encode local funs, which need the defining module's lambda
    /// metadata from the VM's code server (`NEW_FUN_EXT`). Without a resolver such a
    /// term cannot cross the wire.
    pub fn set_local_fun_resolver(
        &self,
        resolver: dreamvm_core_heap::etf_wire::SharedLocalFunResolver,
    ) {
        *self
            .shared
            .local_funs
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(resolver);
    }

    /// Attaches the VM's global literal-pool snapshot resolver (`CodeServer::global_literals`)
    /// so temporary `RegionOwner`s on inbound `DOP_SPAWN_REQUEST` paths resolve `SPACE_LITERAL`
    /// subterms and captured closure environments cleanly.
    pub fn set_literal_resolver(
        &self,
        resolver: Arc<dyn Fn() -> dreamvm_core_heap::literal_pool::LiteralSnapshot + Send + Sync>,
    ) {
        *self
            .shared
            .literals
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(resolver);
    }

    /// Lets connections record each received external fun in the VM's export table: a
    /// decoded `fun M:F/A` makes its export stub, which the next code change activates
    /// (`erts_export_get_or_make_stub`).
    pub fn set_export_stub_maker(&self, maker: dreamvm_core_heap::etf_wire::SharedExportStubMaker) {
        *self
            .shared
            .export_stubs
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(maker);
    }

    /// Asks `resolver` for the cookie of every handshake from now on, as OTP's
    /// `net_kernel` asks `auth:get_cookie(Node)` right before each one. Without a
    /// resolver, or when it answers `None`, the node's own cookie table applies.
    pub fn set_cookie_resolver(&self, resolver: Arc<dyn CoreCookieResolver>) {
        *self
            .shared
            .cookie_resolver
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(resolver);
    }

    /// Resolves every later dial's peer address through `resolver`, as OTP's
    /// `inet_tcp_dist` setup asks the `epmd_module`, instead of this node's EPMD.
    pub fn set_peer_resolver(&self, resolver: Arc<dyn CorePeerResolver>) {
        *self
            .shared
            .peer_resolver
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(resolver);
    }

    /// Enables automatic execution of inbound `DOP_SPAWN_REQUEST` packets (`erpc:call`, `rpc:call`,
    /// `erlang:spawn_request`) directly on [`PidSlotDirectory`].
    pub fn enable_auto_beam_spawn(&self) {
        self.shared
            .auto_spawn_beam_actors
            .store(true, Ordering::Release);
    }

    /// Returns the bound listen address if [`listen`](Self::listen) succeeded.
    #[must_use]
    pub fn listen_addr(&self) -> Option<SocketAddr> {
        *self.listen_addr.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Returns `true` if `peer` is currently connected.
    #[must_use]
    pub fn is_connected(&self, peer: &NodeName) -> bool {
        let guard = self.shared.peers.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(peer).is_some_and(|e| !e.handle.is_closed())
    }

    /// The connection id of a live connection to `peer` (`nodes/2`'s `connection_id`).
    #[must_use]
    pub fn peer_connection_id(&self, peer: &NodeName) -> Option<u64> {
        let guard = self.shared.peers.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get(peer)
            .filter(|e| !e.handle.is_closed())
            .map(|e| e.handle.connection_id)
    }

    /// Number of connected peers.
    #[must_use]
    pub fn connection_count(&self) -> usize {
        self.shared
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|e| !e.handle.is_closed())
            .count()
    }

    /// Returns a cloned [`CorePeerHandle`] for `peer` if connected.
    #[must_use]
    pub fn peer_handle(&self, peer: &NodeName) -> Option<CorePeerHandle> {
        self.shared
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(peer)
            .filter(|e| !e.handle.is_closed())
            .map(|e| e.handle.clone())
    }

    /// Enumerates nodes matching `kind`, mirroring OTP `erlang:nodes/0,1`.
    #[must_use]
    pub fn nodes(&self, kind: NodeVisibility) -> Vec<NodeName> {
        self.nodes_list(&[kind])
    }

    /// Enumerates the deduplicated union of `kinds` in OTP `erlang:nodes/1` category order
    /// (`disconnected_known -> hidden -> visible -> this`).
    #[must_use]
    pub fn nodes_list(&self, kinds: &[NodeVisibility]) -> Vec<NodeName> {
        if kinds.is_empty() {
            return Vec::new();
        }
        let mut want_visible = false;
        let mut want_hidden = false;
        let mut want_this = false;
        let mut want_known = false;
        for kind in kinds {
            match kind {
                NodeVisibility::Visible => want_visible = true,
                NodeVisibility::Hidden => want_hidden = true,
                NodeVisibility::Connected => {
                    want_visible = true;
                    want_hidden = true;
                }
                NodeVisibility::This => want_this = true,
                NodeVisibility::Known => {
                    want_known = true;
                    want_hidden = true;
                    want_visible = true;
                    want_this = true;
                }
            }
        }

        let (connected_hidden, connected_visible): (Vec<NodeName>, Vec<NodeName>) = {
            let guard = self.shared.peers.lock().unwrap_or_else(|e| e.into_inner());
            let mut hid = Vec::new();
            let mut vis = Vec::new();
            for (name, entry) in guard.iter() {
                if entry.handle.is_closed() {
                    continue;
                }
                if entry.handle.visible {
                    vis.push(name.clone());
                } else {
                    hid.push(name.clone());
                }
            }
            (hid, vis)
        };

        let mut out = Vec::new();
        if want_known {
            let mut known_set = self
                .shared
                .known_nodes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            {
                let subs = self
                    .shared
                    .subscribers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                for (_, monitored_node) in subs.monitor_node.keys() {
                    known_set.insert(monitored_node.clone());
                }
            }
            for n in &connected_hidden {
                known_set.remove(n);
            }
            for n in &connected_visible {
                known_set.remove(n);
            }
            known_set.remove(&self.shared.local_name());
            out.extend(known_set);
        }
        if want_hidden {
            out.extend(connected_hidden);
        }
        if want_visible {
            out.extend(connected_visible);
        }
        if want_this {
            out.push(self.shared.local_name().clone());
        }
        out
    }

    /// Drains retained non-delivery [`CoreNodeEvent`]s.
    pub fn drain_events(&self) -> Vec<CoreNodeEvent> {
        let mut guard = self.shared.events.lock().unwrap_or_else(|e| e.into_inner());
        guard.drain(..).collect()
    }

    /// Closes the inbound TCP/TLS/QUIC listener and drops any held EPMD registration while
    /// keeping existing established peer connections alive.
    pub fn stop_listening(&self) {
        let _ = self
            .listener
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        #[cfg(feature = "quic")]
        {
            let _ = self
                .quic_listener
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .take();
        }
        let _ = self
            .listen_addr
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let _ = self
            .epmd_reg
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    /// Installs or clears an inbound message fault mode for frames arriving from `from`.
    pub fn set_link_fault(&self, from: NodeName, mode: Option<crate::link_fault::LinkFaultMode>) {
        let mut guard = self
            .shared
            .link_faults
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match mode {
            Some(fault) => guard.set(from, fault),
            None => guard.clear(&from),
        }
        self.shared
            .has_link_faults
            .store(!guard.is_empty(), Ordering::Release);
    }

    /// Drops the next `count` application messages arriving from `from`.
    pub fn drop_messages(&self, from: &NodeName, count: usize) {
        self.set_link_fault(
            from.clone(),
            Some(crate::link_fault::LinkFaultMode::Drop { remaining: count }),
        );
    }

    /// Delivers the next `count` application messages arriving from `from` twice.
    pub fn duplicate_messages(&self, from: &NodeName, count: usize) {
        self.set_link_fault(
            from.clone(),
            Some(crate::link_fault::LinkFaultMode::Duplicate { remaining: count }),
        );
    }

    /// Buffers inbound application messages from `from` in groups of `window` and
    /// releases each group in reverse order.
    pub fn reorder_messages(&self, from: &NodeName, window: usize) {
        self.set_link_fault(
            from.clone(),
            Some(crate::link_fault::LinkFaultMode::Reorder {
                window,
                buffer: Vec::new(),
            }),
        );
    }

    /// Removes any inbound message fault installed for `from`.
    pub fn clear_link_fault(&self, from: &NodeName) {
        self.set_link_fault(from.clone(), None);
    }

    /// Updates `net_ticktime` on future and live peer connections.
    ///
    /// QUIC connections accept a tick intensity of `4..=1000` (a configured
    /// intensity outside it is clamped) and a tick interval
    /// (`net_ticktime / tick_intensity`) of at least 1 ms. A value outside that
    /// range leaves live QUIC connections on their current timing and makes new
    /// QUIC connections fail with [`DistNodeError::InvalidConfig`].
    pub fn set_net_ticktime(&self, net_ticktime: Duration) {
        self.shared.tick_config.send_if_modified(|tick| {
            let changed = tick.net_ticktime != net_ticktime;
            tick.net_ticktime = net_ticktime;
            changed
        });
    }

    /// Accepts on `listener`, which the caller bound, under `creation`, the creation
    /// the node's registrar assigned. This is the shape of OTP's `inet_tcp_dist`
    /// listen: the `epmd_module` registers the name and its answer names the node,
    /// so this node does not contact EPMD. Must run inside a Tokio runtime.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if already listening or `listener` cannot be adopted.
    pub fn adopt_listener(
        &self,
        listener: std::net::TcpListener,
        creation: u32,
    ) -> Result<SocketAddr, DistNodeError> {
        let mut slot = self.listener.write().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return Err(DistNodeError::AlreadyListening);
        }
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;
        let tcp_listener = TcpListener::from_std(listener)?;
        self.shared.shutting_down.store(false, Ordering::Release);
        self.shared.set_local_creation(creation);
        self.shared
            .nodes
            .set_local(self.shared.local_name().as_str(), creation);
        *self.listen_addr.write().unwrap_or_else(|e| e.into_inner()) = Some(local_addr);
        *slot = Some(Arc::new(tcp_listener));
        Ok(local_addr)
    }

    fn has_bound_listener(&self) -> bool {
        let has_tcp = self
            .listener
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        #[cfg(feature = "quic")]
        if self
            .quic_listener
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
        {
            return true;
        }
        has_tcp
    }

    /// Binds the distribution TCP, TLS, or QUIC listener and registers with EPMD unless
    /// `erl_dist_port` bypass is configured.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if already listening, socket bind fails, or EPMD registration fails.
    pub async fn listen(&self, bind_addr: SocketAddr) -> Result<SocketAddr, DistNodeError> {
        if self.has_bound_listener() {
            return Err(DistNodeError::AlreadyListening);
        }
        self.shared.shutting_down.store(false, Ordering::Release);
        let target_addr = match self.erl_dist_port {
            Some(port) => SocketAddr::new(bind_addr.ip(), port),
            None => bind_addr,
        };

        #[cfg(feature = "quic")]
        if let Some(ref quic_cfg) = self.quic {
            return self.listen_quic(target_addr, quic_cfg).await;
        }

        let tcp_listener = TcpListener::bind(target_addr).await?;
        let local_addr = tcp_listener.local_addr()?;

        if self.erl_dist_port.is_none() {
            let epmd = EpmdClient::new(self.epmd_addr);
            let req = RegisterRequest {
                name: self.shared.local_name().name().to_owned(),
                port: local_addr.port(),
                node_type: if self.shared.is_visible() {
                    NodeType::Normal
                } else {
                    NodeType::Hidden
                },
                protocol: Protocol::TcpIpv4,
                highest_version: OUR_DIST_HIGH,
                lowest_version: OUR_DIST_LOW,
                extra: vec![],
            };
            let reg = epmd.register(&req).await?;
            let assigned = reg.creation().max(1);
            self.shared.set_local_creation(assigned);
            *self.epmd_reg.lock().unwrap_or_else(|e| e.into_inner()) = Some(reg);
        }
        self.shared.nodes.set_local(
            self.shared.local_name().as_str(),
            self.shared.local_creation(),
        );

        *self.listen_addr.write().unwrap_or_else(|e| e.into_inner()) = Some(local_addr);
        *self.listener.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(tcp_listener));
        Ok(local_addr)
    }

    #[cfg(feature = "quic")]
    async fn listen_quic(
        &self,
        target_addr: SocketAddr,
        quic_cfg: &NodeQuicConfig,
    ) -> Result<SocketAddr, DistNodeError> {
        let mut accept_opts =
            erly_dist::tokio::quic::QuicAcceptOptions::from_dist_tls(quic_cfg.tls.as_dist_tls())
                .map_err(DistNodeError::TlsConfig)?;
        accept_opts.transport = quic_cfg.tuning.clone();
        accept_opts.epmd_address = self.epmd_addr;
        accept_opts.handshake_timeout = self.handshake_timeout;
        let tick = *self.shared.tick_config.borrow();
        accept_opts.net_ticktime = tick.net_ticktime;
        accept_opts.tick_intensity = tick.quic_tick_intensity();
        accept_opts.max_pending_writes_bytes = usize::MAX / 2;
        let shared_cookie = Arc::clone(&self.shared);
        let hs_timeout = self.handshake_timeout;
        accept_opts.cookie_resolver = Some(Arc::new(move |peer: NodeName| {
            let s = Arc::clone(&shared_cookie);
            Box::pin(async move { Ok(Some(s.handshake_cookie(&peer, hs_timeout).await?)) })
        }));

        let local_id = self.shared.handshake_identity(HandshakeRole::Acceptor);
        let default_cookie = self.default_cookie();
        let mut quic_listener = erly_dist::tokio::quic::bind_without_epmd(
            &local_id,
            &default_cookie,
            target_addr,
            accept_opts,
        )
        .await
        .map_err(map_quic_err)?;
        let local_addr = quic_listener.local_addr();

        if self.erl_dist_port.is_none() {
            let epmd = EpmdClient::new(self.epmd_addr);
            let req = RegisterRequest {
                name: self.shared.local_name().name().to_owned(),
                port: local_addr.port(),
                node_type: if self.shared.is_visible() {
                    NodeType::Normal
                } else {
                    NodeType::Hidden
                },
                protocol: Protocol::TcpIpv4,
                highest_version: OUR_DIST_HIGH,
                lowest_version: OUR_DIST_LOW,
                extra: vec![],
            };
            let reg = epmd.register(&req).await?;
            let assigned = reg.creation().max(1);
            quic_listener.set_creation(assigned);
            self.shared.set_local_creation(assigned);
            *self.epmd_reg.lock().unwrap_or_else(|e| e.into_inner()) = Some(reg);
        } else {
            quic_listener.set_creation(self.shared.local_creation());
        }
        self.shared.nodes.set_local(
            self.shared.local_name().as_str(),
            self.shared.local_creation(),
        );

        *self.listen_addr.write().unwrap_or_else(|e| e.into_inner()) = Some(local_addr);
        *self
            .quic_listener
            .write()
            .unwrap_or_else(|e| e.into_inner()) =
            Some(Arc::new(tokio::sync::Mutex::new(quic_listener)));
        Ok(local_addr)
    }

    /// Accepts and completes one inbound peer connection (`5`-step OTP 29 handshake).
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if not listening, accept fails, or handshake fails.
    pub async fn accept_one(&self) -> Result<NodeName, DistNodeError> {
        #[cfg(feature = "quic")]
        let maybe_ql = {
            let guard = self.quic_listener.read().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(Arc::clone)
        };
        #[cfg(feature = "quic")]
        if let Some(ql) = maybe_ql {
            let conn = ql.lock().await.accept().await.map_err(map_quic_err)?;
            let peer_name = conn.peer().name.clone();
            if !admit_quic_peer(&self.shared, conn, CorePeerDirection::Inbound) {
                return Err(DistNodeError::HandshakeFailed(
                    "inbound QUIC peer rejected at admission".to_owned(),
                ));
            }
            return Ok(peer_name);
        }

        let tcp_listener = {
            let guard = self.listener.read().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(Arc::clone)
        }
        .ok_or(DistNodeError::NotListening)?;

        let (stream, _addr) = tcp_listener.accept().await?;
        accept_socket_and_admit(
            Arc::clone(&self.shared),
            stream,
            #[cfg(feature = "tls")]
            self.tls.as_ref(),
            self.handshake_timeout,
        )
        .await
    }

    /// Where a dial to `peer` connects: the peer resolver's answer when one is
    /// installed, otherwise `ERL_DIST_PORT` or this node's EPMD lookup.
    async fn peer_address(&self, peer: &NodeName) -> Result<SocketAddr, DistNodeError> {
        let resolver = self
            .shared
            .peer_resolver
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(resolver) = resolver {
            return match time::timeout(self.connect_timeout, resolver.address_of(peer)).await {
                Ok(Some(addr)) => Ok(addr),
                Ok(None) => Err(DistNodeError::PeerNotRegistered { peer: peer.clone() }),
                Err(_) => Err(DistNodeError::PeerResolveTimeout { peer: peer.clone() }),
            };
        }
        let peer_port = if let Some(fixed_port) = self.erl_dist_port {
            fixed_port
        } else {
            let epmd = EpmdClient::new(self.epmd_addr);
            let resp = time::timeout(self.connect_timeout, epmd.port_please(peer.name()))
                .await
                .map_err(|_| EpmdTokioError::Timeout {
                    stage: erly_epmd::tokio::TimeoutStage::Read,
                })??;
            match resp {
                PortResponse::Found(reg) => reg.port,
                PortResponse::NotFound { .. } => {
                    return Err(DistNodeError::PeerNotRegistered { peer: peer.clone() });
                }
            }
        };
        resolve_peer_socket_addr(peer.host(), peer_port, self.connect_timeout).await
    }

    /// Connects to `peer` (OTP `net_kernel:connect_node/1`).
    ///
    /// Returns `Ok(true)` when connected (or connecting to self). Returns
    /// `Ok(false)` when admission is refused and there is no live connection to `peer`.
    ///
    /// Without a [`CorePeerResolver`], a host name in `peer` resolves to its
    /// first IPv4 address, as OTP's default `inet_tcp_dist` does; an IP address
    /// literal is used as written.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if address resolution, TCP/TLS connect, or handshake fails.
    pub async fn connect_node(&self, peer: &NodeName) -> Result<bool, DistNodeError> {
        if *peer == self.shared.local_name() {
            return Ok(true);
        }
        if self.shared.is_peer_blocked(peer) {
            return Err(DistNodeError::Io(std::io::Error::new(
                ErrorKind::ConnectionRefused,
                format!("peer '{peer}' is blocked by network partition"),
            )));
        }
        if self.is_connected(peer) {
            return Ok(true);
        }
        let LocalIdentity {
            name: local_name,
            creation: local_creation,
            awaiting_name,
        } = self.shared.local_identity();
        if !awaiting_name && !self.has_bound_listener() {
            let needs_sync = match self.shared.nodes.local() {
                None => true,
                Some((name, creation)) => {
                    name == "nonode@nohost"
                        || name != local_name.as_str()
                        || creation != local_creation
                }
            };
            if needs_sync {
                self.shared.record_identity(&local_name, local_creation);
            }
        }
        let attempt = Arc::clone(
            self.shared
                .connect_attempts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(peer.clone())
                .or_default(),
        );
        let Ok(_attempt) = attempt.try_lock() else {
            // A second dial would race the first into the peer's acceptor, which
            // keeps the later connection and drops the earlier one.
            drop(attempt.lock().await);
            return Ok(self.is_connected(peer));
        };
        if self.is_connected(peer) {
            return Ok(true);
        }
        {
            let mut known = self
                .shared
                .known_nodes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            known.insert(peer.clone());
        }

        // Wait for any in-flight inbound handshake from `peer`, then register
        // `PendingDial` BEFORE `peer_address().await?` so an inbound accept
        // cannot slip past simultaneous-connect arbitration during EPMD/DNS lookup.
        let deadline = tokio::time::Instant::now().checked_add(self.handshake_timeout);
        let dial = loop {
            let notified = self.shared.peer_admitted_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            match PendingDial::try_register(&self.shared, peer) {
                DialRegistration::AlreadyConnected => return Ok(true),
                DialRegistration::Registered(dial) => break dial,
                DialRegistration::InboundActive => {
                    if until_deadline(deadline, notified).await.is_err() {
                        return if self.is_connected(peer) {
                            Ok(true)
                        } else {
                            Err(DistNodeError::HandshakeFailed(
                                "simultaneous inbound connection did not complete before timeout"
                                    .to_owned(),
                            ))
                        };
                    }
                }
            }
        };

        let peer_addr = match self.peer_address(peer).await {
            Ok(addr) => addr,
            Err(err) => {
                let yielded_to_inbound = !dial.is_still_pending();
                drop(dial);
                return self.resolve_dial_err(peer, yielded_to_inbound, err).await;
            }
        };
        if self.is_connected(peer) {
            return Ok(true);
        }
        if !dial.is_still_pending() {
            drop(dial);
            return self.await_simultaneous_inbound(peer).await;
        }

        #[cfg(feature = "quic")]
        if let Some(ref quic_cfg) = self.quic {
            let quic_res = self
                .dial_quic_and_handshake(peer, peer_addr, dial.token, quic_cfg)
                .await;
            let yielded_to_inbound = !dial.is_still_pending();
            drop(dial);
            let outcome = match quic_res {
                Ok(outcome) => outcome,
                Err(err) => return self.resolve_dial_err(peer, yielded_to_inbound, err).await,
            };
            return match outcome {
                QuicDialOutcome::Connected(conn) => {
                    let admitted =
                        admit_quic_peer(&self.shared, *conn, CorePeerDirection::Outbound);
                    Ok(admitted || self.is_connected(peer))
                }
                QuicDialOutcome::SimultaneousHandover => {
                    self.await_simultaneous_inbound(peer).await
                }
            };
        }

        let dial_res = self.dial_and_handshake(peer, peer_addr, dial.token).await;
        let yielded_to_inbound = !dial.is_still_pending();
        drop(dial);

        let outcome = match dial_res {
            Ok(outcome) => outcome,
            Err(err) => return self.resolve_dial_err(peer, yielded_to_inbound, err).await,
        };

        match outcome {
            InitiatorDialOutcome::Connected {
                stream,
                peer_info,
                negotiated_dflags,
                remainder,
            } => {
                let admitted = admit_connected_peer(
                    &self.shared,
                    stream,
                    peer_info,
                    negotiated_dflags,
                    remainder,
                    CorePeerDirection::Outbound,
                );
                Ok(admitted || self.is_connected(peer))
            }
            InitiatorDialOutcome::SimultaneousHandover => {
                self.await_simultaneous_inbound(peer).await
            }
        }
    }

    async fn resolve_dial_err(
        &self,
        peer: &NodeName,
        yielded_to_inbound: bool,
        err: DistNodeError,
    ) -> Result<bool, DistNodeError> {
        if !self.shared.shutting_down.load(Ordering::Acquire) && !self.shared.is_peer_blocked(peer)
        {
            if yielded_to_inbound && self.shared.has_active_inbound(peer) {
                return self.await_simultaneous_inbound(peer).await;
            }
            if self.is_connected(peer) {
                return Ok(true);
            }
        }
        Err(err)
    }

    async fn await_simultaneous_inbound(&self, peer: &NodeName) -> Result<bool, DistNodeError> {
        // Our outbound dial yielded to the greater-named peer's simultaneous inbound
        // connection (`nok` or remarked `alive`). Wait boundedly for that inbound
        // handshake to complete and admit the peer, mirroring `net_kernel:reply_waiting`.
        let deadline = tokio::time::Instant::now().checked_add(self.handshake_timeout);
        loop {
            let notified = self.shared.peer_admitted_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_connected(peer) {
                return Ok(true);
            }
            if until_deadline(deadline, notified).await.is_err() {
                return if self.is_connected(peer) {
                    Ok(true)
                } else {
                    Err(DistNodeError::HandshakeFailed(
                        "simultaneous inbound connection did not complete before timeout"
                            .to_owned(),
                    ))
                };
            }
        }
    }

    #[cfg(feature = "quic")]
    async fn dial_quic_and_handshake(
        &self,
        peer: &NodeName,
        peer_addr: SocketAddr,
        dial_token: u64,
        quic_cfg: &NodeQuicConfig,
    ) -> Result<QuicDialOutcome, DistNodeError> {
        let endpoint = {
            let mut guard = self
                .quic_client_endpoint
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let slot = &mut guard[usize::from(peer_addr.is_ipv6())];
            if let Some(ep) = slot {
                ep.clone()
            } else {
                let bind_ip = if peer_addr.is_ipv4() {
                    std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED)
                } else {
                    std::net::IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED)
                };
                let ep =
                    erly_dist::tokio::quic::QuicClientEndpoint::bind(SocketAddr::new(bind_ip, 0))
                        .map_err(map_quic_err)?;
                *slot = Some(ep.clone());
                ep
            }
        };

        let mut connect_opts =
            erly_dist::tokio::quic::QuicConnectOptions::from_dist_tls(quic_cfg.tls.as_dist_tls())
                .map_err(DistNodeError::TlsConfig)?;
        connect_opts.transport = quic_cfg.tuning.clone();
        connect_opts.epmd_address = self.epmd_addr;
        connect_opts.connect_timeout = self.connect_timeout;
        connect_opts.handshake_timeout = self.handshake_timeout;
        let tick = *self.shared.tick_config.borrow();
        connect_opts.net_ticktime = tick.net_ticktime;
        connect_opts.tick_intensity = tick.quic_tick_intensity();
        connect_opts.max_pending_writes_bytes = usize::MAX / 2;
        connect_opts.alive_resolution = if self.shared.should_accept_alive(peer, dial_token) {
            erly_dist::tokio::quic::AliveResolution::Replace
        } else {
            erly_dist::tokio::quic::AliveResolution::Decline
        };

        let cookie = self
            .shared
            .handshake_cookie(peer, self.handshake_timeout)
            .await
            .map_err(|e| DistNodeError::HandshakeFailed(format!("cookie for '{peer}': {e}")))?;
        let local_id = self.shared.handshake_identity(HandshakeRole::Initiator);

        match endpoint
            .connect_at(peer_addr, &local_id, peer, &cookie, &connect_opts)
            .await
        {
            Ok(conn) => Ok(QuicDialOutcome::Connected(Box::new(conn))),
            Err(erly_dist::tokio::quic::QuicDistError::ConnectionAliveDeclined) => {
                Ok(QuicDialOutcome::SimultaneousHandover)
            }
            Err(erly_dist::tokio::quic::QuicDistError::ClosedDuringHandshake {
                reason: CloseReason::ProtocolError(ref err),
            }) if matches!(**err, DistError::PeerStatusNok) && self.shared.local_name() < *peer => {
                Ok(QuicDialOutcome::SimultaneousHandover)
            }
            Err(err) => Err(map_quic_err(err)),
        }
    }

    async fn dial_and_handshake(
        &self,
        peer: &NodeName,
        peer_addr: SocketAddr,
        dial_token: u64,
    ) -> Result<InitiatorDialOutcome, DistNodeError> {
        let tcp = time::timeout(self.connect_timeout, TcpStream::connect(peer_addr))
            .await
            .map_err(|_| {
                DistNodeError::Io(std::io::Error::new(
                    ErrorKind::TimedOut,
                    "TCP connect timeout",
                ))
            })??;
        let _ = tcp.set_nodelay(true);

        #[cfg(feature = "tls")]
        let (stream, framing) = match &self.tls {
            None => (CoreStream::Plain(tcp), Framing::Packet2),
            Some(tls_cfg) => {
                let client_cfg = tls_cfg.build_client_config(peer.clone())?;
                let connector = TlsConnector::from(client_cfg);
                let bare_host = peer
                    .host()
                    .strip_prefix('[')
                    .and_then(|s| s.strip_suffix(']'))
                    .unwrap_or(peer.host());
                let server_name = ServerName::try_from(bare_host.to_owned()).unwrap_or_else(|_| {
                    ServerName::try_from("localhost".to_owned()).expect("valid fallback DNS")
                });
                let tls_stream =
                    time::timeout(self.handshake_timeout, connector.connect(server_name, tcp))
                        .await
                        .map_err(|_| {
                            DistNodeError::Io(std::io::Error::new(
                                ErrorKind::TimedOut,
                                "TLS connect handshake timeout",
                            ))
                        })??;
                (
                    CoreStream::Tls(Box::new(TlsStream::Client(tls_stream))),
                    Framing::Packet4,
                )
            }
        };
        #[cfg(not(feature = "tls"))]
        let (stream, framing) = (CoreStream::Plain(tcp), Framing::Packet2);

        let cookie = self
            .shared
            .handshake_cookie(peer, self.handshake_timeout)
            .await
            .map_err(|e| DistNodeError::HandshakeFailed(format!("cookie for '{peer}': {e}")))?;
        let local_id = self.shared.handshake_identity(HandshakeRole::Initiator);
        run_initiator_handshake(
            stream,
            local_id,
            peer.clone(),
            &cookie,
            framing,
            self.handshake_timeout,
            &self.shared,
            dial_token,
        )
        .await
    }

    /// Disconnects `peer` cleanly (OTP `erlang:disconnect_node/1`).
    ///
    /// Returns `Ok(true)` if `peer` was connected and torn down, `Ok(false)` if not connected.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] only on unexpected internal channel errors.
    pub async fn disconnect_node(&self, peer: &NodeName) -> Result<bool, DistNodeError> {
        let Some(done) = self.begin_disconnect(peer, &tokio::runtime::Handle::current()) else {
            return Ok(false);
        };
        let _ = done.await;
        Ok(true)
    }

    /// Takes `peer` out of this node's connections at once, as
    /// `erlang:disconnect_node/1` does before it returns, and starts closing the
    /// connection on `rt`. The close reports the `nodedown` whether or not the
    /// returned handle is awaited. `None` when `peer` is not connected.
    pub(crate) fn begin_disconnect(
        &self,
        peer: &NodeName,
        rt: &tokio::runtime::Handle,
    ) -> Option<JoinHandle<()>> {
        let entry = self
            .shared
            .peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(peer)?;
        // Mark the removed handle closed synchronously before spawning teardown
        // so concurrent callers holding a cloned handle fail immediately.
        entry.handle.closed.store(true, Ordering::Release);
        if let Some(signal) = entry.shutdown.as_ref() {
            signal.request(Some(CoreNodeDownCause::Disconnect));
        }
        let shared = Arc::clone(&self.shared);
        let peer = peer.clone();
        Some(rt.spawn(async move {
            let visible = entry.handle.visible;
            let conn_id = entry.handle.connection_id;
            shutdown_peer_entry(entry, Some(CoreNodeDownCause::Disconnect)).await;
            shared.notify_nodedown(&peer, visible, conn_id, CoreNodeDownCause::Disconnect);
            shared.push_node_event(CoreNodeEvent::NodeDown {
                peer: peer.clone(),
                cause: CoreNodeDownCause::Disconnect,
            });
            shared.on_hub_direct_peer_removed(&peer);
        }))
    }
}

enum PendingPeerResolution {
    None,
    Replace(PeerPoolEntry),
    LiveSameCreation(Option<Arc<PeerShutdownSignal>>),
}

enum DialRegistration<'a> {
    AlreadyConnected,
    InboundActive,
    Registered(PendingDial<'a>),
}

/// An outbound dial in progress, as the acceptor's simultaneous-connect
/// arbitration sees it. Dropping it retires the entry unless an inbound
/// arbitration already took it, including when the dialing future is cancelled.
struct PendingDial<'a> {
    shared: &'a CoreSharedState,
    peer: &'a NodeName,
    token: u64,
}

impl<'a> PendingDial<'a> {
    fn try_register(shared: &'a CoreSharedState, peer: &'a NodeName) -> DialRegistration<'a> {
        let peers = shared.peers.lock().unwrap_or_else(|e| e.into_inner());
        if peers.get(peer).is_some_and(|e| !e.handle.is_closed()) {
            return DialRegistration::AlreadyConnected;
        }
        let mut pending = shared
            .pending_outbound_dials
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let inbound = shared
            .active_inbound_handshakes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if inbound.contains_key(peer) {
            return DialRegistration::InboundActive;
        }
        let token = shared.next_dial_id.fetch_add(1, Ordering::Relaxed);
        pending.insert(peer.clone(), token);
        DialRegistration::Registered(Self {
            shared,
            peer,
            token,
        })
    }

    fn is_still_pending(&self) -> bool {
        self.shared
            .pending_outbound_dials
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(self.peer)
            == Some(&self.token)
    }
}

impl Drop for PendingDial<'_> {
    fn drop(&mut self) {
        let mut pending = self
            .shared
            .pending_outbound_dials
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if pending.get(self.peer) == Some(&self.token) {
            pending.remove(self.peer);
        }
    }
}

/// Tracks an in-flight inbound handshake across authentication and admission so
/// concurrent outbound dials wait for it instead of racing it. Dropping on any
/// return, cancellation, or unwind path decrements the count and wakes waiters.
struct InboundHandshakeGuard<'a> {
    shared: &'a CoreSharedState,
    peer: NodeName,
}

impl Drop for InboundHandshakeGuard<'_> {
    fn drop(&mut self) {
        {
            let mut active = self
                .shared
                .active_inbound_handshakes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(count) = active.get_mut(&self.peer) {
                if *count <= 1 {
                    active.remove(&self.peer);
                } else {
                    *count -= 1;
                }
            }
        }
        self.shared.peer_admitted_notify.notify_waiters();
    }
}

impl CoreDreamNode {
    /// Shuts down the listener, EPMD registration, and all active peer tasks.
    pub async fn shutdown(&self) {
        self.shared.shutting_down.store(true, Ordering::Release);
        self.stop_listening();
        #[cfg(feature = "quic")]
        {
            *self
                .quic_client_endpoint
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = [None, None];
        }

        let entries: Vec<(NodeName, PeerPoolEntry)> = {
            let mut guard = self.shared.peers.lock().unwrap_or_else(|e| e.into_inner());
            core::mem::take(&mut *guard).into_iter().collect()
        };
        for (peer_name, entry) in entries {
            let visible = entry.handle.visible;
            let conn_id = entry.handle.connection_id;
            shutdown_peer_entry(entry, Some(CoreNodeDownCause::Disconnect)).await;
            // Connections closed because this node stops being distributed are
            // reported as `net_kernel_terminated`, as OTP's `erts_do_net_exits` does.
            self.shared.notify_nodedown(
                &peer_name,
                visible,
                conn_id,
                CoreNodeDownCause::NetKernelTerminated,
            );
            self.shared.push_node_event(CoreNodeEvent::NodeDown {
                peer: peer_name,
                cause: CoreNodeDownCause::NetKernelTerminated,
            });
        }
        let routed: Vec<(NodeName, CoreDistPeer)> = {
            let mut guard = self
                .shared
                .routed_peers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            core::mem::take(&mut *guard).into_iter().collect()
        };
        for (_, mut vpeer) in routed {
            let _ = vpeer.on_nodedown(&self.shared.dir, &self.shared.atoms, None);
            self.shared.report_retired_monitors(&mut vpeer);
        }
    }

    // ========================================================================
    // `net_kernel:monitor_nodes/1,2` & `erlang:monitor_node/2,3`
    // ========================================================================

    /// Subscribes or unsubscribes `subscriber_pid` for node lifecycle events
    /// (`net_kernel:monitor_nodes/1,2`).
    ///
    /// Matches OTP `net_kernel`: calling `monitor_nodes(pid, true, opts)` `N` times registers `N`
    /// subscriptions (delivering `N` messages per transition), whereas `monitor_nodes(pid, false, opts)`
    /// removes all matching `(pid, opts)` subscriptions for `subscriber_pid` and returns `true`.
    pub fn monitor_nodes(
        &self,
        subscriber_pid: RawWord,
        flag: bool,
        opts: CoreMonitorNodesOpts,
    ) -> bool {
        let mut guard = self
            .shared
            .subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if flag {
            if guard.monitor_nodes.len() >= MAX_MONITOR_NODES_SUBS {
                return false;
            }
            guard.monitor_nodes.push(CoreMonitorNodesSub {
                pid: subscriber_pid,
                opts,
            });
            true
        } else {
            guard
                .monitor_nodes
                .retain(|s| !(s.pid == subscriber_pid && s.opts == opts));
            true
        }
    }

    /// Arms (`flag == true`) or drops one `erlang:monitor_node/2,3` watch of
    /// `subscriber_pid` on `node`.
    ///
    /// A watch waits on the live connection, or on the connection attempt in
    /// progress (`dist.c::monitor_node`'s CONNECTED and PENDING arms). When
    /// that connection goes down, or [`Self::fail_node_watches`] reports that
    /// the attempt failed, the subscriber receives one `{nodedown, Node}` per
    /// watch. Dropping a watch neither connects nor sends anything.
    pub fn monitor_node(&self, subscriber_pid: RawWord, node: &NodeName, flag: bool) -> bool {
        if *node == self.shared.local_name() {
            return true;
        }
        {
            self.shared
                .known_nodes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(node.clone());
        }
        if flag {
            let mut guard = self
                .shared
                .subscribers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let count = guard
                .monitor_node
                .entry((subscriber_pid.0, node.clone()))
                .or_insert(0);
            *count = count.saturating_add(1);
            true
        } else {
            let mut guard = self
                .shared
                .subscribers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let key = (subscriber_pid.0, node.clone());
            if let Some(count) = guard.monitor_node.get_mut(&key) {
                if *count <= 1 {
                    guard.monitor_node.remove(&key);
                } else {
                    *count -= 1;
                }
            }
            true
        }
    }

    /// The connection attempt the watches on `node` were waiting for failed:
    /// each [`Self::monitor_node`] watch on it receives its `{nodedown, Node}`.
    /// Does nothing once the node is connected.
    pub fn fail_node_watches(&self, node: &NodeName) {
        if !self.is_connected(node) {
            self.shared.fire_node_watches(node);
        }
    }

    // ========================================================================
    // Zero-AST Outbound Sends & Control Signals (`CoreDistPeer` Bridge)
    // ========================================================================

    fn get_peer_handle(&self, peer: &NodeName) -> Result<CorePeerHandle, DistNodeError> {
        let guard = self.shared.peers.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get(peer)
            .filter(|e| !e.handle.is_closed())
            .map(|e| e.handle.clone())
            .ok_or_else(|| DistNodeError::NotConnected { peer: peer.clone() })
    }

    /// Sends a [`DetachedTerm`] to a remote PID (`DOP_SEND` / `DOP_SEND_TT`).
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if peer is disconnected, backpressured, or channel closed.
    pub fn send_detached_to_pid(
        &self,
        peer: &NodeName,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        payload: DetachedTerm,
        trace_token: Option<DetachedTerm>,
    ) -> Result<(), DistNodeError> {
        self.send_detached_to_pid_with(
            peer,
            to_slot,
            remote_id_serial,
            payload,
            trace_token,
            TxAdmission::Refuse,
        )
    }

    /// [`Self::send_detached_to_pid`] with an explicit [`TxAdmission`].
    pub(crate) fn send_detached_to_pid_with(
        &self,
        peer: &NodeName,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        payload: DetachedTerm,
        trace_token: Option<DetachedTerm>,
        admission: TxAdmission,
    ) -> Result<(), DistNodeError> {
        self.send_vm_command(
            peer,
            CorePeerCmd::SendPid {
                from_local_pid: None,
                to_slot,
                remote_id_serial,
                payload,
                trace_token,
            },
            admission,
        )
    }

    /// Blocks all outbound dials, inbound admissions, and hub-routed delivery with `peer`.
    pub(crate) fn block_peer(&self, peer: &NodeName) {
        self.shared
            .blocked_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(peer.clone());
        self.shared.evict_unreachable_routed_peers();
    }

    /// Removes a partition block on `peer`.
    pub(crate) fn unblock_peer(&self, peer: &NodeName) {
        self.shared
            .blocked_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(peer);
    }

    /// Blocks hub-relayed frames between `a` and `b` in both directions.
    pub(crate) fn block_relay_pair(&self, a: &NodeName, b: &NodeName) {
        self.shared
            .blocked_relay_pairs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(normalized_node_pair(a, b));
    }

    /// Unblocks hub-relayed frames between `a` and `b` in both directions.
    pub(crate) fn unblock_relay_pair(&self, a: &NodeName, b: &NodeName) {
        self.shared
            .blocked_relay_pairs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&normalized_node_pair(a, b));
    }

    pub(crate) fn send_vm_command(
        &self,
        peer: &NodeName,
        cmd: CorePeerCmd,
        admission: TxAdmission,
    ) -> Result<(), DistNodeError> {
        match self.get_peer_handle(peer) {
            Ok(handle) => handle.enqueue_with(cmd, admission),
            Err(_) if self.should_route_via_core(peer) => {
                let (sender_key, slot) = routed_vm_send_meta(&cmd);
                self.shared
                    .with_routed_peer_tx(peer, slot, sender_key, admission, |vp| {
                        encode_routed_vm_send_into(vp, &cmd, &self.shared.atoms, &self.shared.nodes)
                    })
            }
            Err(err) => Err(err),
        }
    }

    pub(crate) async fn send_pending_vm_command(
        &self,
        peer: &NodeName,
        cmd: CorePeerCmd,
    ) -> Result<(), DistNodeError> {
        match self.get_peer_handle(peer) {
            Ok(handle) => handle.enqueue_pending_send(cmd).await,
            Err(_) if self.should_route_via_core(peer) => {
                let (sender_key, slot) = routed_vm_send_meta(&cmd);
                self.shared
                    .with_routed_peer_tx_pending(peer, slot, sender_key, |vp| {
                        encode_routed_vm_send_into(vp, &cmd, &self.shared.atoms, &self.shared.nodes)
                    })
                    .await
            }
            Err(err) => Err(err),
        }
    }

    /// Sends a term from `src` (`TurnRead` / `&HeapMut`) to a remote PID (`DOP_SEND`).
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if `to_remote_pid` is not an external pid or peer queue is full.
    pub fn send_to_pid(
        &self,
        peer: &NodeName,
        src: &impl dreamvm_core_heap::etf_wire::RawWordSource,
        to_remote_pid: RawWord,
        payload: RawWord,
        trace_token: Option<RawWord>,
    ) -> Result<(), DistNodeError> {
        let (to_slot, remote_id_serial) = read_external_pid_from_source(src, to_remote_pid)?;
        let det_payload = copy_from_source_to_detached(src, payload)?;
        let det_tok = match trace_token {
            Some(tok) => Some(copy_from_source_to_detached(src, tok)?),
            None => None,
        };
        self.send_detached_to_pid(peer, to_slot, remote_id_serial, det_payload, det_tok)
    }

    /// Sends a [`DetachedTerm`] to a registered name on `peer` (`DOP_REG_SEND` / `DOP_REG_SEND_TT`).
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if peer is disconnected or backpressured.
    pub fn reg_send_detached(
        &self,
        peer: &NodeName,
        from_local_pid: RawWord,
        to_name_atom: u32,
        payload: DetachedTerm,
        trace_token: Option<DetachedTerm>,
    ) -> Result<(), DistNodeError> {
        self.send_vm_command(
            peer,
            CorePeerCmd::RegSend {
                from_local_pid,
                to_name_atom,
                payload,
                trace_token,
            },
            TxAdmission::Refuse,
        )
    }

    /// Sends a term from `src` (`TurnRead` / `&HeapMut`) to `{RegName, Peer}` (`DOP_REG_SEND`).
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if term encoding fails or peer queue is full.
    pub fn reg_send(
        &self,
        peer: &NodeName,
        from_local_pid: RawWord,
        to_name_atom: u32,
        src: &impl dreamvm_core_heap::etf_wire::RawWordSource,
        payload: RawWord,
        trace_token: Option<RawWord>,
    ) -> Result<(), DistNodeError> {
        let det_payload = copy_from_source_to_detached(src, payload)?;
        let det_tok = match trace_token {
            Some(tok) => Some(copy_from_source_to_detached(src, tok)?),
            None => None,
        };
        self.reg_send_detached(peer, from_local_pid, to_name_atom, det_payload, det_tok)
    }

    /// Sends `DOP_LINK (1)` establishing a cross-node link.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if `peer` is not connected.
    pub fn link(
        &self,
        peer: &NodeName,
        from_local_pid: RawWord,
        to_slot: NodeSlot,
        remote_id_serial: u64,
    ) -> Result<(), DistNodeError> {
        match self.get_peer_handle(peer) {
            Ok(handle) => self.shared.enqueue_uncounted_or_close(
                &handle,
                CorePeerCmd::Link {
                    from_local_pid,
                    to_slot,
                    remote_id_serial,
                },
            ),
            Err(_) if self.should_route_via_core(peer) => {
                let atoms = &self.shared.atoms;
                let nodes = &self.shared.nodes;
                self.shared.with_routed_peer_tx(
                    peer,
                    Some(to_slot),
                    from_local_pid.0,
                    TxAdmission::Uncounted,
                    |vp| vp.send_dop_link(from_local_pid, to_slot, remote_id_serial, atoms, nodes),
                )
            }
            Err(err) => Err(err),
        }
    }

    /// Sends `DOP_UNLINK_ID (35)`.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if `peer` is not connected.
    pub fn unlink_id(
        &self,
        peer: &NodeName,
        unlink_id: u64,
        from_local_pid: RawWord,
        to_slot: NodeSlot,
        remote_id_serial: u64,
    ) -> Result<(), DistNodeError> {
        match self.get_peer_handle(peer) {
            Ok(handle) => self.shared.enqueue_uncounted_or_close(
                &handle,
                CorePeerCmd::UnlinkId {
                    unlink_id,
                    from_local_pid,
                    to_slot,
                    remote_id_serial,
                },
            ),
            Err(_) if self.should_route_via_core(peer) => {
                let atoms = &self.shared.atoms;
                let nodes = &self.shared.nodes;
                self.shared.with_routed_peer_tx(
                    peer,
                    Some(to_slot),
                    from_local_pid.0,
                    TxAdmission::Uncounted,
                    |vp| {
                        let mut ext_slab = DetachedEtfSlab::new();
                        let to_w =
                            alloc_external_pid_into_slab(&mut ext_slab, to_slot, remote_id_serial);
                        vp.send_dop_unlink_id(
                            unlink_id,
                            from_local_pid,
                            &ext_slab.as_turn_read(),
                            to_w,
                            atoms,
                            nodes,
                        )
                    },
                )
            }
            Err(err) => Err(err),
        }
    }

    /// Sends `DOP_MONITOR_P (19)` targeting a remote PID or registered name; its
    /// `'DOWN'` starts with `tag` when one is given.
    ///
    /// Once this returns `Ok`, the monitor ends with exactly one `'DOWN'` to
    /// `watcher_local_pid`, even if the connection ends before its request
    /// reaches the peer: the watcher then hears `noconnection`, and the
    /// [retirement listener](Self::set_monitors_retired_listener) is told.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if `peer` is not connected.
    pub fn monitor_p(
        &self,
        peer: &NodeName,
        watcher_local_pid: RawWord,
        target: CoreMonitorTarget,
        mon_ref_id: u64,
        tag: Option<DetachedTerm>,
    ) -> Result<(), DistNodeError> {
        match self.get_peer_handle(peer) {
            Ok(handle) => {
                let (monitor, state) = QueuedMonitor::new(
                    &self.shared,
                    peer,
                    (watcher_local_pid, target, mon_ref_id),
                    tag,
                );
                self.shared
                    .enqueue_uncounted_or_close(&handle, CorePeerCmd::MonitorP(monitor))?;
                admit_request(&state, peer)
            }
            Err(_) if self.should_route_via_core(peer) => {
                let hint_slot = match target {
                    CoreMonitorTarget::Pid { node_slot, .. } => Some(node_slot),
                    CoreMonitorTarget::RegisteredName { .. } => None,
                };
                let atoms = &self.shared.atoms;
                let nodes = &self.shared.nodes;
                self.shared.with_routed_peer_tx(
                    peer,
                    hint_slot,
                    watcher_local_pid.0,
                    TxAdmission::Uncounted,
                    |vp| {
                        vp.send_dop_monitor_p(
                            watcher_local_pid,
                            target,
                            mon_ref_id,
                            tag,
                            atoms,
                            nodes,
                        )
                    },
                )
            }
            Err(err) => Err(err),
        }
    }

    /// Ends the outbound monitor `mon_ref_id` on `peer` with `DOP_DEMONITOR_P (20)`,
    /// for a monitor whose target only the peer's monitor table records, such as
    /// the one a `spawn_monitor` request made.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if `peer` is not connected.
    pub fn demonitor_ref(
        &self,
        peer: &NodeName,
        watcher_local_pid: RawWord,
        mon_ref_id: u64,
    ) -> Result<(), DistNodeError> {
        match self.get_peer_handle(peer) {
            Ok(handle) => self.shared.enqueue_uncounted_or_close(
                &handle,
                CorePeerCmd::DemonitorRef {
                    watcher_local_pid,
                    mon_ref_id,
                },
            ),
            Err(_) if self.should_route_via_core(peer) => {
                let atoms = &self.shared.atoms;
                let nodes = &self.shared.nodes;
                self.shared.with_routed_peer_tx(
                    peer,
                    None,
                    watcher_local_pid.0,
                    TxAdmission::Uncounted,
                    |vp| vp.send_dop_demonitor_ref(watcher_local_pid, mon_ref_id, atoms, nodes),
                )
            }
            Err(err) => Err(err),
        }
    }

    /// Sends `DOP_DEMONITOR_P (20)`.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if `peer` is not connected.
    pub fn demonitor_p(
        &self,
        peer: &NodeName,
        watcher_local_pid: RawWord,
        target: CoreMonitorTarget,
        mon_ref_id: u64,
    ) -> Result<(), DistNodeError> {
        match self.get_peer_handle(peer) {
            Ok(handle) => self.shared.enqueue_uncounted_or_close(
                &handle,
                CorePeerCmd::DemonitorP {
                    watcher_local_pid,
                    target,
                    mon_ref_id,
                },
            ),
            Err(_) if self.should_route_via_core(peer) => {
                let atoms = &self.shared.atoms;
                let nodes = &self.shared.nodes;
                self.shared.with_routed_peer_tx(
                    peer,
                    None,
                    watcher_local_pid.0,
                    TxAdmission::Uncounted,
                    |vp| {
                        vp.send_dop_demonitor_p(watcher_local_pid, target, mon_ref_id, atoms, nodes)
                    },
                )
            }
            Err(err) => Err(err),
        }
    }

    /// Sends `DOP_EXIT` / `DOP_PAYLOAD_EXIT`.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if `peer` is not connected.
    pub fn exit(
        &self,
        peer: &NodeName,
        from_local_pid: RawWord,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        reason: DetachedTerm,
    ) -> Result<(), DistNodeError> {
        match self.get_peer_handle(peer) {
            Ok(handle) => self.shared.enqueue_uncounted_or_close(
                &handle,
                CorePeerCmd::Exit {
                    from_local_pid,
                    to_slot,
                    remote_id_serial,
                    reason,
                },
            ),
            Err(_) if self.should_route_via_core(peer) => {
                let atoms = &self.shared.atoms;
                let nodes = &self.shared.nodes;
                self.shared.with_routed_peer_tx(
                    peer,
                    Some(to_slot),
                    from_local_pid.0,
                    TxAdmission::Uncounted,
                    |vp| {
                        reason.with_read(|reason_tr, reason_w| {
                            let reason_w = reason_w.raw();
                            vp.send_dop_exit_turn_read(
                                from_local_pid,
                                to_slot,
                                remote_id_serial,
                                reason_tr,
                                reason_w,
                                atoms,
                                nodes,
                            )
                        })
                    },
                )
            }
            Err(err) => Err(err),
        }
    }

    /// Sends `DOP_EXIT2` / `DOP_PAYLOAD_EXIT2`.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if `peer` is not connected.
    pub fn exit2(
        &self,
        peer: &NodeName,
        from_local_pid: RawWord,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        reason: DetachedTerm,
    ) -> Result<(), DistNodeError> {
        match self.get_peer_handle(peer) {
            Ok(handle) => self.shared.enqueue_uncounted_or_close(
                &handle,
                CorePeerCmd::Exit2 {
                    from_local_pid,
                    to_slot,
                    remote_id_serial,
                    reason,
                },
            ),
            Err(_) if self.should_route_via_core(peer) => {
                let atoms = &self.shared.atoms;
                let nodes = &self.shared.nodes;
                self.shared.with_routed_peer_tx(
                    peer,
                    Some(to_slot),
                    from_local_pid.0,
                    TxAdmission::Uncounted,
                    |vp| {
                        reason.with_read(|reason_tr, reason_w| {
                            let reason_w = reason_w.raw();
                            vp.send_dop_exit2_turn_read(
                                from_local_pid,
                                to_slot,
                                remote_id_serial,
                                reason_tr,
                                reason_w,
                                atoms,
                                nodes,
                            )
                        })
                    },
                )
            }
            Err(err) => Err(err),
        }
    }

    /// Sends `DOP_GROUP_LEADER`: `erlang:group_leader(Leader, Pid)` for a `Pid` on `peer`.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if `peer` is not connected.
    pub fn group_leader(
        &self,
        peer: &NodeName,
        from_local_pid: RawWord,
        to_slot: NodeSlot,
        remote_id_serial: u64,
        leader: DetachedTerm,
    ) -> Result<(), DistNodeError> {
        match self.get_peer_handle(peer) {
            Ok(handle) => self.shared.enqueue_uncounted_or_close(
                &handle,
                CorePeerCmd::GroupLeader {
                    from_local_pid,
                    to_slot,
                    remote_id_serial,
                    leader,
                },
            ),
            Err(_) if self.should_route_via_core(peer) => {
                let atoms = &self.shared.atoms;
                let nodes = &self.shared.nodes;
                self.shared.with_routed_peer_tx(
                    peer,
                    Some(to_slot),
                    from_local_pid.0,
                    TxAdmission::Uncounted,
                    |vp| {
                        leader.with_read(|leader_tr, leader_w| {
                            vp.send_dop_group_leader_turn_read(
                                from_local_pid,
                                leader_tr,
                                leader_w.raw(),
                                to_slot,
                                remote_id_serial,
                                atoms,
                                nodes,
                            )
                        })
                    },
                )
            }
            Err(err) => Err(err),
        }
    }

    /// Sends `exit(Alias, Reason)` to a process alias on `peer`
    /// (`DOP_ALTACT_SIG_SEND (37)` with the alias and exit flags).
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if `peer` is not connected or backpressured.
    pub fn alias_exit(
        &self,
        peer: &NodeName,
        from_local_pid: RawWord,
        remote_alias_ref: RemoteWireRef,
        reason: DetachedTerm,
    ) -> Result<(), DistNodeError> {
        match self.get_peer_handle(peer) {
            Ok(handle) => self.shared.enqueue_uncounted_or_close(
                &handle,
                CorePeerCmd::AliasExit {
                    from_local_pid,
                    remote_alias_ref,
                    reason,
                },
            ),
            Err(_) if self.should_route_via_core(peer) => {
                let atoms = &self.shared.atoms;
                let nodes = &self.shared.nodes;
                self.shared.with_routed_peer_tx(
                    peer,
                    Some(remote_alias_ref.node_slot),
                    from_local_pid.0,
                    TxAdmission::Uncounted,
                    |vp| {
                        reason.with_read(|reason_tr, reason_w| {
                            let reason_w = reason_w.raw();
                            vp.send_dop_altact_alias_exit_turn_read(
                                from_local_pid,
                                remote_alias_ref,
                                reason_tr,
                                reason_w,
                                atoms,
                                nodes,
                            )
                        })
                    },
                )
            }
            Err(err) => Err(err),
        }
    }

    /// Sends `DOP_ALIAS_SEND (33)`.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if `peer` is not connected or backpressured.
    pub fn alias_send(
        &self,
        peer: &NodeName,
        from_local_pid: RawWord,
        remote_alias_ref: RemoteWireRef,
        payload: DetachedTerm,
        trace_token: Option<DetachedTerm>,
    ) -> Result<(), DistNodeError> {
        self.send_vm_command(
            peer,
            CorePeerCmd::AliasSend {
                from_local_pid,
                remote_alias_ref,
                payload,
                trace_token,
            },
            TxAdmission::Refuse,
        )
    }

    /// Sends `DOP_SPAWN_REQUEST (29)` while recording caller-local `{reply, ...}`,
    /// `{reply_tag, ...}`, and `{monitor, [{tag, ...}]}` delivery policies.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if `peer` is not connected or backpressured.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_request_with_policy(
        &self,
        peer: &NodeName,
        req_ref_id: u64,
        from_local_pid: RawWord,
        group_leader: DetachedTerm,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
        opts_list: DetachedTerm,
        arg_list: DetachedTerm,
        reply_mode: OutboundSpawnReplyMode,
        reply_tag: Option<DetachedTerm>,
        monitor_tag: Option<DetachedTerm>,
        trace_token: Option<DetachedTerm>,
    ) -> Result<(), DistNodeError> {
        match self.get_peer_handle(peer) {
            Ok(handle) => {
                let (custody, state) = QueuedSpawn::new(
                    &self.shared,
                    peer,
                    req_ref_id,
                    (from_local_pid, reply_mode, reply_tag.clone()),
                );
                handle.enqueue_with(
                    CorePeerCmd::SpawnRequest {
                        req_ref_id,
                        from_local_pid,
                        group_leader,
                        mod_atom,
                        fun_atom,
                        arity,
                        opts_list,
                        arg_list,
                        reply_mode,
                        reply_tag,
                        monitor_tag,
                        trace_token,
                        custody: Box::new(custody),
                    },
                    TxAdmission::Refuse,
                )?;
                admit_request(&state, peer)
            }
            Err(_) if self.should_route_via_core(peer) => {
                let atoms = &self.shared.atoms;
                let nodes = &self.shared.nodes;
                self.shared.with_routed_peer_tx(
                    peer,
                    None,
                    from_local_pid.0,
                    TxAdmission::Refuse,
                    |vp| {
                        let sent = opts_list.with_read(|opts_tr, opts_w| {
                            let opts_w = opts_w.raw();
                            arg_list.with_read(|args_tr, args_w| {
                                let args_w = args_w.raw();
                                group_leader.with_read(|gl_tr, gl_w| {
                                    let gl_w = gl_w.raw();
                                    match trace_token {
                                        None => vp.send_dop_spawn_request_turn_read(
                                            req_ref_id,
                                            from_local_pid,
                                            gl_tr,
                                            gl_w,
                                            mod_atom,
                                            fun_atom,
                                            arity,
                                            opts_tr,
                                            opts_w,
                                            args_tr,
                                            args_w,
                                            None,
                                            atoms,
                                            nodes,
                                        ),
                                        Some(ref tok_term) => {
                                            tok_term.with_read(|tok_tr, tok_w| {
                                                let tok_w = tok_w.raw();
                                                vp.send_dop_spawn_request_turn_read(
                                                    req_ref_id,
                                                    from_local_pid,
                                                    gl_tr,
                                                    gl_w,
                                                    mod_atom,
                                                    fun_atom,
                                                    arity,
                                                    opts_tr,
                                                    opts_w,
                                                    args_tr,
                                                    args_w,
                                                    Some((tok_tr, tok_w)),
                                                    atoms,
                                                    nodes,
                                                )
                                            })
                                        }
                                    }
                                })
                            })
                        });
                        if sent.is_ok() {
                            vp.register_outbound_spawn_policy(
                                req_ref_id,
                                from_local_pid,
                                reply_mode,
                                reply_tag,
                                monitor_tag,
                            );
                        }
                        sent
                    },
                )
            }
            Err(err) => Err(err),
        }
    }

    /// Sends `DOP_SPAWN_REPLY (31)`.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if `peer` is not connected.
    pub fn spawn_reply(
        &self,
        peer: &NodeName,
        remote_req_ref: RemoteWireRef,
        to_slot: NodeSlot,
        to_id_serial: u64,
        flags: u64,
        result: Result<RawWord, u32>,
    ) -> Result<(), DistNodeError> {
        match self.get_peer_handle(peer) {
            Ok(handle) => self.shared.enqueue_uncounted_or_close(
                &handle,
                CorePeerCmd::SpawnReply {
                    remote_req_ref,
                    to_slot,
                    to_id_serial,
                    flags,
                    result,
                },
            ),
            Err(_) if self.should_route_via_core(peer) => {
                let atoms = &self.shared.atoms;
                let nodes = &self.shared.nodes;
                let sender_key = result.map_or(0, |pid| pid.0);
                self.shared.with_routed_peer_tx(
                    peer,
                    Some(to_slot),
                    sender_key,
                    TxAdmission::Uncounted,
                    |vp| {
                        vp.send_dop_spawn_reply(
                            remote_req_ref,
                            to_slot,
                            to_id_serial,
                            flags,
                            result,
                            None,
                            atoms,
                            nodes,
                        )
                    },
                )
            }
            Err(err) => Err(err),
        }
    }

    /// Broadcasts local process termination across all connected AND `hub_tier`-routed peers
    /// so remote links and inbound monitors receive `DOP_PAYLOAD_EXIT` / `DOP_PAYLOAD_MONITOR_P_EXIT`.
    pub fn notify_local_process_exit(
        &self,
        local_pid: RawWord,
        reason: DetachedTerm,
        seq_token: Option<DetachedSeqTraceToken>,
    ) {
        let handles: Vec<CorePeerHandle> = {
            let guard = self.shared.peers.lock().unwrap_or_else(|e| e.into_inner());
            guard.values().map(|e| e.handle.clone()).collect()
        };
        for h in handles {
            let cmd = CorePeerCmd::NotifyLocalProcessExit {
                local_pid,
                reason: reason.clone(),
                seq_token: seq_token.clone(),
            };
            let _ = self.shared.enqueue_uncounted_or_close(&h, cmd);
        }
        let routed: Vec<NodeName> = self
            .shared
            .routed_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, vp)| vp.has_exit_relations(local_pid))
            .map(|(dst, _)| dst.clone())
            .collect();
        for dst in routed {
            self.publish_routed_exit(&dst, local_pid, &reason, seq_token.as_ref());
        }
    }

    /// Publishes a dying process's exit signals to one routed peer, through the
    /// same relay admission as that process's ordinary routed sends, so an exit
    /// follows every message the process sent before it. The relay takes its
    /// place before the peer's state changes, and the seq-trace sends are
    /// published once the relay has them. A peer that no longer holds a relation
    /// of the process is left alone, and is never recreated for it.
    ///
    /// A signal that cannot be published is not dropped quietly: the logical
    /// route to the peer ends, so its watchers fall back to `noconnection`
    /// whichever relay would have carried it.
    fn publish_routed_exit(
        &self,
        dst: &NodeName,
        local_pid: RawWord,
        reason: &DetachedTerm,
        seq_token: Option<&DetachedSeqTraceToken>,
    ) {
        let shared = &self.shared;
        let mut traced = Vec::new();
        let mut unpublished = false;
        let sent = shared.routed_peer_tx(
            dst,
            RoutedEntry::ExitRelations(local_pid),
            local_pid.0,
            TxAdmission::Uncounted,
            |vp| {
                // Relations that fail stay with the peer, and the rest are still
                // published.
                unpublished = reason
                    .with_read(|tr, reason_w| {
                        vp.notify_local_process_exit(
                            local_pid,
                            tr,
                            reason_w.raw(),
                            seq_token,
                            &mut traced,
                            &shared.atoms,
                            &shared.nodes,
                        )
                    })
                    .is_err();
                Ok(())
            },
        );
        if sent.is_ok() {
            trace_exit_sends(shared, local_pid, seq_token, reason, traced);
        }
        if unpublished || sent.is_err() {
            shared.tear_down_routed_peer(dst);
        }
    }
}

// ============================================================================
// CoreDistributionRuntime
// ============================================================================

/// Runtime ownership wrapper combining [`CoreDreamNode`], optional [`EpmdLease`], and
/// the background inbound accept task. A terminal accept failure on the
/// listener is logged and ends the accept task; the runtime stays usable for
/// outbound dials.
#[must_use = "keep CoreDistributionRuntime alive while serving distribution"]
pub struct CoreDistributionRuntime {
    node: Arc<CoreDreamNode>,
    epmd_lease: Option<EpmdLease>,
    accept_stop: watch::Sender<bool>,
    accept_task: Option<JoinHandle<()>>,
}

impl CoreDistributionRuntime {
    /// Starts an inbound accept loop around `node` and optional `epmd_lease`.
    ///
    /// Call [`CoreDreamNode::listen`] before calling this constructor, or use
    /// [`Self::start_with_epmd`].
    ///
    /// # Panics
    /// Panics if called outside a Tokio runtime context: the accept task is
    /// spawned with `tokio::spawn`, which requires a running runtime.
    ///
    /// # Errors
    /// Returns [`DistNodeError::NotListening`] if `node` has no bound listener.
    pub fn start(
        node: CoreDreamNode,
        epmd_lease: Option<EpmdLease>,
    ) -> Result<Self, DistNodeError> {
        Self::start_arc(Arc::new(node), epmd_lease)
    }

    /// Starts an inbound accept loop around a shared `Arc<CoreDreamNode>`.
    ///
    /// # Panics
    /// Panics if called outside a Tokio runtime context: the accept task is
    /// spawned with `tokio::spawn`, which requires a running runtime.
    ///
    /// # Errors
    /// Returns [`DistNodeError::NotListening`] if `node` has no bound listener.
    pub fn start_arc(
        node: Arc<CoreDreamNode>,
        epmd_lease: Option<EpmdLease>,
    ) -> Result<Self, DistNodeError> {
        #[cfg(feature = "quic")]
        let maybe_quic_listener = {
            let guard = node.quic_listener.read().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(Arc::clone)
        };
        #[cfg(feature = "quic")]
        if let Some(quic_listener) = maybe_quic_listener {
            let (accept_stop, mut stop_rx) = watch::channel(false);
            let shared = Arc::clone(&node.shared);
            let accept_task = tokio::spawn(async move {
                loop {
                    let mut ql = quic_listener.lock().await;
                    tokio::select! {
                        changed = stop_rx.changed() => {
                            if changed.is_err() || *stop_rx.borrow() {
                                break;
                            }
                        }
                        accepted = ql.accept() => {
                            drop(ql);
                            match accepted {
                                Ok(conn) => {
                                    if shared.shutting_down.load(Ordering::Acquire) {
                                        break;
                                    }
                                    let _ = admit_quic_peer(&shared, conn, CorePeerDirection::Inbound);
                                }
                                Err(erly_dist::tokio::quic::QuicDistError::Closed) => break,
                                Err(_) => {
                                    if shared.shutting_down.load(Ordering::Acquire) {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            });
            return Ok(Self {
                node,
                epmd_lease,
                accept_stop,
                accept_task: Some(accept_task),
            });
        }

        let tcp_listener = {
            let guard = node.listener.read().unwrap_or_else(|e| e.into_inner());
            guard.as_ref().map(Arc::clone)
        }
        .ok_or(DistNodeError::NotListening)?;

        let (accept_stop, mut stop_rx) = watch::channel(false);
        let shared = Arc::clone(&node.shared);
        #[cfg(feature = "tls")]
        let tls = node.tls.clone();
        let handshake_timeout = node.handshake_timeout;

        let accept_task = tokio::spawn(async move {
            let mut handshakes = JoinSet::new();
            loop {
                tokio::select! {
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                    Some(_) = handshakes.join_next(), if !handshakes.is_empty() => {}
                    accepted = tcp_listener.accept(), if handshakes.len() < MAX_CONCURRENT_HANDSHAKES => {
                        match accepted {
                            Ok((stream, _)) => {
                                if shared.shutting_down.load(Ordering::Acquire) {
                                    break;
                                }
                                let s = Arc::clone(&shared);
                                #[cfg(feature = "tls")]
                                let t = tls.clone();
                                handshakes.spawn(async move {
                                    let _ = accept_socket_and_admit(
                                        s,
                                        stream,
                                        #[cfg(feature = "tls")]
                                        t.as_ref(),
                                        handshake_timeout,
                                    )
                                    .await;
                                });
                            }
                            Err(err) => {
                                // The listener itself failed (EMFILE, EBADF, ...): no
                                // further inbound connections can be accepted, so the
                                // loop ends and the runtime's accept task finishes.
                                tracing::warn!(%err, "distribution listener stopped accepting");
                                break;
                            }
                        }
                    }
                }
            }
            handshakes.abort_all();
            while handshakes.join_next().await.is_some() {}
        });

        Ok(Self {
            node,
            epmd_lease,
            accept_stop,
            accept_task: Some(accept_task),
        })
    }

    /// Runs `node` without accepting connections, as OTP's `dist_listen false`
    /// does: it only dials out.
    pub fn outbound_only(node: Arc<CoreDreamNode>, epmd_lease: Option<EpmdLease>) -> Self {
        let (accept_stop, _) = watch::channel(false);
        Self {
            node,
            epmd_lease,
            accept_stop,
            accept_task: None,
        }
    }

    /// Binds `node` to `listen_addr`, registers with `epmd_lease`, and spawns the accept loop.
    ///
    /// # Errors
    /// Returns [`DistNodeError`] if listening fails.
    pub async fn start_with_epmd(
        node: CoreDreamNode,
        listen_addr: SocketAddr,
        epmd_lease: Option<EpmdLease>,
    ) -> Result<Self, DistNodeError> {
        let node = if let Some(ref lease) = epmd_lease {
            node.with_epmd(lease.address())
        } else {
            node
        };
        node.listen(listen_addr).await?;
        Self::start(node, epmd_lease)
    }

    /// Borrows the underlying [`CoreDreamNode`].
    #[must_use]
    pub fn node(&self) -> &CoreDreamNode {
        &self.node
    }

    /// Returns a cloned `Arc<CoreDreamNode>` handle.
    #[must_use]
    pub fn node_arc(&self) -> Arc<CoreDreamNode> {
        Arc::clone(&self.node)
    }

    /// Borrows the optional [`EpmdLease`].
    #[must_use]
    pub fn epmd_lease(&self) -> Option<&EpmdLease> {
        self.epmd_lease.as_ref()
    }

    /// Phase 1 shutdown: stops accepting new inbound connections and aborts in-flight handshakes
    /// while keeping existing peers live.
    pub async fn begin_shutdown(&mut self) {
        let _ = self.accept_stop.send(true);
        if let Some(task) = self.accept_task.take() {
            let _ = time::timeout(Duration::from_secs(2), task).await;
        }
    }

    /// Phase 2 shutdown: disconnects all peers, unregisters EPMD, and stops any owned [`EpmdLease`].
    pub async fn finish_shutdown(mut self) {
        self.node
            .shared
            .shutting_down
            .store(true, Ordering::Release);
        self.begin_shutdown().await;
        self.node.shutdown().await;
        if let Some(lease) = self.epmd_lease.take() {
            lease.shutdown().await;
        }
    }
}

impl Drop for CoreDistributionRuntime {
    fn drop(&mut self) {
        let _ = self.accept_stop.send(true);
        if let Some(task) = self.accept_task.take() {
            task.abort();
        }
    }
}

// ============================================================================
// Handshake Drivers & Peer Admission
// ============================================================================

enum InitiatorDialOutcome {
    Connected {
        stream: CoreStream,
        peer_info: PeerInfo,
        negotiated_dflags: DFlags,
        remainder: Vec<u8>,
    },
    SimultaneousHandover,
}

#[cfg(feature = "quic")]
enum QuicDialOutcome {
    Connected(Box<erly_dist::tokio::quic::QuicDistConnection>),
    SimultaneousHandover,
}

#[cfg(feature = "quic")]
fn map_quic_err(err: erly_dist::tokio::quic::QuicDistError) -> DistNodeError {
    match err {
        erly_dist::tokio::quic::QuicDistError::EpmdLookup(e)
        | erly_dist::tokio::quic::QuicDistError::EpmdRegister(e) => DistNodeError::Epmd(e),
        erly_dist::tokio::quic::QuicDistError::PeerNotRegistered { name } => NodeName::parse(&name)
            .map_or_else(
                |_| DistNodeError::HandshakeFailed(format!("peer '{name}' not registered")),
                |peer| DistNodeError::PeerNotRegistered { peer },
            ),
        erly_dist::tokio::quic::QuicDistError::TlsConfiguration(cfg_err) => {
            DistNodeError::TlsConfig(cfg_err)
        }
        erly_dist::tokio::quic::QuicDistError::AuthFailed { stage } => {
            DistNodeError::AuthFailed { stage }
        }
        erly_dist::tokio::quic::QuicDistError::MissingMandatoryFlags { missing } => {
            DistNodeError::MissingMandatoryFlags { missing }
        }
        erly_dist::tokio::quic::QuicDistError::InvalidConfig { reason } => {
            DistNodeError::InvalidConfig(reason.to_owned())
        }
        erly_dist::tokio::quic::QuicDistError::EndpointBind { source, .. }
        | erly_dist::tokio::quic::QuicDistError::EndpointRebind(source) => {
            DistNodeError::Io(source)
        }
        other => DistNodeError::HandshakeFailed(other.to_string()),
    }
}

async fn shutdown_peer_entry(mut entry: PeerPoolEntry, cause: Option<CoreNodeDownCause>) {
    entry.handle.closed.store(true, Ordering::Release);
    if let Some(signal) = entry.shutdown.as_ref() {
        signal.request(cause);
        if time::timeout(Duration::from_secs(2), signal.wait_finished())
            .await
            .is_err()
            && let Some(ref task) = entry.task
        {
            task.abort();
        }
    } else if let Some(ref task) = entry.task {
        task.abort();
    }
    if let Some(task) = entry.task.take() {
        let _ = time::timeout(Duration::from_secs(1), task).await;
    }
}

fn abort_peer_entry_silent(mut entry: PeerPoolEntry, cause: Option<CoreNodeDownCause>) {
    entry.handle.closed.store(true, Ordering::Release);
    if let Some(signal) = entry.shutdown.as_ref() {
        signal.request(cause);
    } else if let Some(task) = entry.task.take() {
        task.abort();
    }
}

async fn resolve_peer_socket_addr(
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<SocketAddr, DistNodeError> {
    if let Ok(addr) = format!("{host}:{port}").parse::<SocketAddr>() {
        return Ok(addr);
    }
    let mut addrs = time::timeout(timeout, tokio::net::lookup_host((host, port)))
        .await
        .map_err(|_| DistNodeError::ResolveFailed {
            host: host.to_owned(),
            port,
            reason: "DNS resolution timeout".to_owned(),
        })?
        .map_err(|e| DistNodeError::ResolveFailed {
            host: host.to_owned(),
            port,
            reason: e.to_string(),
        })?;
    addrs
        .find(SocketAddr::is_ipv4)
        .ok_or_else(|| DistNodeError::ResolveFailed {
            host: host.to_owned(),
            port,
            reason: "no IPv4 address resolved".to_owned(),
        })
}

async fn accept_socket_and_admit(
    shared: Arc<CoreSharedState>,
    tcp: TcpStream,
    #[cfg(feature = "tls")] tls: Option<&NodeTlsConfig>,
    handshake_timeout: Duration,
) -> Result<NodeName, DistNodeError> {
    if shared.shutting_down.load(Ordering::Acquire) {
        return Err(DistNodeError::HandshakeFailed(
            "node is shutting down".to_owned(),
        ));
    }
    let _ = tcp.set_nodelay(true);
    #[cfg(feature = "tls")]
    let (stream, framing) = match tls {
        None => (CoreStream::Plain(tcp), Framing::Packet2),
        Some(tls_cfg) => {
            // Built per accept, so replaced certificate files apply to the next connection.
            let server_cfg = tls_cfg.build_server_config()?;
            let acceptor = TlsAcceptor::from(server_cfg);
            let tls_stream = time::timeout(handshake_timeout, acceptor.accept(tcp))
                .await
                .map_err(|_| {
                    DistNodeError::Io(std::io::Error::new(
                        ErrorKind::TimedOut,
                        "TLS accept handshake timeout",
                    ))
                })??;
            (
                CoreStream::Tls(Box::new(TlsStream::Server(tls_stream))),
                Framing::Packet4,
            )
        }
    };
    #[cfg(not(feature = "tls"))]
    let (stream, framing) = (CoreStream::Plain(tcp), Framing::Packet2);

    let local_id = shared.handshake_identity(HandshakeRole::Acceptor);
    let AcceptedHandshake {
        stream,
        peer_info,
        negotiated_dflags,
        remainder,
        _inbound_guard,
    } = run_acceptor_handshake(
        stream,
        local_id,
        &shared,
        framing,
        handshake_timeout,
        #[cfg(feature = "tls")]
        tls.is_some_and(|config| {
            config.mode() == TlsVerifyMode::MutualAuth && config.node_name_pin()
        }),
    )
    .await?;

    let peer_name = peer_info.name.clone();
    if !admit_connected_peer(
        &shared,
        stream,
        peer_info,
        negotiated_dflags,
        remainder,
        CorePeerDirection::Inbound,
    ) {
        return Err(DistNodeError::HandshakeFailed(
            "inbound peer rejected at admission".to_owned(),
        ));
    }
    Ok(peer_name)
}

#[allow(clippy::too_many_arguments)]
async fn run_initiator_handshake(
    mut stream: CoreStream,
    local: HandshakeIdentity,
    peer: NodeName,
    cookie: &str,
    framing: Framing,
    hs_timeout: Duration,
    shared: &CoreSharedState,
    dial_token: u64,
) -> Result<InitiatorDialOutcome, DistNodeError> {
    let (mut handshake, initial_bytes) =
        Handshake::initiate(local, peer.clone(), cookie, 0, framing);
    // One setup deadline covers `send_name` through the challenge reply, as in
    // `dist_util:handshake_we_started/1`.
    let mut stage = HandshakeStage::start(hs_timeout);
    write_all_stream(&mut stream, &initial_bytes, stage.deadline).await?;

    let mut read_buf = [0u8; 4096];
    let mut missing_flags = DFlags::from_bits(0);

    let (peer_info, negotiated_flags) = 'hs: loop {
        let n = read_stream(&mut stream, &mut read_buf, stage.deadline).await?;
        if n == 0 {
            return Err(DistNodeError::HandshakeFailed(
                "EOF during initiator handshake".to_owned(),
            ));
        }
        let slice = read_buf.get(..n).unwrap_or(&[]);
        let mut events: VecDeque<HandshakeEvent> = handshake.feed_bytes(slice).into();
        while let Some(event) = events.pop_front() {
            match event {
                HandshakeEvent::WriteBytes(bytes) => {
                    // After `send_name`, the initiator's only write here is its
                    // challenge reply, after which OTP restarts the setup timer.
                    write_all_stream(&mut stream, &bytes, stage.deadline).await?;
                    stage.advance();
                }
                HandshakeEvent::HandshakeComplete {
                    peer,
                    negotiated_flags,
                } => break 'hs (peer, negotiated_flags),
                HandshakeEvent::AuthFailed { stage } => {
                    return Err(DistNodeError::AuthFailed { stage });
                }
                HandshakeEvent::MissingMandatoryFlag { flag } => {
                    missing_flags = DFlags::from_bits(missing_flags.bits() | flag.bits());
                }
                HandshakeEvent::FlagNegotiationFailed { .. } => {
                    return Err(DistNodeError::MissingMandatoryFlags {
                        missing: missing_flags,
                    });
                }
                HandshakeEvent::StatusAlive { ref peer } => {
                    let accept = shared.should_accept_alive(peer, dial_token);
                    for rev in handshake.resolve_alive(accept) {
                        match rev {
                            HandshakeEvent::WriteBytes(bytes) => {
                                write_all_stream(&mut stream, &bytes, stage.deadline).await?;
                            }
                            HandshakeEvent::Closed { reason } => {
                                return Err(map_hs_close_reason(reason));
                            }
                            _ => {}
                        }
                    }
                    if !accept {
                        return Ok(InitiatorDialOutcome::SimultaneousHandover);
                    }
                }
                HandshakeEvent::Closed { reason } => {
                    if let CloseReason::ProtocolError(ref err) = reason
                        && matches!(**err, DistError::PeerStatusNok)
                        && shared.local_name() < peer
                    {
                        return Ok(InitiatorDialOutcome::SimultaneousHandover);
                    }
                    return Err(map_hs_close_reason(reason));
                }
                HandshakeEvent::UnsupportedVersion { peer_supports } => {
                    return Err(DistNodeError::HandshakeFailed(format!(
                        "unsupported distribution version {peer_supports:?}"
                    )));
                }
                HandshakeEvent::DynamicNameProposed { name, creation } => {
                    // The first peer names a dynamic node, as `dist_util:recv_status`
                    // adopts the `named:` name and creation before the challenge.
                    // A dial that raced it to the naming loses.
                    let accept = shared.name_dynamic_node(name.clone(), creation);
                    events.extend(handshake.resolve_dynamic_name(accept));
                    if !accept {
                        return Err(DistNodeError::HandshakeFailed(
                            "this node was already named by another peer".to_owned(),
                        ));
                    }
                }
                _ => {}
            }
        }
    };

    let (_, remainder) = handshake
        .into_connection_with_remainder()
        .map_err(|_| DistNodeError::HandshakeFailed("incomplete handshake".to_owned()))?;
    Ok(InitiatorDialOutcome::Connected {
        stream,
        peer_info,
        negotiated_dflags: negotiated_flags,
        remainder,
    })
}

/// The deadline of the current handshake phase. Like OTP's `dist_util` setup
/// timer, each phase gets the whole handshake timeout and the deadline restarts
/// only where `dist_util` calls `reset_timer/1`, so a peer cannot stretch a phase
/// by trickling bytes. `None` is a timeout too large to represent: no deadline.
struct HandshakeStage {
    timeout: Duration,
    deadline: Option<time::Instant>,
}

impl HandshakeStage {
    fn start(timeout: Duration) -> Self {
        Self {
            timeout,
            deadline: time::Instant::now().checked_add(timeout),
        }
    }

    fn advance(&mut self) {
        self.deadline = time::Instant::now().checked_add(self.timeout);
    }
}

/// Runs `fut` until `deadline`, or to completion without one.
async fn until_deadline<F: std::future::Future>(
    deadline: Option<time::Instant>,
    fut: F,
) -> Result<F::Output, time::error::Elapsed> {
    match deadline {
        Some(deadline) => time::timeout_at(deadline, fut).await,
        None => Ok(fut.await),
    }
}

async fn read_exact_stream(
    stream: &mut CoreStream,
    mut buf: &mut [u8],
    deadline: Option<time::Instant>,
) -> Result<(), DistNodeError> {
    while !buf.is_empty() {
        let n = read_stream(stream, buf, deadline).await?;
        if n == 0 {
            return Err(DistNodeError::HandshakeFailed(
                "EOF during handshake frame read".to_owned(),
            ));
        }
        buf = buf.get_mut(n..).unwrap_or(&mut []);
    }
    Ok(())
}

fn send_name_creation(body: &[u8]) -> Option<u32> {
    let bytes: [u8; 4] = body.get(9..13)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

struct AcceptedHandshake<'a> {
    stream: CoreStream,
    peer_info: PeerInfo,
    negotiated_dflags: DFlags,
    remainder: Vec<u8>,
    _inbound_guard: Option<InboundHandshakeGuard<'a>>,
}

async fn run_acceptor_handshake<'a>(
    mut stream: CoreStream,
    local: HandshakeIdentity,
    shared: &'a CoreSharedState,
    framing: Framing,
    hs_timeout: Duration,
    #[cfg(feature = "tls")] pin_peer_name: bool,
) -> Result<AcceptedHandshake<'a>, DistNodeError> {
    let prefix_len = framing.prefix_len();
    let mut prefix_buf = [0u8; 4];
    let prefix_slice = prefix_buf.get_mut(..prefix_len).unwrap_or(&mut []);
    let mut stage = HandshakeStage::start(hs_timeout);
    read_exact_stream(&mut stream, prefix_slice, stage.deadline).await?;
    let frame_len = framing.decode_len(prefix_slice).unwrap_or(0);
    if frame_len == 0 || frame_len > MAX_HANDSHAKE_FRAME_LEN {
        return Err(DistNodeError::HandshakeFailed(format!(
            "invalid initial send_name frame length {frame_len}"
        )));
    }
    let mut initial_frame = vec![0u8; prefix_len + frame_len];
    if let Some(dst_prefix) = initial_frame.get_mut(..prefix_len) {
        dst_prefix.copy_from_slice(prefix_slice);
    }
    if let Some(dst_body) = initial_frame.get_mut(prefix_len..) {
        read_exact_stream(&mut stream, dst_body, stage.deadline).await?;
    }

    let parsed_static_peer = initial_frame
        .get(prefix_len..)
        .and_then(erly_dist::send_name_peer);
    let incoming_creation = parsed_static_peer
        .as_ref()
        .and_then(|_| initial_frame.get(prefix_len..).and_then(send_name_creation));

    let mut handshake = Handshake::accept(local, "", framing).with_deferred_accept_cookie();
    let mut observed_connection_id = None;
    let mut observed_shutdown = None;
    let mut inbound_guard = None;
    if let Some(ref peer) = parsed_static_peer {
        if shared.is_peer_blocked(peer) {
            return Err(DistNodeError::HandshakeFailed(format!(
                "inbound peer '{peer}' is blocked by network partition"
            )));
        }
        let local_name = shared.local_name();
        let reject_nok = {
            let peers = shared.peers.lock().unwrap_or_else(|e| e.into_inner());
            let mut pending_dials = shared
                .pending_outbound_dials
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut active_inbound = shared
                .active_inbound_handshakes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = peers.get(peer).filter(|entry| !entry.handle.is_closed()) {
                observed_connection_id = Some(entry.handle.connection_id);
                observed_shutdown = entry.shutdown.clone();
                handshake.mark_up_pending();
                false
            } else if pending_dials.contains_key(peer) {
                if local_name > *peer {
                    true
                } else {
                    pending_dials.remove(peer);
                    handshake.mark_allow_simultaneous();
                    *active_inbound.entry(peer.clone()).or_insert(0) += 1;
                    inbound_guard = Some(InboundHandshakeGuard {
                        shared,
                        peer: peer.clone(),
                    });
                    false
                }
            } else {
                *active_inbound.entry(peer.clone()).or_insert(0) += 1;
                inbound_guard = Some(InboundHandshakeGuard {
                    shared,
                    peer: peer.clone(),
                });
                false
            }
        };
        if reject_nok {
            let nok_frame = framing.frame(b"snok");
            let _ = write_all_stream(&mut stream, &nok_frame, stage.deadline).await;
            return Err(DistNodeError::HandshakeFailed(format!(
                "simultaneous connect from '{peer}' rejected (nok_pending)"
            )));
        }
    }

    let mut read_buf = [0u8; 4096];
    let mut missing_flags = DFlags::from_bits(0);
    let mut events: VecDeque<HandshakeEvent> = handshake.feed_bytes(&initial_frame).into();

    let (peer_info, negotiated_flags) = 'hs: loop {
        while let Some(event) = events.pop_front() {
            match event {
                HandshakeEvent::WriteBytes(bytes) => {
                    // The acceptor's writes are its status, challenge, and
                    // challenge ack; `dist_util` restarts the timer after each
                    // of the first two, and the ack ends the handshake.
                    write_all_stream(&mut stream, &bytes, stage.deadline).await?;
                    stage.advance();
                }
                HandshakeEvent::CookieSelection { peer } => {
                    if shared.is_peer_blocked(&peer) {
                        return Err(DistNodeError::HandshakeFailed(format!(
                            "inbound peer '{peer}' is blocked by network partition"
                        )));
                    }
                    // The final peer name is known here, before WaitPending can
                    // retire an incumbent or the handshake can acknowledge it.
                    #[cfg(feature = "tls")]
                    if pin_peer_name && let CoreStream::Tls(tls) = &stream {
                        let certs = match tls.as_ref() {
                            TlsStream::Server(s) => s.get_ref().1.peer_certificates(),
                            TlsStream::Client(c) => c.get_ref().1.peer_certificates(),
                        };
                        let leaf = certs.and_then(|c| c.first()).ok_or_else(|| {
                            DistNodeError::HandshakeFailed(
                                "mutual TLS acceptor missing client certificate".to_owned(),
                            )
                        })?;
                        erly_dist::tokio::tls::verify_node_name_pin(leaf, &peer)
                            .map_err(|err| DistNodeError::HandshakeFailed(err.to_string()))?;
                    }
                    let cookie = shared.handshake_cookie(&peer, hs_timeout).await;
                    events.extend(handshake.resolve_accept_cookie(cookie.map(Some)));
                }
                HandshakeEvent::WaitPending { peer_name } => {
                    let old_entry = match shared.resolve_pending_peer(
                        &peer_name,
                        observed_connection_id,
                        observed_shutdown.as_deref(),
                        incoming_creation,
                    )? {
                        PendingPeerResolution::None => None,
                        PendingPeerResolution::Replace(old) => Some(old),
                        PendingPeerResolution::LiveSameCreation(shutdown) => {
                            if let Some(signal) = shutdown {
                                let wait_budget = hs_timeout.min(Duration::from_millis(200));
                                let _ = time::timeout(wait_budget, signal.wait_finished()).await;
                            }
                            match shared.resolve_pending_peer(
                                &peer_name,
                                observed_connection_id,
                                observed_shutdown.as_deref(),
                                incoming_creation,
                            )? {
                                PendingPeerResolution::None => None,
                                PendingPeerResolution::Replace(old) => Some(old),
                                PendingPeerResolution::LiveSameCreation(_) => {
                                    return Err(DistNodeError::HandshakeFailed(format!(
                                        "healthy same-creation connection to '{peer_name}' is still active"
                                    )));
                                }
                            }
                        }
                    };
                    if let Some(old) = old_entry {
                        let old_vis = old.handle.visible;
                        let old_cid = old.handle.connection_id;
                        shutdown_peer_entry(old, Some(CoreNodeDownCause::ConnectionClosed)).await;
                        shared.notify_nodedown(
                            &peer_name,
                            old_vis,
                            old_cid,
                            CoreNodeDownCause::ConnectionClosed,
                        );
                        shared.push_node_event(CoreNodeEvent::NodeDown {
                            peer: peer_name,
                            cause: CoreNodeDownCause::ConnectionClosed,
                        });
                    }
                    events.extend(handshake.resolve_pending());
                }
                HandshakeEvent::HandshakeComplete {
                    peer,
                    negotiated_flags,
                } => break 'hs (peer, negotiated_flags),
                HandshakeEvent::AuthFailed { stage } => {
                    return Err(DistNodeError::AuthFailed { stage });
                }
                HandshakeEvent::MissingMandatoryFlag { flag } => {
                    missing_flags = DFlags::from_bits(missing_flags.bits() | flag.bits());
                }
                HandshakeEvent::FlagNegotiationFailed { .. } => {
                    return Err(DistNodeError::MissingMandatoryFlags {
                        missing: missing_flags,
                    });
                }
                HandshakeEvent::Closed { reason } => {
                    return Err(map_hs_close_reason(reason));
                }
                HandshakeEvent::UnsupportedVersion { peer_supports } => {
                    return Err(DistNodeError::HandshakeFailed(format!(
                        "unsupported distribution version {peer_supports:?}"
                    )));
                }
                _ => {}
            }
        }

        let n = read_stream(&mut stream, &mut read_buf, stage.deadline).await?;
        if n == 0 {
            return Err(DistNodeError::HandshakeFailed(
                "EOF during acceptor handshake".to_owned(),
            ));
        }
        let slice = read_buf.get(..n).unwrap_or(&[]);
        events.extend(handshake.feed_bytes(slice));
    };

    let (_, remainder) = handshake
        .into_connection_with_remainder()
        .map_err(|_| DistNodeError::HandshakeFailed("incomplete handshake".to_owned()))?;
    Ok(AcceptedHandshake {
        stream,
        peer_info,
        negotiated_dflags: negotiated_flags,
        remainder,
        _inbound_guard: inbound_guard,
    })
}

async fn read_stream(
    stream: &mut CoreStream,
    buf: &mut [u8],
    deadline: Option<time::Instant>,
) -> Result<usize, DistNodeError> {
    let fut = async {
        match stream {
            CoreStream::Plain(tcp) => tcp.read(buf).await,
            #[cfg(feature = "tls")]
            CoreStream::Tls(tls) => tls.read(buf).await,
        }
    };
    Ok(until_deadline(deadline, fut).await.map_err(|_| {
        DistNodeError::Io(std::io::Error::new(
            ErrorKind::TimedOut,
            "handshake read timeout",
        ))
    })??)
}

async fn write_all_stream(
    stream: &mut CoreStream,
    buf: &[u8],
    deadline: Option<time::Instant>,
) -> Result<(), DistNodeError> {
    let fut = async {
        match stream {
            CoreStream::Plain(tcp) => tcp.write_all(buf).await,
            #[cfg(feature = "tls")]
            CoreStream::Tls(tls) => tls.write_all(buf).await,
        }
    };
    until_deadline(deadline, fut).await.map_err(|_| {
        DistNodeError::Io(std::io::Error::new(
            ErrorKind::TimedOut,
            "handshake write timeout",
        ))
    })??;
    Ok(())
}

fn map_hs_close_reason(reason: CloseReason) -> DistNodeError {
    DistNodeError::HandshakeFailed(format!("closed during handshake: {reason:?}"))
}

// ============================================================================
// Peer Task & Non-Blocking Wire Framing Bridge
// ============================================================================

/// A connection's distribution engine, with `transport` applying its framing
/// before the node's fun resolvers are installed. It interns the peer's
/// `(name, creation)` in the node table, so it is built only once the
/// connection is admitted.
fn new_core_peer(
    shared: &CoreSharedState,
    peer_name: &NodeName,
    peer_creation: u32,
    negotiated_dflags: DFlags,
    transport: impl FnOnce(&mut CoreDistPeer),
) -> CoreDistPeer {
    let mut core_peer = CoreDistPeer::new(
        shared.vm_identity(),
        peer_name.as_str(),
        peer_creation,
        negotiated_dflags,
        &shared.atoms,
        &shared.nodes,
    );
    transport(&mut core_peer);
    core_peer.framer.local_funs = shared
        .local_funs
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    core_peer.export_stubs = shared
        .export_stubs
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    core_peer
}

fn admit_connected_peer(
    shared: &Arc<CoreSharedState>,
    stream: CoreStream,
    peer_info: PeerInfo,
    negotiated_dflags: DFlags,
    remainder: Vec<u8>,
    direction: CorePeerDirection,
) -> bool {
    if shared.shutting_down.load(Ordering::Acquire) || shared.is_peer_blocked(&peer_info.name) {
        return false;
    }
    let peer_name = peer_info.name.clone();
    let peer_creation = peer_info.creation;
    let visible = negotiated_dflags.contains(DFlag::Published);
    let max_tx_queue_bytes = shared.max_tx_queue_bytes.load(Ordering::Acquire);

    enum AdmitDecision {
        RejectIncoming,
        Accept {
            displaced: Option<(PeerPoolEntry, bool)>,
            emit_nodeup: bool,
        },
    }

    let conn_id = shared.next_conn_id.fetch_add(1, Ordering::AcqRel);
    let wire_tx_bytes = Arc::new(AtomicUsize::new(0));
    let pending_cmd_bytes = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(AtomicBool::new(false));
    let busy_senders = Arc::new(Mutex::new(Vec::new()));
    let (cmd_tx, cmd_rx) = mpsc::channel(MAX_PEER_CMD_QUEUE);
    let shutdown = PeerShutdownSignal::new();

    let decision = {
        let mut peers = shared.peers.lock().unwrap_or_else(|e| e.into_inner());
        if shared.shutting_down.load(Ordering::Acquire) || shared.is_peer_blocked(&peer_name) {
            drop(stream);
            AdmitDecision::RejectIncoming
        } else if let Some(existing) = peers.get(&peer_name)
            && !existing.handle.is_closed()
            && existing.handle.direction != direction
            && existing.handle.peer_creation == peer_creation
            && !shared.incoming_wins_simultaneous(&peer_name, direction)
        {
            drop(stream);
            AdmitDecision::RejectIncoming
        } else {
            let displaced_entry = peers.remove(&peer_name);
            let silent_handover = displaced_entry.as_ref().is_some_and(|old| {
                !old.handle.is_closed()
                    && old.handle.direction != direction
                    && old.handle.peer_creation == peer_creation
            });
            let emit_nodeup = !silent_handover;
            let displaced = displaced_entry.map(|old| (old, !silent_handover));
            let core_peer =
                new_core_peer(shared, &peer_name, peer_creation, negotiated_dflags, |_| {});
            let handle = CorePeerHandle {
                peer_name: peer_name.clone(),
                connection_id: conn_id,
                peer_slot: core_peer.peer_slot,
                peer_creation,
                direction,
                visible,
                negotiated_dflags,
                max_tx_queue_bytes,
                wire_tx_bytes: Arc::clone(&wire_tx_bytes),
                pending_cmd_bytes: Arc::clone(&pending_cmd_bytes),
                closed: Arc::clone(&closed),
                cmd_tx,
                busy_senders: Arc::clone(&busy_senders),
                #[cfg(feature = "quic")]
                quic_stats: None,
            };
            let shared_task = Arc::clone(shared);
            let peer_name_task = peer_name.clone();
            let shutdown_task = Arc::clone(&shutdown);
            let task = tokio::spawn(async move {
                run_core_peer_task(
                    shared_task,
                    peer_name_task,
                    conn_id,
                    visible,
                    stream,
                    core_peer,
                    remainder,
                    cmd_rx,
                    shutdown_task,
                    wire_tx_bytes,
                    pending_cmd_bytes,
                    closed,
                    busy_senders,
                )
                .await;
            });
            peers.insert(
                peer_name.clone(),
                PeerPoolEntry {
                    handle,
                    shutdown: Some(shutdown),
                    task: Some(task),
                },
            );
            AdmitDecision::Accept {
                displaced,
                emit_nodeup,
            }
        }
    };

    match decision {
        AdmitDecision::RejectIncoming => false,
        AdmitDecision::Accept {
            displaced,
            emit_nodeup,
        } => {
            if let Some((old, announce_down)) = displaced {
                let old_vis = old.handle.visible;
                let old_cid = old.handle.connection_id;
                if announce_down {
                    abort_peer_entry_silent(old, Some(CoreNodeDownCause::ConnectionClosed));
                    shared.notify_nodedown(
                        &peer_name,
                        old_vis,
                        old_cid,
                        CoreNodeDownCause::ConnectionClosed,
                    );
                    shared.push_node_event(CoreNodeEvent::NodeDown {
                        peer: peer_name.clone(),
                        cause: CoreNodeDownCause::ConnectionClosed,
                    });
                } else {
                    abort_peer_entry_silent(old, None);
                }
            }
            {
                shared
                    .known_nodes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(peer_name.clone());
            }
            if emit_nodeup {
                shared.notify_nodeup(&peer_name, visible, conn_id);
                shared.push_node_event(CoreNodeEvent::NodeUp {
                    peer: peer_name,
                    visible,
                    connection_id: conn_id,
                });
            }
            shared.sync_hub_membership_after_peer_change();
            shared.peer_admitted_notify.notify_waiters();
            true
        }
    }
}

/// Cancellation-safe teardown guard owned by each peer task.
///
/// Delivers local `'EXIT'`/`'DOWN'` signals (`on_nodedown`), notifies
/// `monitor_nodes` watchers (`on_peer_task_exited`), resumes all suspended
/// `busy_senders`, and signals `shutdown.mark_finished()` synchronously BEFORE
/// any bounded socket `shutdown()`/`close()`, and still executes on `Drop` if
/// the peer task is ever aborted mid-flight.
struct PeerExitGuard<'a> {
    shared: &'a CoreSharedState,
    peer_name: &'a NodeName,
    connection_id: u64,
    visible: bool,
    core_peer: Option<CoreDistPeer>,
    closed: &'a AtomicBool,
    wire_tx_bytes: &'a AtomicUsize,
    busy_senders: &'a Mutex<Vec<RawWord>>,
    shutdown: &'a PeerShutdownSignal,
    finalized: bool,
}

impl PeerExitGuard<'_> {
    #[inline]
    fn peer_mut(&mut self) -> &mut CoreDistPeer {
        self.core_peer
            .as_mut()
            .expect("core_peer present until finalize_local_state")
    }

    fn finalize_local_state(&mut self, exit_cause: Option<CoreNodeDownCause>) {
        if self.finalized {
            return;
        }
        self.finalized = true;
        self.closed.store(true, Ordering::Release);
        self.wire_tx_bytes.store(0, Ordering::Release);
        let nd_reason = exit_cause.and_then(CoreNodeDownCause::to_node_down_reason);
        if let Some(mut core_peer) = self.core_peer.take() {
            let _ = core_peer.on_nodedown(&self.shared.dir, &self.shared.atoms, nd_reason);
            self.shared.report_retired_monitors(&mut core_peer);
        }
        self.shared.on_peer_task_exited(
            self.peer_name,
            self.connection_id,
            self.visible,
            exit_cause,
        );
        {
            let mut waiters = self.busy_senders.lock().unwrap_or_else(|e| e.into_inner());
            for pid in waiters.drain(..) {
                let _ = self.shared.dir.send_signal(pid, SignalEnvelope::PollHome);
            }
        }
        self.shutdown.mark_finished();
    }
}

impl Drop for PeerExitGuard<'_> {
    fn drop(&mut self) {
        let cause = self
            .shutdown
            .requested_cause()
            .unwrap_or(Some(CoreNodeDownCause::ConnectionClosed));
        self.finalize_local_state(cause);
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_core_peer_task(
    shared: Arc<CoreSharedState>,
    peer_name: NodeName,
    connection_id: u64,
    visible: bool,
    stream: CoreStream,
    core_peer: CoreDistPeer,
    remainder: Vec<u8>,
    mut cmd_rx: mpsc::Receiver<QueuedPeerCmd>,
    shutdown: Arc<PeerShutdownSignal>,
    wire_tx_bytes: Arc<AtomicUsize>,
    pending_cmd_bytes: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
    busy_senders: Arc<Mutex<Vec<RawWord>>>,
) {
    // Resumes the senders suspended on this connection once it is no longer busy.
    let resume_senders_if_admitting = || {
        let mut waiters = busy_senders.lock().unwrap_or_else(|e| e.into_inner());
        if waiters.is_empty() {
            return;
        }
        let queued = wire_tx_bytes
            .load(Ordering::Acquire)
            .saturating_add(pending_cmd_bytes.load(Ordering::Acquire));
        let max = shared.max_tx_queue_bytes.load(Ordering::Acquire);
        if core_node_can_admit_tx(queued, max) {
            for pid in waiters.drain(..) {
                let _ = shared.dir.send_signal(pid, SignalEnvelope::PollHome);
            }
        }
    };
    let mut exit_guard = PeerExitGuard {
        shared: &shared,
        peer_name: &peer_name,
        connection_id,
        visible,
        core_peer: Some(core_peer),
        closed: &closed,
        wire_tx_bytes: &wire_tx_bytes,
        busy_senders: &busy_senders,
        shutdown: &shutdown,
        finalized: false,
    };

    let (mut rd, mut wr) = stream.into_split();
    let mut rx_buf: Vec<u8> = remainder;
    let mut read_scratch = vec![0u8; 64 * 1024];
    let mut pending_tx = PendingTxBatch::new();

    let mut tick_rx = shared.tick_config.subscribe();
    let tick = *tick_rx.borrow_and_update();
    let mut net_ticktime = tick.net_ticktime;
    let mut tick_interval = tick.interval();
    let mut last_write_at = Instant::now();
    let mut next_tick_at = last_write_at + tick_interval;
    let mut not_responding_at = Instant::now() + net_ticktime;
    let mut write_stall_deadline: Option<Instant> = None;
    let mut bytes_received_total: u64 = 0;
    let mut bytes_received_at_last_tick: u64 = 0;

    // Process any post-handshake remainder pipelined with challenge_ack.
    if !rx_buf.is_empty()
        && let Err(cause) =
            process_inbound_rx_buf(&shared, &peer_name, exit_guard.peer_mut(), &mut rx_buf)
    {
        finalize_peer_exit(
            &mut exit_guard,
            Some(cause),
            &closed,
            &mut cmd_rx,
            &wire_tx_bytes,
            &pending_cmd_bytes,
            &mut wr,
        )
        .await;
        return;
    }

    let exit_cause: Option<CoreNodeDownCause>;

    loop {
        pending_tx.refill_from(exit_guard.peer_mut());
        update_tx_gauge(exit_guard.peer_mut(), pending_tx.bytes, &wire_tx_bytes);
        resume_senders_if_admitting();

        // Enforce tick emission, silence timeout, and write-stall timeout at the top of every
        // iteration so continuous read or command traffic cannot starve timer enforcement.
        let now = Instant::now();
        if now >= not_responding_at {
            exit_cause = Some(CoreNodeDownCause::NetTickTimeout);
            break;
        }
        if let Some(stall_at) = write_stall_deadline
            && now >= stall_at
        {
            exit_cause = Some(CoreNodeDownCause::SendNetTickFailed);
            break;
        }
        let mut has_pending_tx = !pending_tx.is_empty();
        if now >= next_tick_at {
            let should_tick = if visible {
                now.saturating_duration_since(last_write_at) >= tick_interval
                    && !has_pending_tx
                    && exit_guard.peer_mut().tx_queue.is_empty()
            } else {
                bytes_received_total == bytes_received_at_last_tick
                    || now.saturating_duration_since(last_write_at) >= tick_interval
            };
            if should_tick {
                exit_guard.peer_mut().queue_heartbeat_tick();
                bytes_received_at_last_tick = bytes_received_total;
                pending_tx.refill_from(exit_guard.peer_mut());
                has_pending_tx = !pending_tx.is_empty();
                update_tx_gauge(exit_guard.peer_mut(), pending_tx.bytes, &wire_tx_bytes);
            }
            next_tick_at = now + tick_interval;
        }
        if has_pending_tx {
            if write_stall_deadline.is_none() {
                write_stall_deadline = Some(now + net_ticktime);
            }
        } else {
            write_stall_deadline = None;
        }

        let mut next_deadline = next_tick_at.min(not_responding_at);
        if let Some(stall_at) = write_stall_deadline
            && stall_at < next_deadline
        {
            next_deadline = stall_at;
        }

        tokio::select! {
            cause = shutdown.wait_requested() => {
                exit_cause = cause;
                break;
            }

            Ok(()) = tick_rx.changed() => {
                let tick = *tick_rx.borrow_and_update();
                net_ticktime = tick.net_ticktime;
                tick_interval = tick.interval();
                let t_now = Instant::now();
                next_tick_at = t_now + tick_interval;
                not_responding_at = t_now + net_ticktime;
                if write_stall_deadline.is_some() {
                    write_stall_deadline = Some(t_now + net_ticktime);
                }
            }

            cmd_opt = cmd_rx.recv() => {
                let Some(queued_cmd) = cmd_opt else {
                    exit_cause = Some(CoreNodeDownCause::ConnectionClosed);
                    break;
                };
                let (released_est, fatal) = apply_peer_cmd_quantum(&shared, exit_guard.peer_mut(), queued_cmd, &mut cmd_rx);
                // Publish framed `wire_tx_bytes` BEFORE releasing `pending_cmd_bytes` so
                // concurrent senders never observe an artificial zero-byte dip.
                update_tx_gauge(exit_guard.peer_mut(), pending_tx.bytes, &wire_tx_bytes);
                if released_est > 0 {
                    pending_cmd_bytes.fetch_sub(released_est, Ordering::AcqRel);
                }
                if fatal.is_some() {
                    exit_cause = fatal;
                    break;
                }
            }

            write_res = pending_tx.write_some(&mut wr), if has_pending_tx => {
                match write_res {
                    Ok(0) => {
                        exit_cause = Some(CoreNodeDownCause::ConnectionClosed);
                        break;
                    }
                    Ok(n) => {
                        pending_tx.advance(n);
                        let t_now = Instant::now();
                        last_write_at = t_now;
                        next_tick_at = t_now + tick_interval;
                        if !pending_tx.is_empty() || !exit_guard.peer_mut().tx_queue.is_empty() {
                            write_stall_deadline = Some(t_now + net_ticktime);
                        } else {
                            write_stall_deadline = None;
                        }
                    }
                    Err(_) => {
                        let only_tick = pending_tx.is_only_tick();
                        exit_cause = Some(if only_tick {
                            CoreNodeDownCause::SendNetTickFailed
                        } else {
                            CoreNodeDownCause::ConnectionClosed
                        });
                        break;
                    }
                }
            }

            read_res = rd.read(&mut read_scratch) => {
                match read_res {
                    Ok(0) => {
                        exit_cause = Some(CoreNodeDownCause::ConnectionClosed);
                        break;
                    }
                    Ok(n) => {
                        let t_now = Instant::now();
                        not_responding_at = t_now + net_ticktime;
                        bytes_received_total = bytes_received_total.saturating_add(n as u64);
                        if let Some(chunk) = read_scratch.get(..n) {
                            rx_buf.extend_from_slice(chunk);
                        }
                        if let Err(cause) = process_inbound_rx_buf(&shared, &peer_name, exit_guard.peer_mut(), &mut rx_buf) {
                            exit_cause = Some(cause);
                            break;
                        }
                    }
                    Err(_) => {
                        exit_cause = Some(CoreNodeDownCause::ConnectionClosed);
                        break;
                    }
                }
            }

            _ = time::sleep_until(tokio::time::Instant::from_std(next_deadline)) => {}
        }
    }

    finalize_peer_exit(
        &mut exit_guard,
        exit_cause,
        &closed,
        &mut cmd_rx,
        &wire_tx_bytes,
        &pending_cmd_bytes,
        &mut wr,
    )
    .await;
}

async fn finalize_peer_exit(
    exit_guard: &mut PeerExitGuard<'_>,
    exit_cause: Option<CoreNodeDownCause>,
    closed: &AtomicBool,
    cmd_rx: &mut mpsc::Receiver<QueuedPeerCmd>,
    wire_tx_bytes: &AtomicUsize,
    pending_cmd_bytes: &AtomicUsize,
    wr: &mut CoreWriteHalf,
) {
    retire_peer_queue(closed, cmd_rx, wire_tx_bytes, pending_cmd_bytes).await;
    // Deliver local `'EXIT'`/`'DOWN'` signals, wake all `busy_senders`, and
    // signal shutdown completion BEFORE attempting bounded socket `shutdown()`
    // so a wedged TCP/TLS peer can never delay or skip local cleanup.
    exit_guard.finalize_local_state(exit_cause);
    let _ = time::timeout(Duration::from_millis(500), wr.shutdown()).await;
}

/// Closes a retiring connection's command queue. Later enqueues fail with
/// `NotConnected` and roll back their own byte reservation, while every command
/// still queued, or sent through a permit reserved before the close, releases
/// its reservation here, so each is released exactly once. Permits are held
/// only between a reservation and its send, so the drain ends promptly.
async fn retire_peer_queue(
    closed: &AtomicBool,
    cmd_rx: &mut mpsc::Receiver<QueuedPeerCmd>,
    wire_tx_bytes: &AtomicUsize,
    pending_cmd_bytes: &AtomicUsize,
) {
    closed.store(true, Ordering::Release);
    cmd_rx.close();
    while let Some(queued) = cmd_rx.recv().await {
        pending_cmd_bytes.fetch_sub(queued.est_bytes, Ordering::AcqRel);
    }
    wire_tx_bytes.store(0, Ordering::Release);
}

#[cfg(feature = "quic")]
fn admit_quic_peer(
    shared: &Arc<CoreSharedState>,
    conn: erly_dist::tokio::quic::QuicDistConnection,
    direction: CorePeerDirection,
) -> bool {
    if shared.shutting_down.load(Ordering::Acquire) || shared.is_peer_blocked(&conn.peer().name) {
        return false;
    }
    let peer_name = conn.peer().name.clone();
    let peer_creation = conn.peer().creation;
    let negotiated_dflags = conn.negotiated_flags();
    let visible = negotiated_dflags.contains(DFlag::Published);
    let max_tx_queue_bytes = shared.max_tx_queue_bytes.load(Ordering::Acquire);

    enum AdmitDecision {
        RejectIncoming,
        Accept {
            displaced: Option<(PeerPoolEntry, bool)>,
            emit_nodeup: bool,
        },
    }

    let conn_id = shared.next_conn_id.fetch_add(1, Ordering::AcqRel);
    let wire_tx_bytes = Arc::new(AtomicUsize::new(0));
    let pending_cmd_bytes = Arc::new(AtomicUsize::new(0));
    let closed = Arc::new(AtomicBool::new(false));
    let busy_senders = Arc::new(Mutex::new(Vec::new()));
    let quic_stats = Arc::new(RwLock::new(conn.stats()));
    let (cmd_tx, cmd_rx) = mpsc::channel(MAX_PEER_CMD_QUEUE);
    let shutdown = PeerShutdownSignal::new();

    let decision = {
        let mut peers = shared.peers.lock().unwrap_or_else(|e| e.into_inner());
        if shared.shutting_down.load(Ordering::Acquire) || shared.is_peer_blocked(&peer_name) {
            drop(conn);
            AdmitDecision::RejectIncoming
        } else if let Some(existing) = peers.get(&peer_name)
            && !existing.handle.is_closed()
            && existing.handle.direction != direction
            && existing.handle.peer_creation == peer_creation
            && !shared.incoming_wins_simultaneous(&peer_name, direction)
        {
            drop(conn);
            AdmitDecision::RejectIncoming
        } else {
            let displaced_entry = peers.remove(&peer_name);
            let silent_handover = displaced_entry.as_ref().is_some_and(|old| {
                !old.handle.is_closed()
                    && old.handle.direction != direction
                    && old.handle.peer_creation == peer_creation
            });
            let emit_nodeup = !silent_handover;
            let displaced = displaced_entry.map(|old| (old, !silent_handover));
            let core_peer = new_core_peer(
                shared,
                &peer_name,
                peer_creation,
                negotiated_dflags,
                crate::quic_bridge::QuicWireBridge::configure_peer,
            );
            let handle = CorePeerHandle {
                peer_name: peer_name.clone(),
                connection_id: conn_id,
                peer_slot: core_peer.peer_slot,
                peer_creation,
                direction,
                visible,
                negotiated_dflags,
                max_tx_queue_bytes,
                wire_tx_bytes: Arc::clone(&wire_tx_bytes),
                pending_cmd_bytes: Arc::clone(&pending_cmd_bytes),
                closed: Arc::clone(&closed),
                cmd_tx,
                busy_senders: Arc::clone(&busy_senders),
                quic_stats: Some(Arc::clone(&quic_stats)),
            };
            let shared_task = Arc::clone(shared);
            let peer_name_task = peer_name.clone();
            let shutdown_task = Arc::clone(&shutdown);
            let task = tokio::spawn(async move {
                run_quic_peer_task(
                    shared_task,
                    peer_name_task,
                    conn_id,
                    visible,
                    conn,
                    core_peer,
                    cmd_rx,
                    shutdown_task,
                    wire_tx_bytes,
                    pending_cmd_bytes,
                    closed,
                    busy_senders,
                    quic_stats,
                )
                .await;
            });
            peers.insert(
                peer_name.clone(),
                PeerPoolEntry {
                    handle,
                    shutdown: Some(shutdown),
                    task: Some(task),
                },
            );
            AdmitDecision::Accept {
                displaced,
                emit_nodeup,
            }
        }
    };

    match decision {
        AdmitDecision::RejectIncoming => false,
        AdmitDecision::Accept {
            displaced,
            emit_nodeup,
        } => {
            if let Some((old, announce_down)) = displaced {
                let old_vis = old.handle.visible;
                let old_cid = old.handle.connection_id;
                if announce_down {
                    abort_peer_entry_silent(old, Some(CoreNodeDownCause::ConnectionClosed));
                    shared.notify_nodedown(
                        &peer_name,
                        old_vis,
                        old_cid,
                        CoreNodeDownCause::ConnectionClosed,
                    );
                    shared.push_node_event(CoreNodeEvent::NodeDown {
                        peer: peer_name.clone(),
                        cause: CoreNodeDownCause::ConnectionClosed,
                    });
                } else {
                    abort_peer_entry_silent(old, None);
                }
            }
            {
                shared
                    .known_nodes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(peer_name.clone());
            }
            if emit_nodeup {
                shared.notify_nodeup(&peer_name, visible, conn_id);
                shared.push_node_event(CoreNodeEvent::NodeUp {
                    peer: peer_name,
                    visible,
                    connection_id: conn_id,
                });
            }
            shared.sync_hub_membership_after_peer_change();
            shared.peer_admitted_notify.notify_waiters();
            true
        }
    }
}

#[cfg(feature = "quic")]
#[allow(clippy::too_many_arguments)]
async fn run_quic_peer_task(
    shared: Arc<CoreSharedState>,
    peer_name: NodeName,
    connection_id: u64,
    visible: bool,
    mut conn: erly_dist::tokio::quic::QuicDistConnection,
    core_peer: CoreDistPeer,
    mut cmd_rx: mpsc::Receiver<QueuedPeerCmd>,
    shutdown: Arc<PeerShutdownSignal>,
    wire_tx_bytes: Arc<AtomicUsize>,
    pending_cmd_bytes: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
    busy_senders: Arc<Mutex<Vec<RawWord>>>,
    quic_stats: Arc<RwLock<QuicDistStats>>,
) {
    use crate::quic_bridge::{
        OutboundRawQuicFrame, QuicInboundFrame, QuicWireBridge, RawEnqueueError,
        causal_lane_for_sender, to_quic_sender_key,
    };

    let resume_senders_if_admitting = || {
        let mut waiters = busy_senders.lock().unwrap_or_else(|e| e.into_inner());
        if waiters.is_empty() {
            return;
        }
        let queued = wire_tx_bytes
            .load(Ordering::Acquire)
            .saturating_add(pending_cmd_bytes.load(Ordering::Acquire));
        let max = shared.max_tx_queue_bytes.load(Ordering::Acquire);
        if core_node_can_admit_tx(queued, max) {
            for pid in waiters.drain(..) {
                let _ = shared.dir.send_signal(pid, SignalEnvelope::PollHome);
            }
        }
    };

    let mut exit_guard = PeerExitGuard {
        shared: &shared,
        peer_name: &peer_name,
        connection_id,
        visible,
        core_peer: Some(core_peer),
        closed: &closed,
        wire_tx_bytes: &wire_tx_bytes,
        busy_senders: &busy_senders,
        shutdown: &shutdown,
        finalized: false,
    };

    let mut deferred_outbound: VecDeque<OutboundRawQuicFrame> = VecDeque::new();
    let flush_outbound = |conn: &mut erly_dist::tokio::quic::QuicDistConnection,
                          core_peer: &mut CoreDistPeer,
                          deferred: &mut VecDeque<OutboundRawQuicFrame>,
                          wire_tx_bytes: &AtomicUsize,
                          quic_stats: &RwLock<QuicDistStats>|
     -> Result<(), CoreNodeDownCause> {
        for frame in QuicWireBridge::drain_outbound_frames(core_peer) {
            deferred.push_back(frame);
        }
        // Push deferred frames into their QUIC causal lanes while preserving
        // per-lane FIFO: if one lane hits its per-lane watermark (`BufferFull`),
        // defer further frames on that lane while allowing unrelated lanes to
        // keep making progress.
        let lane_count = conn.lane_count();
        let mut blocked_lanes = HashSet::new();
        let mut still_deferred = VecDeque::new();
        while let Some(frame) = deferred.pop_front() {
            let sender = frame.sender;
            let class = frame.class;
            let quic_sender = to_quic_sender_key(sender);
            let lane = causal_lane_for_sender(quic_sender, lane_count);
            if blocked_lanes.contains(&lane) {
                still_deferred.push_back(frame);
                continue;
            }
            match conn.enqueue_raw_frame(quic_sender, class, frame.body) {
                Ok(()) => {}
                Err(RawEnqueueError::BufferFull { body, .. }) => {
                    blocked_lanes.insert(lane);
                    still_deferred.push_back(OutboundRawQuicFrame {
                        sender,
                        class,
                        body,
                    });
                }
                Err(RawEnqueueError::Fatal(_)) => {
                    return Err(CoreNodeDownCause::ConnectionClosed);
                }
            }
        }
        *deferred = still_deferred;
        let snap = conn.stats();
        let deferred_bytes: usize = deferred.iter().map(|f| 4 + f.body.len()).sum();
        wire_tx_bytes.store(
            snap.inner
                .current_pending_write_bytes
                .saturating_add(deferred_bytes),
            Ordering::Release,
        );
        *quic_stats.write().unwrap_or_else(|e| e.into_inner()) = snap;
        Ok(())
    };

    let mut bridge = QuicWireBridge::new(
        conn.local_creation(),
        conn.peer().creation,
        conn.negotiated_flags(),
    );
    let mut rx_buf: Vec<u8> = Vec::with_capacity(4096);
    let exit_cause: Option<CoreNodeDownCause>;
    // Apply the live tick configuration once at start, in case it changed
    // after the handshake fixed the connection's timing.
    let mut tick_rx = shared.tick_config.subscribe();
    tick_rx.mark_changed();

    loop {
        if !deferred_outbound.is_empty()
            && let Err(cause) = flush_outbound(
                &mut conn,
                exit_guard.peer_mut(),
                &mut deferred_outbound,
                &wire_tx_bytes,
                &quic_stats,
            )
        {
            exit_cause = Some(cause);
            break;
        }
        let snap = conn.stats();
        let deferred_bytes: usize = deferred_outbound.iter().map(|f| 4 + f.body.len()).sum();
        wire_tx_bytes.store(
            snap.inner
                .current_pending_write_bytes
                .saturating_add(deferred_bytes),
            Ordering::Release,
        );
        *quic_stats.write().unwrap_or_else(|e| e.into_inner()) = snap;
        resume_senders_if_admitting();

        tokio::select! {
            cause = shutdown.wait_requested() => {
                exit_cause = cause;
                break;
            }

            Ok(()) = tick_rx.changed() => {
                let tick = *tick_rx.borrow_and_update();
                if let Err(err) = conn.set_net_ticktime(tick.net_ticktime, tick.quic_tick_intensity()) {
                    tracing::warn!(peer = %peer_name, %err, "QUIC connection kept its tick time");
                }
            }

            cmd_opt = cmd_rx.recv() => {
                let Some(queued_cmd) = cmd_opt else {
                    exit_cause = Some(CoreNodeDownCause::ConnectionClosed);
                    break;
                };
                let (released_est, fatal) = apply_peer_cmd_quantum(&shared, exit_guard.peer_mut(), queued_cmd, &mut cmd_rx);
                if let Err(cause) = flush_outbound(&mut conn, exit_guard.peer_mut(), &mut deferred_outbound, &wire_tx_bytes, &quic_stats) {
                    if released_est > 0 {
                        pending_cmd_bytes.fetch_sub(released_est, Ordering::AcqRel);
                    }
                    exit_cause = Some(cause);
                    break;
                }
                if released_est > 0 {
                    pending_cmd_bytes.fetch_sub(released_est, Ordering::AcqRel);
                }
                if fatal.is_some() {
                    exit_cause = fatal;
                    break;
                }
            }

            poll_res = conn.poll_frames_with_timeout(Duration::from_millis(50)) => {
                match poll_res {
                    Ok(frames) => {
                        let mut fatal_cause = None;
                        for frame in frames {
                            match frame {
                                QuicInboundFrame::Raw { class, body, .. } => {
                                    if QuicWireBridge::append_inbound_raw_frame(class, &body, &mut rx_buf).is_err() {
                                        fatal_cause = Some(CoreNodeDownCause::BadFrame);
                                        break;
                                    }
                                    if let Err(cause) = process_inbound_rx_buf(&shared, &peer_name, exit_guard.peer_mut(), &mut rx_buf) {
                                        fatal_cause = Some(cause);
                                        break;
                                    }
                                }
                                QuicInboundFrame::Dist(erly_dist::DistEvent::Message(msg)) => {
                                    if bridge.encode_inbound_compat_message(*msg, &mut rx_buf).is_err() {
                                        fatal_cause = Some(CoreNodeDownCause::BadFrame);
                                        break;
                                    }
                                    if let Err(cause) = process_inbound_rx_buf(&shared, &peer_name, exit_guard.peer_mut(), &mut rx_buf) {
                                        fatal_cause = Some(cause);
                                        break;
                                    }
                                }
                                QuicInboundFrame::Dist(erly_dist::DistEvent::BadFrame { .. }) => {
                                    fatal_cause = Some(CoreNodeDownCause::BadFrame);
                                    break;
                                }
                                QuicInboundFrame::Dist(erly_dist::DistEvent::Closed { reason }) => {
                                    fatal_cause = Some(match reason {
                                        NodeDownReason::NetTickTimeout => CoreNodeDownCause::NetTickTimeout,
                                        NodeDownReason::SendNetTickFailed { .. } => CoreNodeDownCause::SendNetTickFailed,
                                        NodeDownReason::ConnectionClosed => CoreNodeDownCause::ConnectionClosed,
                                    });
                                    break;
                                }
                                QuicInboundFrame::Dist(
                                    erly_dist::DistEvent::Tick
                                    | erly_dist::DistEvent::FragmentFrame { .. },
                                ) => {}
                            }
                        }
                        if fatal_cause.is_none()
                            && let Err(cause) = flush_outbound(&mut conn, exit_guard.peer_mut(), &mut deferred_outbound, &wire_tx_bytes, &quic_stats)
                        {
                            fatal_cause = Some(cause);
                        }
                        if let Some(cause) = fatal_cause {
                            exit_cause = Some(cause);
                            break;
                        }
                    }
                    Err(_) => {
                        exit_cause = Some(CoreNodeDownCause::ConnectionClosed);
                        break;
                    }
                }
            }
        }
    }

    retire_peer_queue(&closed, &mut cmd_rx, &wire_tx_bytes, &pending_cmd_bytes).await;
    *quic_stats.write().unwrap_or_else(|e| e.into_inner()) = conn.stats();
    // Deliver local `'EXIT'`/`'DOWN'` and resume `busy_senders` BEFORE bounded
    // `conn.close()` so a wedged transport can never delay or skip local cleanup.
    exit_guard.finalize_local_state(exit_cause);
    let _ = time::timeout(Duration::from_millis(500), conn.close()).await;
}

/// Live keepalive timing: `net_ticktime` and the ticks sent per `net_ticktime`.
#[derive(Clone, Copy)]
struct TickConfig {
    net_ticktime: Duration,
    tick_intensity: u32,
}

impl TickConfig {
    fn interval(self) -> Duration {
        (self.net_ticktime / self.tick_intensity.max(1)).max(Duration::from_millis(1))
    }

    /// QUIC connections take the intensity within the `4..=1000` range OTP's
    /// `net_tickintensity` accepts.
    #[cfg(feature = "quic")]
    fn quic_tick_intensity(self) -> u32 {
        self.tick_intensity.clamp(4, 1000)
    }
}

/// Most commands a peer task applies before it returns to its timers, reads,
/// and writes, so a steady stream of commands cannot starve them.
const PEER_CMD_QUANTUM: usize = 256;

/// `seq_trace_output_exit`: tells the system seq tracer each link exit a dying
/// process sent, `{send, {LastCnt, Serial}, Pid, To, {'EXIT', Pid, Reason}}`.
/// `traced` holds each exit's serial and remote pid.
fn trace_exit_sends(
    shared: &CoreSharedState,
    local_pid: RawWord,
    seq_token: Option<&DetachedSeqTraceToken>,
    reason: &DetachedTerm,
    traced: Vec<(u64, DetachedTerm)>,
) {
    let Some(token) =
        seq_token.filter(|t| t.flags & dreamvm_core_actor::seq_trace_flags::SEQ_SEND != 0)
    else {
        return;
    };
    let Some(tracer) = shared.dir.get_system_seq_tracer() else {
        return;
    };
    let atoms = &shared.atoms;
    let exit = crate::vm_hooks::build_detached_tuple_on_fresh_owner(|owner| {
        let reason_w = reason.materialize_into(owner);
        crate::vm_hooks::alloc_tuple_on_owner(
            owner,
            &[
                RawWord::atom(dreamvm_core_word::ATOM_EXIT_UPPER),
                local_pid,
                reason_w,
            ],
        )
    });
    for (serial, to) in traced {
        let event = crate::vm_hooks::seq_trace_event(
            atoms,
            token,
            "send",
            (token.lastcnt, serial),
            &token.sender,
            &to,
            &exit,
        );
        let _ = shared.dir.send_signal(
            tracer,
            SignalEnvelope::Message {
                from: local_pid,
                payload: event,
            },
        );
    }
}

/// Applies `first` and then up to [`PEER_CMD_QUANTUM`] commands in all that are
/// already queued, returning the byte estimates they held. A dying process whose
/// exit signals could not all be published ends the connection, so that its
/// remote links and monitors fall back to `noconnection` instead of waiting for
/// an exit that never comes.
fn apply_peer_cmd_quantum(
    shared: &CoreSharedState,
    core_peer: &mut CoreDistPeer,
    first: QueuedPeerCmd,
    cmd_rx: &mut mpsc::Receiver<QueuedPeerCmd>,
) -> (usize, Option<CoreNodeDownCause>) {
    let mut released_est = 0usize;
    let mut fatal = None;
    let ready = std::iter::from_fn(|| cmd_rx.try_recv().ok());
    for queued in std::iter::once(first).chain(ready).take(PEER_CMD_QUANTUM) {
        released_est = released_est.saturating_add(queued.est_bytes);
        let is_exit = matches!(queued.cmd, CorePeerCmd::NotifyLocalProcessExit { .. });
        if apply_peer_cmd(shared, core_peer, queued.cmd).is_err() && is_exit {
            fatal = Some(CoreNodeDownCause::ConnectionClosed);
        }
    }
    (released_est, fatal)
}

struct PendingTxBatch {
    frames: VecDeque<([u8; 4], Vec<u8>)>,
    front_off: usize,
    bytes: usize,
}

impl PendingTxBatch {
    fn new() -> Self {
        Self {
            frames: VecDeque::with_capacity(8),
            front_off: 0,
            bytes: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.bytes == 0
    }

    fn refill_from(&mut self, peer: &mut CoreDistPeer) {
        const MAX_BATCH_FRAMES: usize = 8;
        // Refill watermark, not a hard byte cap: once the batch holds at least
        // one frame, another whole frame is taken only while the accumulated
        // byte count stays below this, so a single large frame always passes.
        const REFILL_WATERMARK_BYTES: usize = 512 * 1024;
        while self.frames.len() < MAX_BATCH_FRAMES
            && (self.frames.is_empty() || self.bytes < REFILL_WATERMARK_BYTES)
        {
            let Some((hdr, body)) = peer.tx_queue.pop_next_wire_parts() else {
                break;
            };
            self.bytes = self.bytes.saturating_add(4 + body.len());
            self.frames.push_back((hdr, body));
        }
    }

    fn is_only_tick(&self) -> bool {
        self.frames.len() == 1
            && self.front_off == 0
            && self
                .frames
                .front()
                .is_some_and(|(hdr, body)| *hdr == [0, 0, 0, 0] && body.is_empty())
    }

    fn advance(&mut self, mut n: usize) {
        self.bytes = self.bytes.saturating_sub(n);
        while n > 0 {
            let Some((_, body)) = self.frames.front() else {
                self.front_off = 0;
                self.bytes = 0;
                break;
            };
            let rem = (4 + body.len()).saturating_sub(self.front_off);
            if n < rem {
                self.front_off += n;
                break;
            }
            n -= rem;
            self.frames.pop_front();
            self.front_off = 0;
        }
    }

    async fn write_some(&self, wr: &mut CoreWriteHalf) -> std::io::Result<usize> {
        let mut slices = [std::io::IoSlice::new(&[]); 16];
        let mut count = 0usize;
        for (idx, (hdr, body)) in self.frames.iter().enumerate() {
            if idx == 0 {
                if self.front_off < 4 {
                    slices[count] = std::io::IoSlice::new(&hdr[self.front_off..]);
                    count += 1;
                    if !body.is_empty() && count < slices.len() {
                        slices[count] = std::io::IoSlice::new(body);
                        count += 1;
                    }
                } else {
                    let body_off = self.front_off - 4;
                    if body_off < body.len() {
                        slices[count] = std::io::IoSlice::new(&body[body_off..]);
                        count += 1;
                    }
                }
            } else {
                let needed = 1 + usize::from(!body.is_empty());
                if count + needed > slices.len() {
                    break;
                }
                slices[count] = std::io::IoSlice::new(hdr);
                count += 1;
                if !body.is_empty() {
                    slices[count] = std::io::IoSlice::new(body);
                    count += 1;
                }
            }
        }
        match count {
            0 => Ok(0),
            1 => wr.write_some(&slices[0]).await,
            _ => wr.write_vectored_some(&slices[..count]).await,
        }
    }
}

fn update_tx_gauge(core_peer: &CoreDistPeer, pending_bytes: usize, gauge: &AtomicUsize) {
    let total = core_peer
        .tx_queue
        .queued_bytes()
        .saturating_add(pending_bytes);
    gauge.store(total, Ordering::Release);
}

fn process_inbound_rx_buf(
    shared: &CoreSharedState,
    peer_name: &NodeName,
    core_peer: &mut CoreDistPeer,
    rx_buf: &mut Vec<u8>,
) -> Result<(), CoreNodeDownCause> {
    let mut pos = 0usize;
    let mut normalized_scratch: Vec<u8> = Vec::new();

    while let Some(rest) = rx_buf.get(pos..) {
        let Some((len_bytes, after_len)) = rest.split_first_chunk::<4>() else {
            break;
        };
        let len = u32::from_be_bytes(*len_bytes) as usize;
        if len > MAX_WIRE_FRAME_BYTES {
            return Err(CoreNodeDownCause::BadFrame);
        }
        if after_len.len() < len {
            break;
        }
        let frame_slice = rx_buf.get(pos..pos + 4 + len).unwrap_or(&[]);
        let body = after_len.get(..len).unwrap_or(&[]);
        if len >= 2 && body.first() == Some(&131) {
            match body.get(1).copied() {
                Some(DIST_HUB_META_TAG) => {
                    if !shared.handle_inbound_hub_membership(peer_name, body) {
                        return Err(CoreNodeDownCause::BadFrame);
                    }
                    pos += 4 + len;
                    continue;
                }
                Some(DIST_HUB_ROUTE_TAG) => {
                    process_inbound_hub_routed_frame(shared, peer_name, body)?;
                    pos += 4 + len;
                    continue;
                }
                _ => {}
            }
        }
        let wire_slice: &[u8] = if len > 0 && body.first() == Some(&b'p') {
            normalize_passthrough_to_dist_header(
                body,
                &shared.atoms,
                &shared.nodes,
                &core_peer.local_id,
                core_peer.safe_mode,
                &mut normalized_scratch,
            )
            .map_err(|_| CoreNodeDownCause::BadFrame)?;
            &normalized_scratch
        } else {
            frame_slice
        };
        let mut events = if shared.has_link_faults.load(Ordering::Acquire) {
            let (frames, _, _) = core_peer
                .extract_wire_frames(wire_slice, &shared.atoms)
                .map_err(|_| CoreNodeDownCause::BadFrame)?;
            let transformed = {
                let mut ctl = shared.link_faults.lock().unwrap_or_else(|e| e.into_inner());
                ctl.apply(peer_name, frames)
            };
            let mut collected = Vec::with_capacity(transformed.len());
            for frame in transformed {
                if let Some(ev) = core_peer
                    .dispatch_wire_frame(frame, &shared.atoms, &shared.nodes, &shared.dir)
                    .map_err(|_| CoreNodeDownCause::BadFrame)?
                {
                    collected.push(ev);
                }
            }
            collected
        } else {
            core_peer
                .feed_wire_bytes(wire_slice, &shared.atoms, &shared.nodes, &shared.dir)
                .map_err(|_| CoreNodeDownCause::BadFrame)?
                .events
        };

        shared.report_retired_monitors(core_peer);
        for ev in events.drain(..) {
            match ev {
                CoreDistEvent::SpawnRequest {
                    request_ref,
                    from_slot,
                    from_id_serial,
                    module_atom,
                    function_atom,
                    arity,
                    opts,
                    arg_list,
                    group_leader,
                    seq_trace,
                } => {
                    if shared.auto_spawn_beam_actors.load(Ordering::Acquire) {
                        handle_inbound_beam_spawn_request(
                            shared,
                            core_peer,
                            request_ref,
                            from_slot,
                            from_id_serial,
                            module_atom,
                            function_atom,
                            arity,
                            opts,
                            &arg_list,
                            group_leader,
                            seq_trace.as_deref(),
                        );
                    } else {
                        shared.push_node_event(CoreNodeEvent::SpawnRequest {
                            peer: peer_name.clone(),
                            request_ref,
                            from_slot,
                            from_id_serial,
                            module_atom,
                            function_atom,
                            arity,
                            opts,
                            arg_list,
                            group_leader,
                        });
                    }
                }
                CoreDistEvent::UnlinkAck {
                    unlink_id,
                    local_pid,
                } => {
                    shared.push_node_event(CoreNodeEvent::UnlinkAck {
                        peer: peer_name.clone(),
                        unlink_id,
                        local_pid,
                    });
                }
                CoreDistEvent::Delivered { .. }
                | CoreDistEvent::TargetNotFound { .. }
                | CoreDistEvent::SpawnReply { .. } => {}
            }
        }
        pos += 4 + len;
    }

    if pos > 0 {
        if pos >= rx_buf.len() {
            rx_buf.clear();
        } else {
            let rem = rx_buf.len() - pos;
            rx_buf.copy_within(pos.., 0);
            rx_buf.truncate(rem);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_inbound_beam_spawn_request(
    shared: &CoreSharedState,
    core_peer: &mut CoreDistPeer,
    request_ref: RemoteWireRef,
    from_slot: NodeSlot,
    from_id_serial: u64,
    module_atom: u32,
    function_atom: u32,
    arity: u8,
    opts: crate::core_dist::CoreSpawnOpts,
    arg_list: &DetachedTerm,
    group_leader: DetachedTerm,
    seq_trace: Option<&InboundSpawnSeqTrace>,
) {
    let refuse = |core_peer: &mut CoreDistPeer, reason: u32| {
        let token = seq_trace.map(|seq| traced_spawn_refusal(shared, seq, reason));
        let _ = core_peer.send_dop_spawn_reply(
            request_ref,
            from_slot,
            from_id_serial,
            0,
            Err(reason),
            token.as_ref(),
            &shared.atoms,
            &shared.nodes,
        );
    };
    // `erts_parse_spawn_opts` refuses before any process exists (`dist.c:2930`), and its
    // `{scheduler, N}` bound is this node's scheduler count (`erl_process.c:12361`).
    let scheduler_out_of_range = opts
        .scheduler
        .is_some_and(|n| n < 0 || n > shared.dir.num_schedulers() as i64);
    let heap = shared
        .dir
        .resolve_spawn_heap(opts.heap)
        .filter(|_| !opts.badopt && !scheduler_out_of_range);
    let Some(heap) = heap else {
        refuse(core_peer, shared.atoms.intern("badopt"));
        return;
    };
    let mut owner = shared.scratch_owner(256, 64);
    let list_w = arg_list.materialize_into(&mut owner);
    let raw_elems: Option<Vec<RawWord>> = owner
        .with_turn_read(list_w, |read, bw| {
            let mut cur = bw;
            let mut out = Vec::with_capacity(usize::from(arity));
            let mut steps = 0usize;
            while !cur.raw().is_nil() {
                if steps > 256 || cur.raw().tag() != TAG_CONS {
                    return None;
                }
                let (h, t) = read.as_cons(cur)?;
                out.push(h.raw());
                cur = t;
                steps += 1;
            }
            (out.len() == usize::from(arity)).then_some(out)
        })
        .flatten();
    let Some(elems) = raw_elems else {
        refuse(core_peer, ATOM_BADARG);
        return;
    };
    let arity = elems.len();
    let det_args = DetachedTerm::from_owner(&mut owner, list_w);
    // `{scheduler, 0}` and no option leave the child unbound; the range was checked above.
    let bound_scheduler = opts.scheduler.map_or(0, |n| n as u16);
    // `dist.c` answers a DOP_SPAWN_REQUEST that `erl_create_process` cannot admit with
    // an `error, system_limit` spawn reply.
    let new = NewProcess {
        initial_call: u8::try_from(arity)
            .ok()
            .map(|arity| (module_atom, function_atom, arity)),
        max_heap: heap.max_heap,
        off_heap_message_queue: opts.off_heap_message_queue,
        ..NewProcess::default()
    };
    let reserved = shared
        .dir
        .try_reserve_pid(bound_scheduler.checked_sub(1), &new);
    let Some((sched_id, child_pid, slot_idx)) = reserved else {
        send_emulator_error_to_logger(shared, &group_leader, "Too many processes\n");
        refuse(core_peer, shared.atoms.intern("system_limit"));
        return;
    };
    let flags: u64 = u64::from(opts.link) | (u64::from(opts.monitor) << 1);
    let mon_tag = core_peer.register_inbound_spawn_relations(
        request_ref,
        from_slot,
        from_id_serial,
        flags,
        child_pid,
    );
    let child_seq = seq_trace.map(|seq| traced_spawn_acceptance(shared, seq, child_pid, arg_list));
    let reply_token = child_seq
        .as_ref()
        .map(|(reply_token, _)| reply_token.clone());
    let _ = core_peer.send_dop_spawn_reply(
        request_ref,
        from_slot,
        from_id_serial,
        flags,
        Ok(child_pid),
        reply_token.as_ref(),
        &shared.atoms,
        &shared.nodes,
    );
    let peer_word = core_peer.peer_link_word(&shared.atoms);
    let initial_monitor = mon_tag.map(|tag| MonitorEntry::pid(tag, peer_word));
    shared.dir.shards[sched_id as usize].enqueue_spawn(PendingSpawn {
        pid: child_pid,
        slot_idx,
        target: SpawnTarget::BeamMfa {
            mod_atom: module_atom,
            fun_atom: function_atom,
            args: det_args,
            arity,
        },
        initial_link: None,
        initial_remote_link: opts.link.then_some(dreamvm_core_actor::RemoteLink {
            slot: from_slot,
            id_serial: from_id_serial,
        }),
        initial_monitor,
        young_cap: heap.young_cap,
        old_cap: 0,
        mem_opts: SpawnMemOpts {
            max_heap: Some(heap.max_heap),
            min_heap_size: heap.min_heap_size,
            async_dist: opts.async_dist,
            bound_scheduler,
            priority: opts.priority,
            off_heap_message_queue: opts.off_heap_message_queue,
            min_bin_vheap_size: opts.min_bin_vheap_size,
            fullsweep_after: opts.fullsweep_after,
            ..SpawnMemOpts::default()
        },
        // The child runs under the requester's group leader (`so.group_leader`, `dist.c`),
        // so its I/O goes back to the requesting node.
        group_leader: Some(group_leader),
        dictionary: Vec::new(),
        trace: Vec::new(),
        seq_token: child_seq.map(|(_, init)| init),
        spawn_reply: None,
    });
}

/// The traced reception of a spawn request (`erl_create_process`, `dist.c`). The
/// requester's token has advanced for the request and for the argument list, so
/// the request is received one serial earlier.
fn trace_spawn_request_receipt(
    shared: &CoreSharedState,
    seq: &InboundSpawnSeqTrace,
    tracer: RawWord,
    receiver: &DetachedTerm,
) {
    let token = &seq.token;
    if token.flags & dreamvm_core_actor::seq_trace_flags::SEQ_RECEIVE != 0 {
        let event = crate::vm_hooks::seq_trace_event(
            &shared.atoms,
            token,
            "receive",
            (token.lastcnt, token.serial.saturating_sub(1)),
            &token.sender,
            receiver,
            &seq.request,
        );
        let _ = shared.dir.send_signal(
            tracer,
            SignalEnvelope::Message {
                from: RawWord::NIL,
                payload: event,
            },
        );
    }
}

/// `{spawn_reply, Ref, Status, Result}` for the traced request.
fn traced_spawn_reply(
    shared: &CoreSharedState,
    seq: &InboundSpawnSeqTrace,
    status: &str,
    result: RawWord,
) -> DetachedTerm {
    let mut owner = shared.scratch_owner(128, 32);
    let request = seq.request.materialize_into(&mut owner);
    let ref_w = owner
        .with_turn_read(request, |read, bw| {
            read.tuple_element_1based(bw, 2).map(|w| w.raw())
        })
        .flatten()
        .unwrap_or(RawWord::NIL);
    let root = crate::vm_hooks::alloc_tuple_on_owner(
        &mut owner,
        &[
            RawWord::atom(shared.atoms.intern("spawn_reply")),
            ref_w,
            RawWord::atom(shared.atoms.intern(status)),
            result,
        ],
    );
    DetachedTerm::from_owner(&mut owner, root)
}

/// A traced refusal (`dist.c`): the request is received by the node, which then
/// sends the error reply under its own name. Returns the reply's wire token.
fn traced_spawn_refusal(
    shared: &CoreSharedState,
    seq: &InboundSpawnSeqTrace,
    reason: u32,
) -> DetachedTerm {
    let node = DetachedTerm::immediate(RawWord::atom(
        shared.atoms.intern(shared.local_name().as_str()),
    ));
    let token = &seq.token;
    let received = token.serial.saturating_sub(1);
    if let Some(tracer) = shared.dir.get_system_seq_tracer() {
        trace_spawn_request_receipt(shared, seq, tracer, &node);
        if token.flags & dreamvm_core_actor::seq_trace_flags::SEQ_SEND != 0 {
            let reply = traced_spawn_reply(shared, seq, "error", RawWord::atom(reason));
            let event = crate::vm_hooks::seq_trace_event(
                &shared.atoms,
                token,
                "send",
                (received, token.serial),
                &node,
                &token.sender,
                &reply,
            );
            let _ = shared.dir.send_signal(
                tracer,
                SignalEnvelope::Message {
                    from: RawWord::NIL,
                    payload: event,
                },
            );
        }
    }
    crate::vm_hooks::wire_seq_token(&DetachedSeqTraceToken {
        sender: node,
        lastcnt: received,
        ..token.clone()
    })
}

/// A traced acceptance (`erl_create_process`): the child receives the request,
/// sends its spawn reply, then receives the argument list as its first message,
/// which leaves it holding the requester's token. Returns the reply's wire token
/// and the child's starting token with its clock and last count.
fn traced_spawn_acceptance(
    shared: &CoreSharedState,
    seq: &InboundSpawnSeqTrace,
    child_pid: RawWord,
    arg_list: &DetachedTerm,
) -> (DetachedTerm, (u64, u64, DetachedSeqTraceToken)) {
    let child = DetachedTerm::immediate(child_pid);
    let token = &seq.token;
    let received = token.serial.saturating_sub(1);
    if let Some(tracer) = shared.dir.get_system_seq_tracer() {
        trace_spawn_request_receipt(shared, seq, tracer, &child);
        if token.flags & dreamvm_core_actor::seq_trace_flags::SEQ_SEND != 0 {
            let reply = traced_spawn_reply(shared, seq, "ok", child_pid);
            let event = crate::vm_hooks::seq_trace_event(
                &shared.atoms,
                token,
                "send",
                (received, token.serial),
                &child,
                &token.sender,
                &reply,
            );
            let _ = shared.dir.send_signal(
                tracer,
                SignalEnvelope::Message {
                    from: child_pid,
                    payload: event,
                },
            );
        }
        if token.flags & dreamvm_core_actor::seq_trace_flags::SEQ_RECEIVE != 0 {
            let event = crate::vm_hooks::seq_trace_event(
                &shared.atoms,
                token,
                "receive",
                (token.lastcnt, token.serial),
                &token.sender,
                &child,
                arg_list,
            );
            let _ = shared.dir.send_signal(
                tracer,
                SignalEnvelope::Message {
                    from: child_pid,
                    payload: event,
                },
            );
        }
    }
    let reply_token = crate::vm_hooks::wire_seq_token(&DetachedSeqTraceToken {
        sender: child,
        lastcnt: received,
        ..token.clone()
    });
    (reply_token, (token.serial, token.serial, token.clone()))
}

/// `erts_send_error_to_logger_str(GL, Text)` from a spawn with no current process
/// (`erl_process.c:12538`, built by `do_send_logger_message` in `utils.c:770-860`):
/// `{log, error, "~s~n", [Text], #{error_logger => #{emulator => true, tag => error},
/// gl => GL, time => SystemTimeUs}}`, queued to the system logger. Nothing is sent
/// when no logger runs.
fn send_emulator_error_to_logger(
    shared: &CoreSharedState,
    group_leader: &DetachedTerm,
    text: &str,
) {
    let resolver = shared
        .system_logger
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(target) = resolver.and_then(|resolve| resolve()) else {
        return;
    };
    let atoms = &shared.atoms;
    let time_us = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX));
    let mut owner = shared.scratch_owner(512, 64);
    let charlist = |owner: &mut dreamvm_core_heap::region::RegionOwner, text: &str| {
        let mut list = RawWord::NIL;
        for b in text.bytes().rev() {
            list = owner
                .try_alloc_cons(RawWord::small(i64::from(b)), list)
                .unwrap_or(RawWord::NIL);
        }
        list
    };
    let gl_w = group_leader.materialize_into(&mut owner);
    let format = charlist(&mut owner, "~s~n");
    let text_w = charlist(&mut owner, text);
    let args = owner
        .try_alloc_cons(text_w, RawWord::NIL)
        .unwrap_or(RawWord::NIL);
    let atom = |name: &str| RawWord::atom(atoms.intern(name));
    let flatmap = |owner: &mut dreamvm_core_heap::region::RegionOwner,
                   pairs: &[(RawWord, RawWord)]| {
        owner
            .with_heap_mut(|h| dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw(h, pairs))
            .and_then(|(res, _)| res.ok())
    };
    let Some(error_logger) = flatmap(
        &mut owner,
        &[
            (atom("emulator"), atom("true")),
            (atom("tag"), atom("error")),
        ],
    ) else {
        return;
    };
    let Some(meta) = flatmap(
        &mut owner,
        &[
            (atom("error_logger"), error_logger),
            (atom("gl"), gl_w),
            (atom("time"), RawWord::small(time_us)),
        ],
    ) else {
        return;
    };
    let Some(message) = owner.try_alloc_tuple(&[atom("log"), atom("error"), format, args, meta])
    else {
        return;
    };
    let payload = DetachedTerm::from_owner(&mut owner, message);
    let _ = shared.dir.send_signal(
        target,
        SignalEnvelope::Message {
            from: RawWord::NIL,
            payload,
        },
    );
}

/// Bridges a legacy `'p'` (`pass_through`) frame `[b'p', 131, Ctrl..., (131, Payload...)]` into a
/// zero-ref `DIST_HEADER` (`[len: u32 BE, 131, b'D', 0, CtrlBody..., PayloadBody...]`) so it routes
/// directly through [`CoreDistPeer::feed_wire_bytes`] without `erly_etf::Term` AST allocation.
fn normalize_passthrough_to_dist_header(
    body: &[u8],
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
    local_id: &VmIdentity,
    safe: bool,
    out: &mut Vec<u8>,
) -> Result<(), CoreDistErr> {
    let ctrl_and_pay = body
        .get(1..)
        .ok_or(CoreDistErr::Decode(EtfDecodeErr::Truncated))?;
    if ctrl_and_pay.first() != Some(&131) {
        return Err(CoreDistErr::Decode(EtfDecodeErr::InvalidVersion(
            ctrl_and_pay.first().copied().unwrap_or(0),
        )));
    }
    let ctrl_body = ctrl_and_pay
        .get(1..)
        .ok_or(CoreDistErr::Decode(EtfDecodeErr::Truncated))?;
    let probe = core_dist_ctrl_opcode_probe(ctrl_body);
    if (probe.hi & 1) == 0 {
        return Err(CoreDistErr::InvalidControlTuple("pass_through opcode"));
    }
    let has_payload = (probe.hi & 2) != 0;

    out.clear();
    out.extend_from_slice(&[0u8; 4]);
    out.push(131);
    out.push(DIST_HEADER_TAG);
    out.push(0); // NumberOfAtomCacheRefs = 0

    if !has_payload {
        out.extend_from_slice(ctrl_body);
    } else {
        let (_, ctrl_used) = decode_etf_v131_to_detached(
            ctrl_and_pay,
            atoms,
            nodes,
            local_id,
            None,
            EtfDecodeOpts {
                safe,
                used: true,
                ..EtfDecodeOpts::default()
            },
        )?;
        let ctrl_without_magic = ctrl_and_pay
            .get(1..ctrl_used)
            .ok_or(CoreDistErr::Decode(EtfDecodeErr::Truncated))?;
        let payload_with_magic = ctrl_and_pay
            .get(ctrl_used..)
            .ok_or(CoreDistErr::Decode(EtfDecodeErr::Truncated))?;
        if payload_with_magic.first() != Some(&131) {
            return Err(CoreDistErr::Decode(EtfDecodeErr::InvalidVersion(
                payload_with_magic.first().copied().unwrap_or(0),
            )));
        }
        let payload_without_magic = payload_with_magic
            .get(1..)
            .ok_or(CoreDistErr::Decode(EtfDecodeErr::Truncated))?;
        out.extend_from_slice(ctrl_without_magic);
        out.extend_from_slice(payload_without_magic);
    }

    let body_len = u32::try_from(out.len().saturating_sub(4))
        .map_err(|_| CoreDistErr::Encode(EtfEncodeErr::SystemLimit))?;
    if let Some(hdr) = out.get_mut(..4) {
        hdr.copy_from_slice(&body_len.to_be_bytes());
    }
    Ok(())
}

fn process_inbound_hub_routed_frame(
    shared: &CoreSharedState,
    from_peer: &NodeName,
    body: &[u8],
) -> Result<(), CoreNodeDownCause> {
    let Some(env) = decode_hub_routed_body(body) else {
        return Err(CoreNodeDownCause::BadFrame);
    };
    let policy = shared.topology();
    if !policy.is_core_node(from_peer) && env.src_node != from_peer.as_str() {
        return Err(CoreNodeDownCause::BadFrame);
    }
    let local = shared.local_name();
    if env.dst_node != local.as_str() {
        if matches!(
            policy,
            TopologyPolicy::HubTier {
                role: HubRole::Core,
                ..
            }
        ) {
            return shared.forward_hub_routed_on_core(from_peer, body);
        }
        return Err(CoreNodeDownCause::BadFrame);
    }

    let Ok(src_name) = NodeName::parse(env.src_node) else {
        return Err(CoreNodeDownCause::BadFrame);
    };
    if shared.is_peer_blocked(from_peer)
        || shared.is_peer_blocked(&src_name)
        || shared.is_relay_pair_blocked(&src_name, &local)
    {
        return Ok(());
    }
    let Ok(inner_len) = u32::try_from(env.inner_frame.len()) else {
        return Err(CoreNodeDownCause::BadFrame);
    };
    let mut inner_wire = Vec::with_capacity(4 + env.inner_frame.len());
    inner_wire.extend_from_slice(&inner_len.to_be_bytes());
    inner_wire.extend_from_slice(env.inner_frame);

    let src_slot = shared.nodes.intern(src_name.as_str(), env.src_creation);
    let retired;
    let reply_frames = {
        let mut routed = shared
            .routed_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let vp = shared.ensure_routed_peer_entry(&mut routed, &src_name, Some(src_slot));
        let events = vp
            .feed_wire_bytes(&inner_wire, &shared.atoms, &shared.nodes, &shared.dir)
            .map_err(|_| CoreNodeDownCause::BadFrame)?
            .events;
        retired = vp.take_retired_monitors();
        for ev in events {
            match ev {
                CoreDistEvent::SpawnRequest {
                    request_ref,
                    from_slot,
                    from_id_serial,
                    module_atom,
                    function_atom,
                    arity,
                    opts,
                    arg_list,
                    group_leader,
                    seq_trace,
                } => {
                    if shared.auto_spawn_beam_actors.load(Ordering::Acquire) {
                        handle_inbound_beam_spawn_request(
                            shared,
                            vp,
                            request_ref,
                            from_slot,
                            from_id_serial,
                            module_atom,
                            function_atom,
                            arity,
                            opts,
                            &arg_list,
                            group_leader,
                            seq_trace.as_deref(),
                        );
                    } else {
                        shared.push_node_event(CoreNodeEvent::SpawnRequest {
                            peer: src_name.clone(),
                            request_ref,
                            from_slot,
                            from_id_serial,
                            module_atom,
                            function_atom,
                            arity,
                            opts,
                            arg_list,
                            group_leader,
                        });
                    }
                }
                CoreDistEvent::UnlinkAck {
                    unlink_id,
                    local_pid,
                } => {
                    shared.push_node_event(CoreNodeEvent::UnlinkAck {
                        peer: src_name.clone(),
                        unlink_id,
                        local_pid,
                    });
                }
                CoreDistEvent::Delivered { .. }
                | CoreDistEvent::TargetNotFound { .. }
                | CoreDistEvent::SpawnReply { .. } => {}
            }
        }
        let mut replies: Vec<(u64, Vec<Vec<u8>>)> = Vec::new();
        while let Some((_, reply_body, sender)) = vp.pop_next_wire_parts_with_sender() {
            let sender_key = match sender {
                SenderKey::Pid(raw) => raw,
                _ => 0,
            };
            if let Some(last) = replies.last_mut().filter(|(s, _)| *s == sender_key) {
                last.1.push(reply_body);
            } else {
                replies.push((sender_key, vec![reply_body]));
            }
        }
        replies
    };
    // The listener takes the monitor owner's locks, and that owner holds them
    // while it sets monitors up through `routed_peers`.
    shared.notify_monitors_retired(&retired);
    for (sender_key, frames) in reply_frames {
        let _ = shared.route_inner_frames(&src_name, sender_key, frames, TxAdmission::Uncounted);
    }
    Ok(())
}

fn routed_vm_send_meta(cmd: &CorePeerCmd) -> (u64, Option<NodeSlot>) {
    match cmd {
        CorePeerCmd::SendPid {
            from_local_pid,
            to_slot,
            ..
        } => (from_local_pid.map_or(0, |pid| pid.0), Some(*to_slot)),
        CorePeerCmd::RegSend { from_local_pid, .. } => (from_local_pid.0, None),
        CorePeerCmd::AliasSend {
            from_local_pid,
            remote_alias_ref,
            ..
        } => (from_local_pid.0, Some(remote_alias_ref.node_slot)),
        _ => unreachable!("only message sends use routed VM send admission"),
    }
}

fn encode_routed_vm_send_into(
    vp: &mut CoreDistPeer,
    cmd: &CorePeerCmd,
    atoms: &AtomTable,
    nodes: &NodeIdentityTable,
) -> Result<(), CoreDistErr> {
    let (from, payload, token) = match cmd {
        CorePeerCmd::SendPid {
            from_local_pid,
            payload,
            trace_token,
            ..
        } => (*from_local_pid, payload, trace_token),
        CorePeerCmd::RegSend {
            from_local_pid,
            payload,
            trace_token,
            ..
        } => (Some(*from_local_pid), payload, trace_token),
        CorePeerCmd::AliasSend {
            from_local_pid,
            payload,
            trace_token,
            ..
        } => (Some(*from_local_pid), payload, trace_token),
        _ => unreachable!("only message sends use routed VM send admission"),
    };
    let sender = from.map_or(SenderKey::Anonymous, |pid| SenderKey::Pid(pid.0));
    payload.with_read(|read, root| {
        let root = root.raw();
        let mut encode = |token: Option<(&TurnRead<'_, '_>, RawWord)>| match *cmd {
            CorePeerCmd::SendPid {
                to_slot,
                remote_id_serial,
                ..
            } => vp.send_dop_send_ext_pid_detached_from(
                sender,
                read,
                to_slot,
                remote_id_serial,
                root,
                token,
                atoms,
                nodes,
            ),
            CorePeerCmd::RegSend {
                from_local_pid,
                to_name_atom,
                ..
            } => vp.send_dop_reg_send_turn_read(
                read,
                from_local_pid,
                to_name_atom,
                root,
                token,
                atoms,
                nodes,
            ),
            CorePeerCmd::AliasSend {
                from_local_pid,
                remote_alias_ref,
                ..
            } => vp.send_dop_alias_send_turn_read(
                read,
                from_local_pid,
                remote_alias_ref,
                root,
                token,
                atoms,
                nodes,
            ),
            _ => unreachable!("only message sends use routed VM send admission"),
        };
        if let Some(token) = token {
            token.with_read(|read, root| {
                let root = root.raw();
                encode(Some((read, root)))
            })
        } else {
            encode(None)
        }
    })
}

fn apply_peer_cmd(
    shared: &CoreSharedState,
    core_peer: &mut CoreDistPeer,
    cmd: CorePeerCmd,
) -> Result<(), CoreDistErr> {
    let atoms = &shared.atoms;
    let nodes = &shared.nodes;
    match cmd {
        CorePeerCmd::SendPid {
            from_local_pid,
            to_slot,
            remote_id_serial,
            payload,
            trace_token,
        } => {
            let sender = from_local_pid.map_or(SenderKey::Anonymous, |p| SenderKey::Pid(p.0));
            payload.with_read(|tr, pay_word| {
                let pay_word = pay_word.raw();
                match trace_token {
                    None => core_peer.send_dop_send_ext_pid_detached_from(
                        sender,
                        tr,
                        to_slot,
                        remote_id_serial,
                        pay_word,
                        None,
                        atoms,
                        nodes,
                    ),
                    Some(ref tok_term) => tok_term.with_read(|tok_tr, tok_w| {
                        let tok_w = tok_w.raw();
                        core_peer.send_dop_send_ext_pid_detached_from(
                            sender,
                            tr,
                            to_slot,
                            remote_id_serial,
                            pay_word,
                            Some((tok_tr, tok_w)),
                            atoms,
                            nodes,
                        )
                    }),
                }
            })
        }
        CorePeerCmd::RegSend {
            from_local_pid,
            to_name_atom,
            payload,
            trace_token,
        } => payload.with_read(|tr, pay_word| {
            let pay_word = pay_word.raw();
            match trace_token {
                None => core_peer.send_dop_reg_send_turn_read(
                    tr,
                    from_local_pid,
                    to_name_atom,
                    pay_word,
                    None,
                    atoms,
                    nodes,
                ),
                Some(ref tok_term) => tok_term.with_read(|tok_tr, tok_w| {
                    let tok_w = tok_w.raw();
                    core_peer.send_dop_reg_send_turn_read(
                        tr,
                        from_local_pid,
                        to_name_atom,
                        pay_word,
                        Some((tok_tr, tok_w)),
                        atoms,
                        nodes,
                    )
                }),
            }
        }),
        CorePeerCmd::Link {
            from_local_pid,
            to_slot,
            remote_id_serial,
        } => core_peer.send_dop_link(from_local_pid, to_slot, remote_id_serial, atoms, nodes),
        CorePeerCmd::UnlinkId {
            unlink_id,
            from_local_pid,
            to_slot,
            remote_id_serial,
        } => {
            let mut ext_slab = DetachedEtfSlab::new();
            let to_w = alloc_external_pid_into_slab(&mut ext_slab, to_slot, remote_id_serial);
            core_peer.send_dop_unlink_id(
                unlink_id,
                from_local_pid,
                &ext_slab.as_turn_read(),
                to_w,
                atoms,
                nodes,
            )
        }
        CorePeerCmd::MonitorP(monitor) => monitor.apply(core_peer, atoms, nodes),
        CorePeerCmd::DemonitorP {
            watcher_local_pid,
            target,
            mon_ref_id,
        } => core_peer.send_dop_demonitor_p(watcher_local_pid, target, mon_ref_id, atoms, nodes),
        CorePeerCmd::DemonitorRef {
            watcher_local_pid,
            mon_ref_id,
        } => core_peer.send_dop_demonitor_ref(watcher_local_pid, mon_ref_id, atoms, nodes),
        CorePeerCmd::Exit {
            from_local_pid,
            to_slot,
            remote_id_serial,
            reason,
        } => reason.with_read(|reason_tr, reason_w| {
            let reason_w = reason_w.raw();
            core_peer.send_dop_exit_turn_read(
                from_local_pid,
                to_slot,
                remote_id_serial,
                reason_tr,
                reason_w,
                atoms,
                nodes,
            )
        }),
        CorePeerCmd::Exit2 {
            from_local_pid,
            to_slot,
            remote_id_serial,
            reason,
        } => reason.with_read(|reason_tr, reason_w| {
            let reason_w = reason_w.raw();
            core_peer.send_dop_exit2_turn_read(
                from_local_pid,
                to_slot,
                remote_id_serial,
                reason_tr,
                reason_w,
                atoms,
                nodes,
            )
        }),
        CorePeerCmd::GroupLeader {
            from_local_pid,
            to_slot,
            remote_id_serial,
            leader,
        } => leader.with_read(|leader_tr, leader_w| {
            core_peer.send_dop_group_leader_turn_read(
                from_local_pid,
                leader_tr,
                leader_w.raw(),
                to_slot,
                remote_id_serial,
                atoms,
                nodes,
            )
        }),
        CorePeerCmd::AliasExit {
            from_local_pid,
            remote_alias_ref,
            reason,
        } => reason.with_read(|reason_tr, reason_w| {
            let reason_w = reason_w.raw();
            core_peer.send_dop_altact_alias_exit_turn_read(
                from_local_pid,
                remote_alias_ref,
                reason_tr,
                reason_w,
                atoms,
                nodes,
            )
        }),
        CorePeerCmd::AliasSend {
            from_local_pid,
            remote_alias_ref,
            payload,
            trace_token,
        } => payload.with_read(|tr, pay_w| {
            let pay_w = pay_w.raw();
            match trace_token {
                None => core_peer.send_dop_alias_send_turn_read(
                    tr,
                    from_local_pid,
                    remote_alias_ref,
                    pay_w,
                    None,
                    atoms,
                    nodes,
                ),
                Some(ref tok_term) => tok_term.with_read(|tok_tr, tok_w| {
                    let tok_w = tok_w.raw();
                    core_peer.send_dop_alias_send_turn_read(
                        tr,
                        from_local_pid,
                        remote_alias_ref,
                        pay_w,
                        Some((tok_tr, tok_w)),
                        atoms,
                        nodes,
                    )
                }),
            }
        }),
        CorePeerCmd::SpawnRequest {
            req_ref_id,
            from_local_pid,
            group_leader,
            mod_atom,
            fun_atom,
            arity,
            opts_list,
            arg_list,
            reply_mode,
            reply_tag,
            monitor_tag,
            trace_token,
            custody,
        } => {
            let sent = opts_list.with_read(|opts_tr, opts_w| {
                let opts_w = opts_w.raw();
                arg_list.with_read(|args_tr, args_w| {
                    let args_w = args_w.raw();
                    group_leader.with_read(|gl_tr, gl_w| {
                        let gl_w = gl_w.raw();
                        match trace_token {
                            None => core_peer.send_dop_spawn_request_turn_read(
                                req_ref_id,
                                from_local_pid,
                                gl_tr,
                                gl_w,
                                mod_atom,
                                fun_atom,
                                arity,
                                opts_tr,
                                opts_w,
                                args_tr,
                                args_w,
                                None,
                                atoms,
                                nodes,
                            ),
                            Some(ref tok_term) => tok_term.with_read(|tok_tr, tok_w| {
                                let tok_w = tok_w.raw();
                                core_peer.send_dop_spawn_request_turn_read(
                                    req_ref_id,
                                    from_local_pid,
                                    gl_tr,
                                    gl_w,
                                    mod_atom,
                                    fun_atom,
                                    arity,
                                    opts_tr,
                                    opts_w,
                                    args_tr,
                                    args_w,
                                    Some((tok_tr, tok_w)),
                                    atoms,
                                    nodes,
                                )
                            }),
                        }
                    })
                })
            });
            // A request that never reached the wire leaves no reply policy
            // behind; dropping `custody` settles its caller instead.
            if sent.is_ok() {
                core_peer.register_outbound_spawn_policy(
                    req_ref_id,
                    from_local_pid,
                    reply_mode,
                    reply_tag,
                    monitor_tag,
                );
                custody.applied();
            }
            sent
        }
        CorePeerCmd::SpawnReply {
            remote_req_ref,
            to_slot,
            to_id_serial,
            flags,
            result,
        } => core_peer.send_dop_spawn_reply(
            remote_req_ref,
            to_slot,
            to_id_serial,
            flags,
            result,
            None,
            atoms,
            nodes,
        ),
        CorePeerCmd::NotifyLocalProcessExit {
            local_pid,
            reason,
            seq_token,
        } => {
            let mut traced = Vec::new();
            let published = reason.with_read(|tr, reason_w| {
                let reason_w = reason_w.raw();
                core_peer.notify_local_process_exit(
                    local_pid,
                    tr,
                    reason_w,
                    seq_token.as_ref(),
                    &mut traced,
                    atoms,
                    nodes,
                )
            });
            // The links that were published are traced even when another failed.
            trace_exit_sends(shared, local_pid, seq_token.as_ref(), &reason, traced);
            published.map(|_| ())
        }
        CorePeerCmd::RawRoutedFrames { sender, bodies } => {
            bodies.into_iter().try_for_each(|body| {
                core_peer
                    .tx_queue
                    .push_raw_body_for_sender(body, false, sender)
            })
        }
    }
}

// ============================================================================
// Zero-AST `DetachedTerm` / `ProcessSlab` / `TurnRead` Helpers
// ============================================================================

fn copy_from_source_to_detached(
    src: &impl dreamvm_core_heap::etf_wire::RawWordSource,
    word: RawWord,
) -> Result<DetachedTerm, DistNodeError> {
    if !word.is_direct_ptr() && (word.0 & 0b110) == 0 {
        return Ok(DetachedTerm::Immediate(word));
    }
    let mut slab = DetachedEtfSlab::new();
    let root = copy_word_into_etf_slab(src, word, &mut slab);
    Ok(detached_slab_to_term(slab, root))
}

fn copy_word_into_etf_slab(
    src: &impl dreamvm_core_heap::etf_wire::RawWordSource,
    root: RawWord,
    dst: &mut DetachedEtfSlab,
) -> RawWord {
    if !root.is_direct_ptr() && (root.0 & 0b110) == 0 {
        return root;
    }
    enum Work {
        Copy { word: RawWord, dst_idx: usize },
    }
    let root_slot = dst.words.len();
    dst.words.push(RawWord::nil());
    let mut stack = vec![Work::Copy {
        word: root,
        dst_idx: root_slot,
    }];
    let mut memo: BTreeMap<u64, RawWord> = BTreeMap::new();

    while let Some(Work::Copy { word, dst_idx }) = stack.pop() {
        if !word.is_direct_ptr() && (word.0 & 0b110) == 0 {
            if let Some(slot) = dst.words.get_mut(dst_idx) {
                *slot = word;
            }
            continue;
        }
        if let Some(&cached) = memo.get(&word.0) {
            if let Some(slot) = dst.words.get_mut(dst_idx) {
                *slot = cached;
            }
            continue;
        }
        if word.tag() == TAG_CONS || matches!(word.as_overflow_ref(), Some((TAG_CONS, _))) {
            let Some(pair) = src.read_tail(word, TAG_CONS).and_then(|s| s.get(..2)) else {
                continue;
            };
            let base = dst.words.len();
            dst.words.push(RawWord::nil());
            dst.words.push(RawWord::nil());
            let new_w = RawWord::direct(TAG_CONS, SPACE_DETACHED, base);
            memo.insert(word.0, new_w);
            if let Some(slot) = dst.words.get_mut(dst_idx) {
                *slot = new_w;
            }
            stack.push(Work::Copy {
                word: pair[1],
                dst_idx: base + 1,
            });
            stack.push(Work::Copy {
                word: pair[0],
                dst_idx: base,
            });
            continue;
        }
        if word.tag() == TAG_TUPLE || matches!(word.as_overflow_ref(), Some((TAG_TUPLE, _))) {
            let Some(tail) = src.read_tail(word, TAG_TUPLE) else {
                continue;
            };
            let Some(&hdr_w) = tail.first() else {
                continue;
            };
            let arity = RawWord::header_payload(hdr_w.0);
            let Some(elems) = tail.get(1..1 + arity) else {
                continue;
            };
            let base = dst.words.len();
            dst.words.push(hdr_w);
            dst.words.resize(base + 1 + arity, RawWord::nil());
            let new_w = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, base);
            memo.insert(word.0, new_w);
            if let Some(slot) = dst.words.get_mut(dst_idx) {
                *slot = new_w;
            }
            for (i, &el) in elems.iter().enumerate().rev() {
                stack.push(Work::Copy {
                    word: el,
                    dst_idx: base + 1 + i,
                });
            }
            continue;
        }
        let Some(tail) = src.read_tail(word, TAG_BOXED) else {
            continue;
        };
        let Some(&hdr_w) = tail.first() else {
            continue;
        };
        let Some(layout) = dreamvm_core_heap::region::decode_header_layout(hdr_w.0) else {
            continue;
        };
        if layout.marks_refc_bin {
            let byte_len = RawWord::header_payload(hdr_w.0);
            let bin_id = tail.get(1).map_or(0, |w| w.0 as u32);
            if let Some(bytes) = src.read_bin_slice(bin_id, byte_len) {
                let dst_bin_id = dst.bins.alloc_shared_bytes(bytes);
                let base = dst.words.len();
                dst.words.push(RawWord::refc_bin_header(byte_len));
                dst.words.push(RawWord(u64::from(dst_bin_id)));
                let new_w = RawWord::direct(TAG_BOXED, SPACE_DETACHED, base);
                memo.insert(word.0, new_w);
                if let Some(slot) = dst.words.get_mut(dst_idx) {
                    *slot = new_w;
                }
            }
            continue;
        }
        let Some(slice) = tail.get(..layout.total_words) else {
            continue;
        };
        let base = dst.words.len();
        dst.words.extend_from_slice(slice);
        let new_w = RawWord::direct(TAG_BOXED, SPACE_DETACHED, base);
        memo.insert(word.0, new_w);
        if let Some(slot) = dst.words.get_mut(dst_idx) {
            *slot = new_w;
        }
        for off in (layout.traced_start..layout.traced_end).rev() {
            if let Some(&child) = slice.get(off) {
                stack.push(Work::Copy {
                    word: child,
                    dst_idx: base + off,
                });
            }
        }
    }
    dst.words.get(root_slot).copied().unwrap_or(RawWord::nil())
}

fn read_external_pid_from_source(
    src: &impl dreamvm_core_heap::etf_wire::RawWordSource,
    word: RawWord,
) -> Result<(NodeSlot, u64), DistNodeError> {
    let tail = src
        .read_tail(word, TAG_BOXED)
        .ok_or(DistNodeError::CoreDist(CoreDistErr::InvalidControlTuple(
            "expected external pid",
        )))?;
    let hdr = tail
        .first()
        .ok_or(DistNodeError::CoreDist(CoreDistErr::InvalidControlTuple(
            "missing external pid hdr",
        )))?
        .0;
    if (hdr & HDR_SUBTAG_MASK) != HDR_EXTERNAL_ID
        || (HeaderWord(hdr).flags() & 0b11) != EXT_KIND_PID
    {
        return Err(DistNodeError::CoreDist(CoreDistErr::InvalidControlTuple(
            "boxed term is not an external pid",
        )));
    }
    let id_ser = tail
        .get(1)
        .ok_or(DistNodeError::CoreDist(CoreDistErr::InvalidControlTuple(
            "missing external pid payload",
        )))?
        .0;
    let slot = NodeSlot(RawWord::header_payload(hdr) as u32);
    Ok((slot, id_ser))
}

pub(crate) fn alloc_external_pid_into_slab(
    slab: &mut DetachedEtfSlab,
    slot: NodeSlot,
    packed_id_serial: u64,
) -> RawWord {
    let idx = slab.words.len();
    let hdr = RawWord(HeaderWord::new(HeaderSubtag::ExternalId, EXT_KIND_PID, u64::from(slot.0)).0);
    slab.words.push(hdr);
    slab.words.push(RawWord(packed_id_serial));
    RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
}

pub(crate) fn alloc_slab_tuple(slab: &mut DetachedEtfSlab, elems: &[RawWord]) -> RawWord {
    if elems.is_empty() {
        return RawWord::EMPTY_TUPLE;
    }
    let idx = slab.words.len();
    slab.words.push(RawWord::tuple_header(elems.len()));
    slab.words.extend_from_slice(elems);
    RawWord::direct(TAG_TUPLE, SPACE_DETACHED, idx)
}

fn alloc_slab_cons(slab: &mut DetachedEtfSlab, head: RawWord, tail: RawWord) -> RawWord {
    let idx = slab.words.len();
    slab.words.push(head);
    slab.words.push(tail);
    RawWord::direct(TAG_CONS, SPACE_DETACHED, idx)
}

fn build_inline_two_tuple(elem1_atom: u32, elem2_atom: u32) -> DetachedTerm {
    DetachedTerm::InlineWords {
        root: RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0),
        len: 3,
        words: [
            RawWord::tuple_header(2),
            RawWord::atom(elem1_atom),
            RawWord::atom(elem2_atom),
            RawWord::nil(),
        ],
    }
}

fn build_node_lifecycle_term(
    atoms: &AtomTable,
    tag: &str,
    peer_atom: u32,
    visible: bool,
    connection_id: u64,
    down_cause: Option<CoreNodeDownCause>,
    opts: CoreMonitorNodesOpts,
) -> DetachedTerm {
    let tag_atom = atoms.intern(tag);
    if opts.is_bare() {
        return build_inline_two_tuple(tag_atom, peer_atom);
    }

    let mut slab = DetachedEtfSlab::new();
    // Up to 3 `(key_atom_word, val_word)` entries stored inline on the stack (0 Vec allocs,
    // 0 `quicksort` / `slice_index_fail` calls).
    let mut raw_pairs = [(RawWord::NIL, RawWord::NIL); 3];
    let mut count = 0usize;
    if opts.conn_id
        && let Some(slot) = raw_pairs.get_mut(count)
    {
        let id_w = if connection_id == LOCAL_NODE_CONNECTION_ID {
            RawWord::atom(atoms.intern("undefined"))
        } else {
            RawWord::try_from_i64(i64::try_from(connection_id).unwrap_or(0))
                .unwrap_or(RawWord::small(0))
        };
        *slot = (RawWord::atom(atoms.intern("connection_id")), id_w);
        count += 1;
    }
    // OTP's info list is `[connection_id, nodedown_reason, node_type]` (`dist.c:7037-7073`);
    // the map form sorts its keys below.
    if opts.reason
        && let Some(cause) = down_cause
        && let Some(slot) = raw_pairs.get_mut(count)
    {
        let reason_atom = atoms.intern(cause.to_reason_atom());
        *slot = (
            RawWord::atom(atoms.intern("nodedown_reason")),
            RawWord::atom(reason_atom),
        );
        count += 1;
    }
    if opts.node_type != CoreNodeTypeOpt::None
        && let Some(slot) = raw_pairs.get_mut(count)
    {
        let vis_atom = atoms.intern(if visible { "visible" } else { "hidden" });
        *slot = (
            RawWord::atom(atoms.intern("node_type")),
            RawWord::atom(vis_atom),
        );
        count += 1;
    }

    let info_w = if opts.info_map {
        if count == 0 {
            let empty_flags = FLATMAP_FLAG_ALL_ATOMS | FLATMAP_FLAG_SORTED_CANON;
            let hdr = RawWord::flatmap_header(0, empty_flags);
            let idx = slab.words.len();
            slab.words.push(hdr);
            slab.words.push(RawWord::EMPTY_TUPLE);
            RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
        } else {
            // Co-sort `(key_word, val_word)` by `RawWord::immediate_key_cmp` using a 3-element
            // sorting network so the keys tuple and `FlatMap` value slots satisfy `SORTED_CANON`.
            let [mut p0, mut p1, mut p2] = raw_pairs;
            if count >= 2 && p0.0.immediate_key_cmp(p1.0).is_gt() {
                core::mem::swap(&mut p0, &mut p1);
            }
            if count == 3 {
                if p1.0.immediate_key_cmp(p2.0).is_gt() {
                    core::mem::swap(&mut p1, &mut p2);
                }
                if p0.0.immediate_key_cmp(p1.0).is_gt() {
                    core::mem::swap(&mut p0, &mut p1);
                }
            }
            raw_pairs = [p0, p1, p2];
            let active = raw_pairs.get(..count).unwrap_or(&[]);
            let mut key_buf = [RawWord::NIL; 3];
            for (dst, &(k, _)) in key_buf.iter_mut().zip(active.iter()) {
                *dst = k;
            }
            let key_slice = key_buf.get(..count).unwrap_or(&[]);
            let kt_flags = compute_flatmap_flags(key_slice);
            let kt_w = alloc_slab_tuple(&mut slab, key_slice);

            let fm_idx = slab.words.len();
            slab.words.push(RawWord::flatmap_header(count, kt_flags));
            slab.words.push(kt_w);
            for &(_, v) in active {
                slab.words.push(v);
            }
            RawWord::direct(TAG_BOXED, SPACE_DETACHED, fm_idx)
        }
    } else {
        let active = raw_pairs.get(..count).unwrap_or(&[]);
        let mut list = RawWord::NIL;
        for &(k_atom, v) in active.iter().rev() {
            let pair_tup = alloc_slab_tuple(&mut slab, &[k_atom, v]);
            list = alloc_slab_cons(&mut slab, pair_tup, list);
        }
        list
    };

    let root = alloc_slab_tuple(
        &mut slab,
        &[RawWord::atom(tag_atom), RawWord::atom(peer_atom), info_w],
    );
    let shared_bins: ProcBinVec = Vec::new_in(OriginAlloc::new());
    DetachedTerm::Slab(ProcessSlab {
        words: slab.words,
        shared_bins,
        root,
        custody: SlabCustody::default(),
    })
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pending_send_retains_its_command_until_the_peer_has_capacity() {
        let peer = NodeName::parse("peer@localhost").unwrap();
        let (cmd_tx, mut cmd_rx) = mpsc::channel(1);
        let handle = CorePeerHandle {
            peer_name: peer,
            connection_id: 1,
            peer_slot: NodeSlot(1),
            peer_creation: 4,
            direction: CorePeerDirection::Outbound,
            visible: true,
            negotiated_dflags: DFlags::default(),
            max_tx_queue_bytes: usize::MAX,
            wire_tx_bytes: Arc::default(),
            pending_cmd_bytes: Arc::default(),
            closed: Arc::default(),
            cmd_tx,
            busy_senders: Arc::default(),
            #[cfg(feature = "quic")]
            quic_stats: None,
        };
        let send = |value| CorePeerCmd::RegSend {
            from_local_pid: RawWord::pid(1, 0),
            to_name_atom: 0,
            payload: DetachedTerm::immediate(RawWord::small(value)),
            trace_token: None,
        };
        assert!(!handle.is_busy());
        handle.enqueue_with(send(1), TxAdmission::Admit).unwrap();
        assert!(handle.is_busy());
        let pending = handle.enqueue_pending_send(send(2));
        tokio::pin!(pending);
        tokio::select! {
            biased;
            _ = &mut pending => panic!("a full channel cannot take ownership yet"),
            () = std::future::ready(()) => {},
        }
        assert!(cmd_rx.try_recv().is_ok());
        pending.await.unwrap();
        assert!(matches!(cmd_rx.try_recv().unwrap().cmd,
            CorePeerCmd::RegSend { payload: DetachedTerm::Immediate(value), .. } if value == RawWord::small(2)
        ));
        assert!(!handle.is_busy());
    }

    fn test_node(name: &str) -> CoreDreamNode {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        CoreDreamNode::start(
            NodeName::parse(name).unwrap(),
            "test_cookie",
            atoms,
            Arc::new(NodeIdentityTable::new()),
            dir,
        )
        .unwrap()
    }

    impl CoreDreamNode {
        /// A node whose connection to `peer` is busy and takes `capacity` more commands
        /// while the returned receiver lives.
        pub(crate) fn with_busy_peer(peer: &NodeName, capacity: usize) -> (Self, impl Sized) {
            let node = test_node("local@localhost");
            let (cmd_tx, cmd_rx) = mpsc::channel(capacity);
            let handle = CorePeerHandle {
                peer_name: peer.clone(),
                connection_id: 1,
                peer_slot: NodeSlot(1),
                peer_creation: 4,
                direction: CorePeerDirection::Outbound,
                visible: true,
                negotiated_dflags: DFlags::default(),
                max_tx_queue_bytes: 0,
                wire_tx_bytes: Arc::default(),
                pending_cmd_bytes: Arc::default(),
                closed: Arc::default(),
                cmd_tx,
                busy_senders: Arc::default(),
                #[cfg(feature = "quic")]
                quic_stats: None,
            };
            let entry = PeerPoolEntry {
                handle,
                shutdown: None,
                task: None,
            };
            node.shared
                .peers
                .lock()
                .unwrap()
                .insert(peer.clone(), entry);
            (node, cmd_rx)
        }
    }

    #[test]
    fn full_hub_relay_channel_is_busy_and_suspends_the_sender() {
        let relay = NodeName::parse("core@localhost").unwrap();
        let target = NodeName::parse("worker_b@localhost").unwrap();
        let node = test_node("worker_a@localhost")
            .with_topology(TopologyPolicy::hub_worker([relay.clone()], 1));
        let (cmd_tx, _cmd_rx) = mpsc::channel(1);
        let handle = CorePeerHandle {
            peer_name: relay.clone(),
            connection_id: 1,
            peer_slot: NodeSlot(1),
            peer_creation: 4,
            direction: CorePeerDirection::Outbound,
            visible: true,
            negotiated_dflags: DFlags::default(),
            max_tx_queue_bytes: usize::MAX,
            wire_tx_bytes: Arc::default(),
            pending_cmd_bytes: Arc::default(),
            closed: Arc::default(),
            cmd_tx,
            busy_senders: Arc::default(),
            #[cfg(feature = "quic")]
            quic_stats: None,
        };
        handle
            .enqueue_with(
                CorePeerCmd::RawRoutedFrames {
                    sender: SenderKey::Anonymous,
                    bodies: vec![vec![]],
                },
                TxAdmission::Admit,
            )
            .unwrap();
        node.shared.peers.lock().unwrap().insert(
            relay,
            PeerPoolEntry {
                handle: handle.clone(),
                shutdown: None,
                task: None,
            },
        );
        assert!(node.get_peer_handle(&target).is_err());
        let pid = RawWord::pid(1, 0);
        assert_eq!(
            (
                node.is_busy(&target, pid),
                node.suspend_if_busy(&target, pid)
            ),
            (true, true)
        );
        assert_eq!(handle.busy_senders.lock().unwrap().as_slice(), [pid]);
    }

    #[tokio::test]
    async fn connect_reports_refused_publication_during_shutdown() {
        let acceptor = test_node("acceptor@127.0.0.1").with_erl_dist_port(0);
        let addr = acceptor
            .listen((Ipv4Addr::LOCALHOST, 0).into())
            .await
            .unwrap();
        let initiator = test_node("initiator@127.0.0.1").with_erl_dist_port(addr.port());
        let peer = acceptor.shared.local_name();
        initiator.shutdown().await;

        let (outbound, inbound) =
            tokio::join!(initiator.connect_node(&peer), acceptor.accept_one());
        assert_eq!(inbound.unwrap(), initiator.shared.local_name());
        assert!(!outbound.unwrap(), "local admission refused the connection");
        assert!(!initiator.is_connected(&peer));
        acceptor.shutdown().await;
    }

    #[test]
    fn pending_retirement_requires_the_observed_connection_generation() {
        let node = test_node("local@127.0.0.1");
        let peer = NodeName::parse("peer@127.0.0.1").unwrap();
        let current = 2;
        let (cmd_tx, _cmd_rx) = mpsc::channel(1);
        let entry = PeerPoolEntry {
            handle: CorePeerHandle {
                peer_name: peer.clone(),
                connection_id: current,
                peer_slot: NodeSlot(1),
                peer_creation: 4,
                direction: CorePeerDirection::Outbound,
                visible: true,
                negotiated_dflags: DFlags::from_bits(0),
                max_tx_queue_bytes: 1,
                wire_tx_bytes: Arc::default(),
                pending_cmd_bytes: Arc::default(),
                closed: Arc::default(),
                cmd_tx,
                busy_senders: Arc::default(),
                #[cfg(feature = "quic")]
                quic_stats: None,
            },
            shutdown: None,
            task: None,
        };
        node.shared
            .peers
            .lock()
            .unwrap()
            .insert(peer.clone(), entry);

        assert!(
            node.shared
                .resolve_pending_peer(&peer, Some(current - 1), None, Some(5))
                .is_err()
        );
        assert_eq!(node.peer_connection_id(&peer), Some(current));
        assert!(matches!(
            node.shared
                .resolve_pending_peer(&peer, Some(current), None, Some(4))
                .unwrap(),
            PendingPeerResolution::LiveSameCreation(_)
        ));
        assert_eq!(node.peer_connection_id(&peer), Some(current));
        let retired = match node
            .shared
            .resolve_pending_peer(&peer, Some(current), None, Some(5))
            .unwrap()
        {
            PendingPeerResolution::Replace(old) => old,
            _ => panic!("expected replacement for newer peer creation"),
        };
        assert_eq!(retired.handle.connection_id, current);
        assert!(matches!(
            node.shared
                .resolve_pending_peer(&peer, Some(current), None, Some(5))
                .unwrap(),
            PendingPeerResolution::None
        ));
    }

    #[cfg(feature = "tls")]
    #[tokio::test]
    async fn mutual_tls_name_pin_is_required_before_cookie_selection() {
        struct CookieLookup(AtomicBool);
        impl CoreCookieResolver for CookieLookup {
            fn cookie_for(&self, _peer: &NodeName) -> erly_dist::AcceptCookieFuture {
                self.0.store(true, Ordering::Relaxed);
                Box::pin(async { Ok(None) })
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca_params = rcgen::CertificateParams::default();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned()])
            .unwrap()
            .signed_by(&key, &ca, &ca_key)
            .unwrap();
        let ca_path = tmp.path().join("ca.pem");
        let cert_path = tmp.path().join("cert.pem");
        let key_path = tmp.path().join("key.pem");
        std::fs::write(&ca_path, ca.pem()).unwrap();
        std::fs::write(&cert_path, cert.pem()).unwrap();
        std::fs::write(&key_path, key.serialize_pem()).unwrap();
        let tls = NodeTlsConfig::mutual_auth(cert_path, key_path, ca_path);

        let acceptor = test_node("acceptor@127.0.0.1")
            .with_erl_dist_port(0)
            .with_tls(tls.clone());
        let lookup = Arc::new(CookieLookup(AtomicBool::new(false)));
        acceptor.set_cookie_resolver(lookup.clone());
        let addr = acceptor
            .listen((Ipv4Addr::LOCALHOST, 0).into())
            .await
            .unwrap();
        let initiator = test_node("initiator@localhost")
            .with_erl_dist_port(addr.port())
            .with_tls(tls);
        let peer = acceptor.shared.local_name();
        let (_outbound, inbound) =
            tokio::join!(initiator.connect_node(&peer), acceptor.accept_one());
        assert!(
            matches!(inbound, Err(DistNodeError::HandshakeFailed(ref reason)) if reason.contains("CN/SAN pin")),
            "{inbound:?}"
        );
        assert!(
            !lookup.0.load(Ordering::Relaxed),
            "pin must run before cookie selection"
        );
        assert!(acceptor.drain_events().is_empty());
        initiator.shutdown().await;
        acceptor.shutdown().await;
    }

    #[test]
    fn wire_frame_probe_handles_all_frame_kinds_without_panics() {
        assert_eq!(core_node_probe_wire_frame(&[]), ScalarPair { lo: 0, hi: 0 });
        assert_eq!(
            core_node_probe_wire_frame(&[0, 0, 0, 0]),
            ScalarPair { lo: 0, hi: 1 }
        );
        let p_frame = [0, 0, 0, 2, b'p', 131];
        let p_probe = core_node_probe_wire_frame(&p_frame);
        assert_eq!(p_probe.lo, 2);
        assert_eq!(p_probe.hi & 1, 1);
        assert_eq!(p_probe.hi >> 8, 1);

        let d_frame = [0, 0, 0, 3, 131, b'D', 0];
        let d_probe = core_node_probe_wire_frame(&d_frame);
        assert_eq!(d_probe.hi >> 8, 2);

        let e_frame = [0, 0, 0, 2, 131, b'E'];
        assert_eq!(core_node_probe_wire_frame(&e_frame).hi >> 8, 3);

        let f_frame = [0, 0, 0, 2, 131, b'F'];
        assert_eq!(core_node_probe_wire_frame(&f_frame).hi >> 8, 4);

        assert!(core_node_can_admit_tx(0, 1024));
        assert!(!core_node_can_admit_tx(1024, 1024));
    }

    #[test]
    fn passthrough_frame_normalizes_to_dist_header() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let nodes = Arc::new(NodeIdentityTable::new());
        let local_id = VmIdentity::new(&atoms, "alpha@localhost", 1);

        // `DOP_REG_SEND (6)` `{6, From, '', echo}` + payload `hello` in `'p'` format.
        let from_pid = RawWord::pid(42, 1);
        let empty = atoms.intern("");
        let echo = atoms.intern("echo");
        let hello = atoms.intern("hello");
        let mut slab = DetachedEtfSlab::new();
        let ctrl = alloc_slab_tuple(
            &mut slab,
            &[
                RawWord::small(6),
                from_pid,
                RawWord::atom(empty),
                RawWord::atom(echo),
            ],
        );
        let ctx = dreamvm_core_heap::etf_wire::EtfContext {
            atoms: &atoms,
            nodes: &nodes,
            local_id: &local_id,
            cold_table: None,
        };
        let ctrl_etf = dreamvm_core_heap::etf_wire::encode_etf_v131(
            &slab.as_turn_read(),
            ctrl,
            ctx.atoms,
            ctx.nodes,
            ctx.local_id,
            Default::default(),
        )
        .unwrap();
        let pay_etf = dreamvm_core_heap::etf_wire::encode_etf_v131(
            &slab.as_turn_read(),
            RawWord::atom(hello),
            ctx.atoms,
            ctx.nodes,
            ctx.local_id,
            Default::default(),
        )
        .unwrap();

        let mut p_body = Vec::new();
        p_body.push(b'p');
        p_body.extend_from_slice(&ctrl_etf);
        p_body.extend_from_slice(&pay_etf);

        let mut normalized = Vec::new();
        normalize_passthrough_to_dist_header(
            &p_body,
            &atoms,
            &nodes,
            &local_id,
            false,
            &mut normalized,
        )
        .expect("normalize pass_through");
        // `p`-framed body -> `[len: u32 BE, 131, 'D', 0, ctrl..., payload...]` with the
        // `131` version magics stripped from both the embedded control and payload parts.
        let mut expected = Vec::new();
        let body_len = 3 + (ctrl_etf.len() - 1) + (pay_etf.len() - 1);
        expected.extend_from_slice(&(u32::try_from(body_len).unwrap()).to_be_bytes());
        expected.extend_from_slice(&[131, b'D', 0]);
        expected.extend_from_slice(&ctrl_etf[1..]);
        expected.extend_from_slice(&pay_etf[1..]);
        assert_eq!(normalized, expected);
    }

    #[test]
    fn core_dflags_include_mandatory_otp29_capabilities() {
        let vis = core_default_dflags(true);
        assert!(vis.contains(DFlag::Published));
        assert!(vis.contains(DFlag::Fragments));
        assert!(vis.contains(DFlag::V4Nc));
        assert!(vis.contains(DFlag::Spawn));
        assert!(vis.contains(DFlag::Alias));
        assert!(vis.contains(DFlag::UnlinkId));
        assert!(vis.contains(DFlag::Mandatory25Digest));
        assert!(vis.contains(DFlag::DistHdrAtomCache));

        let hid = core_default_dflags(false);
        assert!(!hid.contains(DFlag::Published));
        assert!(hid.contains(DFlag::DistHdrAtomCache));
    }

    /// Caller conversion that probes the credential lock while it runs.
    struct LockProbingCookie(Arc<CoreSharedState>, Arc<AtomicBool>);

    impl From<LockProbingCookie> for String {
        fn from(probe: LockProbingCookie) -> Self {
            // A held write lock makes `try_read` fail (`WouldBlock`).
            let free = probe.0.cookies.try_read().is_ok();
            probe.1.store(free, Ordering::SeqCst);
            "converted".to_owned()
        }
    }

    #[test]
    fn cookie_setters_convert_the_caller_value_before_locking() {
        let node = test_node("alpha@127.0.0.1");
        let peer = NodeName::parse("beta@127.0.0.1").unwrap();
        let lock_was_free = Arc::new(AtomicBool::new(false));

        node.set_default_cookie(LockProbingCookie(
            Arc::clone(&node.shared),
            Arc::clone(&lock_was_free),
        ));
        assert!(lock_was_free.load(Ordering::SeqCst), "default setter");
        assert_eq!(
            node.cookie_for(&NodeName::parse("gamma@h").unwrap()),
            "converted"
        );

        lock_was_free.store(false, Ordering::SeqCst);
        node.set_peer_cookie(
            &peer,
            LockProbingCookie(Arc::clone(&node.shared), Arc::clone(&lock_was_free)),
        );
        assert!(lock_was_free.load(Ordering::SeqCst), "peer setter");
        assert_eq!(node.cookie_for(&peer), "converted");
    }

    #[test]
    fn identity_snapshots_never_pair_one_name_with_another_creation() {
        let node = test_node("undefined@127.0.0.1");
        let a = NodeName::parse("a@127.0.0.1").unwrap();
        let b = NodeName::parse("b@127.0.0.1").unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let writer = {
            let shared = Arc::clone(&node.shared);
            let done = Arc::clone(&done);
            let (a, b) = (a.clone(), b.clone());
            std::thread::spawn(move || {
                for i in 0..20_000 {
                    if i % 2 == 0 {
                        shared.assign_local_identity(a.clone(), 1);
                    } else {
                        shared.assign_local_identity(b.clone(), 2);
                    }
                }
                done.store(true, Ordering::SeqCst);
            })
        };
        let paired = |name: &str, creation: u32| match name {
            n if n == a.as_str() => creation == 1,
            n if n == b.as_str() => creation == 2,
            _ => true, // the initial identity, before the first assignment
        };
        while !done.load(Ordering::SeqCst) {
            let vm = node.vm_identity();
            assert!(paired(&vm.node_name, vm.creation), "{vm:?}");
            let hs = node.shared.handshake_identity(HandshakeRole::Initiator);
            let hs_name = hs.node_name.as_str().to_owned();
            assert!(paired(&hs_name, hs.creation), "{hs_name} {}", hs.creation);
        }
        writer.join().unwrap();
    }

    #[test]
    fn core_node_cookies_and_monitor_nodes_lifecycle() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let nodes = Arc::new(NodeIdentityTable::new());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let (_, pid, _) = dir.reserve_pid_on(0);
        let local = NodeName::parse("alpha@127.0.0.1").unwrap();
        let peer = NodeName::parse("beta@127.0.0.1").unwrap();

        let node = CoreDreamNode::start(
            local.clone(),
            "default_cookie",
            Arc::clone(&atoms),
            nodes,
            Arc::clone(&dir),
        )
        .expect("start CoreDreamNode");
        assert_eq!(node.cookie_for(&peer), "default_cookie");
        node.set_peer_cookie(&peer, "peer_secret");
        assert_eq!(node.cookie_for(&peer), "peer_secret");
        assert_eq!(node.nodes(NodeVisibility::This), vec![local]);
        assert!(node.nodes(NodeVisibility::Connected).is_empty());

        // A watch on a node that is not connected waits on the connection
        // attempt; that attempt failing is its one `{nodedown, Peer}`.
        assert!(node.monitor_node(pid, &peer, true));
        let slot = dir.shards[0].slot_arc(0).unwrap();
        let mut drained = Vec::new_in(OriginAlloc::new());
        slot.drain_into(&mut drained);
        assert!(drained.is_empty());
        node.fail_node_watches(&peer);
        slot.drain_into(&mut drained);
        assert_eq!(drained.len(), 1);
        let SignalEnvelope::Message { from, payload } = &drained[0] else {
            panic!("expected a message envelope, got {:?}", drained[0]);
        };
        assert_eq!(*from, RawWord::atom(atoms.intern("beta@127.0.0.1")));
        let DetachedTerm::InlineWords { root, len, words } = payload else {
            panic!("expected an inline nodedown tuple, got {payload:?}");
        };
        assert_eq!(*len, 3);
        assert_eq!(*root, RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0));
        assert_eq!(
            &words[..3],
            &[
                RawWord::tuple_header(2),
                RawWord::atom(atoms.intern("nodedown")),
                RawWord::atom(atoms.intern("beta@127.0.0.1")),
            ]
        );
        node.fail_node_watches(&peer);
        slot.drain_into(&mut drained);
        assert_eq!(drained.len(), 1);
    }

    #[test]
    fn simultaneous_tiebreak_keeps_greater_outbound_and_lesser_inbound() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let nodes = Arc::new(NodeIdentityTable::new());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let alpha = NodeName::parse("alpha@127.0.0.1").unwrap();
        let beta = NodeName::parse("beta@127.0.0.1").unwrap();

        let node_alpha = CoreDreamNode::start(
            alpha.clone(),
            "c",
            Arc::clone(&atoms),
            Arc::clone(&nodes),
            Arc::clone(&dir),
        )
        .unwrap();
        let node_beta = CoreDreamNode::start(beta.clone(), "c", atoms, nodes, dir).unwrap();

        // alpha < beta: alpha keeps inbound, drops outbound; beta keeps outbound, drops inbound.
        assert!(
            node_alpha
                .shared
                .incoming_wins_simultaneous(&beta, CorePeerDirection::Inbound)
        );
        assert!(
            !node_alpha
                .shared
                .incoming_wins_simultaneous(&beta, CorePeerDirection::Outbound)
        );
        assert!(
            node_beta
                .shared
                .incoming_wins_simultaneous(&alpha, CorePeerDirection::Outbound)
        );
        assert!(
            !node_beta
                .shared
                .incoming_wins_simultaneous(&alpha, CorePeerDirection::Inbound)
        );
    }

    #[test]
    fn monitor_nodes_info_map_and_proplist_build_valid_slabs() {
        let atoms = AtomTable::with_bootstrap();
        let peer_atom = atoms.intern("beta@127.0.0.1");
        let term_map = build_node_lifecycle_term(
            &atoms,
            "nodedown",
            peer_atom,
            false,
            7,
            Some(CoreNodeDownCause::NetTickTimeout),
            CoreMonitorNodesOpts {
                info_map: true,
                conn_id: true,
                node_type: CoreNodeTypeOpt::All,
                reason: true,
            },
        );
        assert!(matches!(term_map, DetachedTerm::Slab(_)));
        // `{nodedown, Peer, #{connection_id => 7, nodedown_reason => net_tick_timeout,
        //                     node_type => hidden}}` with sorted canonical map keys.
        term_map.with_read(|read, root| {
            assert_eq!(read.tuple_arity(root), Some(3));
            assert_eq!(
                read.tuple_element_1based(root, 1).map(|w| w.raw()),
                Some(RawWord::atom(atoms.intern("nodedown")))
            );
            assert_eq!(
                read.tuple_element_1based(root, 2).map(|w| w.raw()),
                Some(RawWord::atom(peer_atom))
            );
            let info = read.tuple_element_1based(root, 3).unwrap().raw();
            let slice = read.space_slice(info.0);
            let idx = info.ptr_index();
            let hdr = slice.get(idx).unwrap().0;
            assert_eq!(hdr & HDR_SUBTAG_MASK, dreamvm_core_word::HDR_FLATMAP);
            assert_eq!(RawWord::header_payload(hdr), 3);
            let keys_w = *slice.get(idx + 1).unwrap();
            let kslice = read.space_slice(keys_w.0);
            let kid = keys_w.ptr_index();
            assert_eq!(RawWord::header_payload(kslice.get(kid).unwrap().0), 3);
            for (i, name) in ["connection_id", "nodedown_reason", "node_type"]
                .into_iter()
                .enumerate()
            {
                assert_eq!(
                    *kslice.get(kid + 1 + i).unwrap(),
                    RawWord::atom(atoms.intern(name))
                );
            }
            assert_eq!(*slice.get(idx + 2).unwrap(), RawWord::small(7));
            assert_eq!(
                *slice.get(idx + 3).unwrap(),
                RawWord::atom(atoms.intern("net_tick_timeout"))
            );
            assert_eq!(
                *slice.get(idx + 4).unwrap(),
                RawWord::atom(atoms.intern("hidden"))
            );
        });

        let term_list = build_node_lifecycle_term(
            &atoms,
            "nodeup",
            peer_atom,
            true,
            7,
            None,
            CoreMonitorNodesOpts {
                info_map: false,
                conn_id: true,
                node_type: CoreNodeTypeOpt::Visible,
                reason: false,
            },
        );
        assert!(matches!(term_list, DetachedTerm::Slab(_)));
        // `{nodeup, Peer, [{connection_id, 7}, {node_type, visible}]}`.
        term_list.with_read(|read, root| {
            assert_eq!(read.tuple_arity(root), Some(3));
            assert_eq!(
                read.tuple_element_1based(root, 1).map(|w| w.raw()),
                Some(RawWord::atom(atoms.intern("nodeup")))
            );
            assert_eq!(
                read.tuple_element_1based(root, 2).map(|w| w.raw()),
                Some(RawWord::atom(peer_atom))
            );
            let mut cur = read.tuple_element_1based(root, 3).unwrap();
            let mut pairs = Vec::new();
            while let Some((pair, tail)) = read.as_cons(cur) {
                let k = read.tuple_element_1based(pair, 1).unwrap().raw();
                let v = read.tuple_element_1based(pair, 2).unwrap().raw();
                pairs.push((k, v));
                cur = tail;
            }
            assert!(cur.raw().is_nil());
            assert_eq!(
                pairs,
                vec![
                    (
                        RawWord::atom(atoms.intern("connection_id")),
                        RawWord::small(7),
                    ),
                    (
                        RawWord::atom(atoms.intern("node_type")),
                        RawWord::atom(atoms.intern("visible")),
                    ),
                ]
            );
        });

        let term_bare = build_node_lifecycle_term(
            &atoms,
            "nodedown",
            peer_atom,
            true,
            7,
            None,
            CoreMonitorNodesOpts::bare(),
        );
        let DetachedTerm::InlineWords { root, len, words } = &term_bare else {
            panic!("bare lifecycle term must be inline words");
        };
        assert_eq!(*len, 3);
        assert_eq!(*root, RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0));
        assert_eq!(
            &words[..3],
            &[
                RawWord::tuple_header(2),
                RawWord::atom(atoms.intern("nodedown")),
                RawWord::atom(peer_atom),
            ]
        );
        assert_eq!(words[3], RawWord::nil());
    }

    #[tokio::test]
    async fn core_node_hidden_visibility_disconnect_and_net_tick_keepalive() {
        let atoms_a = Arc::new(AtomTable::with_bootstrap());
        let nodes_a = Arc::new(NodeIdentityTable::new());
        let dir_a = PidSlotDirectory::new(
            1,
            atoms_a.intern("kill"),
            atoms_a.intern("killed"),
            atoms_a.intern("noproc"),
        );

        let atoms_b = Arc::new(AtomTable::with_bootstrap());
        let nodes_b = Arc::new(NodeIdentityTable::new());
        let dir_b = PidSlotDirectory::new(
            1,
            atoms_b.intern("kill"),
            atoms_b.intern("killed"),
            atoms_b.intern("noproc"),
        );

        let epmd = EpmdLease::start(
            crate::EpmdStrategy::Embedded,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        )
        .await
        .expect("start embedded epmd");

        let name_a = NodeName::parse("vis_a@127.0.0.1").unwrap();
        let name_b = NodeName::parse("hid_b@127.0.0.1").unwrap();

        let node_a = CoreDreamNode::start(
            name_a.clone(),
            "tick_secret",
            Arc::clone(&atoms_a),
            Arc::clone(&nodes_a),
            Arc::clone(&dir_a),
        )
        .unwrap()
        .with_net_ticktime(Duration::from_millis(250))
        .with_tick_intensity(4);

        let node_b = CoreDreamNode::start(
            name_b.clone(),
            "tick_secret",
            Arc::clone(&atoms_b),
            Arc::clone(&nodes_b),
            Arc::clone(&dir_b),
        )
        .unwrap()
        .with_visibility(false)
        .with_epmd(epmd.address())
        .with_net_ticktime(Duration::from_millis(250))
        .with_tick_intensity(4);

        let rt_a = CoreDistributionRuntime::start_with_epmd(
            node_a,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            Some(epmd),
        )
        .await
        .unwrap();
        node_b
            .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let rt_b = CoreDistributionRuntime::start(node_b, None).unwrap();

        assert!(rt_a.node().connect_node(&name_b).await.unwrap());
        assert!(rt_a.node().nodes(NodeVisibility::Visible).is_empty());
        assert_eq!(
            rt_a.node().nodes(NodeVisibility::Hidden),
            vec![name_b.clone()]
        );
        assert_eq!(
            rt_a.node().nodes(NodeVisibility::Connected),
            vec![name_b.clone()]
        );

        // Keepalive ticks keep both sides alive past 2x net_ticktime (500 ms);
        // a silenced connection would die at one ticktime.
        tokio::time::sleep(Duration::from_millis(550)).await;
        assert!(rt_a.node().is_connected(&name_b));

        assert!(rt_a.node().disconnect_node(&name_b).await.unwrap());
        assert!(!rt_a.node().is_connected(&name_b));
        assert!(!rt_a.node().disconnect_node(&name_b).await.unwrap());

        rt_b.finish_shutdown().await;
        rt_a.finish_shutdown().await;
    }

    #[tokio::test]
    async fn outbound_only_connect_node_replaces_preseeded_nonode_local_identity() {
        let epmd = EpmdLease::start(
            crate::EpmdStrategy::Embedded,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        )
        .await
        .expect("start embedded epmd");
        let name_a = NodeName::parse("outbound_only_a@127.0.0.1").unwrap();
        let name_b = NodeName::parse("listener_b@127.0.0.1").unwrap();

        let atoms_a = Arc::new(AtomTable::with_bootstrap());
        let nodes_a = Arc::new(NodeIdentityTable::new());
        // Simulate `CodeServer::with_node_table` pre-seeding `("nonode@nohost", 0)`.
        nodes_a.set_local("nonode@nohost", 0);
        let dir_a = PidSlotDirectory::new(
            1,
            atoms_a.intern("kill"),
            atoms_a.intern("killed"),
            atoms_a.intern("noproc"),
        );

        let atoms_b = Arc::new(AtomTable::with_bootstrap());
        let nodes_b = Arc::new(NodeIdentityTable::new());
        let dir_b = PidSlotDirectory::new(
            1,
            atoms_b.intern("kill"),
            atoms_b.intern("killed"),
            atoms_b.intern("noproc"),
        );

        let node_a = CoreDreamNode::start(
            name_a.clone(),
            "preseed_secret",
            Arc::clone(&atoms_a),
            Arc::clone(&nodes_a),
            Arc::clone(&dir_a),
        )
        .unwrap()
        .with_epmd(epmd.address());

        let node_b = CoreDreamNode::start(
            name_b.clone(),
            "preseed_secret",
            Arc::clone(&atoms_b),
            Arc::clone(&nodes_b),
            Arc::clone(&dir_b),
        )
        .unwrap()
        .with_epmd(epmd.address());

        let rt_b = CoreDistributionRuntime::start_with_epmd(
            node_b,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            Some(epmd),
        )
        .await
        .unwrap();

        // Outbound-only `node_a` never called `listen` or `adopt_listener`.
        assert!(node_a.connect_node(&name_b).await.unwrap());
        assert_ne!(node_a.creation(), 0);
        assert_eq!(
            nodes_a.local(),
            Some(("outbound_only_a@127.0.0.1".to_owned(), node_a.creation()))
        );

        let _ = node_a.disconnect_node(&name_b).await;
        rt_b.finish_shutdown().await;
    }

    fn test_handle(peer: NodeName, cmd_tx: mpsc::Sender<QueuedPeerCmd>) -> CorePeerHandle {
        CorePeerHandle {
            peer_name: peer,
            connection_id: 1,
            peer_slot: NodeSlot(1),
            peer_creation: 4,
            direction: CorePeerDirection::Outbound,
            visible: true,
            negotiated_dflags: DFlags::default(),
            max_tx_queue_bytes: 1 << 20,
            wire_tx_bytes: Arc::default(),
            pending_cmd_bytes: Arc::default(),
            closed: Arc::default(),
            cmd_tx,
            busy_senders: Arc::default(),
            #[cfg(feature = "quic")]
            quic_stats: None,
        }
    }

    fn reg_send(atoms: &AtomTable) -> CorePeerCmd {
        CorePeerCmd::RegSend {
            from_local_pid: RawWord::pid(1, 0),
            to_name_atom: atoms.intern("nobody"),
            payload: DetachedTerm::immediate(RawWord::small(0)),
            trace_token: None,
        }
    }

    /// Fills `handle`'s command channel while its peer task cannot run.
    fn fill_command_queue(handle: &CorePeerHandle, atoms: &AtomTable) {
        let mut queued = 0;
        while handle
            .enqueue_with(reg_send(atoms), TxAdmission::Uncounted)
            .is_ok()
        {
            queued += 1;
            assert!(queued <= MAX_PEER_CMD_QUEUE, "the queue must fill");
        }
    }

    async fn connect_pair(acceptor: &CoreDreamNode, initiator: &CoreDreamNode) {
        let acceptor_name = acceptor.shared.local_name();
        let (dialed, accepted) = tokio::join!(
            initiator.connect_node(&acceptor_name),
            acceptor.accept_one()
        );
        assert!(dialed.unwrap());
        assert_eq!(accepted.unwrap(), initiator.shared.local_name());
    }

    #[tokio::test]
    async fn handshake_stage_deadline_bounds_a_trickled_send_name() {
        let acceptor = test_node("acceptor@127.0.0.1")
            .with_erl_dist_port(0)
            .with_timeouts(Duration::from_secs(1), Duration::from_millis(300));
        let addr = acceptor
            .listen((Ipv4Addr::LOCALHOST, 0).into())
            .await
            .unwrap();
        let mut stream = TcpStream::connect(addr).await.unwrap();
        // Each byte arrives well within one read timeout, but the stage as a whole
        // takes ten seconds.
        let trickle = tokio::spawn(async move {
            stream.write_all(&100u16.to_be_bytes()).await?;
            for _ in 0..100 {
                time::sleep(Duration::from_millis(100)).await;
                stream.write_all(b"N").await?;
            }
            Ok::<_, std::io::Error>(())
        });
        let accepted = time::timeout(Duration::from_secs(3), acceptor.accept_one())
            .await
            .expect("the stage deadline must end a trickled handshake");
        assert!(accepted.is_err());
        trickle.abort();
        acceptor.shutdown().await;
    }

    #[tokio::test]
    async fn cancelled_dial_does_not_refuse_the_peers_later_dial() {
        struct Fixed(SocketAddr);
        impl CorePeerResolver for Fixed {
            fn address_of(
                &self,
                _peer: &NodeName,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<SocketAddr>> + Send>>
            {
                let addr = self.0;
                Box::pin(async move { Some(addr) })
            }
        }

        // Accepts connections into its backlog and never answers a handshake.
        let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let high = test_node("zz_high@127.0.0.1").with_erl_dist_port(0);
        let addr = high.listen((Ipv4Addr::LOCALHOST, 0).into()).await.unwrap();
        high.set_peer_resolver(Arc::new(Fixed(silent.local_addr().unwrap())));
        let low = test_node("aa_low@127.0.0.1")
            .with_erl_dist_port(addr.port())
            .with_timeouts(Duration::from_secs(1), Duration::from_secs(1));

        let low_name = low.shared.local_name();
        let cancelled = time::timeout(Duration::from_millis(200), high.connect_node(&low_name));
        assert!(
            cancelled.await.is_err(),
            "the dial is cancelled mid-handshake"
        );

        // The greater-named node arbitrates against its own pending dial, so a
        // leftover entry would refuse this connection with `nok`.
        connect_pair(&high, &low).await;
        low.shutdown().await;
        high.shutdown().await;
    }

    #[tokio::test]
    async fn peer_resolver_timeout_is_reported_as_a_timeout() {
        struct Unanswered;
        impl CorePeerResolver for Unanswered {
            fn address_of(
                &self,
                _peer: &NodeName,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<SocketAddr>> + Send>>
            {
                Box::pin(std::future::pending())
            }
        }

        let node = test_node("dialer@127.0.0.1")
            .with_timeouts(Duration::from_millis(50), Duration::from_secs(1));
        node.set_peer_resolver(Arc::new(Unanswered));
        let peer = NodeName::parse("peer@127.0.0.1").unwrap();
        assert!(matches!(
            node.connect_node(&peer).await,
            Err(DistNodeError::PeerResolveTimeout { peer: p }) if p == peer
        ));
    }

    #[tokio::test]
    async fn shutdown_retires_the_listen_address() {
        let node = test_node("listener@127.0.0.1").with_erl_dist_port(0);
        node.listen((Ipv4Addr::LOCALHOST, 0).into()).await.unwrap();
        assert!(node.listen_addr().is_some());
        node.shutdown().await;
        assert_eq!(node.listen_addr(), None);
    }

    #[tokio::test]
    async fn retiring_a_queue_keeps_in_flight_reservations_balanced() {
        let atoms = AtomTable::with_bootstrap();
        let (cmd_tx, mut cmd_rx) = mpsc::channel(4);
        let handle = test_handle(NodeName::parse("peer@127.0.0.1").unwrap(), cmd_tx);
        handle
            .enqueue_with(reg_send(&atoms), TxAdmission::Admit)
            .unwrap();
        // One sender holds a permit across the close, as `enqueue_pending_send`
        // does between its reservation and its send; another has reserved bytes
        // and not yet tried its send, as `enqueue_with` does.
        let permit = handle.cmd_tx.reserve().await.unwrap();
        handle.pending_cmd_bytes.fetch_add(7, Ordering::AcqRel);
        handle.pending_cmd_bytes.fetch_add(5, Ordering::AcqRel);

        let retire = retire_peer_queue(
            &handle.closed,
            &mut cmd_rx,
            &handle.wire_tx_bytes,
            &handle.pending_cmd_bytes,
        );
        tokio::pin!(retire);
        tokio::select! {
            biased;
            () = &mut retire => panic!("retirement waits for the outstanding permit"),
            () = std::future::ready(()) => {}
        }
        let late = handle.cmd_tx.try_send(QueuedPeerCmd {
            est_bytes: 5,
            cmd: reg_send(&atoms),
        });
        assert!(matches!(late, Err(mpsc::error::TrySendError::Closed(_))));
        handle.pending_cmd_bytes.fetch_sub(5, Ordering::AcqRel);
        permit.send(QueuedPeerCmd {
            est_bytes: 7,
            cmd: reg_send(&atoms),
        });
        retire.await;

        assert_eq!(handle.tx_queued_bytes(), 0);
        assert!(matches!(
            handle.enqueue_with(reg_send(&atoms), TxAdmission::Admit),
            Err(DistNodeError::NotConnected { .. })
        ));
    }

    #[test]
    fn full_channel_reports_the_queued_byte_tally() {
        let atoms = AtomTable::with_bootstrap();
        let (cmd_tx, _cmd_rx) = mpsc::channel(1);
        let handle = test_handle(NodeName::parse("peer@127.0.0.1").unwrap(), cmd_tx);
        handle
            .enqueue_with(reg_send(&atoms), TxAdmission::Admit)
            .unwrap();
        let queued = handle.tx_queued_bytes();
        assert!(matches!(
            handle.enqueue_with(reg_send(&atoms), TxAdmission::Refuse),
            Err(DistNodeError::TxQueueFull { queued_bytes, max_bytes, .. })
                if queued_bytes == queued && max_bytes == 1 << 20
        ));
    }

    #[test]
    fn monitor_estimate_counts_its_tag() {
        let node = test_node("local@127.0.0.1");
        let monitor = |tag| {
            let target = CoreMonitorTarget::Pid {
                node_slot: NodeSlot(1),
                packed_id_serial: 0,
            };
            let peer = NodeName::parse("peer@127.0.0.1").unwrap();
            let (queued, _) =
                QueuedMonitor::new(&node.shared, &peer, (RawWord::pid(1, 0), target, 1), tag);
            CorePeerCmd::MonitorP(queued)
        };
        let tag = DetachedTerm::immediate(RawWord::small(1));
        assert_eq!(
            estimate_cmd_bytes(&monitor(Some(tag.clone()))),
            estimate_cmd_bytes(&monitor(None)) + estimate_detached_term_bytes(&tag)
        );
    }

    #[test]
    fn peer_task_applies_at_most_one_command_quantum_per_turn() {
        let node = test_node("local@127.0.0.1");
        let shared = &node.shared;
        let mut core_peer = CoreDistPeer::new(
            shared.vm_identity(),
            "peer@127.0.0.1",
            1,
            core_default_dflags(true),
            &shared.atoms,
            &shared.nodes,
        );
        let queued = |atoms: &AtomTable| QueuedPeerCmd {
            est_bytes: 1,
            cmd: reg_send(atoms),
        };
        let (cmd_tx, mut cmd_rx) = mpsc::channel(2 * PEER_CMD_QUANTUM);
        for _ in 0..PEER_CMD_QUANTUM + 10 {
            cmd_tx.try_send(queued(&shared.atoms)).unwrap();
        }
        let (released, fatal) =
            apply_peer_cmd_quantum(shared, &mut core_peer, queued(&shared.atoms), &mut cmd_rx);
        assert_eq!(released, PEER_CMD_QUANTUM);
        assert_eq!(fatal, None);
        assert_eq!(cmd_rx.len(), 11);
    }

    #[tokio::test]
    async fn live_net_ticktime_reaches_a_peer_whose_command_queue_is_full() {
        let node = test_node("ticker@127.0.0.1").with_erl_dist_port(0);
        let addr = node.listen((Ipv4Addr::LOCALHOST, 0).into()).await.unwrap();
        let silent = NodeName::parse("silent@127.0.0.1").unwrap();
        let identity = dreamvm_test_support::epmd::initiator_identity(silent.as_str());
        let node_name = node.shared.local_name();
        let options = erly_dist::tokio::ConnectOptions::default();
        let (accepted, connected) = tokio::join!(
            node.accept_one(),
            erly_dist::tokio::connect_at(addr, &identity, &node_name, "test_cookie", &options)
        );
        assert_eq!(accepted.unwrap(), silent);
        // Held and never polled, so the peer sends nothing more.
        let _silent_conn = connected.unwrap();

        let handle = node.peer_handle(&silent).unwrap();
        fill_command_queue(&handle, &node.shared.atoms);
        node.set_net_ticktime(Duration::from_millis(400));

        let went_down = time::timeout(Duration::from_secs(5), async {
            while node.is_connected(&silent) {
                time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            went_down.is_ok(),
            "a silent peer must time out under the new net_ticktime"
        );
        node.shutdown().await;
    }

    #[cfg(feature = "quic")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_net_ticktime_reaches_a_quic_peer() {
        let tmp = tempfile::tempdir().unwrap();
        let tls = quic_test_tls(tmp.path());

        let node = test_node("ticker@127.0.0.1")
            .with_erl_dist_port(0)
            .with_quic(NodeQuicConfig::new(tls.clone()));
        let addr = node.listen((Ipv4Addr::LOCALHOST, 0).into()).await.unwrap();
        let silent = NodeName::parse("silent@127.0.0.1").unwrap();
        let identity = dreamvm_test_support::epmd::initiator_identity(silent.as_str());
        let node_name = node.shared.local_name();
        let options =
            erly_dist::tokio::quic::QuicConnectOptions::from_dist_tls(tls.as_dist_tls()).unwrap();
        let (accepted, connected) = tokio::join!(
            node.accept_one(),
            erly_dist::tokio::quic::connect_at(
                addr,
                &identity,
                &node_name,
                "test_cookie",
                &options
            )
        );
        assert_eq!(accepted.unwrap(), silent);
        // Held and never polled, so the peer sends no ticks.
        let _silent_conn = connected.unwrap();

        node.set_net_ticktime(Duration::from_millis(400));
        let went_down = time::timeout(Duration::from_secs(5), async {
            while node.is_connected(&silent) {
                time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            went_down.is_ok(),
            "a silent QUIC peer must time out under the new net_ticktime"
        );
        node.shutdown().await;
    }

    #[tokio::test]
    async fn relay_closes_a_full_next_hop_instead_of_dropping_the_frame() {
        let core = test_node("core@127.0.0.1").with_erl_dist_port(0);
        let addr = core.listen((Ipv4Addr::LOCALHOST, 0).into()).await.unwrap();
        let worker = test_node("worker_b@127.0.0.1").with_erl_dist_port(addr.port());
        connect_pair(&core, &worker).await;
        let worker_name = worker.shared.local_name();
        let core_name = core.shared.local_name();
        let _ = core.drain_events();

        let hop = core.peer_handle(&worker_name).unwrap();
        fill_command_queue(&hop, &core.shared.atoms);
        let src = NodeName::parse("worker_a@127.0.0.1").unwrap();
        let body = encode_hub_routed_body(
            MAX_HUB_ROUTE_TTL,
            src.as_str(),
            1,
            worker_name.as_str(),
            7,
            b"frame",
        )
        .unwrap();
        assert!(core.shared.forward_hub_routed_on_core(&src, &body).is_ok());
        assert!(hop.is_closed(), "later frames must not cross the gap");

        let mut core_saw_nodedown = false;
        let both_down = time::timeout(Duration::from_secs(5), async {
            loop {
                core_saw_nodedown |= core.drain_events().iter().any(|event| {
                    matches!(
                        event,
                        CoreNodeEvent::NodeDown { peer, cause: CoreNodeDownCause::ConnectionClosed }
                            if *peer == worker_name
                    )
                });
                if core_saw_nodedown && !worker.is_connected(&core_name) {
                    break;
                }
                time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(both_down.is_ok(), "both ends must see the hop break");
        worker.shutdown().await;
        core.shutdown().await;
    }

    #[tokio::test]
    async fn routed_batch_is_one_command_under_queue_pressure() {
        let relay = NodeName::parse("core@localhost").unwrap();
        let target = NodeName::parse("worker_b@localhost").unwrap();
        let node = test_node("worker_a@localhost")
            .with_topology(TopologyPolicy::hub_worker([relay.clone()], 1));
        let (cmd_tx, mut cmd_rx) = mpsc::channel(2);
        let handle = test_handle(relay.clone(), cmd_tx);
        node.shared.peers.lock().unwrap().insert(
            relay,
            PeerPoolEntry {
                handle: handle.clone(),
                shutdown: None,
                task: None,
            },
        );
        let atoms = &node.shared.atoms;
        let nodes = &node.shared.nodes;
        let (_, from_pid, _) = node.shared.dir.reserve_pid_on(0);
        let target_slot = nodes.intern(target.as_str(), 1);
        let emit_two_frames = |vp: &mut CoreDistPeer| {
            vp.send_dop_link(from_pid, target_slot, 1, atoms, nodes)?;
            vp.send_dop_link(from_pid, target_slot, 2, atoms, nodes)
        };
        let whole_batch = |queued: QueuedPeerCmd| matches!(queued.cmd, CorePeerCmd::RawRoutedFrames { ref bodies, .. } if bodies.len() == 2);

        // One free slot takes a whole waiting batch at once.
        handle
            .enqueue_with(reg_send(atoms), TxAdmission::Admit)
            .unwrap();
        let pending = node.shared.with_routed_peer_tx_pending(
            &target,
            Some(target_slot),
            from_pid.0,
            emit_two_frames,
        );
        tokio::pin!(pending);
        tokio::select! {
            biased;
            sent = &mut pending => sent.unwrap(),
            () = std::future::ready(()) => panic!("one slot holds the whole batch"),
        }
        assert!(matches!(
            cmd_rx.try_recv().unwrap().cmd,
            CorePeerCmd::RegSend { .. }
        ));
        assert!(whole_batch(cmd_rx.try_recv().unwrap()));

        // A full queue refuses a batch without mutating CoreDistPeer, and a
        // cancelled pending wait never invokes the encoder closure at all.
        handle
            .enqueue_with(reg_send(atoms), TxAdmission::Admit)
            .unwrap();
        handle
            .enqueue_with(reg_send(atoms), TxAdmission::Admit)
            .unwrap();
        let mut invoked = false;
        assert!(matches!(
            node.shared.with_routed_peer_tx(
                &target,
                Some(target_slot),
                from_pid.0,
                TxAdmission::Admit,
                |vp| {
                    invoked = true;
                    emit_two_frames(vp)
                }
            ),
            Err(DistNodeError::TxQueueFull { .. })
        ));
        assert!(
            !invoked,
            "full hop cmd_tx must refuse before invoking encoder on CoreDistPeer"
        );
        {
            let pending_invoked = std::sync::atomic::AtomicBool::new(false);
            let pending = node.shared.with_routed_peer_tx_pending(
                &target,
                Some(target_slot),
                from_pid.0,
                |vp| {
                    pending_invoked.store(true, Ordering::Relaxed);
                    emit_two_frames(vp)
                },
            );
            tokio::pin!(pending);
            tokio::select! {
                biased;
                _ = &mut pending => panic!("a full queue cannot take the batch"),
                () = std::future::ready(()) => {}
            }
            assert!(
                !pending_invoked.load(Ordering::Relaxed),
                "cancelled pending wait must not mutate CoreDistPeer"
            );
        }
        for _ in 0..2 {
            assert!(matches!(
                cmd_rx.try_recv().unwrap().cmd,
                CorePeerCmd::RegSend { .. }
            ));
        }
        assert!(
            cmd_rx.try_recv().is_err(),
            "no part of either batch is queued"
        );

        node.shared
            .with_routed_peer_tx(
                &target,
                Some(target_slot),
                from_pid.0,
                TxAdmission::Admit,
                emit_two_frames,
            )
            .unwrap();
        assert!(whole_batch(cmd_rx.try_recv().unwrap()));
    }

    #[test]
    fn leaving_hub_tier_ends_its_routed_peers() {
        let relay = NodeName::parse("core@localhost").unwrap();
        let routed = NodeName::parse("worker_b@localhost").unwrap();
        let node =
            test_node("worker_a@localhost").with_topology(TopologyPolicy::hub_worker([relay], 1));
        {
            let mut map = node.shared.routed_peers.lock().unwrap();
            node.shared
                .ensure_routed_peer_entry(&mut map, &routed, None);
        }
        node.set_topology(TopologyPolicy::FullMesh);
        assert!(node.shared.routed_peers.lock().unwrap().is_empty());
    }

    fn unpoisoned<T>(lock: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        lock.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn nodedown_reports_the_outbound_monitors_a_peer_ended() {
        let relay = NodeName::parse("core@localhost").unwrap();
        let routed = NodeName::parse("worker_b@localhost").unwrap();
        let node =
            test_node("worker_a@localhost").with_topology(TopologyPolicy::hub_worker([relay], 1));
        let retired = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&retired);
        node.set_monitors_retired_listener(Arc::new(move |refs| {
            unpoisoned(&sink).extend_from_slice(refs);
            refs.to_vec()
        }));
        {
            let shared = &node.shared;
            let slot = shared.nodes.intern(routed.as_str(), 1);
            let mut map = unpoisoned(&shared.routed_peers);
            let vp = shared.ensure_routed_peer_entry(&mut map, &routed, Some(slot));
            let target = CoreMonitorTarget::Pid {
                node_slot: slot,
                packed_id_serial: 9,
            };
            vp.send_dop_monitor_p(
                RawWord::pid(5, 0),
                target,
                77,
                None,
                &shared.atoms,
                &shared.nodes,
            )
            .unwrap();
        }
        node.set_topology(TopologyPolicy::FullMesh);
        assert_eq!(*unpoisoned(&retired), [77]);
    }

    /// A worker with a hub relay whose command queue the test reads, and a routed
    /// peer `worker_b` that has a link to the returned local process.
    fn worker_with_linked_routed_peer() -> (
        CoreDreamNode,
        RawWord,
        CorePeerHandle,
        mpsc::Receiver<QueuedPeerCmd>,
        NodeName,
    ) {
        let relay = NodeName::parse("core@localhost").unwrap();
        let routed = NodeName::parse("worker_b@localhost").unwrap();
        let node = test_node("worker_a@localhost")
            .with_topology(TopologyPolicy::hub_worker([relay.clone()], 1));
        let (cmd_tx, cmd_rx) = mpsc::channel(8);
        let handle = test_handle(relay.clone(), cmd_tx);
        unpoisoned(&node.shared.peers).insert(
            relay,
            PeerPoolEntry {
                handle: handle.clone(),
                shutdown: None,
                task: None,
            },
        );
        let shared = &node.shared;
        let (_, local_pid, _) = shared.dir.reserve_pid_on(0);
        let slot = shared.nodes.intern(routed.as_str(), 1);
        {
            let mut map = unpoisoned(&shared.routed_peers);
            let vp = shared.ensure_routed_peer_entry(&mut map, &routed, Some(slot));
            vp.send_dop_link(local_pid, slot, 1, &shared.atoms, &shared.nodes)
                .unwrap();
            while vp.pop_next_wire_parts().is_some() {}
        }
        (node, local_pid, handle, cmd_rx, routed)
    }

    fn normal(node: &CoreDreamNode) -> DetachedTerm {
        DetachedTerm::immediate(RawWord::atom(node.shared.atoms.intern("normal")))
    }

    #[tokio::test]
    async fn routed_exit_publishes_its_seq_trace_sends() {
        let (node, local_pid, handle, mut relay, _) = worker_with_linked_routed_peer();
        let shared = &node.shared;
        let (_, tracer, _) = shared.dir.reserve_pid_on(0);
        shared.dir.set_system_seq_tracer(Some(tracer));
        // The serial wraps at the end of its range, as an ordinary traced send's does.
        let token = DetachedSeqTraceToken {
            flags: dreamvm_core_actor::seq_trace_flags::SEQ_SEND,
            label: DetachedTerm::immediate(RawWord::small(1)),
            serial: u64::MAX,
            sender: DetachedTerm::immediate(local_pid),
            lastcnt: 3,
            reset_epoch: 0,
        };
        node.notify_local_process_exit(local_pid, normal(&node), Some(token));

        let slot = shared.dir.slot_for_pid(tracer).unwrap();
        let mut drained = Vec::new_in(OriginAlloc::new());
        slot.drain_into(&mut drained);
        assert_eq!(drained.len(), 1, "the routed link's exit is traced");
        assert!(matches!(drained[0], SignalEnvelope::Message { from, .. } if from == local_pid));
        // The relay hears of the exit itself, then carries the routed link's.
        assert!(matches!(
            relay.try_recv().unwrap().into_cmd(),
            CorePeerCmd::NotifyLocalProcessExit { .. }
        ));
        assert!(matches!(
            relay.try_recv().unwrap().into_cmd(),
            CorePeerCmd::RawRoutedFrames { .. }
        ));
        assert!(!handle.is_closed());
    }

    #[tokio::test]
    async fn a_routed_exit_the_relay_refuses_is_not_traced() {
        let (node, local_pid, handle, relay, routed) = worker_with_linked_routed_peer();
        let shared = &node.shared;
        let (_, tracer, _) = shared.dir.reserve_pid_on(0);
        shared.dir.set_system_seq_tracer(Some(tracer));
        // The direct exit notice takes the last free slot, so only the routed
        // exit finds the relay full.
        fill_command_queue_to(&handle, &shared.atoms, 1);
        let token = DetachedSeqTraceToken {
            flags: dreamvm_core_actor::seq_trace_flags::SEQ_SEND,
            label: DetachedTerm::immediate(RawWord::small(1)),
            serial: 4,
            sender: DetachedTerm::immediate(local_pid),
            lastcnt: 3,
            reset_epoch: 0,
        };
        node.notify_local_process_exit(local_pid, normal(&node), Some(token));

        let mut drained = Vec::new_in(OriginAlloc::new());
        shared
            .dir
            .slot_for_pid(tracer)
            .unwrap()
            .drain_into(&mut drained);
        assert!(drained.is_empty(), "nothing reached the relay to trace");
        assert!(handle.is_closed(), "a refused exit ends the connection");
        // The route ends with the connection, so the link's other end is
        // settled by its nodedown rather than left waiting.
        assert!(!unpoisoned(&shared.routed_peers).contains_key(&routed));
        drop(relay);
    }

    /// Adds a second hub relay to `node`, connected, and returns its handle.
    fn add_second_core(
        node: &CoreDreamNode,
        name: &str,
    ) -> (CorePeerHandle, mpsc::Receiver<QueuedPeerCmd>) {
        let relay = NodeName::parse(name).unwrap();
        let (cmd_tx, cmd_rx) = mpsc::channel(8);
        let handle = test_handle(relay.clone(), cmd_tx);
        unpoisoned(&node.shared.peers).insert(
            relay,
            PeerPoolEntry {
                handle: handle.clone(),
                shutdown: None,
                task: None,
            },
        );
        (handle, cmd_rx)
    }

    #[tokio::test]
    async fn a_routed_exit_that_partly_fails_ends_the_route_not_a_relay() {
        let (node, local_pid, handle, mut relay, routed) = worker_with_linked_routed_peer();
        let shared = &node.shared;
        // The topology names both cores, and both stay connected.
        node.set_topology(TopologyPolicy::hub_worker(
            [
                NodeName::parse("core@localhost").unwrap(),
                NodeName::parse("core2@localhost").unwrap(),
            ],
            2,
        ));
        let (other, mut other_rx) = add_second_core(&node, "core2@localhost");
        let retired = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&retired);
        node.set_monitors_retired_listener(Arc::new(move |refs| {
            unpoisoned(&sink).extend_from_slice(refs);
            refs.to_vec()
        }));
        let slot = shared.nodes.intern(routed.as_str(), 1);
        {
            // The topology change ended the first route; a new one has the
            // link, and a watcher of a process on the peer, waiting for `DOWN`.
            let mut map = unpoisoned(&shared.routed_peers);
            let vp = shared.ensure_routed_peer_entry(&mut map, &routed, Some(slot));
            vp.send_dop_link(local_pid, slot, 1, &shared.atoms, &shared.nodes)
                .unwrap();
            let watcher = RawWord::pid(6, 0);
            vp.send_dop_monitor_p(
                watcher,
                CoreMonitorTarget::Pid {
                    node_slot: slot,
                    packed_id_serial: 9,
                },
                77,
                None,
                &shared.atoms,
                &shared.nodes,
            )
            .unwrap();
            while vp.pop_next_wire_parts().is_some() {}
            vp.hold_unencodable_monitor(local_pid);
        }
        node.notify_local_process_exit(local_pid, normal(&node), None);

        // The link's exit went out; the monitor's could not, so the route to
        // the peer ends and its watchers fall back to `noconnection`, while
        // both relays stay up for everyone else's traffic.
        let mut routed_frames = 0;
        for rx in [&mut relay, &mut other_rx] {
            while let Ok(queued) = rx.try_recv() {
                routed_frames += usize::from(matches!(
                    queued.into_cmd(),
                    CorePeerCmd::RawRoutedFrames { .. }
                ));
            }
        }
        assert_eq!(
            routed_frames, 1,
            "the link's exit went out through one relay"
        );
        assert!(!handle.is_closed() && !other.is_closed());
        assert!(!unpoisoned(&shared.routed_peers).contains_key(&routed));
        assert_eq!(*unpoisoned(&retired), [77]);
    }

    #[tokio::test]
    async fn an_unrelated_exit_leaves_a_full_relay_and_a_gone_route_alone() {
        let (node, local_pid, handle, relay, routed) = worker_with_linked_routed_peer();
        let shared = &node.shared;
        let (_, unrelated, _) = shared.dir.reserve_pid_on(0);
        // The direct exit notice takes the last free slot: a routed publication
        // would find the relay full.
        fill_command_queue_to(&handle, &shared.atoms, 1);
        node.notify_local_process_exit(unrelated, normal(&node), None);
        assert!(!handle.is_closed(), "nothing of the process was routed");
        assert!(unpoisoned(&shared.routed_peers).contains_key(&routed));

        // A route evicted before the exit is published is not recreated by it.
        unpoisoned(&shared.routed_peers).remove(&routed);
        node.notify_local_process_exit(local_pid, normal(&node), None);
        assert!(unpoisoned(&shared.routed_peers).is_empty());
        drop(relay);
    }

    #[tokio::test]
    async fn a_monitor_still_queued_when_its_connection_retires_is_settled() {
        let node = test_node("local@127.0.0.1");
        let shared = &node.shared;
        let settled = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&settled);
        node.set_monitors_retired_listener(Arc::new(move |refs| {
            unpoisoned(&sink).extend_from_slice(refs);
            refs.to_vec()
        }));
        let peer = NodeName::parse("peer@127.0.0.1").unwrap();
        let mut cmd_rx = node.insert_test_peer(peer.clone(), 4);
        let handle = node.peer_handle(&peer).unwrap();
        let (sched, watcher, slot_idx) = shared.dir.reserve_pid_on(0);
        let target = CoreMonitorTarget::Pid {
            node_slot: shared.nodes.intern(peer.as_str(), 1),
            packed_id_serial: 3,
        };
        let unencodable = CoreMonitorTarget::Pid {
            node_slot: NodeSlot(9_999),
            packed_id_serial: 3,
        };
        node.monitor_p(&peer, watcher, target, 31, None).unwrap();
        node.monitor_p(&peer, watcher, unencodable, 34, None)
            .unwrap();
        node.monitor_p(&peer, watcher, target, 32, None).unwrap();

        // The first request is applied; the connection retires before the second.
        let mut core_peer = CoreDistPeer::new(
            shared.vm_identity(),
            peer.as_str(),
            1,
            core_default_dflags(true),
            &shared.atoms,
            &shared.nodes,
        );
        apply_peer_cmd(
            shared,
            &mut core_peer,
            cmd_rx.recv().await.unwrap().into_cmd(),
        )
        .unwrap();
        // A request that cannot be encoded ends as the lost ones do.
        let unencodable_cmd = cmd_rx.recv().await.unwrap().into_cmd();
        apply_peer_cmd(shared, &mut core_peer, unencodable_cmd).unwrap_err();
        assert_eq!(*unpoisoned(&settled), [34]);
        retire_peer_queue(
            &handle.closed,
            &mut cmd_rx,
            &handle.wire_tx_bytes,
            &handle.pending_cmd_bytes,
        )
        .await;
        assert_eq!(*unpoisoned(&settled), [34, 32]);
        let mut signals = Vec::new_in(OriginAlloc::new());
        shared.dir.shards[usize::from(sched)]
            .slot_arc(slot_idx)
            .unwrap()
            .drain_into(&mut signals);
        assert_eq!(signals.len(), 2, "one terminal DOWN for each lost request");

        // The applied one is the peer's, and its nodedown reports it.
        let _ = core_peer.on_nodedown(&shared.dir, &shared.atoms, None);
        assert_eq!(core_peer.take_retired_monitors(), [31]);
        // Once the queue is closed, a request is refused outright.
        assert!(matches!(
            node.monitor_p(&peer, watcher, target, 33, None),
            Err(DistNodeError::NotConnected { .. })
        ));
    }

    /// A spawn another node requested starts with the heap and `async_dist` options it
    /// asked for, unless this node's settings refuse them.
    #[test]
    fn an_inbound_spawn_applies_its_process_options() {
        use dreamvm_core_actor::{MaxHeapSize, SpawnHeap, SpawnHeapRequest};

        let node = test_node("local@127.0.0.1");
        let shared = &node.shared;
        let heap = SpawnHeap {
            young_cap: 1_598,
            min_heap_size: 1_598,
            max_heap: MaxHeapSize {
                size: 5_000,
                ..MaxHeapSize::DEFAULT
            },
        };
        shared.dir.set_spawn_heap_resolver(Box::new(move |request| {
            (request.min_heap_size == Some(1_000)).then_some(heap)
        }));
        let mut core_peer = CoreDistPeer::new(
            shared.vm_identity(),
            "peer@127.0.0.1",
            1,
            core_default_dflags(true),
            &shared.atoms,
            &shared.nodes,
        );
        let peer_slot = core_peer.peer_slot;
        let mut request = |min_heap_size| {
            let opts = crate::core_dist::CoreSpawnOpts {
                async_dist: true,
                heap: SpawnHeapRequest {
                    min_heap_size: Some(min_heap_size),
                    max_heap: None,
                },
                ..Default::default()
            };
            handle_inbound_beam_spawn_request(
                shared,
                &mut core_peer,
                RemoteWireRef::new3(peer_slot, [1, 2, 3]),
                peer_slot,
                3,
                shared.atoms.intern("erlang"),
                shared.atoms.intern("self"),
                0,
                opts,
                &DetachedTerm::immediate(RawWord::NIL),
                DetachedTerm::immediate(RawWord::NIL),
                None,
            );
            let mut spawns = Vec::new_in(OriginAlloc::new());
            for shard in &shared.dir.shards {
                shard.drain_spawns(&mut spawns);
            }
            spawns
        };
        assert!(request(9_999).is_empty(), "answered `badopt`");
        let spawns = request(1_000);
        let [spawn] = spawns.as_slice() else {
            panic!("one child");
        };
        assert_eq!(spawn.young_cap, 1_598);
        assert_eq!(spawn.mem_opts.min_heap_size, 1_598);
        assert_eq!(spawn.mem_opts.max_heap, Some(heap.max_heap));
        assert!(spawn.mem_opts.async_dist);
    }

    #[tokio::test]
    async fn a_spawn_request_still_queued_when_its_connection_retires_is_settled() {
        let node = test_node("local@127.0.0.1");
        let shared = &node.shared;
        let settled = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&settled);
        node.set_monitors_retired_listener(Arc::new(move |refs| {
            unpoisoned(&sink).extend_from_slice(refs);
            refs.to_vec()
        }));
        let peer = NodeName::parse("peer@127.0.0.1").unwrap();
        let mut cmd_rx = node.insert_test_peer(peer.clone(), 4);
        let handle = node.peer_handle(&peer).unwrap();
        let (sched, caller, slot_idx) = shared.dir.reserve_pid_on(0);
        let nil = || DetachedTerm::immediate(RawWord::nil());
        let request = |req_ref_id, reply_mode| {
            node.spawn_request_with_policy(
                &peer,
                req_ref_id,
                caller,
                DetachedTerm::immediate(caller),
                shared.atoms.intern("erlang"),
                shared.atoms.intern("self"),
                0,
                nil(),
                nil(),
                reply_mode,
                None,
                None,
                None,
            )
            .unwrap();
        };
        request(41, OutboundSpawnReplyMode::Yes);
        request(42, OutboundSpawnReplyMode::Yes);
        request(43, OutboundSpawnReplyMode::No);
        request(44, OutboundSpawnReplyMode::Yes);

        // The first request is applied; the connection retires before the others.
        let mut core_peer = CoreDistPeer::new(
            shared.vm_identity(),
            peer.as_str(),
            1,
            core_default_dflags(true),
            &shared.atoms,
            &shared.nodes,
        );
        apply_peer_cmd(
            shared,
            &mut core_peer,
            cmd_rx.recv().await.unwrap().into_cmd(),
        )
        .unwrap();
        assert!(unpoisoned(&settled).is_empty());

        // A peer that did not negotiate spawn cannot send the second request. The
        // request leaves no reply policy behind, and its caller is settled.
        let mut spawnless = CoreDistPeer::new(
            shared.vm_identity(),
            peer.as_str(),
            1,
            core_default_dflags(true).clear(DFlag::Spawn),
            &shared.atoms,
            &shared.nodes,
        );
        let refused = apply_peer_cmd(
            shared,
            &mut spawnless,
            cmd_rx.recv().await.unwrap().into_cmd(),
        );
        assert!(matches!(
            refused,
            Err(CoreDistErr::MissingCapability(DFlag::Spawn))
        ));
        let _ = spawnless.on_nodedown(&shared.dir, &shared.atoms, None);
        assert!(spawnless.take_retired_monitors().is_empty());
        assert_eq!(*unpoisoned(&settled), [42]);
        retire_peer_queue(
            &handle.closed,
            &mut cmd_rx,
            &handle.wire_tx_bytes,
            &handle.pending_cmd_bytes,
        )
        .await;

        // Each lost request retires its monitor row, and its caller hears
        // `noconnection` unless it asked for no replies.
        assert_eq!(*unpoisoned(&settled), [42, 43, 44]);
        let mut signals = Vec::new_in(OriginAlloc::new());
        shared.dir.shards[usize::from(sched)]
            .slot_arc(slot_idx)
            .unwrap()
            .drain_into(&mut signals);
        assert_eq!(signals.len(), 2, "one terminal reply for each lost request");

        // The applied one is the peer's, and its nodedown answers for it.
        let _ = core_peer.on_nodedown(&shared.dir, &shared.atoms, None);
        assert_eq!(core_peer.take_retired_monitors(), [41]);
    }

    #[test]
    fn dynamic_name_and_awaiting_flag_change_together() {
        let name = NodeName::parse("named@127.0.0.1").unwrap();
        for _ in 0..2_000 {
            let node = test_node("undefined@127.0.0.1").with_dynamic_name();
            let shared = Arc::clone(&node.shared);
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let claimer = {
                let (shared, barrier, name) =
                    (Arc::clone(&shared), Arc::clone(&barrier), name.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    assert!(shared.claim_dynamic_identity(name, 7));
                })
            };
            barrier.wait();
            loop {
                let hs = shared.handshake_identity(HandshakeRole::Initiator);
                let asks_for_a_name = hs.dflags.contains(DFlag::NameMe);
                if asks_for_a_name {
                    assert_eq!(
                        (hs.node_name.as_str(), hs.creation),
                        ("undefined@127.0.0.1", 0)
                    );
                } else {
                    assert_eq!((hs.node_name.as_str(), hs.creation), ("named@127.0.0.1", 7));
                    break;
                }
            }
            claimer.join().unwrap();
            assert!(!node.awaits_dynamic_name());
            assert!(
                !shared.claim_dynamic_identity(name.clone(), 8),
                "the first peer names it"
            );
        }
    }

    #[test]
    fn an_exit_that_does_not_publish_ends_the_direct_connection() {
        let node = test_node("local@127.0.0.1");
        let shared = &node.shared;
        let mut core_peer = CoreDistPeer::new(
            shared.vm_identity(),
            "peer@127.0.0.1",
            1,
            core_default_dflags(true),
            &shared.atoms,
            &shared.nodes,
        );
        let (_, local_pid, _) = shared.dir.reserve_pid_on(0);
        core_peer.hold_unencodable_monitor(local_pid);
        let (cmd_tx, mut cmd_rx) = mpsc::channel(4);
        let exit = QueuedPeerCmd {
            est_bytes: 1,
            cmd: CorePeerCmd::NotifyLocalProcessExit {
                local_pid,
                reason: normal(&node),
                seq_token: None,
            },
        };
        cmd_tx
            .try_send(QueuedPeerCmd {
                est_bytes: 1,
                cmd: reg_send(&shared.atoms),
            })
            .unwrap();
        let (released, fatal) = apply_peer_cmd_quantum(shared, &mut core_peer, exit, &mut cmd_rx);
        assert_eq!(released, 2, "the commands behind it still ran");
        assert_eq!(fatal, Some(CoreNodeDownCause::ConnectionClosed));
    }

    #[test]
    fn reentering_hub_tier_forgets_earlier_membership_views() {
        let relay = NodeName::parse("core@localhost").unwrap();
        let remote = NodeName::parse("worker_b@localhost").unwrap();
        let hub = || TopologyPolicy::hub_worker([NodeName::parse("core@localhost").unwrap()], 1);
        let node = test_node("worker_a@localhost").with_topology(hub());
        let (cmd_tx, _cmd_rx) = mpsc::channel(8);
        node.shared.peers.lock().unwrap().insert(
            relay.clone(),
            PeerPoolEntry {
                handle: test_handle(relay.clone(), cmd_tx),
                shutdown: None,
                task: None,
            },
        );
        node.shared
            .hub_state
            .lock()
            .unwrap()
            .uplink_views
            .insert(relay, BTreeSet::from([remote.clone()]));
        assert!(node.cluster_members().contains(&remote));

        node.set_topology(TopologyPolicy::FullMesh);
        node.set_topology(hub());
        assert!(
            !node.cluster_members().contains(&remote),
            "membership comes from fresh snapshots after re-entry"
        );
    }

    fn interned(nodes: &NodeIdentityTable, name: &NodeName) -> bool {
        (0..)
            .map_while(|slot| nodes.resolve(NodeSlot(slot)))
            .any(|(interned, _)| interned == name.as_str())
    }

    #[tokio::test]
    async fn refused_admission_interns_no_peer_identity() {
        let node = test_node("zz_local@127.0.0.1");
        let peer = NodeName::parse("aa_peer@127.0.0.1").unwrap();
        // The incumbent outbound connection to this incarnation wins the
        // simultaneous-connect arbitration, so the inbound one is refused.
        let (cmd_tx, _cmd_rx) = mpsc::channel(1);
        let mut incumbent = test_handle(peer.clone(), cmd_tx);
        incumbent.peer_creation = 9;
        node.shared.peers.lock().unwrap().insert(
            peer.clone(),
            PeerPoolEntry {
                handle: incumbent,
                shutdown: None,
                task: None,
            },
        );
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let (dialed, accepted) = tokio::join!(
            TcpStream::connect(listener.local_addr().unwrap()),
            listener.accept()
        );
        let _dialed = dialed.unwrap();
        let admitted = admit_connected_peer(
            &node.shared,
            CoreStream::Plain(accepted.unwrap().0),
            PeerInfo {
                name: peer.clone(),
                creation: 9,
            },
            DFlags::default(),
            Vec::new(),
            CorePeerDirection::Inbound,
        );
        assert!(!admitted);
        assert!(
            !interned(&node.shared.nodes, &peer),
            "a refused incarnation takes no node slot"
        );
    }

    /// Waits until `observer` reports `peer` down and `peer` no longer sees it.
    async fn assert_connection_breaks(
        observer: &CoreDreamNode,
        peer: &CoreDreamNode,
        cause: CoreNodeDownCause,
    ) {
        let peer_name = peer.shared.local_name();
        let observer_name = observer.shared.local_name();
        let mut saw_nodedown = false;
        let both_down = time::timeout(Duration::from_secs(5), async {
            loop {
                saw_nodedown |= observer.drain_events().iter().any(|event| {
                    matches!(event, CoreNodeEvent::NodeDown { peer, cause: c }
                        if *peer == peer_name && *c == cause)
                });
                if saw_nodedown && !peer.is_connected(&observer_name) {
                    break;
                }
                time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(both_down.is_ok(), "both ends must see the connection break");
    }

    /// Queues fillers until `handle`'s command channel has `free` slots left.
    fn fill_command_queue_to(handle: &CorePeerHandle, atoms: &AtomTable, free: usize) {
        while handle.cmd_tx.capacity() > free {
            handle
                .enqueue_with(reg_send(atoms), TxAdmission::Uncounted)
                .unwrap();
        }
    }

    #[tokio::test]
    async fn full_uplink_closes_instead_of_dropping_a_routed_exit() {
        let core_name = NodeName::parse("core@127.0.0.1").unwrap();
        let core = test_node("core@127.0.0.1")
            .with_erl_dist_port(0)
            .with_topology(TopologyPolicy::hub_core([core_name.clone()]));
        let addr = core.listen((Ipv4Addr::LOCALHOST, 0).into()).await.unwrap();
        let worker = test_node("worker_a@127.0.0.1")
            .with_erl_dist_port(addr.port())
            .with_topology(TopologyPolicy::hub_worker([core_name.clone()], 1));
        connect_pair(&core, &worker).await;
        let _ = core.drain_events();

        // A process on another worker, reached through the core, links to a
        // local process.
        let local_pid = RawWord::pid(5, 0);
        {
            let shared = &worker.shared;
            let routed = NodeName::parse("worker_b@127.0.0.1").unwrap();
            let slot = shared.nodes.intern(routed.as_str(), 1);
            let mut map = shared.routed_peers.lock().unwrap();
            let vp = shared.ensure_routed_peer_entry(&mut map, &routed, Some(slot));
            vp.send_dop_link(local_pid, slot, 1, &shared.atoms, &shared.nodes)
                .unwrap();
            while vp.pop_next_wire_parts().is_some() {}
        }
        // The direct exit notice takes the last free slot, so only the routed
        // exit finds the uplink full.
        let uplink = worker.peer_handle(&core_name).unwrap();
        fill_command_queue_to(&uplink, &worker.shared.atoms, 1);
        let reason = DetachedTerm::immediate(RawWord::atom(worker.shared.atoms.intern("normal")));
        worker.notify_local_process_exit(local_pid, reason, None);

        assert!(uplink.is_closed(), "the routed exit must not be dropped");
        assert_connection_breaks(&core, &worker, CoreNodeDownCause::ConnectionClosed).await;
        worker.shutdown().await;
        core.shutdown().await;
    }

    #[tokio::test]
    async fn full_connection_closes_instead_of_dropping_a_direct_exit() {
        let core = test_node("acceptor@127.0.0.1").with_erl_dist_port(0);
        let addr = core.listen((Ipv4Addr::LOCALHOST, 0).into()).await.unwrap();
        let worker = test_node("initiator@127.0.0.1").with_erl_dist_port(addr.port());
        connect_pair(&core, &worker).await;
        let _ = core.drain_events();

        let handle = worker.peer_handle(&core.shared.local_name()).unwrap();
        fill_command_queue(&handle, &worker.shared.atoms);
        let reason = DetachedTerm::immediate(RawWord::atom(worker.shared.atoms.intern("normal")));
        worker.notify_local_process_exit(RawWord::pid(5, 0), reason, None);

        assert!(handle.is_closed(), "the exit notice must not be dropped");
        assert_connection_breaks(&core, &worker, CoreNodeDownCause::ConnectionClosed).await;
        worker.shutdown().await;
        core.shutdown().await;
    }

    #[tokio::test]
    async fn dropped_disconnect_still_reports_nodedown() {
        let acceptor = test_node("acceptor@127.0.0.1").with_erl_dist_port(0);
        let addr = acceptor
            .listen((Ipv4Addr::LOCALHOST, 0).into())
            .await
            .unwrap();
        let initiator = test_node("initiator@127.0.0.1").with_erl_dist_port(addr.port());
        connect_pair(&acceptor, &initiator).await;
        let peer = acceptor.shared.local_name();
        let _ = initiator.drain_events();

        {
            let disconnect = initiator.disconnect_node(&peer);
            tokio::pin!(disconnect);
            tokio::select! {
                biased;
                _ = &mut disconnect => panic!("closing waits for the peer task"),
                () = std::future::ready(()) => {}
            }
        }
        assert!(
            !initiator.is_connected(&peer),
            "removed before the first await"
        );
        let reported = time::timeout(Duration::from_secs(5), async {
            loop {
                if initiator.drain_events().iter().any(|event| {
                    matches!(event, CoreNodeEvent::NodeDown { peer: p, cause: CoreNodeDownCause::Disconnect } if *p == peer)
                }) {
                    break;
                }
                time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            reported.is_ok(),
            "a dropped disconnect still reports nodedown"
        );
        initiator.shutdown().await;
        acceptor.shutdown().await;
    }

    #[tokio::test]
    async fn send_name_without_mandatory_flags_is_refused_before_arbitration() {
        let acceptor = test_node("zz_acceptor@127.0.0.1")
            .with_erl_dist_port(0)
            .with_timeouts(Duration::from_secs(1), Duration::from_secs(1));
        let addr = acceptor
            .listen((Ipv4Addr::LOCALHOST, 0).into())
            .await
            .unwrap();
        let peer = NodeName::parse("aa_peer@127.0.0.1").unwrap();
        // An outbound dial to the peer is pending; this node's name is greater,
        // so a valid inbound connection would be refused with `nok`.
        acceptor
            .shared
            .pending_outbound_dials
            .lock()
            .unwrap()
            .insert(peer.clone(), 1);

        let mut stream = TcpStream::connect(addr).await.unwrap();
        let name = peer.as_str().as_bytes();
        let mut body = vec![b'N'];
        body.extend_from_slice(&0u64.to_be_bytes());
        body.extend_from_slice(&1u32.to_be_bytes());
        body.extend_from_slice(&u16::try_from(name.len()).unwrap().to_be_bytes());
        body.extend_from_slice(name);
        stream
            .write_all(&u16::try_from(body.len()).unwrap().to_be_bytes())
            .await
            .unwrap();
        stream.write_all(&body).await.unwrap();

        let (accepted, status) = tokio::join!(acceptor.accept_one(), async {
            let mut len = [0u8; 2];
            stream.read_exact(&mut len).await?;
            let mut status = vec![0u8; usize::from(u16::from_be_bytes(len))];
            stream.read_exact(&mut status).await?;
            Ok::<_, std::io::Error>(status)
        });
        assert!(accepted.is_err());
        assert_eq!(status.unwrap(), b"snot_allowed");
        assert!(
            acceptor
                .shared
                .pending_outbound_dials
                .lock()
                .unwrap()
                .contains_key(&peer),
            "the rejected frame does not touch the pending dial"
        );
        acceptor.shutdown().await;
    }

    #[tokio::test]
    async fn unbounded_handshake_timeout_connects() {
        let acceptor = test_node("acceptor@127.0.0.1")
            .with_erl_dist_port(0)
            .with_timeouts(Duration::from_secs(1), Duration::MAX);
        let addr = acceptor
            .listen((Ipv4Addr::LOCALHOST, 0).into())
            .await
            .unwrap();
        let initiator = test_node("initiator@127.0.0.1")
            .with_erl_dist_port(addr.port())
            .with_timeouts(Duration::from_secs(1), Duration::MAX);
        connect_pair(&acceptor, &initiator).await;
        initiator.shutdown().await;
        acceptor.shutdown().await;
    }

    #[cfg(feature = "tls")]
    #[test]
    fn missing_pem_keeps_its_typed_io_source() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing.pem");
        let tls = NodeTlsConfig::mutual_auth(&missing, &missing, &missing);
        let err = tls.build_server_config().unwrap_err();
        assert!(
            matches!(
                &err,
                DistNodeError::TlsConfig(erly_dist::tokio::tls::ConfigError::Io { path, .. })
                    if *path == missing
            ),
            "{err:?}"
        );
        let source = std::error::Error::source(&err).unwrap();
        assert!(
            std::error::Error::source(source)
                .unwrap()
                .is::<std::io::Error>()
        );
    }

    #[cfg(feature = "quic")]
    fn quic_test_tls(dir: &std::path::Path) -> NodeTlsConfig {
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca_params = rcgen::CertificateParams::default();
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let sans = vec![
            "127.0.0.1".to_owned(),
            "::1".to_owned(),
            "localhost".to_owned(),
        ];
        let cert = rcgen::CertificateParams::new(sans)
            .unwrap()
            .signed_by(&key, &ca, &ca_key)
            .unwrap();
        let (ca_path, cert_path, key_path) = (
            dir.join("ca.pem"),
            dir.join("cert.pem"),
            dir.join("key.pem"),
        );
        std::fs::write(&ca_path, ca.pem()).unwrap();
        std::fs::write(&cert_path, cert.pem()).unwrap();
        std::fs::write(&key_path, key.serialize_pem()).unwrap();
        NodeTlsConfig::mutual_auth(cert_path, key_path, ca_path)
    }

    #[cfg(feature = "quic")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn quic_dials_reach_ipv4_then_ipv6_peers() {
        struct ByName(Vec<(NodeName, SocketAddr)>);
        impl CorePeerResolver for ByName {
            fn address_of(
                &self,
                peer: &NodeName,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<SocketAddr>> + Send>>
            {
                let addr = self.0.iter().find(|(n, _)| n == peer).map(|(_, a)| *a);
                Box::pin(async move { addr })
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let tls = quic_test_tls(tmp.path());
        let quic = || NodeQuicConfig::new(tls.clone());
        let v4 = test_node("v4@127.0.0.1")
            .with_erl_dist_port(0)
            .with_quic(quic());
        let v4_addr = v4.listen((Ipv4Addr::LOCALHOST, 0).into()).await.unwrap();
        let v6 = test_node("v6@localhost")
            .with_erl_dist_port(0)
            .with_quic(quic());
        let v6_addr = v6
            .listen((std::net::Ipv6Addr::LOCALHOST, 0).into())
            .await
            .unwrap();
        let dialer = test_node("dialer@127.0.0.1").with_quic(quic());
        let (v4_name, v6_name) = (v4.shared.local_name(), v6.shared.local_name());
        dialer.set_peer_resolver(Arc::new(ByName(vec![
            (v4_name.clone(), v4_addr),
            (v6_name.clone(), v6_addr),
        ])));

        let bound = Duration::from_secs(10);
        let (dialed, accepted) = tokio::join!(dialer.connect_node(&v4_name), v4.accept_one());
        assert!(dialed.unwrap(), "{accepted:?}");
        let (dialed, _accepted) = tokio::join!(
            time::timeout(bound, dialer.connect_node(&v6_name)),
            time::timeout(bound, v6.accept_one())
        );
        assert!(
            matches!(dialed, Ok(Ok(true))),
            "an IPv6 dial after an IPv4 one: {dialed:?}"
        );
        for node in [&dialer, &v4, &v6] {
            node.shutdown().await;
        }
    }

    #[tokio::test]
    async fn direct_peer_uncounted_control_signals_close_on_full_queue() {
        let peer_name = NodeName::parse("full_peer@localhost").unwrap();
        let make_full_node = || {
            let node = test_node("sender@localhost");
            let (cmd_tx, cmd_rx) = mpsc::channel(1);
            let handle = test_handle(peer_name.clone(), cmd_tx);
            let atoms = &node.shared.atoms;
            handle
                .enqueue_with(reg_send(atoms), TxAdmission::Admit)
                .unwrap();
            node.shared.peers.lock().unwrap().insert(
                peer_name.clone(),
                PeerPoolEntry {
                    handle: handle.clone(),
                    shutdown: None,
                    task: None,
                },
            );
            (node, handle, cmd_rx)
        };

        // 1. link
        {
            let (node, handle, _rx) = make_full_node();
            let slot = node.shared.nodes.intern(peer_name.as_str(), 1);
            let (_, local_pid, _) = node.shared.dir.reserve_pid_on(0);
            let err = node.link(&peer_name, local_pid, slot, 42).unwrap_err();
            assert!(matches!(err, DistNodeError::PeerChannelUnavailable { .. }));
            assert!(handle.is_closed(), "full link must close peer connection");
        }
        // 2. unlink_id
        {
            let (node, handle, _rx) = make_full_node();
            let slot = node.shared.nodes.intern(peer_name.as_str(), 1);
            let (_, local_pid, _) = node.shared.dir.reserve_pid_on(0);
            let err = node
                .unlink_id(&peer_name, 99, local_pid, slot, 42)
                .unwrap_err();
            assert!(matches!(err, DistNodeError::PeerChannelUnavailable { .. }));
            assert!(
                handle.is_closed(),
                "full unlink_id must close peer connection"
            );
        }
        // 3. monitor_p
        {
            let (node, handle, _rx) = make_full_node();
            let slot = node.shared.nodes.intern(peer_name.as_str(), 1);
            let (_, local_pid, _) = node.shared.dir.reserve_pid_on(0);
            let target = CoreMonitorTarget::Pid {
                node_slot: slot,
                packed_id_serial: 42,
            };
            let err = node
                .monitor_p(&peer_name, local_pid, target, 7, None)
                .unwrap_err();
            assert!(matches!(err, DistNodeError::PeerChannelUnavailable { .. }));
            assert!(
                handle.is_closed(),
                "full monitor_p must close peer connection"
            );
        }
        // 4. demonitor_p
        {
            let (node, handle, _rx) = make_full_node();
            let slot = node.shared.nodes.intern(peer_name.as_str(), 1);
            let (_, local_pid, _) = node.shared.dir.reserve_pid_on(0);
            let target = CoreMonitorTarget::Pid {
                node_slot: slot,
                packed_id_serial: 42,
            };
            let err = node
                .demonitor_p(&peer_name, local_pid, target, 7)
                .unwrap_err();
            assert!(matches!(err, DistNodeError::PeerChannelUnavailable { .. }));
            assert!(
                handle.is_closed(),
                "full demonitor_p must close peer connection"
            );
        }
        // 5. exit
        {
            let (node, handle, _rx) = make_full_node();
            let slot = node.shared.nodes.intern(peer_name.as_str(), 1);
            let (_, local_pid, _) = node.shared.dir.reserve_pid_on(0);
            let reason = DetachedTerm::Immediate(RawWord::atom(node.shared.atoms.intern("boom")));
            let err = node
                .exit(&peer_name, local_pid, slot, 42, reason)
                .unwrap_err();
            assert!(matches!(err, DistNodeError::PeerChannelUnavailable { .. }));
            assert!(handle.is_closed(), "full exit must close peer connection");
        }
        // 6. exit2
        {
            let (node, handle, _rx) = make_full_node();
            let slot = node.shared.nodes.intern(peer_name.as_str(), 1);
            let (_, local_pid, _) = node.shared.dir.reserve_pid_on(0);
            let reason = DetachedTerm::Immediate(RawWord::atom(node.shared.atoms.intern("kill")));
            let err = node
                .exit2(&peer_name, local_pid, slot, 42, reason)
                .unwrap_err();
            assert!(matches!(err, DistNodeError::PeerChannelUnavailable { .. }));
            assert!(handle.is_closed(), "full exit2 must close peer connection");
        }
        // 7. group_leader
        {
            let (node, handle, _rx) = make_full_node();
            let slot = node.shared.nodes.intern(peer_name.as_str(), 1);
            let (_, local_pid, _) = node.shared.dir.reserve_pid_on(0);
            let leader = DetachedTerm::Immediate(local_pid);
            let err = node
                .group_leader(&peer_name, local_pid, slot, 42, leader)
                .unwrap_err();
            assert!(matches!(err, DistNodeError::PeerChannelUnavailable { .. }));
            assert!(
                handle.is_closed(),
                "full group_leader must close peer connection"
            );
        }
        // 8. alias_exit
        {
            let (node, handle, _rx) = make_full_node();
            let slot = node.shared.nodes.intern(peer_name.as_str(), 1);
            let (_, local_pid, _) = node.shared.dir.reserve_pid_on(0);
            let reason = DetachedTerm::Immediate(RawWord::atom(node.shared.atoms.intern("boom")));
            let alias = RemoteWireRef {
                node_slot: slot,
                ids: [1, 2, 3, 0, 0],
                len: 3,
            };
            let err = node
                .alias_exit(&peer_name, local_pid, alias, reason)
                .unwrap_err();
            assert!(matches!(err, DistNodeError::PeerChannelUnavailable { .. }));
            assert!(
                handle.is_closed(),
                "full alias_exit must close peer connection"
            );
        }
        // 9. spawn_reply
        {
            let (node, handle, _rx) = make_full_node();
            let slot = node.shared.nodes.intern(peer_name.as_str(), 1);
            let (_, local_pid, _) = node.shared.dir.reserve_pid_on(0);
            let req_ref = RemoteWireRef {
                node_slot: slot,
                ids: [4, 5, 6, 0, 0],
                len: 3,
            };
            let err = node
                .spawn_reply(&peer_name, req_ref, slot, 42, 0, Ok(local_pid))
                .unwrap_err();
            assert!(matches!(err, DistNodeError::PeerChannelUnavailable { .. }));
            assert!(
                handle.is_closed(),
                "full spawn_reply must close peer connection"
            );
        }
    }

    #[tokio::test]
    async fn begin_disconnect_and_peer_exit_guard_are_cancellation_safe() {
        let node = test_node("teardown@localhost");
        let peer_name = NodeName::parse("wedged@localhost").unwrap();
        let (cmd_tx, _cmd_rx) = mpsc::channel(4);
        let handle = test_handle(peer_name.clone(), cmd_tx);
        let (_, waiter_pid, _) = node.shared.dir.reserve_pid_on(0);
        let (_, watcher_pid, _) = node.shared.dir.reserve_pid_on(0);
        let peer_slot = node.shared.nodes.intern(peer_name.as_str(), 1);

        let mut core_peer = CoreDistPeer::new(
            node.shared.vm_identity(),
            peer_name.as_str(),
            1,
            core_default_dflags(true),
            &node.shared.atoms,
            &node.shared.nodes,
        );
        core_peer
            .send_dop_link(
                watcher_pid,
                peer_slot,
                77,
                &node.shared.atoms,
                &node.shared.nodes,
            )
            .unwrap();
        handle.busy_senders.lock().unwrap().push(waiter_pid);

        let shutdown = PeerShutdownSignal::new();
        let shared_task = Arc::clone(&node.shared);
        let peer_name_task = peer_name.clone();
        let shutdown_task = Arc::clone(&shutdown);
        let closed_task = Arc::clone(&handle.closed);
        let wire_task = Arc::clone(&handle.wire_tx_bytes);
        let busy_task = Arc::clone(&handle.busy_senders);

        // Simulate a peer task that gets aborted mid-flight; its PeerExitGuard
        // Drop must still deliver nodedown `'EXIT'` and resume `busy_senders`.
        let task = tokio::spawn(async move {
            let _guard = PeerExitGuard {
                shared: &shared_task,
                peer_name: &peer_name_task,
                connection_id: 1,
                visible: true,
                core_peer: Some(core_peer),
                closed: &closed_task,
                wire_tx_bytes: &wire_task,
                busy_senders: &busy_task,
                shutdown: &shutdown_task,
                finalized: false,
            };
            std::future::pending::<()>().await;
        });

        node.shared.peers.lock().unwrap().insert(
            peer_name.clone(),
            PeerPoolEntry {
                handle: handle.clone(),
                shutdown: Some(Arc::clone(&shutdown)),
                task: Some(task),
            },
        );

        // `begin_disconnect` must mark `handle.is_closed()` synchronously before returning.
        assert!(
            node.begin_disconnect(&peer_name, &tokio::runtime::Handle::current())
                .is_some()
        );
        assert!(
            handle.is_closed(),
            "begin_disconnect must mark handle closed synchronously"
        );
        assert!(
            shutdown.requested_cause().is_some(),
            "begin_disconnect must signal shutdown synchronously"
        );

        // Wait for the spawned teardown timeout / abort to complete and verify
        // PeerExitGuard delivered both local `'EXIT'` and `PollHome` wakeups.
        let cleaned = time::timeout(Duration::from_secs(5), shutdown.wait_finished()).await;
        assert!(cleaned.is_ok(), "PeerExitGuard must mark shutdown finished");

        let drain_for = |pid: RawWord| {
            let (sched, _, slot_idx) = pid.as_pid().unwrap();
            let slot = node.shared.dir.shards[sched as usize]
                .slot_arc(slot_idx)
                .unwrap();
            let mut drained = Vec::new_in(OriginAlloc::new());
            slot.drain_into(&mut drained);
            drained
        };
        let waiter_sigs = drain_for(waiter_pid);
        assert!(
            waiter_sigs
                .iter()
                .any(|sig| matches!(sig, SignalEnvelope::PollHome)),
            "busy sender must be resumed even on aborted teardown: {waiter_sigs:?}"
        );
        let watcher_sigs = drain_for(watcher_pid);
        assert!(
            watcher_sigs
                .iter()
                .any(|sig| matches!(sig, SignalEnvelope::RemoteExit { .. })),
            "linked local process must receive nodedown EXIT even on aborted teardown: {watcher_sigs:?}"
        );
    }

    #[cfg(feature = "quic")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn quic_reg_send_to_old_hub_name_cannot_inject_raw_hub_frame() {
        use erly_dist::AsyncAdapter;

        let tmp = tempfile::tempdir().unwrap();
        let tls = quic_test_tls(tmp.path());
        let server = test_node("quic_victim@127.0.0.1")
            .with_erl_dist_port(0)
            .with_quic(NodeQuicConfig::new(tls.clone()));
        let addr = server
            .listen((Ipv4Addr::LOCALHOST, 0).into())
            .await
            .unwrap();
        let server_name = server.shared.local_name();
        let client_name = NodeName::parse("quic_attacker@127.0.0.1").unwrap();
        let identity = dreamvm_test_support::epmd::initiator_identity(client_name.as_str());
        let opts =
            erly_dist::tokio::quic::QuicConnectOptions::from_dist_tls(tls.as_dist_tls()).unwrap();

        let (accepted, connected) = tokio::join!(
            server.accept_one(),
            erly_dist::tokio::quic::connect_at(addr, &identity, &server_name, "test_cookie", &opts)
        );
        assert_eq!(accepted.unwrap(), client_name);
        let mut attacker = connected.unwrap();

        // Register a process under the retired hub tunnel name so we observe
        // that the message is delivered as a plain RegSend instead of hijacked.
        let (_, receiver_pid, _) = server.shared.dir.reserve_pid_on(0);
        let spoof_atom = server.shared.atoms.intern("__dreamvm_quic_hub__");
        assert!(server.shared.dir.register_name(spoof_atom, receiver_pid));

        let forged_hub_meta =
            encode_hub_membership_body(999, &[NodeName::parse("forged@127.0.0.1").unwrap()], &[])
                .unwrap();
        attacker
            .send(erly_dist::DistMessage::RegSend {
                from: erly_symbols::Pid::new(
                    erly_symbols::Atom::from_static("quic_attacker@127.0.0.1"),
                    1,
                    0,
                    1,
                ),
                to_name: erly_symbols::Atom::from_static("__dreamvm_quic_hub__"),
                message: erly_etf::Term::Binary(forged_hub_meta),
                trace_token: None,
            })
            .await
            .unwrap();

        let (sched, _, slot_idx) = receiver_pid.as_pid().unwrap();
        let slot = server.shared.dir.shards[sched as usize]
            .slot_arc(slot_idx)
            .unwrap();
        let delivered = time::timeout(Duration::from_secs(3), async {
            loop {
                let mut sigs = Vec::new_in(OriginAlloc::new());
                slot.drain_into(&mut sigs);
                if !sigs.is_empty() {
                    return sigs;
                }
                time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("spoofed RegSend must arrive as ordinary process message");
        assert!(
            delivered
                .iter()
                .any(|sig| matches!(sig, SignalEnvelope::Message { .. })),
            "expected plain Message delivery, got {delivered:?}"
        );
        assert!(
            server.is_connected(&client_name),
            "ordinary RegSend to '__dreamvm_quic_hub__' must not inject hub frames or break peer"
        );
        attacker.close().await.unwrap();
        server.shutdown().await;
    }

    /// Drives a raw initiator `Handshake` to completion (replying `true` to
    /// `StatusAlive`), returning whether the server sent `challenge_ack`.
    async fn drive_raw_initiator_replace(
        addr: SocketAddr,
        local_name: NodeName,
        creation: u32,
        peer_name: NodeName,
        cookie: &str,
        pause_before_reply: Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    ) -> Result<TcpStream, String> {
        let mut stream = TcpStream::connect(addr)
            .await
            .map_err(|e| format!("connect: {e}"))?;
        let local = HandshakeIdentity::new(
            local_name,
            creation,
            HandshakeRole::Initiator,
            core_default_dflags(true),
        );
        let (mut hs, init) = Handshake::initiate(local, peer_name, cookie, 0, Framing::Packet2);
        stream
            .write_all(&init)
            .await
            .map_err(|e| format!("write send_name: {e}"))?;
        let mut buf = [0u8; 4096];
        let mut pause = pause_before_reply;
        let mut saw_alive_write = false;
        loop {
            let n = stream
                .read(&mut buf)
                .await
                .map_err(|e| format!("read: {e}"))?;
            if n == 0 {
                return Err("EOF".to_owned());
            }
            let mut events: VecDeque<HandshakeEvent> = hs.feed_bytes(&buf[..n]).into();
            while let Some(ev) = events.pop_front() {
                match ev {
                    HandshakeEvent::StatusAlive { .. } => {
                        events.extend(hs.resolve_alive(true));
                    }
                    HandshakeEvent::WriteBytes(bytes) => {
                        if saw_alive_write && let Some((ready_tx, go_rx)) = pause.take() {
                            let _ = ready_tx.send(());
                            let _ = go_rx.await;
                        }
                        saw_alive_write = true;
                        stream
                            .write_all(&bytes)
                            .await
                            .map_err(|e| format!("write: {e}"))?;
                    }
                    HandshakeEvent::HandshakeComplete { .. } => return Ok(stream),
                    HandshakeEvent::Closed { reason } => return Err(format!("closed: {reason:?}")),
                    HandshakeEvent::AuthFailed { stage } => {
                        return Err(format!("auth failed: {stage:?}"));
                    }
                    _ => {}
                }
            }
        }
    }

    #[tokio::test]
    async fn status_alive_declines_when_greater_node_already_has_live_inbound_peer() {
        let alpha = test_node("aa_alive@127.0.0.1").with_erl_dist_port(0);
        let beta = test_node("zz_alive@127.0.0.1").with_erl_dist_port(0);
        let alpha_addr = alpha.listen((Ipv4Addr::LOCALHOST, 0).into()).await.unwrap();
        let beta_addr = beta.listen((Ipv4Addr::LOCALHOST, 0).into()).await.unwrap();
        let alpha_name = alpha.shared.local_name();
        let beta_name = beta.shared.local_name();

        // Establish alpha -> beta so beta (greater name!) holds a live Inbound peer.
        let alpha_with_port = alpha.with_erl_dist_port(beta_addr.port());
        connect_pair(&beta, &alpha_with_port).await;
        assert_eq!(
            beta.peer_handle(&alpha_name).unwrap().direction(),
            CorePeerDirection::Inbound
        );
        let alpha_cid = alpha_with_port.peer_connection_id(&beta_name).unwrap();
        let beta_cid = beta.peer_connection_id(&alpha_name).unwrap();
        let _ = alpha_with_port.drain_events();
        let _ = beta.drain_events();

        // Now run a duplicate outbound handshake from beta -> alpha while beta's
        // live Inbound connection is healthy. Beta must decline StatusAlive.
        let dial_token = 777;
        beta.shared
            .pending_outbound_dials
            .lock()
            .unwrap()
            .insert(alpha_name.clone(), dial_token);
        let tcp = TcpStream::connect(alpha_addr).await.unwrap();
        let local_id = beta.shared.handshake_identity(HandshakeRole::Initiator);
        let (init_res, acc_res) = tokio::join!(
            run_initiator_handshake(
                CoreStream::Plain(tcp),
                local_id,
                alpha_name.clone(),
                "test_cookie",
                Framing::Packet2,
                Duration::from_secs(2),
                &beta.shared,
                dial_token,
            ),
            alpha_with_port.accept_one(),
        );
        beta.shared
            .pending_outbound_dials
            .lock()
            .unwrap()
            .remove(&alpha_name);

        assert!(
            matches!(init_res, Ok(InitiatorDialOutcome::SimultaneousHandover)),
            "greater node with live inbound must decline StatusAlive"
        );
        assert!(acc_res.is_err(), "acceptor must abort declined alive");
        assert_eq!(
            alpha_with_port.peer_connection_id(&beta_name),
            Some(alpha_cid)
        );
        assert_eq!(beta.peer_connection_id(&alpha_name), Some(beta_cid));
        assert!(
            !alpha_with_port
                .drain_events()
                .iter()
                .any(|e| matches!(e, CoreNodeEvent::NodeDown { .. })),
            "incumbent must not emit nodedown on declined StatusAlive"
        );
        assert!(
            !beta
                .drain_events()
                .iter()
                .any(|e| matches!(e, CoreNodeEvent::NodeDown { .. })),
            "greater node must not emit nodedown on declined StatusAlive"
        );
        alpha_with_port.shutdown().await;
        beta.shutdown().await;
    }

    #[tokio::test]
    async fn wait_pending_preserves_healthy_same_creation_incumbent_and_replaces_new_creation() {
        let acceptor = test_node("aa_wp@127.0.0.1").with_erl_dist_port(0);
        let addr = acceptor
            .listen((Ipv4Addr::LOCALHOST, 0).into())
            .await
            .unwrap();
        let initiator = test_node("zz_wp@127.0.0.1").with_erl_dist_port(addr.port());
        let acc_name = acceptor.shared.local_name();
        let init_name = initiator.shared.local_name();
        let orig_creation = initiator.creation();

        connect_pair(&acceptor, &initiator).await;
        let cid1 = acceptor.peer_connection_id(&init_name).unwrap();
        let _ = acceptor.drain_events();

        // Part A: authenticated reconnect with the SAME creation while the incumbent
        // is still healthy must NOT tear down the incumbent or emit nodedown.
        let (acc_same, raw_same) = tokio::join!(
            acceptor.accept_one(),
            drive_raw_initiator_replace(
                addr,
                init_name.clone(),
                orig_creation,
                acc_name.clone(),
                "test_cookie",
                None,
            ),
        );
        assert!(
            acc_same.is_err(),
            "healthy same-creation incumbent must not be torn down: {acc_same:?}"
        );
        assert!(raw_same.is_err());
        assert_eq!(acceptor.peer_connection_id(&init_name), Some(cid1));
        assert!(
            !acceptor
                .drain_events()
                .iter()
                .any(|e| matches!(e, CoreNodeEvent::NodeDown { .. })),
            "healthy same-creation incumbent must not emit spurious nodedown"
        );

        // Part B: authenticated reconnect with a NEW creation (real peer restart)
        // must cleanly replace the incumbent with exactly one NodeDown + one NodeUp.
        let (acc_new, raw_new) = tokio::join!(
            acceptor.accept_one(),
            drive_raw_initiator_replace(
                addr,
                init_name.clone(),
                orig_creation + 1,
                acc_name.clone(),
                "test_cookie",
                None,
            ),
        );
        assert_eq!(acc_new.unwrap(), init_name);
        let _raw_stream = raw_new.unwrap();
        let cid2 = acceptor.peer_connection_id(&init_name).unwrap();
        assert_ne!(cid1, cid2);

        let events = acceptor.drain_events();
        let downs = events
            .iter()
            .filter(|e| matches!(e, CoreNodeEvent::NodeDown { peer, .. } if *peer == init_name))
            .count();
        let ups = events
            .iter()
            .filter(|e| matches!(e, CoreNodeEvent::NodeUp { peer, .. } if *peer == init_name))
            .count();
        assert_eq!(downs, 1, "expected exactly one NodeDown, got {events:?}");
        assert_eq!(ups, 1, "expected exactly one NodeUp, got {events:?}");

        initiator.shutdown().await;
        acceptor.shutdown().await;
    }

    #[tokio::test]
    async fn explicit_disconnect_rejects_stale_up_pending_and_allows_fresh_same_creation_reconnect()
    {
        let acceptor = test_node("aa_disc@127.0.0.1").with_erl_dist_port(0);
        let addr = acceptor
            .listen((Ipv4Addr::LOCALHOST, 0).into())
            .await
            .unwrap();
        let initiator = test_node("zz_disc@127.0.0.1").with_erl_dist_port(addr.port());
        let acc_name = acceptor.shared.local_name();
        let init_name = initiator.shared.local_name();

        connect_pair(&acceptor, &initiator).await;
        let cid1 = acceptor.peer_connection_id(&init_name).unwrap();
        let _ = acceptor.drain_events();
        let _ = initiator.drain_events();

        // Part A: peer calls non-blocking `begin_disconnect` (erlang:disconnect_node/1)
        // and IMMEDIATELY reconnects with the SAME creation. Must succeed cleanly!
        let disc_task = initiator
            .begin_disconnect(&acc_name, &tokio::runtime::Handle::current())
            .expect("connected");
        let (acc_reconn, init_reconn) =
            tokio::join!(acceptor.accept_one(), initiator.connect_node(&acc_name));
        let _ = disc_task.await;
        assert_eq!(acc_reconn.unwrap(), init_name);
        assert!(init_reconn.unwrap());
        let cid2 = acceptor.peer_connection_id(&init_name).unwrap();
        assert_ne!(cid1, cid2);
        let acc_events = acceptor.drain_events();
        let acc_downs = acc_events
            .iter()
            .filter(|e| matches!(e, CoreNodeEvent::NodeDown { peer, .. } if *peer == init_name))
            .count();
        assert_eq!(
            acc_downs, 1,
            "disconnect+reconnect must emit exactly one NodeDown, got {acc_events:?}"
        );

        // Part B: local node explicitly calls `disconnect_node` while an `up_pending`
        // handshake is paused before challenge_reply. The stale `up_pending` must NOT
        // resurrect the disconnected peer or double-fire NodeDown.
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let (go_tx, go_rx) = tokio::sync::oneshot::channel();
        let raw_task = tokio::spawn(drive_raw_initiator_replace(
            addr,
            init_name.clone(),
            initiator.creation() + 1,
            acc_name.clone(),
            "test_cookie",
            Some((ready_tx, go_rx)),
        ));
        let acc_task = tokio::spawn({
            let shared = Arc::clone(&acceptor.shared);
            let listener = acceptor.listener.read().unwrap().clone().unwrap();
            async move {
                let (tcp, _) = listener.accept().await.unwrap();
                accept_socket_and_admit(
                    shared,
                    tcp,
                    #[cfg(feature = "tls")]
                    None,
                    Duration::from_secs(2),
                )
                .await
            }
        });

        // Wait until the stale up_pending handshake has answered `salive` -> `strue`
        // and received the challenge, then explicitly disconnect on the acceptor.
        ready_rx.await.unwrap();
        assert!(acceptor.disconnect_node(&init_name).await.unwrap());
        let _ = go_tx.send(());

        let acc_res = acc_task.await.unwrap();
        let raw_res = raw_task.await.unwrap();
        assert!(
            acc_res.is_err(),
            "stale up_pending after explicit disconnect_node must fail: {acc_res:?}"
        );
        assert!(raw_res.is_err());
        assert!(
            !acceptor.is_connected(&init_name),
            "stale up_pending must not resurrect an explicitly disconnected peer"
        );
        let post_events = acceptor.drain_events();
        let post_downs = post_events
            .iter()
            .filter(|e| matches!(e, CoreNodeEvent::NodeDown { peer, .. } if *peer == init_name))
            .count();
        assert_eq!(
            post_downs, 1,
            "explicit disconnect_node must emit exactly one NodeDown, got {post_events:?}"
        );

        initiator.shutdown().await;
        acceptor.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn simultaneous_connect_race_with_slow_peer_resolver_never_drops_live_connection() {
        struct DelayedResolver {
            target: SocketAddr,
            delay: Duration,
        }
        impl CorePeerResolver for DelayedResolver {
            fn address_of(
                &self,
                _peer: &NodeName,
            ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<SocketAddr>> + Send>>
            {
                let target = self.target;
                let delay = self.delay;
                Box::pin(async move {
                    if !delay.is_zero() {
                        time::sleep(delay).await;
                    }
                    Some(target)
                })
            }
        }

        for round in 0..25u64 {
            let alpha = test_node("aa_race@127.0.0.1").with_erl_dist_port(0);
            let beta = test_node("zz_race@127.0.0.1").with_erl_dist_port(0);
            let alpha_addr = alpha.listen((Ipv4Addr::LOCALHOST, 0).into()).await.unwrap();
            let beta_addr = beta.listen((Ipv4Addr::LOCALHOST, 0).into()).await.unwrap();
            let alpha_name = alpha.shared.local_name();
            let beta_name = beta.shared.local_name();

            // Alternate which side has the slow `peer_address()` lookup to exercise
            // both simultaneous-dial orders across the EPMD/DNS window.
            let (delay_a, delay_b) = match round % 3 {
                0 => (Duration::ZERO, Duration::from_millis(4)),
                1 => (Duration::from_millis(4), Duration::ZERO),
                _ => (Duration::ZERO, Duration::ZERO),
            };
            alpha.set_peer_resolver(Arc::new(DelayedResolver {
                target: beta_addr,
                delay: delay_a,
            }));
            beta.set_peer_resolver(Arc::new(DelayedResolver {
                target: alpha_addr,
                delay: delay_b,
            }));

            let alpha = Arc::new(alpha);
            let beta = Arc::new(beta);
            let rt_a = CoreDistributionRuntime::start_arc(Arc::clone(&alpha), None).unwrap();
            let rt_b = CoreDistributionRuntime::start_arc(Arc::clone(&beta), None).unwrap();

            let (res_a, res_b) = tokio::join!(
                alpha.connect_node(&beta_name),
                beta.connect_node(&alpha_name),
            );
            assert!(
                res_a.expect("alpha connect_node"),
                "round {round}: alpha connect_node must return true"
            );
            assert!(
                res_b.expect("beta connect_node"),
                "round {round}: beta connect_node must return true"
            );
            assert!(alpha.is_connected(&beta_name));
            assert!(beta.is_connected(&alpha_name));

            // Allow any losing socket to finish closing and verify neither node
            // emitted a spurious NodeDown or leaked handshake tracking state.
            time::sleep(Duration::from_millis(10)).await;
            assert!(alpha.is_connected(&beta_name));
            assert!(beta.is_connected(&alpha_name));
            assert!(
                !alpha
                    .drain_events()
                    .iter()
                    .any(|e| matches!(e, CoreNodeEvent::NodeDown { .. })),
                "round {round}: alpha emitted spurious NodeDown"
            );
            assert!(
                !beta
                    .drain_events()
                    .iter()
                    .any(|e| matches!(e, CoreNodeEvent::NodeDown { .. })),
                "round {round}: beta emitted spurious NodeDown"
            );
            assert!(
                alpha
                    .shared
                    .pending_outbound_dials
                    .lock()
                    .unwrap()
                    .is_empty()
            );
            assert!(
                beta.shared
                    .pending_outbound_dials
                    .lock()
                    .unwrap()
                    .is_empty()
            );
            assert!(
                alpha
                    .shared
                    .active_inbound_handshakes
                    .lock()
                    .unwrap()
                    .is_empty()
            );
            assert!(
                beta.shared
                    .active_inbound_handshakes
                    .lock()
                    .unwrap()
                    .is_empty()
            );

            rt_a.finish_shutdown().await;
            rt_b.finish_shutdown().await;
        }
    }
}
