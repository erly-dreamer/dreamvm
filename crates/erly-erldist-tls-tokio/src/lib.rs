//! Tokio TLS adapter for `erly-erldist`.
//!
//! Drives the sans-io [`Handshake`](erly_erldist::Handshake) and [`Connection`] state machines over
//! `tokio-rustls` / `tokio::net::TcpStream`. TLS first, then the dist
//! handshake, mirroring OTP's `inet_tls_dist` layering:
//! `do_setup/7` (initiator) and `accept_one/3` (acceptor).
//!
//! See `docs/crates/erly-erldist-tls-tokio.md` for full scope, performance
//! budget, and open questions. Reference: `lib/kernel/src/inet_tls_dist.erl`
//! (TLS dist adapter), `lib/kernel/src/dist_util.erl` (handshake and tick
//! driver).
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG over
//! `erly-erldist-tokio` (also layer 5) and `erly-epmd-tokio` (also layer 5)
//! per ADR 0009.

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
