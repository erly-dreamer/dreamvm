//! QUIC + TLS 1.3 configuration, transport tuning, and session-resumption
//! caches for the QUIC adapter ([`crate::tokio::quic`]).

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::net::SocketAddr;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::AcceptCookieResolver;
use crate::tokio::tls::{
    ClientCertVerifier, ConfigError, DistTlsConfig, ServerCertVerifier, TlsClientMode, TlsConfig,
    TlsServerConfig, TlsServerMode, VerifyError,
};
use crate::tokio::{AliveResolution, DynamicNameAdmission, DynamicNameAssigner};
use erly_symbols::NodeName;
use rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier as RustlsServerVerifier,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier as RustlsClientVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};

use crate::tokio::quic::error::QuicDistError;
use crate::tokio::quic::lane::{
    DEFAULT_BULK_THRESHOLD_BYTES, DEFAULT_CAUSAL_LANES, DEFAULT_MAX_INFLIGHT_BULK_BYTES,
    MAX_CAUSAL_LANES, QUIC_DIST_ALPN,
};

// ---------------------------------------------------------------------------
// QuicTransportTuning
// ---------------------------------------------------------------------------

/// Multi-stream QUIC transport parameters controlling causal lane fan-out,
/// bulk stream offload threshold, flow-control windows, and `0-RTT`/`1-RTT`
/// session resumption.
#[derive(Debug, Clone)]
pub struct QuicTransportTuning {
    /// Number of persistent unidirectional causal actor lanes (`0..L-1`).
    ///
    /// Must be a power of two in `1..=256`. Default: [`DEFAULT_CAUSAL_LANES`] (`64`).
    pub causal_lanes: usize,
    /// Payload size threshold in bytes at or above which outbound messages are
    /// offloaded onto a dedicated short-lived unidirectional QUIC stream bound
    /// by a `16 B` [`crate::tokio::quic::BulkTransferToken`].
    ///
    /// Default: [`DEFAULT_BULK_THRESHOLD_BYTES`] (`256 KiB`).
    pub bulk_threshold_bytes: usize,
    /// Connection-wide inbound received-frame byte budget across active Stream
    /// Class 2 bulk reads and unclaimed `BulkRendezvous` entries.
    ///
    /// Accounts for received wire frame bytes (`4`-byte length prefix plus
    /// body bytes), not allocator spare capacity, per-stream read scratch
    /// buffers (up to `64 KiB`), or decoded `Term` heap expansion.
    ///
    /// Default: [`DEFAULT_MAX_INFLIGHT_BULK_BYTES`] (`64 MiB`).
    pub max_inflight_bulk_bytes: usize,
    /// Per-stream QUIC receive window in bytes. Default: `2 MiB`.
    pub stream_receive_window_bytes: u32,
    /// Connection-wide QUIC receive window in bytes. Default: `32 MiB`.
    pub receive_window_bytes: u32,
    /// Connection-wide QUIC send window in bytes. Default: `32 MiB`.
    pub send_window_bytes: u64,
    /// Maximum concurrent unidirectional streams peer may open (covers `L`
    /// persistent causal lanes plus concurrent ephemeral bulk transfers).
    /// Default: `512`.
    pub max_concurrent_uni_streams: u32,
    /// Maximum concurrent bidirectional streams peer may open (Stream 0 control
    /// stream plus headroom). Default: `8`.
    pub max_concurrent_bidi_streams: u32,
    /// Optional QUIC-level PING keep-alive interval. Default: `None` (Erlang's
    /// `net_ticktime` on Stream 0 governs peer liveness).
    pub keep_alive_interval: Option<Duration>,
    /// Maximum QUIC transport idle timeout. Default: `Some(120 s)`.
    pub max_idle_timeout: Option<Duration>,
    /// Allow `0-RTT` early-data transmission of the initiator's initial
    /// `send_name` frame during resumed TLS 1.3 sessions.
    ///
    /// Replay-safe because the acceptor always issues a fresh random challenge
    /// nonce in `1-RTT` before `Handshake::into_connection` completes; actor
    /// messages never travel in `0-RTT`. Default: `true`.
    pub allow_0rtt_handshake: bool,
}

impl Default for QuicTransportTuning {
    fn default() -> Self {
        Self {
            causal_lanes: DEFAULT_CAUSAL_LANES,
            bulk_threshold_bytes: DEFAULT_BULK_THRESHOLD_BYTES,
            max_inflight_bulk_bytes: DEFAULT_MAX_INFLIGHT_BULK_BYTES,
            stream_receive_window_bytes: 2 * 1024 * 1024,
            receive_window_bytes: 32 * 1024 * 1024,
            send_window_bytes: 32 * 1024 * 1024,
            max_concurrent_uni_streams: 512,
            max_concurrent_bidi_streams: 8,
            keep_alive_interval: None,
            max_idle_timeout: Some(Duration::from_secs(120)),
            allow_0rtt_handshake: true,
        }
    }
}

impl QuicTransportTuning {
    pub(crate) fn validate(&self) -> Result<(), QuicDistError> {
        if !self.causal_lanes.is_power_of_two()
            || !(1..=MAX_CAUSAL_LANES).contains(&self.causal_lanes)
        {
            return Err(QuicDistError::InvalidConfig {
                reason: "causal_lanes must be a power of two in 1..=256",
            });
        }
        if self.bulk_threshold_bytes < 1024 {
            return Err(QuicDistError::InvalidConfig {
                reason: "bulk_threshold_bytes must be at least 1024 bytes",
            });
        }
        if self.max_inflight_bulk_bytes < self.bulk_threshold_bytes
            || self.max_inflight_bulk_bytes > DEFAULT_MAX_INFLIGHT_BULK_BYTES
        {
            return Err(QuicDistError::InvalidConfig {
                reason: "max_inflight_bulk_bytes must be in bulk_threshold_bytes..=64 MiB",
            });
        }
        if (self.max_concurrent_uni_streams as usize) <= self.causal_lanes {
            return Err(QuicDistError::InvalidConfig {
                reason: "max_concurrent_uni_streams must exceed causal_lanes to leave headroom for ephemeral bulk streams",
            });
        }
        if self.max_concurrent_bidi_streams == 0 {
            return Err(QuicDistError::InvalidConfig {
                reason: "max_concurrent_bidi_streams must be at least 1 for Stream Class 0",
            });
        }
        if self.stream_receive_window_bytes == 0 {
            return Err(QuicDistError::InvalidConfig {
                reason: "stream_receive_window_bytes must be greater than zero",
            });
        }
        if self.receive_window_bytes == 0 {
            return Err(QuicDistError::InvalidConfig {
                reason: "receive_window_bytes must be greater than zero",
            });
        }
        if self.send_window_bytes == 0 {
            return Err(QuicDistError::InvalidConfig {
                reason: "send_window_bytes must be greater than zero",
            });
        }
        Ok(())
    }

    pub(crate) fn to_quinn_transport_config(
        &self,
    ) -> Result<quinn::TransportConfig, QuicDistError> {
        self.validate()?;
        let mut tc = quinn::TransportConfig::default();
        tc.max_concurrent_uni_streams(quinn::VarInt::from_u32(self.max_concurrent_uni_streams));
        tc.max_concurrent_bidi_streams(quinn::VarInt::from_u32(self.max_concurrent_bidi_streams));
        tc.stream_receive_window(quinn::VarInt::from_u32(self.stream_receive_window_bytes));
        tc.receive_window(quinn::VarInt::from_u32(self.receive_window_bytes));
        tc.send_window(self.send_window_bytes);
        tc.keep_alive_interval(self.keep_alive_interval);
        match self.max_idle_timeout {
            Some(dur) => {
                let idle = quinn::IdleTimeout::try_from(dur).map_err(|_| {
                    QuicDistError::InvalidConfig {
                        reason: "max_idle_timeout exceeds QUIC VarInt milliseconds range",
                    }
                })?;
                tc.max_idle_timeout(Some(idle));
            }
            None => {
                tc.max_idle_timeout(None);
            }
        }
        Ok(tc)
    }
}

// ---------------------------------------------------------------------------
// QuicConnectOptions & QuicAcceptOptions
// ---------------------------------------------------------------------------

/// Initiator options for [`crate::tokio::quic::connect`], [`crate::tokio::quic::connect_at`], and
/// [`crate::tokio::quic::QuicClientEndpoint`].
pub struct QuicConnectOptions {
    /// Address of the EPMD daemon to query. Default: `127.0.0.1:4369`.
    pub epmd_address: SocketAddr,
    /// Deadline for each peer-discovery operation: the EPMD port lookup and,
    /// when the peer's host is a name, the DNS resolution. Direct-address
    /// entries bypass discovery and never apply it. QUIC establishment and
    /// the distribution handshake are bounded by [`Self::handshake_timeout`].
    /// Default: `10 s`.
    pub connect_timeout: Duration,
    /// Deadline for the awaited QUIC connection establishment plus the
    /// TLS 1.3 and distribution handshake. Default: `10 s`.
    pub handshake_timeout: Duration,
    /// How long without inbound frames/ticks before the peer is declared dead.
    /// Default: `60 s`.
    pub net_ticktime: Duration,
    /// Divisor controlling how often ticks are sent (`net_ticktime / tick_intensity`).
    /// Default: `4`.
    pub tick_intensity: u32,
    /// Maximum outbound bytes queued before `enqueue` returns `BufferFull`.
    /// Default: `16 MiB`.
    ///
    /// Minimum: one byte. Validation rejects a zero watermark because the
    /// pre-append refusal predicate (`pending >= watermark`) fires on an
    /// empty buffer and no message could ever be queued.
    pub max_pending_writes_bytes: usize,
    /// Backpressure warning threshold percentage (`1..=99`). Default: `50`.
    pub backpressure_warn_pct: u8,
    /// Backpressure recovery threshold percentage (`1..=99`). Default: `25`.
    pub backpressure_recover_pct: u8,
    /// Initiator TLS verification posture and credentials (reused from
    /// [`crate::tokio::tls`]; QUIC always negotiates TLS 1.3).
    pub tls: TlsConfig,
    /// Multi-stream QUIC lane, bulk-threshold, and window tuning.
    pub transport: QuicTransportTuning,
    /// Simultaneous-connect `"alive"` status policy. Default: [`AliveResolution::Decline`].
    pub alive_resolution: AliveResolution,
    /// Optional admission callback for acceptor-proposed dynamic node names.
    pub dynamic_name_admission: Option<DynamicNameAdmission>,
}

impl fmt::Debug for QuicConnectOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuicConnectOptions")
            .field("epmd_address", &self.epmd_address)
            .field("connect_timeout", &self.connect_timeout)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("net_ticktime", &self.net_ticktime)
            .field("tick_intensity", &self.tick_intensity)
            .field("max_pending_writes_bytes", &self.max_pending_writes_bytes)
            .field("tls", &self.tls)
            .field("transport", &self.transport)
            .field("alive_resolution", &self.alive_resolution)
            .finish_non_exhaustive()
    }
}

impl Default for QuicConnectOptions {
    fn default() -> Self {
        Self {
            epmd_address: SocketAddr::from(([127, 0, 0, 1], 4369)),
            connect_timeout: Duration::from_secs(10),
            handshake_timeout: Duration::from_secs(10),
            net_ticktime: Duration::from_secs(60),
            tick_intensity: 4,
            max_pending_writes_bytes: 16 * 1024 * 1024,
            backpressure_warn_pct: 50,
            backpressure_recover_pct: 25,
            tls: TlsConfig {
                mode: TlsClientMode::Insecure,
                server_name_override: None,
                allowed_versions: vec![&rustls::version::TLS13],
                require_ocsp_staple: false,
            },
            transport: QuicTransportTuning::default(),
            alive_resolution: AliveResolution::Decline,
            dynamic_name_admission: None,
        }
    }
}

impl QuicConnectOptions {
    /// Construct [`QuicConnectOptions`] from a unified [`DistTlsConfig`] (loading
    /// PEM files and wiring [`crate::tokio::tls::ServerSidePinVerifier`]
    /// when `node_name_pin` is enabled).
    pub fn from_dist_tls(dist_tls: &DistTlsConfig) -> Result<Self, ConfigError> {
        let tls = dist_tls.build_client()?;
        Ok(Self {
            tls,
            ..Self::default()
        })
    }

    pub(crate) fn validate(&self) -> Result<(), QuicDistError> {
        validate_common_timings(
            self.net_ticktime,
            self.tick_intensity,
            self.backpressure_warn_pct,
            self.backpressure_recover_pct,
            self.max_pending_writes_bytes,
        )?;
        validate_quic_tls_versions(&self.tls.allowed_versions)?;
        self.transport.validate()
    }

    pub(crate) fn tick_interval(&self) -> Duration {
        self.net_ticktime / self.tick_intensity
    }
}

/// Acceptor options for [`crate::tokio::quic::bind`], [`crate::tokio::quic::bind_without_epmd`], and
/// [`crate::tokio::quic::QuicDistListener`].
pub struct QuicAcceptOptions {
    /// Optional per-peer inbound cookie resolver.
    pub cookie_resolver: Option<AcceptCookieResolver>,
    /// Address of the EPMD daemon for registration. Default: `127.0.0.1:4369`.
    pub epmd_address: SocketAddr,
    /// Per-connection QUIC TLS + distribution handshake timeout. Default: `30 s`.
    pub handshake_timeout: Duration,
    /// How long without inbound frames/ticks before the peer is declared dead.
    /// Default: `60 s`.
    pub net_ticktime: Duration,
    /// Divisor controlling how often ticks are sent. Default: `4`.
    pub tick_intensity: u32,
    /// Maximum outbound bytes queued before `enqueue` returns `BufferFull`.
    /// Default: `16 MiB`.
    ///
    /// Minimum: one byte. Validation rejects a zero watermark because the
    /// pre-append refusal predicate (`pending >= watermark`) fires on an
    /// empty buffer and no message could ever be queued.
    pub max_pending_writes_bytes: usize,
    /// Backpressure warning threshold percentage (`1..=99`). Default: `50`.
    pub backpressure_warn_pct: u8,
    /// Backpressure recovery threshold percentage (`1..=99`). Default: `25`.
    pub backpressure_recover_pct: u8,
    /// Acceptor TLS verification posture and server certificate chain.
    pub tls: TlsServerConfig,
    /// Multi-stream QUIC lane, bulk-threshold, and window tuning.
    pub transport: QuicTransportTuning,
    /// Optional callback assigning identities to anonymous `DFLAG_NAME_ME` peers.
    pub dynamic_name_assigner: Option<DynamicNameAssigner>,
}

impl fmt::Debug for QuicAcceptOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuicAcceptOptions")
            .field("epmd_address", &self.epmd_address)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("net_ticktime", &self.net_ticktime)
            .field("tick_intensity", &self.tick_intensity)
            .field("max_pending_writes_bytes", &self.max_pending_writes_bytes)
            .field("tls", &self.tls)
            .field("transport", &self.transport)
            .finish_non_exhaustive()
    }
}

impl Default for QuicAcceptOptions {
    fn default() -> Self {
        Self {
            cookie_resolver: None,
            epmd_address: SocketAddr::from(([127, 0, 0, 1], 4369)),
            handshake_timeout: Duration::from_secs(30),
            net_ticktime: Duration::from_secs(60),
            tick_intensity: 4,
            max_pending_writes_bytes: 16 * 1024 * 1024,
            backpressure_warn_pct: 50,
            backpressure_recover_pct: 25,
            tls: TlsServerConfig {
                mode: TlsServerMode::Insecure,
                server_cert_chain: vec![],
                server_private_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(vec![])),
                allowed_versions: vec![&rustls::version::TLS13],
                ocsp_response: None,
            },
            transport: QuicTransportTuning::default(),
            dynamic_name_assigner: None,
        }
    }
}

impl QuicAcceptOptions {
    /// Construct [`QuicAcceptOptions`] from a unified [`DistTlsConfig`] (loading
    /// PEM files and wiring [`crate::tokio::tls::ClientSidePinVerifier`]
    /// when `node_name_pin` is enabled).
    pub fn from_dist_tls(dist_tls: &DistTlsConfig) -> Result<Self, ConfigError> {
        let tls = dist_tls.build_server()?;
        Ok(Self {
            tls,
            ..Self::default()
        })
    }

    pub(crate) fn validate(&self) -> Result<(), QuicDistError> {
        validate_common_timings(
            self.net_ticktime,
            self.tick_intensity,
            self.backpressure_warn_pct,
            self.backpressure_recover_pct,
            self.max_pending_writes_bytes,
        )?;
        validate_quic_tls_versions(&self.tls.allowed_versions)?;
        self.transport.validate()
    }

    pub(crate) fn tick_interval(&self) -> Duration {
        self.net_ticktime / self.tick_intensity
    }
}

fn validate_quic_tls_versions(
    allowed_versions: &[&'static rustls::SupportedProtocolVersion],
) -> Result<(), QuicDistError> {
    if !allowed_versions
        .iter()
        .any(|v| v.version == rustls::ProtocolVersion::TLSv1_3)
    {
        return Err(QuicDistError::TlsConfiguration(
            ConfigError::InvalidPolicy {
                reason: "QUIC requires TLS 1.3 in allowed_versions",
            },
        ));
    }
    Ok(())
}

fn validate_common_timings(
    net_ticktime: Duration,
    tick_intensity: u32,
    warn: u8,
    recover: u8,
    max_pending_writes_bytes: usize,
) -> Result<(), QuicDistError> {
    validate_tick_timing(net_ticktime, tick_intensity)?;
    if !(1..=99).contains(&warn) || !(1..=99).contains(&recover) || warn <= recover {
        return Err(QuicDistError::InvalidConfig {
            reason: "backpressure_warn_pct must be in 1..=99 and strictly greater than backpressure_recover_pct",
        });
    }
    if max_pending_writes_bytes == 0 {
        return Err(QuicDistError::InvalidConfig {
            reason: "max_pending_writes_bytes must be at least 1; a zero watermark refuses every outbound message",
        });
    }
    Ok(())
}

/// The keepalive timing a QUIC connection accepts, at connect and when changed
/// live: `tick_intensity` in `4..=1000` (OTP's `net_tickintensity` range), a
/// tick interval (`net_ticktime / tick_intensity`) of at least 1 ms, and a
/// `net_ticktime` that still yields a representable deadline.
pub(crate) fn validate_tick_timing(
    net_ticktime: Duration,
    tick_intensity: u32,
) -> Result<(), QuicDistError> {
    if !(4..=1000).contains(&tick_intensity) {
        return Err(QuicDistError::InvalidConfig {
            reason: "tick_intensity must be in 4..=1000 per dist_util.erl",
        });
    }
    if net_ticktime / tick_intensity < Duration::from_millis(1) {
        return Err(QuicDistError::InvalidConfig {
            reason: "net_ticktime / tick_intensity must be at least 1ms",
        });
    }
    if Instant::now().checked_add(net_ticktime).is_none()
        || ::tokio::time::Instant::now()
            .checked_add(net_ticktime)
            .is_none()
    {
        return Err(QuicDistError::InvalidConfig {
            reason: "net_ticktime is too large to represent as a deadline instant",
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// RecordingClientSessionStore (tracks 1-RTT / 0-RTT TLS 1.3 ticket reuse)
// ---------------------------------------------------------------------------

const MAX_CACHED_PEER_NODES: usize = 1024;
const PER_NODE_SESSION_CAPACITY: usize = 32;

/// Cache key partitioning cached `rustls::ClientConfig`s and session stores by
/// target [`NodeName`] and TLS policy.
///
/// `rustls 0.23` validates cached TLS 1.3 tickets using `Weak::ptr_eq` against
/// both the `ClientConfig`'s certificate verifier and its client-certificate
/// resolver (`ClientSessionValue::matches`). Caching `Arc<rustls::ClientConfig>`
/// alongside `RecordingClientSessionStore` keeps those `Arc`s strongly alive so
/// subsequent connects with the same `(NodeName, TlsConfig policy)` genuinely
/// resume 1-RTT PSK and 0-RTT sessions instead of silently falling back to a
/// full handshake.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ClientTlsCacheKey {
    peer: NodeName,
    mode_tag: u8,
    root_store_hash: [u8; 16],
    client_cert_chain: Vec<Vec<u8>>,
    client_key_hash: [u8; 16],
    additional_verifier_ptr: usize,
    require_ocsp_staple: bool,
    allow_0rtt_handshake: bool,
}

impl ClientTlsCacheKey {
    fn from_policy(peer: &NodeName, tls: &TlsConfig, allow_0rtt_handshake: bool) -> Self {
        match &tls.mode {
            TlsClientMode::Insecure => Self {
                peer: peer.clone(),
                mode_tag: 0,
                root_store_hash: [0u8; 16],
                client_cert_chain: Vec::new(),
                client_key_hash: [0u8; 16],
                additional_verifier_ptr: 0,
                require_ocsp_staple: tls.require_ocsp_staple,
                allow_0rtt_handshake,
            },
            TlsClientMode::ServerAuth {
                root_store,
                additional_verifier,
            } => Self {
                peer: peer.clone(),
                mode_tag: 1,
                root_store_hash: hash_root_store(root_store),
                client_cert_chain: Vec::new(),
                client_key_hash: [0u8; 16],
                additional_verifier_ptr: additional_verifier
                    .as_ref()
                    .map_or(0, |v| Arc::as_ptr(v) as *const () as usize),
                require_ocsp_staple: tls.require_ocsp_staple,
                allow_0rtt_handshake,
            },
            TlsClientMode::MutualAuth {
                root_store,
                client_cert_chain,
                client_private_key,
                additional_verifier,
            } => Self {
                peer: peer.clone(),
                mode_tag: 2,
                root_store_hash: hash_root_store(root_store),
                client_cert_chain: client_cert_chain
                    .iter()
                    .map(|c| c.as_ref().to_vec())
                    .collect(),
                client_key_hash: hash_private_key(client_private_key),
                additional_verifier_ptr: additional_verifier
                    .as_ref()
                    .map_or(0, |v| Arc::as_ptr(v) as *const () as usize),
                require_ocsp_staple: tls.require_ocsp_staple,
                allow_0rtt_handshake,
            },
        }
    }
}

fn hash_root_store(store: &rustls::RootCertStore) -> [u8; 16] {
    use md5::{Digest, Md5};
    let mut h = Md5::new();
    h.update((store.roots.len() as u64).to_be_bytes());
    for ta in &store.roots {
        h.update((ta.subject.len() as u64).to_be_bytes());
        h.update(ta.subject.as_ref());
        h.update((ta.subject_public_key_info.len() as u64).to_be_bytes());
        h.update(ta.subject_public_key_info.as_ref());
        if let Some(nc) = &ta.name_constraints {
            h.update([1u8]);
            h.update((nc.len() as u64).to_be_bytes());
            h.update(nc.as_ref());
        } else {
            h.update([0u8]);
        }
    }
    h.finalize().into()
}

fn hash_private_key(key: &PrivateKeyDer<'_>) -> [u8; 16] {
    use md5::{Digest, Md5};
    let mut h = Md5::new();
    let tag: u8 = match key {
        PrivateKeyDer::Pkcs1(_) => 1,
        PrivateKeyDer::Pkcs8(_) => 2,
        PrivateKeyDer::Sec1(_) => 3,
        _ => 255,
    };
    h.update([tag]);
    let secret = key.secret_der();
    h.update((secret.len() as u64).to_be_bytes());
    h.update(secret);
    h.finalize().into()
}

fn build_isolated_client_tls(
    peer: &NodeName,
    tls: &TlsConfig,
    allow_0rtt_handshake: bool,
) -> Result<CachedClientTls, QuicDistError> {
    let session_store = RecordingClientSessionStore::new(PER_NODE_SESSION_CAPACITY);
    build_client_tls(tls, peer.clone(), allow_0rtt_handshake, session_store)
}

/// Cached TLS 1.3 client state for one `(NodeName, TlsConfig policy)` entry.
#[derive(Clone)]
pub(crate) struct CachedClientTls {
    pub(crate) rustls_config: Arc<rustls::ClientConfig>,
    pub(crate) session_store: Arc<RecordingClientSessionStore>,
    pub(crate) captured_err: CapturedVerifyError,
    pub(crate) full_handshakes_verified: Arc<AtomicU64>,
    /// Isolates the QUIC/TLS handshake observation window per cache entry so
    /// concurrent handshakes sharing the same cached verifier and session
    /// store cannot perturb each other's resumption detection, resumed-cert
    /// verification check, or captured verifier error.
    pub(crate) tls_handshake_gate: Arc<::tokio::sync::Mutex<()>>,
}

impl fmt::Debug for CachedClientTls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedClientTls")
            .field("tickets_stored", &self.session_store.tickets_stored())
            .field("tickets_taken", &self.session_store.tickets_taken())
            .field(
                "full_handshakes_verified",
                &self.full_handshakes_verified.load(Ordering::Acquire),
            )
            .finish_non_exhaustive()
    }
}

/// Bounded per-`(NodeName, TlsConfig policy)` TLS 1.3 client config and session
/// store map so distinct BEAM nodes sharing a host (`n1@host` vs `n2@host`) or
/// distinct TLS policies never thrash or cross-reuse each other's PSK session
/// tickets, while identical policies keep strong verifier and client-cert
/// resolver `Arc`s alive across reconnects for `rustls` ticket matching.
#[derive(Debug)]
pub(crate) struct PerNodeSessionStores {
    inner: Mutex<PerNodeStoresInner>,
}

#[derive(Debug)]
struct PerNodeStoresInner {
    order: VecDeque<ClientTlsCacheKey>,
    entries: HashMap<ClientTlsCacheKey, CachedClientTls>,
}

impl PerNodeSessionStores {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(PerNodeStoresInner {
                order: VecDeque::new(),
                entries: HashMap::new(),
            }),
        })
    }

    pub(crate) fn client_tls_for(
        &self,
        peer: &NodeName,
        tls: &TlsConfig,
        allow_0rtt_handshake: bool,
    ) -> Result<CachedClientTls, QuicDistError> {
        let key = ClientTlsCacheKey::from_policy(peer, tls, allow_0rtt_handshake);
        {
            let guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = guard.entries.get(&key) {
                return Ok(existing.clone());
            }
        }

        let built = build_isolated_client_tls(peer, tls, allow_0rtt_handshake)?;

        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = guard.entries.get(&key) {
            return Ok(existing.clone());
        }
        while guard.entries.len() >= MAX_CACHED_PEER_NODES {
            if let Some(oldest) = guard.order.pop_front() {
                guard.entries.remove(&oldest);
            } else {
                break;
            }
        }
        guard.order.push_back(key.clone());
        guard.entries.insert(key, built.clone());
        Ok(built)
    }

    /// Build an isolated one-shot TLS 1.3 client config when the shared cache
    /// entry's handshake gate is currently held by another in-flight dial.
    pub(crate) fn build_isolated(
        peer: &NodeName,
        tls: &TlsConfig,
        allow_0rtt_handshake: bool,
    ) -> Result<CachedClientTls, QuicDistError> {
        build_isolated_client_tls(peer, tls, allow_0rtt_handshake)
    }

    /// Sum cumulative stored-ticket counts across currently retained cache
    /// entries. Evicting an older entry removes its contribution from this sum.
    pub(crate) fn total_tickets_stored(&self) -> u64 {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entries
            .values()
            .map(|e| e.session_store.tickets_stored())
            .sum()
    }

    /// Sum cumulative taken-ticket counts across currently retained cache
    /// entries. Evicting an older entry removes its contribution from this sum.
    pub(crate) fn total_tickets_taken(&self) -> u64 {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entries
            .values()
            .map(|e| e.session_store.tickets_taken())
            .sum()
    }

    /// Sum cumulative stored-ticket counts across currently retained cache
    /// entries matching `peer`. Evicting an older entry removes its
    /// contribution from this sum.
    pub(crate) fn tickets_stored_for(&self, peer: &NodeName) -> u64 {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entries
            .iter()
            .filter(|(k, _)| &k.peer == peer)
            .map(|(_, e)| e.session_store.tickets_stored())
            .sum()
    }
}

#[derive(Debug)]
pub(crate) struct RecordingClientSessionStore {
    inner: rustls::client::ClientSessionMemoryCache,
    tickets_taken: AtomicU64,
    tickets_stored: AtomicU64,
}

impl RecordingClientSessionStore {
    pub(crate) fn new(capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: rustls::client::ClientSessionMemoryCache::new(capacity),
            tickets_taken: AtomicU64::new(0),
            tickets_stored: AtomicU64::new(0),
        })
    }

    pub(crate) fn tickets_taken(&self) -> u64 {
        self.tickets_taken.load(Ordering::Acquire)
    }

    pub(crate) fn tickets_stored(&self) -> u64 {
        self.tickets_stored.load(Ordering::Acquire)
    }
}

impl rustls::client::ClientSessionStore for RecordingClientSessionStore {
    fn set_kx_hint(&self, server_name: ServerName<'static>, group: rustls::NamedGroup) {
        self.inner.set_kx_hint(server_name, group);
    }

    fn kx_hint(&self, server_name: &ServerName<'_>) -> Option<rustls::NamedGroup> {
        self.inner.kx_hint(server_name)
    }

    fn set_tls12_session(
        &self,
        server_name: ServerName<'static>,
        value: rustls::client::Tls12ClientSessionValue,
    ) {
        self.inner.set_tls12_session(server_name, value);
    }

    fn tls12_session(
        &self,
        server_name: &ServerName<'_>,
    ) -> Option<rustls::client::Tls12ClientSessionValue> {
        self.inner.tls12_session(server_name)
    }

    fn remove_tls12_session(&self, server_name: &ServerName<'static>) {
        self.inner.remove_tls12_session(server_name);
    }

    fn insert_tls13_ticket(
        &self,
        server_name: ServerName<'static>,
        value: rustls::client::Tls13ClientSessionValue,
    ) {
        self.inner.insert_tls13_ticket(server_name, value);
        self.tickets_stored.fetch_add(1, Ordering::AcqRel);
    }

    fn take_tls13_ticket(
        &self,
        server_name: &ServerName<'static>,
    ) -> Option<rustls::client::Tls13ClientSessionValue> {
        let out = self.inner.take_tls13_ticket(server_name);
        if out.is_some() {
            self.tickets_taken.fetch_add(1, Ordering::AcqRel);
        }
        out
    }
}

// ---------------------------------------------------------------------------
// rustls -> quinn TLS 1.3 builders + panic-contained verifier shims
// ---------------------------------------------------------------------------

fn ensure_ring_provider() -> Arc<rustls::crypto::CryptoProvider> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    Arc::new(rustls::crypto::ring::default_provider())
}

fn clone_private_key(key: &PrivateKeyDer<'static>) -> PrivateKeyDer<'static> {
    key.clone_key()
}

pub(crate) type CapturedVerifyError = Arc<Mutex<Option<VerifyError>>>;

pub(crate) fn additional_server_verifier(tls: &TlsConfig) -> Option<&Arc<dyn ServerCertVerifier>> {
    match &tls.mode {
        TlsClientMode::Insecure => None,
        TlsClientMode::ServerAuth {
            additional_verifier,
            ..
        }
        | TlsClientMode::MutualAuth {
            additional_verifier,
            ..
        } => additional_verifier.as_ref(),
    }
}

pub(crate) fn build_client_tls(
    tls: &TlsConfig,
    peer_node: NodeName,
    allow_0rtt_handshake: bool,
    session_store: Arc<RecordingClientSessionStore>,
) -> Result<CachedClientTls, QuicDistError> {
    validate_quic_tls_versions(&tls.allowed_versions)?;
    let captured_err: CapturedVerifyError = Arc::new(Mutex::new(None));
    let full_handshakes_verified = Arc::new(AtomicU64::new(0));
    let provider = ensure_ring_provider();
    let builder = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| QuicDistError::TlsConfiguration(ConfigError::TlsConfig { source: e }))?;

    let mut rustls_cfg = match &tls.mode {
        TlsClientMode::Insecure => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoOpServerVerifier {
                provider,
                full_handshakes_verified: Arc::clone(&full_handshakes_verified),
            }))
            .with_no_client_auth(),
        TlsClientMode::ServerAuth {
            root_store,
            additional_verifier,
        } => {
            let webpki = rustls::client::WebPkiServerVerifier::builder_with_provider(
                Arc::clone(root_store),
                provider,
            )
            .build()
            .map_err(|source| {
                QuicDistError::TlsConfiguration(ConfigError::VerifierBuild { source })
            })?;
            let verifier = Arc::new(QuicServerVerifierShim {
                inner: webpki,
                extra: additional_verifier.clone(),
                peer_node,
                require_ocsp_staple: tls.require_ocsp_staple,
                captured_err: Arc::clone(&captured_err),
                full_handshakes_verified: Arc::clone(&full_handshakes_verified),
            });
            builder
                .dangerous()
                .with_custom_certificate_verifier(verifier)
                .with_no_client_auth()
        }
        TlsClientMode::MutualAuth {
            root_store,
            client_cert_chain,
            client_private_key,
            additional_verifier,
        } => {
            let webpki = rustls::client::WebPkiServerVerifier::builder_with_provider(
                Arc::clone(root_store),
                provider,
            )
            .build()
            .map_err(|source| {
                QuicDistError::TlsConfiguration(ConfigError::VerifierBuild { source })
            })?;
            let verifier = Arc::new(QuicServerVerifierShim {
                inner: webpki,
                extra: additional_verifier.clone(),
                peer_node,
                require_ocsp_staple: tls.require_ocsp_staple,
                captured_err: Arc::clone(&captured_err),
                full_handshakes_verified: Arc::clone(&full_handshakes_verified),
            });
            builder
                .dangerous()
                .with_custom_certificate_verifier(verifier)
                .with_client_auth_cert(
                    client_cert_chain.clone(),
                    clone_private_key(client_private_key),
                )
                .map_err(|e| {
                    QuicDistError::TlsConfiguration(ConfigError::TlsConfig { source: e })
                })?
        }
    };

    rustls_cfg.alpn_protocols = vec![QUIC_DIST_ALPN.to_vec()];
    rustls_cfg.resumption = rustls::client::Resumption::store(
        Arc::clone(&session_store) as Arc<dyn rustls::client::ClientSessionStore>
    );
    rustls_cfg.enable_early_data = allow_0rtt_handshake;

    Ok(CachedClientTls {
        rustls_config: Arc::new(rustls_cfg),
        session_store,
        captured_err,
        full_handshakes_verified,
        tls_handshake_gate: Arc::new(::tokio::sync::Mutex::new(())),
    })
}

pub(crate) fn build_quinn_client_config(
    rustls_cfg: Arc<rustls::ClientConfig>,
    tuning: &QuicTransportTuning,
) -> Result<quinn::ClientConfig, QuicDistError> {
    let quic_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(rustls_cfg)
        .map_err(QuicDistError::QuicCryptoConfig)?;
    let mut client_cfg = quinn::ClientConfig::new(Arc::new(quic_crypto));
    client_cfg.transport_config(Arc::new(tuning.to_quinn_transport_config()?));
    Ok(client_cfg)
}

pub(crate) fn build_quic_server_config(
    tls: &TlsServerConfig,
    tuning: &QuicTransportTuning,
) -> Result<(quinn::ServerConfig, Option<Arc<dyn ClientCertVerifier>>), QuicDistError> {
    validate_quic_tls_versions(&tls.allowed_versions)?;
    let provider = ensure_ring_provider();
    let builder = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| QuicDistError::TlsConfiguration(ConfigError::TlsConfig { source: e }))?;

    let (mut rustls_cfg, post_handshake_verifier) = match &tls.mode {
        TlsServerMode::Insecure => {
            let cfg = builder
                .with_client_cert_verifier(Arc::new(NoOpClientVerifier { provider }))
                .with_single_cert(
                    tls.server_cert_chain.clone(),
                    clone_private_key(&tls.server_private_key),
                )
                .map_err(|e| {
                    QuicDistError::TlsConfiguration(ConfigError::TlsConfig { source: e })
                })?;
            (cfg, None)
        }
        TlsServerMode::ServerAuth => {
            let b = builder.with_no_client_auth();
            let cfg = if let Some(ocsp) = &tls.ocsp_response {
                b.with_single_cert_with_ocsp(
                    tls.server_cert_chain.clone(),
                    clone_private_key(&tls.server_private_key),
                    ocsp.clone(),
                )
            } else {
                b.with_single_cert(
                    tls.server_cert_chain.clone(),
                    clone_private_key(&tls.server_private_key),
                )
            }
            .map_err(|e| QuicDistError::TlsConfiguration(ConfigError::TlsConfig { source: e }))?;
            (cfg, None)
        }
        TlsServerMode::MutualAuth {
            client_cert_store,
            client_cert_verifier,
        } => {
            let chain_verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
                Arc::clone(client_cert_store),
                provider,
            )
            .build()
            .map_err(|source| {
                QuicDistError::TlsConfiguration(ConfigError::VerifierBuild { source })
            })?;
            let b = builder.with_client_cert_verifier(chain_verifier);
            let cfg = if let Some(ocsp) = &tls.ocsp_response {
                b.with_single_cert_with_ocsp(
                    tls.server_cert_chain.clone(),
                    clone_private_key(&tls.server_private_key),
                    ocsp.clone(),
                )
            } else {
                b.with_single_cert(
                    tls.server_cert_chain.clone(),
                    clone_private_key(&tls.server_private_key),
                )
            }
            .map_err(|e| QuicDistError::TlsConfiguration(ConfigError::TlsConfig { source: e }))?;
            (cfg, Some(Arc::clone(client_cert_verifier)))
        }
    };

    rustls_cfg.alpn_protocols = vec![QUIC_DIST_ALPN.to_vec()];
    rustls_cfg.session_storage = rustls::server::ServerSessionMemoryCache::new(256);
    rustls_cfg.max_early_data_size = if tuning.allow_0rtt_handshake {
        u32::MAX
    } else {
        0
    };

    let quic_crypto = quinn::crypto::rustls::QuicServerConfig::try_from(Arc::new(rustls_cfg))
        .map_err(QuicDistError::QuicCryptoConfig)?;
    let mut server_cfg = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
    server_cfg.transport_config(Arc::new(tuning.to_quinn_transport_config()?));
    Ok((server_cfg, post_handshake_verifier))
}

pub(crate) fn take_captured_verify_error(slot: &CapturedVerifyError) -> Option<VerifyError> {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
}

pub(crate) fn invoke_server_verifier_catching_panic(
    verifier: &dyn ServerCertVerifier,
    peer_cert: &CertificateDer<'_>,
    intermediates: &[CertificateDer<'_>],
    peer_node: &NodeName,
) -> Result<(), VerifyError> {
    let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
        verifier.verify(peer_cert, intermediates, peer_node)
    }));
    match res {
        Ok(inner) => inner,
        Err(payload) => Err(VerifyError::new(format!(
            "verifier panicked: {}",
            panic_payload_string(payload.as_ref())
        ))),
    }
}

pub(crate) fn invoke_client_verifier_catching_panic(
    verifier: &dyn ClientCertVerifier,
    peer_cert: &CertificateDer<'_>,
    intermediates: &[CertificateDer<'_>],
    peer_node: &NodeName,
) -> Result<(), VerifyError> {
    let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
        verifier.verify(peer_cert, intermediates, Some(peer_node))
    }));
    match res {
        Ok(inner) => inner,
        Err(payload) => Err(VerifyError::new(format!(
            "verifier panicked: {}",
            panic_payload_string(payload.as_ref())
        ))),
    }
}

fn panic_payload_string(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

struct QuicServerVerifierShim {
    inner: Arc<rustls::client::WebPkiServerVerifier>,
    extra: Option<Arc<dyn ServerCertVerifier>>,
    peer_node: NodeName,
    require_ocsp_staple: bool,
    captured_err: CapturedVerifyError,
    full_handshakes_verified: Arc<AtomicU64>,
}

impl fmt::Debug for QuicServerVerifierShim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuicServerVerifierShim")
            .field("peer_node", &self.peer_node)
            .finish_non_exhaustive()
    }
}

impl RustlsServerVerifier for QuicServerVerifierShim {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        if self.require_ocsp_staple && ocsp_response.is_empty() {
            return Err(rustls::Error::General(
                "server did not staple an OCSP response (require_ocsp_staple = true)".to_owned(),
            ));
        }
        if let Some(extra) = &self.extra {
            let cert_owned = CertificateDer::from(end_entity.as_ref().to_vec());
            let ints_owned: Vec<CertificateDer<'static>> = intermediates
                .iter()
                .map(|c| CertificateDer::from(c.as_ref().to_vec()))
                .collect();
            let node = self.peer_node.clone();
            let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
                let ints_borrowed: Vec<CertificateDer<'_>> = ints_owned
                    .iter()
                    .map(|c| CertificateDer::from(c.as_ref()))
                    .collect();
                extra.verify(&cert_owned, &ints_borrowed, &node)
            }));
            match res {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    let msg = e.to_string();
                    *self
                        .captured_err
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(e);
                    return Err(rustls::Error::General(msg));
                }
                Err(payload) => {
                    let err = VerifyError::new(format!(
                        "verifier panicked: {}",
                        panic_payload_string(payload.as_ref())
                    ));
                    let msg = err.to_string();
                    *self
                        .captured_err
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(err);
                    return Err(rustls::Error::General(msg));
                }
            }
        }
        self.full_handshakes_verified.fetch_add(1, Ordering::AcqRel);
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

#[derive(Debug)]
struct NoOpServerVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
    full_handshakes_verified: Arc<AtomicU64>,
}

impl RustlsServerVerifier for NoOpServerVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.full_handshakes_verified.fetch_add(1, Ordering::AcqRel);
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
            .to_vec()
    }
}

#[derive(Debug)]
struct NoOpClientVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl RustlsClientVerifier for NoOpClientVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
            .to_vec()
    }

    fn offer_client_auth(&self) -> bool {
        false
    }

    fn client_auth_mandatory(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod config_unit_tests {
    use super::*;

    #[test]
    fn tuning_rejects_zero_flow_control_windows() {
        let t1 = QuicTransportTuning {
            stream_receive_window_bytes: 0,
            ..Default::default()
        };
        assert!(matches!(
            t1.validate(),
            Err(QuicDistError::InvalidConfig { .. })
        ));

        let t2 = QuicTransportTuning {
            receive_window_bytes: 0,
            ..Default::default()
        };
        assert!(matches!(
            t2.validate(),
            Err(QuicDistError::InvalidConfig { .. })
        ));

        let t3 = QuicTransportTuning {
            send_window_bytes: 0,
            ..Default::default()
        };
        assert!(matches!(
            t3.validate(),
            Err(QuicDistError::InvalidConfig { .. })
        ));
    }

    #[test]
    fn quic_options_reject_tls_policies_excluding_tls13() {
        let mut connect = QuicConnectOptions::default();
        connect.tls.allowed_versions = vec![&rustls::version::TLS12];
        assert!(matches!(
            connect.validate(),
            Err(QuicDistError::TlsConfiguration(
                ConfigError::InvalidPolicy { .. }
            ))
        ));

        let mut accept = QuicAcceptOptions::default();
        accept.tls.allowed_versions = vec![];
        assert!(matches!(
            accept.validate(),
            Err(QuicDistError::TlsConfiguration(
                ConfigError::InvalidPolicy { .. }
            ))
        ));

        let peer = NodeName::parse("peer@127.0.0.1").unwrap();
        let store = RecordingClientSessionStore::new(4);
        assert!(matches!(
            build_client_tls(&connect.tls, peer, true, store),
            Err(QuicDistError::TlsConfiguration(
                ConfigError::InvalidPolicy { .. }
            ))
        ));
        assert!(matches!(
            build_quic_server_config(&accept.tls, &accept.transport),
            Err(QuicDistError::TlsConfiguration(
                ConfigError::InvalidPolicy { .. }
            ))
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_reject_zero_write_watermark() {
        let connect = QuicConnectOptions {
            max_pending_writes_bytes: 0,
            ..Default::default()
        };
        assert!(matches!(
            connect.validate(),
            Err(QuicDistError::InvalidConfig { .. })
        ));

        let accept = QuicAcceptOptions {
            max_pending_writes_bytes: 0,
            ..Default::default()
        };
        assert!(matches!(
            accept.validate(),
            Err(QuicDistError::InvalidConfig { .. })
        ));

        let connect = QuicConnectOptions {
            max_pending_writes_bytes: 1,
            ..Default::default()
        };
        connect.validate().expect("one-byte watermark is valid");
    }
}
