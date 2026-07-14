//! Establish and drive the Erlang distribution protocol over TLS using tokio.
//!
//! This crate wraps the sans-io [`erly_erldist`] handshake and connection
//! state machines with a `tokio-rustls` transport. Two peers complete a TLS
//! handshake first, then run the standard distribution handshake inside the
//! encrypted channel, mirroring OTP's `inet_tls_dist` layering.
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
//!   then the distribution handshake. Returns a [`TlsDistConnection`].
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
// in-tree consumer outside those constructors, hence the crate-level allow.
// The eligibility for removing this allow is documented in the scope doc's
// Deferred section (`docs/crates/erly-erldist-tls-tokio.md`, "File-based TLS
// config helpers" entry).
#![allow(dead_code, unused_imports)]

mod config;
mod connection;
mod error;
mod handshake;
mod listener;
mod verifier;

// Re-export erly-erldist public types so consumers do not need it as a direct
// dependency.
pub use erly_erldist::{
    AsyncAdapter, AtomCacheStats, AuthStage, CloseReason, Connection, DFlag, DFlags, DistError,
    DistEvent, DistMessage, HandshakeIdentity, HandshakeRole, LocalAsyncAdapter, MonitorTarget,
    PeerInfo,
};

// Per-module public surface.
pub use config::{
    AliveResolution, ClientCertVerifier, ConfigError, DynamicNameAssigner, ServerCertVerifier,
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
// Re-export check_ip helpers so consumers can customise the iface provider.
pub use erly_erldist_blocking::{IfaceProvider, SharedIfaceProvider, system_iface_provider};
// Re-export erly-erldist-tokio lifecycle types so consumers do not need it as a
// direct dependency; `TlsDistConnection::lifecycle_events` and `::stats` return
// these types.
pub use erly_erldist_tokio::{DistConnectionEvent, DistConnectionStats};
