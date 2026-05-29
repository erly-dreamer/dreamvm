//! TLS variant of `erly-erldist-blocking`.
//!
//! Drives the same sans-io [`Handshake`](erly_erldist::Handshake) and [`Connection`] state machines
//! from `erly-erldist`, but the transport is
//! `rustls::StreamOwned<_, TcpStream>` instead of a raw `TcpStream`.
//! Wire-compatible with OTP's `inet_tls_dist`: TLS handshake completes first,
//! then the unmodified dist handshake exchanges over the encrypted channel.
//!
//! Reference: `lib/ssl/src/inet_tls_dist.erl` (`do_setup/7` for the
//! initiator path, `accept_one/3` for the acceptor path).
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG over
//! `erly-erldist-blocking` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod config;
mod connection;
mod error;
mod handshake;
mod verifier;

// ---------------------------------------------------------------------------
// Re-exports from erly-erldist
// ---------------------------------------------------------------------------

pub use erly_erldist::{
    Adapter, AdapterWaker, AsyncAdapter, AtomCacheStats, AuthStage, CloseReason, Connection, DFlag,
    DFlags, DistError, DistEvent, DistMessage, Framing, HandshakeIdentity, HandshakeRole,
    LocalAsyncAdapter, MonitorTarget, PeerInfo,
};

// ---------------------------------------------------------------------------
// Re-exports from erly-erldist-blocking (shared types, no import noise)
// ---------------------------------------------------------------------------

pub use erly_erldist_blocking::{
    AcceptDecision, ClockSource, DistConnectionEvent, DistConnectionStats, DynamicNameAssigner,
    PipeWaker, TickConfig, TimeoutStage,
};

pub use erly_epmd_blocking::AddressFamily;

// ---------------------------------------------------------------------------
// This crate's public surface
// ---------------------------------------------------------------------------

pub use config::{
    ClientCertVerifier, ServerCertVerifier, TlsAcceptOptions, TlsClientMode, TlsConfig,
    TlsConnectOptions, TlsServerConfig, TlsServerMode, tls_config_mutual_auth_from_pem_bytes,
    tls_config_mutual_auth_from_pem_files, tls_config_server_auth_from_pem_bytes,
    tls_config_server_auth_from_pem_files, tls_server_config_mutual_auth_from_pem_bytes,
    tls_server_config_mutual_auth_from_pem_files, tls_server_config_server_auth_from_pem_bytes,
    tls_server_config_server_auth_from_pem_files,
};

pub use connection::{TlsDistConnection, TlsDistConnectionStats};

pub use error::{ConfigError, TlsDistBlockingError, VerifyError};

pub use handshake::{TlsListener, connect, connect_at};
