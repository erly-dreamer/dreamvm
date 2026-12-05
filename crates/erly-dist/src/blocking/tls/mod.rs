//! Blocking TLS adapter for the Erlang distribution protocol.
//!
//! Drives the same sans-io [`Handshake`](crate::Handshake) and
//! [`Connection`] state machines as the plaintext adapter, but the transport
//! is `rustls::StreamOwned<_, TcpStream>` instead of a raw `TcpStream`. The
//! TLS handshake completes first, then the unmodified distribution handshake
//! runs over the encrypted channel. This matches OTP's `inet_tls_dist`
//! layering and is wire-compatible with an Erlang node whose distribution is
//! configured for TLS.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_dist::blocking::tls::{
//!     AddressFamily, DFlags, HandshakeIdentity, HandshakeRole, TickConfig,
//!     TlsConnectOptions, connect, tls_config_server_auth_from_pem_files,
//! };
//! use erly_symbols::NodeName;
//! use std::time::Duration;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! // Trust the peer's CA. The `tls_config_*` helpers are the smallest
//! // complete setup (here: server auth against a PEM CA bundle); build
//! // `TlsConfig` by hand for custom protocol versions, client certs, or
//! // an SNI override.
//! let tls = tls_config_server_auth_from_pem_files(std::path::Path::new("ca.pem"))
//!     .expect("read and parse the CA PEM file");
//!
//! let options = TlsConnectOptions {
//!     epmd: Default::default(),
//!     connect_timeout: Duration::from_secs(10),
//!     address_family: AddressFamily::Auto,
//!     address: None,
//!     tick: TickConfig::default(),
//!     tls,
//! };
//!
//! let mut conn = connect(&local, &peer, "cookie", &options).unwrap();
//!
//! // Drive the connection: poll decodes inbound frames into events.
//! let events = conn.poll(Duration::from_secs(1)).unwrap();
//! for event in events {
//!     eprintln!("inbound event: {event:?}");
//! }
//!
//! conn.close().unwrap();
//! ```
//!
//! ## Background
//!
//! This module is the TLS sibling of [`crate::blocking`]. The wire shapes
//! and the [`Connection`] / `Handshake` state machines live in the sans-io
//! [`crate`] crate; this crate adds the rustls transport, the EPMD
//! lookup, the TLS handshake, and the steady-state read/write loop with
//! keepalive ticks. An Erlang node distributes over TLS when its `proto_dist`
//! kernel environment variable is set to `inet_tls`; this adapter speaks that
//! same protocol from Rust. "Blocking" means each call occupies the calling
//! thread until it completes, with no async runtime.
//!
//! ## Main entry points
//!
//! - [`connect`] - establish an outbound connection (EPMD lookup, TCP connect,
//!   TLS handshake, full dist handshake) and return a [`TlsDistConnection`].
//! - [`TlsListener::bind`] - start a listening TLS acceptor; it binds the
//!   TCP socket only, so EPMD registration stays with the caller.
//!   [`TlsListener`] accepts inbound connections into [`TlsDistConnection`]
//!   values.
//! - [`TlsDistConnection`] - an established connection. Drive it with
//!   [`TlsDistConnection::poll`], send with [`TlsDistConnection::send`] or
//!   [`TlsDistConnection::send_blocking`], and probe liveness with
//!   [`TlsDistConnection::health_check`].
//! - [`TlsConfig`] / [`TlsServerConfig`] - TLS material and verification
//!   posture for each side; the `tls_config_*` and `tls_server_config_*`
//!   helpers build them from PEM files or in-memory PEM bytes.
//! - [`TlsDistBlockingError`] - the error type returned across the surface.
//!
//! ## Related crates
//!
//! - [`crate`] - the sans-io distribution codec shared by both
//!   transports. Use it directly to drive your own transport.
//! - [`crate::blocking`] - the plaintext (raw TCP) sibling over the same
//!   driver. This crate re-exports several of its types ([`TickConfig`],
//!   [`PipeWaker`], stats and lifecycle event types).
//! - [`erly_epmd`] - EPMD client used for node lookup and registration.
//! - [`crate::blocking::rpc`] - the blocking RPC layer these host types embed
//!   for typed RPC on top of either adapter.
//!
//! ## Runtime stance and limitations
//!
//! Blocking and std-only, built on rustls with the `ring` crypto provider.
//! `ring` compiles its bundled C and assembly crypto sources at build time
//! (via the `cc` crate), so building this module needs a C toolchain, but no
//! system crypto libraries are linked. [`TlsDistConnection`] owns the rustls
//! stream over a
//! `TcpStream`; each [`TlsDistConnection::poll`] call blocks the calling
//! thread until events arrive or the timeout elapses. The type is
//! `Send + Sync`, but its methods take `&mut self`, so share it via
//! `Arc<Mutex<TlsDistConnection>>` when more than one caller needs access.
//!
//! Unix-only: the wakeup mechanism uses `eventfd` (Linux / Android / FreeBSD)
//! or `socketpair` plus a readiness wait elsewhere, so interrupting a blocked poll
//! from another thread is cheap. For an async runtime, build on a tokio-based
//! adapter instead.

mod config;
mod connection;
mod error;
mod handshake;
mod verifier;

// ---------------------------------------------------------------------------
// Re-exports from the sans-io codec tier
// ---------------------------------------------------------------------------

pub use crate::{
    Adapter, AdapterWaker, AsyncAdapter, AtomCacheStats, AuthStage, CloseReason, Connection, DFlag,
    DFlags, DistError, DistEvent, DistMessage, EnqueueError, Framing, HandshakeIdentity,
    HandshakeRole, LocalAsyncAdapter, MonitorTarget, PeerInfo, TrafficObserver,
};

// `TlsConfig::verify` and the handshake entry points take a `NodeName`.
pub use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// Re-exports from the plaintext blocking module (shared types, no import noise)
// ---------------------------------------------------------------------------

pub use crate::blocking::{
    AcceptDecision, ClockSource, DistConnectionEvent, DistConnectionStats, DynamicNameAssigner,
    PipeWaker, SharedIfaceProvider, TickConfig, TimeoutStage,
};

// `TlsConnectOptions::epmd` nests the EPMD connect options and
// `TlsDistBlockingError::EpmdLookup` sources the EPMD error. The options
// type is aliased so the name says which layer's options it is, matching
// the plaintext blocking module's naming.
pub use erly_epmd::blocking::AddressFamily;
pub use erly_epmd::blocking::{ConnectOptions as EpmdConnectOptions, EpmdBlockingError};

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
