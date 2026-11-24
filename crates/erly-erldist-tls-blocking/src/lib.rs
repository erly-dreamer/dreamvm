//! Blocking TLS adapter for the Erlang distribution protocol.
//!
//! Drives the same sans-io [`Handshake`](erly_erldist::Handshake) and
//! [`Connection`] state machines as `erly-erldist-blocking`, but the transport
//! is `rustls::StreamOwned<_, TcpStream>` instead of a raw `TcpStream`. The
//! TLS handshake completes first, then the unmodified distribution handshake
//! runs over the encrypted channel. This matches OTP's `inet_tls_dist`
//! layering and is wire-compatible with an Erlang node whose distribution is
//! configured for TLS.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_erldist_tls_blocking::{
//!     AddressFamily, DFlags, HandshakeIdentity, HandshakeRole, TickConfig,
//!     TlsClientMode, TlsConfig, TlsConnectOptions, connect,
//! };
//! use erly_symbols::NodeName;
//! use std::sync::Arc;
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
//! let mut roots = rustls::RootCertStore::empty();
//! // add your trusted CA certificate(s) to `roots` here
//!
//! let tls = TlsConfig {
//!     mode: TlsClientMode::ServerAuth {
//!         root_store: Arc::new(roots),
//!         additional_verifier: None,
//!     },
//!     server_name_override: None,
//!     allowed_versions: vec![&rustls::version::TLS12],
//!     require_ocsp_staple: false,
//! };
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
//! This crate is the TLS sibling of `erly-erldist-blocking`. The wire shapes
//! and the [`Connection`] / `Handshake` state machines live in the sans-io
//! [`erly_erldist`] crate; this crate adds the rustls transport, the EPMD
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
//! - [`TlsListener::bind`] - start a listening TLS node registered with EPMD;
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
//! - `erly-erldist` - the sans-io distribution codec shared by both
//!   transports. Use it directly to drive your own transport.
//! - `erly-erldist-blocking` - the plaintext (raw TCP) sibling over the same
//!   driver. This crate re-exports several of its types ([`TickConfig`],
//!   [`PipeWaker`], stats and lifecycle event types).
//! - `erly-epmd-blocking` - EPMD client used for node lookup and registration.
//! - BIF client crates (`erly-supervisor-blocking`, `erly-node-blocking`, ...)
//!   layer typed RPC on top of either adapter.
//!
//! ## Runtime stance and limitations
//!
//! Blocking and std-only, built on rustls (pure-Rust `ring` crypto provider,
//! no C compile step). [`TlsDistConnection`] owns the rustls stream over a
//! `TcpStream`; each [`TlsDistConnection::poll`] call blocks the calling
//! thread until events arrive or the timeout elapses. The type is
//! `Send + Sync`, but its methods take `&mut self`, so share it via
//! `Arc<Mutex<TlsDistConnection>>` when more than one caller needs access.
//!
//! Unix-only: the wakeup mechanism uses `eventfd` (Linux / Android / FreeBSD)
//! or `socketpair` plus `select(2)` elsewhere, so interrupting a blocked poll
//! from another thread is cheap. For an async runtime, build on a tokio-based
//! adapter instead.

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
    DFlags, DistError, DistEvent, DistMessage, EnqueueError, Framing, HandshakeIdentity,
    HandshakeRole, LocalAsyncAdapter, MonitorTarget, PeerInfo, TrafficObserver,
};

// `TlsConfig::verify` and the handshake entry points take a `NodeName`.
pub use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// Re-exports from erly-erldist-blocking (shared types, no import noise)
// ---------------------------------------------------------------------------

pub use erly_erldist_blocking::{
    AcceptDecision, ClockSource, DistConnectionEvent, DistConnectionStats, DynamicNameAssigner,
    PipeWaker, SharedIfaceProvider, TickConfig, TimeoutStage,
};

// `TlsConnectOptions::epmd` nests the EPMD connect options and
// `TlsDistBlockingError::EpmdLookup` sources the EPMD error. The options
// type is aliased so the name says which layer's options it is, matching
// `erly-erldist-blocking`.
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
