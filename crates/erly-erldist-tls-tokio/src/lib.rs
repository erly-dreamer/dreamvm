//! Establish and drive the Erlang distribution protocol over TLS using tokio.
//!
//! This crate wraps the sans-io [`erly_erldist`] handshake and connection
//! state machines with a `tokio-rustls` transport. Two peers complete a TLS
//! handshake first, then run the standard distribution handshake inside the
//! encrypted channel, mirroring OTP's `inet_tls_dist` layering.
//!
//! `TlsDistConnection` is generic over the underlying stream `S` (default
//! `tokio::net::TcpStream`); the TLS stream is `TlsStream<S>`. The default
//! `TlsDistConnection<TcpStream>` (also exported as
//! [`TcpTlsDistConnection`]) covers the OTP `inet_tls_dist` shape -- TLS
//! over TCP. A non-TCP base stream (an in-memory duplex pipe for tests, a
//! fault-injecting or recording wrapper) is interchangeable as `S`.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_erldist_tls_tokio::{
//!     DFlags, HandshakeIdentity, HandshakeRole, TlsClientMode, TlsConfig,
//!     TlsConnectOptions, connect,
//! };
//! use erly_symbols::NodeName;
//! use std::sync::Arc;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1")?,
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1")?;
//!
//! let tls = TlsConfig {
//!     mode: TlsClientMode::ServerAuth {
//!         root_store: Arc::new(rustls::RootCertStore::empty()),
//!         additional_verifier: None,
//!     },
//!     server_name_override: None,
//!     allowed_versions: vec![&rustls::version::TLS12],
//!     require_ocsp_staple: false,
//! };
//! let options = TlsConnectOptions { tls, ..Default::default() };
//!
//! let mut conn = connect(&local, &peer, "cookie", &options).await?;
//!
//! // `conn` implements `erly_erldist::AsyncAdapter`; pass it to a dist
//! // driver or RPC client that feeds it messages and polls for events.
//! conn.health_check().await?;
//! conn.close().await?;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! BEAM nodes talk to each other over the distribution protocol: a
//! challenge-response handshake that authenticates both nodes with a shared
//! cookie, followed by a framed channel carrying process messages, monitor
//! signals, and RPC traffic. By default OTP runs this over plaintext TCP.
//! OTP's `inet_tls_dist` module inserts a TLS layer between the TCP socket
//! and the distribution handshake, so the peers complete TLS first and then
//! run the standard handshake inside the encrypted stream. This crate
//! reproduces that layering in Rust: TLS via `tokio-rustls`, then the
//! handshake and connection logic from [`erly_erldist`].
//!
//! ## Main entry points
//!
//! - [`connect`] - initiator side: EPMD lookup, TCP connect, TLS handshake,
//!   then the distribution handshake. Returns a [`TlsDistConnection<TcpStream>`].
//! - [`bind`] and [`TlsDistListener`] - acceptor side: bind a listening
//!   socket, register with EPMD, and accept inbound TLS distribution
//!   connections.
//! - [`TlsDistConnection`] - the established connection. It implements
//!   `erly_erldist::AsyncAdapter`, so it can be handed to any dist driver or
//!   RPC client built on top of `erly-erldist`.
//! - [`TlsConfig`] and [`TlsServerConfig`] - select the verification posture
//!   (server-auth, mutual-auth, or insecure) and the allowed TLS versions.
//!   The `tls_config_*_from_pem_files` helpers build a config from PEM
//!   material on disk.
//!
//! In acceptor-side mutual-auth mode, rustls first validates the client's
//! certificate chain during TLS. The required [`ClientCertVerifier`] hook is
//! then called once the encrypted distribution handshake has established the
//! peer's final [`erly_symbols::NodeName`], allowing policy to bind a CA-valid
//! certificate to the node identity it claims. A verifier rejection or panic
//! closes the connection and surfaces as
//! [`TlsDistTokioError::TlsCertVerification`].
//!
//! ## Related crates
//!
//! - [`erly_erldist`] - the sans-io handshake and connection state machines
//!   this crate drives.
//! - [`erly_erldist_tokio`] - the plaintext tokio sibling (no TLS).
//! - `erly-erldist-tls-blocking` - the blocking TLS sibling with the same
//!   configuration surface.
//!
//! ## Runtime stance and limitations
//!
//! Tokio with `tokio-rustls` (pure-Rust TLS via the `ring` provider). No
//! blocking I/O. TLS 1.2 is the default, matching OTP's `inet_tls_dist`;
//! pass `&rustls::version::TLS13` in `allowed_versions` to opt into TLS 1.3.
//! The `TlsClientMode::Insecure` and `TlsServerMode::Insecure` variants
//! disable certificate verification and are intended for test fixtures.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
// File-based TLS config constructors are public API for operator code that
// loads PEM material at startup. Their private load/parse helpers have no
// in-tree caller outside those constructors, hence the crate-level allow.
// The eligibility for removing this allow is documented in the scope doc's
// Deferred section (`docs/crates/erly-erldist-tls-tokio.md`, "File-based TLS
// config helpers" entry).
#![allow(dead_code, unused_imports)]

pub mod cn_san_verifier;
mod config;
mod connection;
mod error;
mod handshake;
mod listener;
mod verifier;

// Re-export erly-erldist public types so callers do not need it as a direct
// dependency.
pub use erly_erldist::{
    AcceptCookieFuture, AcceptCookieResolver, AsyncAdapter, AtomCacheStats, AuthStage, CloseReason,
    Connection, CookieResolverError, DFlag, DFlags, DistError, DistEvent, DistMessage,
    EnqueueError, HandshakeIdentity, HandshakeRole, LocalAsyncAdapter, MonitorTarget, PeerInfo,
    PreencodedEtfTerm, PreencodedEtfTermRejection, PreencodedEtfTermRejectionKind,
    PreparedDistFrame, PreparedDistSend, PreparedDistSendFailure, PreparedDistSendFailureKind,
    PreparedDistSendTarget, PreparedDistSpawnReply, PreparedDistSpawnReplyFailure,
    PreparedDistSpawnReplyFailureKind, PreparedDistSpawnRequest, PreparedDistSpawnRequestFailure,
    PreparedDistSpawnRequestFailureKind, PreparedFrameAdmissionFailure,
    PreparedFrameAdmissionFailureKind, PreparedFrameCommitFailure, TrafficObserver,
};

// `local_node_name` and the handshake entry points hand back / take a
// `NodeName`; `TlsDistTokioError::EpmdLookup` carries the EPMD error.
pub use erly_epmd_tokio::EpmdTokioError;
pub use erly_symbols::NodeName;

// Per-module public surface.
pub use cn_san_verifier::{ClientSidePinVerifier, ServerSidePinVerifier, verify_node_name_pin};
pub use config::{
    AliveResolution, ClientCertVerifier, ConfigError, DistTlsConfig, DynamicNameAdmission,
    DynamicNameAdmissionError, DynamicNameAssigner, PeerVerifyMode, ServerCertVerifier,
    TlsClientMode, TlsConfig, TlsConnectOptions, TlsServerConfig, TlsServerMode, VerifyError,
    tls_config_mutual_auth_from_pem_files, tls_config_server_auth_from_pem_files,
    tls_server_config_server_auth_from_pem_files,
};
pub use connection::{TlsDistConnection, TlsDistConnectionStats};
pub use error::TlsDistTokioError;
pub use handshake::{connect, connect_at};
pub use listener::{
    TlsAcceptOptions, TlsDistListener, TlsDistListenerNoEpmd, bind, bind_without_epmd,
};
// Re-export check_ip helpers so callers can customise the iface provider.
pub use erly_erldist_blocking::{IfaceProvider, SharedIfaceProvider, system_iface_provider};
// Re-export erly-erldist-tokio lifecycle types so callers do not need it as a
// direct dependency; `TlsDistConnection::lifecycle_events` and `::stats` return
// these types.
pub use erly_erldist_tokio::{DistConnectionEvent, DistConnectionStats, TimeoutStage};
// Re-export the default base stream + io traits so callers can name the
// `TlsDistConnection<S>` bounds without adding tokio as a direct dep.
pub use tokio::io::{AsyncRead, AsyncWrite};
pub use tokio::net::TcpStream;
// Re-export the rustls TlsStream type so callers can name
// `TlsStream<TcpStream>` (or `TlsStream<S>`) without adding tokio-rustls as
// a direct dependency.
pub use tokio_rustls::TlsStream;

/// The TLS-over-TCP instantiation of [`TlsDistConnection`].
///
/// `TlsDistConnection<TcpStream>` is what [`connect`] / [`connect_at`] return
/// and what [`TlsDistListener::accept`] yields. The alias is provided for
/// callers that prefer an explicit name over the default type parameter on
/// [`TlsDistConnection`]. Covers the OTP `inet_tls_dist` shape: rustls
/// over tokio TCP.
///
/// [`TlsDistListener::accept`]: TlsDistListener::accept
pub type TcpTlsDistConnection = TlsDistConnection<TcpStream>;
