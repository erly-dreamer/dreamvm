//! Multi-stream QUIC Erlang distribution transport (`inet_quic_dist`) over
//! `tokio`, `quinn`, and `rustls` (`ring` provider).
//!
//! Eliminates transport-layer TCP head-of-line (HoL) blocking while preserving
//! 100% strict OTP per-pair causal FIFO signal and message ordering across a
//! 3-class QUIC stream layout:
//!
//! | Stream Class | QUIC Stream Mapping | Ordering & Isolation Guarantee |
//! | :--- | :--- | :--- |
//! | **0. Control & Heartbeat** | `1` dedicated bidirectional stream | Runs the `Framing::Packet4` distribution handshake, `0x0000_0000` keepalive ticks, `GOAWAY`, and explicit [`QuicDistConnection::sync_epoch`] barriers. |
//! | **1. Causal Actor Lanes (`0..L`, default `64`)** | `L` persistent unidirectional streams (`lane = causal_lane_for(&msg, L)`) | Every PID-targeted signal (`SEND`, `SEND_SENDER`, `EXIT*`, `MONITOR_P_EXIT*` including `{RegName, Node}` `'DOWN'`, `LINK`, `UNLINK_ID*`, `GROUP_LEADER`, `SPAWN_REPLY`) hashes `Pid(to)` onto the exact same QUIC stream with its own per-lane `AtomCache`, so UDP packet loss or reordering on one lane causes zero stall and zero `ATOM_CACHE_REF` race on the other `L - 1` lanes. |
//! | **2. Ephemeral Bulk Streams (`>= 256 KiB`)** | Short-lived unidirectional stream per large payload | Bound back to the selected causal lane by a `16 B` [`BulkTransferToken`] (`22 B` ticket on the causal lane) and reassembled in bounded `<= 64 KiB` chunks under [`DEFAULT_MAX_INFLIGHT_BULK_BYTES`]; every message co-routed onto that lane queues behind the bulk payload in FIFO order, while small RPCs on other lanes keep flowing. |
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_dist::tokio::quic::{
//!     AsyncAdapter, DFlags, DistTlsConfig, HandshakeIdentity, HandshakeRole,
//!     QuicAcceptOptions, QuicClientEndpoint, QuicConnectOptions, bind_without_epmd,
//! };
//! use erly_symbols::NodeName;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let tls = DistTlsConfig::mutual_auth("/etc/node.pem", "/etc/node.key", "/etc/ca.pem");
//! let accept_opts = QuicAcceptOptions::from_dist_tls(&tls)?;
//! let connect_opts = QuicConnectOptions::from_dist_tls(&tls)?;
//!
//! let server_id = HandshakeIdentity::new(
//!     NodeName::parse("n1@127.0.0.1")?,
//!     1,
//!     HandshakeRole::Acceptor,
//!     DFlags::default(),
//! );
//! let mut listener = bind_without_epmd(
//!     &server_id,
//!     "secret-cookie",
//!     "127.0.0.1:0".parse()?,
//!     accept_opts,
//! ).await?;
//! let addr = listener.local_addr();
//!
//! let client_id = HandshakeIdentity::new(
//!     NodeName::parse("n2@127.0.0.1")?,
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let endpoint = QuicClientEndpoint::bind("127.0.0.1:0".parse()?)?;
//! let mut conn = endpoint
//!     .connect_at(addr, &client_id, &server_id.node_name, "secret-cookie", &connect_opts)
//!     .await?;
//!
//! let _events = conn.poll().await?;
//! conn.close().await?;
//! # Ok(())
//! # }
//! ```
//!
//! ## Runtime stance and limitations
//!
//! Tokio async runtime over `quinn` (`runtime-tokio` + `rustls-ring`, pure safe
//! Rust with `#![forbid(unsafe_code)]` and zero `aws-lc-sys` CMake dependencies).
//! QUIC mandates TLS 1.3 (`RFC 9001`). Reuses [`DistTlsConfig`],
//! [`ClientSidePinVerifier`], and [`ServerSidePinVerifier`] from
//! [`crate::tokio::tls`]. [`QuicDistConnection::poll`] is cancellation-safe.

mod config;
mod connection;
mod error;
mod handshake;
mod lane;
mod listener;

// Re-export sans-io distribution vocabulary so callers do not need a separate
// separate dependency to name types handed back by `QuicDistConnection`.
pub use crate::{
    AcceptCookieFuture, AcceptCookieResolver, AsyncAdapter, AtomCacheStats, AuthStage, CloseReason,
    Connection, CookieResolverError, DFlag, DFlags, DistError, DistEvent, DistMessage,
    EnqueueError, HandshakeIdentity, HandshakeRole, LocalAsyncAdapter, MonitorTarget,
    NodeDownReason, PeerInfo, TrafficObserver,
};

// Re-export EPMD types used in `QuicDistError` and `bind` / `connect`.
pub use erly_epmd::tokio::{EpmdClient, EpmdRegistration, EpmdTokioError};

// Re-export shared tokio-tier lifecycle and admission types.
pub use crate::tokio::{
    AliveResolution, DistConnectionEvent, DistConnectionStats, DynamicNameAdmission,
    DynamicNameAdmissionError, DynamicNameAssigner, TimeoutStage,
};

// Re-export TLS configuration and X.509 CN/SAN pinning types from
// the tokio TLS module so callers configure TCP-TLS and QUIC from one API.
pub use crate::tokio::tls::{
    ClientCertVerifier, ClientSidePinVerifier, ConfigError, DistTlsConfig, PeerVerifyMode,
    ServerCertVerifier, ServerSidePinVerifier, TlsClientMode, TlsConfig, TlsServerConfig,
    TlsServerMode, VerifyError, verify_node_name_pin,
};

pub use erly_symbols::NodeName;

pub use config::{QuicAcceptOptions, QuicConnectOptions, QuicTransportTuning};
pub use connection::{QuicDistConnection, QuicDistStats, QuicInboundFrame, RawEnqueueError};
pub use error::QuicDistError;
pub use handshake::{QuicClientEndpoint, connect, connect_at};
pub use lane::{
    BULK_TICKET_FRAME_LEN, BulkTransferToken, DEFAULT_BULK_THRESHOLD_BYTES, DEFAULT_CAUSAL_LANES,
    DEFAULT_MAX_INFLIGHT_BULK_BYTES, MAX_CAUSAL_LANES, QUIC_DIST_ALPN, QuicFrameClass, SenderKey,
    StreamClass, causal_lane_for, causal_lane_for_sender, estimated_payload_bytes, sender_key_for,
};
pub use listener::{QuicDistListener, QuicDistListenerNoEpmd, bind, bind_without_epmd};
