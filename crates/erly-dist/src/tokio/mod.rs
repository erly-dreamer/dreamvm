//! Async tokio adapter for the Erlang distribution protocol.
//!
//! Drives the sans-io `Handshake` and [`Connection`] state machines from
//! [`crate`] over any stream implementing
//! `AsyncRead + AsyncWrite + Unpin + Send`, owning the stream lifetime,
//! the framing buffer, the keepalive (tick) timer, and write coalescing.
//! Plain TCP (`S = tokio::net::TcpStream`) is the default instantiation;
//! the type alias [`TcpDistConnection`] spells it out for callers that
//! prefer an explicit name. Other concrete streams (an in-memory duplex
//! pipe, a TLS stream, a fault-injecting or recording wrapper) are
//! interchangeable as `S`. No blocking I/O, no `std::net` socket types.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_dist::tokio::{
//!     AsyncAdapter, ConnectOptions, DFlags, DistEvent, DistConnection,
//!     HandshakeIdentity, HandshakeRole, connect,
//! };
//! use erly_symbols::NodeName;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let mut conn = connect(&local, &peer, "cookie", &ConnectOptions::default())
//!     .await?;
//!
//! // Drive the connection: poll decodes inbound frames into events and
//! // services the keepalive (net_tick) schedule.
//! let events = conn.poll().await?;
//! for event in events {
//!     if let DistEvent::Message(msg) = &event {
//!         eprintln!("inbound message: {msg:?}");
//!     }
//! }
//!
//! conn.close().await?;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! This crate is the async adapter in the distribution family. The wire
//! shapes and the [`Connection`] / `Handshake` state machines live in the
//! sans-io [`crate`] crate; this crate adds the tokio TCP socket, the
//! EPMD lookup, the handshake driver, and the steady-state read/write loop
//! with keepalive ticks. Each call is `async fn` and driven over a tokio
//! task; the equivalent BEAM shape is a process sitting in a `receive` loop
//! over a gen_tcp socket, yielding to the scheduler between messages.
//!
//! If you are coming from the BEAM side: "sans-io" means the codec takes
//! bytes in and gives typed values out without owning a socket or a runtime.
//! Your code drives the I/O, the same way a gen_server's `handle_info`
//! callback is driven by the VM rather than calling `recv` on a socket
//! directly. This crate does that driving for you on tokio.
//!
//! ## Pluggable transport
//!
//! [`DistConnection`] is generic over `S: AsyncRead + AsyncWrite + Unpin +
//! Send` with a default of `TcpStream`. The TCP instantiation is exported
//! as [`TcpDistConnection`] for callers that prefer an explicit name. A
//! non-TCP stream (an in-memory `tokio::io::DuplexStream`, a recording or
//! fault-injecting wrapper, a future QUIC stream) can be driven by the
//! same machinery; see `tests/in_memory_transport.rs` for an end-to-end
//! example. The `connect` and `connect_at` constructors and the
//! [`DistListener`] accept path instantiate `S = TcpStream`; callers that
//! need a different stream type construct it themselves and feed it
//! through [`connect_with_stream`] / [`accept_with_stream`].
//!
//! ## Main entry points
//!
//! - [`connect`] - establish an outbound connection (EPMD lookup, TCP
//!   connect, full handshake) and return a [`DistConnection<TcpStream>`].
//! - [`bind`] - start a listening node registered with EPMD, returning a
//!   [`DistListener`] that accepts inbound connections.
//! - [`DistConnection`] - an established connection. Drive it with
//!   [`DistConnection::poll`] (or [`DistConnection::poll_with_timeout`] for
//!   concurrent multi-peer drivers), send with the [`AsyncAdapter`] methods,
//!   and probe liveness with [`DistConnection::health_check`].
//! - [`ConnectOptions`] / [`AcceptOptions`] - timeouts, keepalive, and
//!   backpressure configuration.
//! - [`DistTokioError`] - the error type returned across the surface.
//!
//! The codec types ([`Connection`], `Handshake`, [`DistEvent`],
//! [`DistMessage`], [`DFlags`], [`HandshakeIdentity`], ...) are re-exported
//! from [`crate`] so the common cases need no separate dependency.
//!
//! ## Related crates
//!
//! - `erly-erldist` - the sans-io distribution codec. Use it directly to
//!   drive your own transport.
//! - `erly-erldist-blocking` - the blocking sibling with the same surface
//!   over `std::net::TcpStream`.
//! - `erly-erldist-tls-tokio` - TLS sibling over tokio-rustls.
//! - `erly-epmd-tokio` - the EPMD client used for node lookup and
//!   registration.
//! - BIF client crates (`erly-supervisor-tokio`, `erly-node-tokio`, ...)
//!   layer typed RPC on top of this adapter.
//!
//! ## Runtime stance and limitations
//!
//! Tokio, plain TCP only via the default `S = TcpStream`. [`DistConnection`]
//! owns the stream; each [`DistConnection::poll`] call awaits inbound bytes
//! for up to one tick interval and returns the decoded events. The type is
//! `Send` but not `Sync`; share it via `tokio::sync::Mutex<DistConnection>`
//! when more than one task needs access.
//!
//! For TLS distribution, use `erly-erldist-tls-tokio`, the rustls sibling.

mod connection;
mod error;
mod events;
mod handshake;
mod listener;
mod options;
mod transport;

#[cfg(feature = "quic")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod quic;
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod rpc;
#[cfg(feature = "tls")]
#[allow(
    dead_code,
    unused_imports,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc
)]
pub mod tls;

// Re-export erly-erldist public types so callers do not need it as a direct
// dependency.
pub use crate::{
    AcceptCookieFuture, AcceptCookieResolver, AsyncAdapter, AtomCacheStats, AuthStage, CloseReason,
    Connection, CookieResolverError, DFlag, DFlags, DistError, DistEvent, DistMessage,
    EnqueueError, HandshakeIdentity, HandshakeRole, LocalAsyncAdapter, MonitorTarget,
    NodeDownReason, PeerInfo, PreencodedEtfTerm, PreencodedEtfTermRejection,
    PreencodedEtfTermRejectionKind, PreparedDistFrame, PreparedDistSend, PreparedDistSendFailure,
    PreparedDistSendFailureKind, PreparedDistSendTarget, PreparedDistSpawnReply,
    PreparedDistSpawnReplyFailure, PreparedDistSpawnReplyFailureKind, PreparedDistSpawnRequest,
    PreparedDistSpawnRequestFailure, PreparedDistSpawnRequestFailureKind,
    PreparedFrameAdmissionFailure, PreparedFrameAdmissionFailureKind, PreparedFrameCommitFailure,
    TrafficObserver,
};

// Re-export epmd types useful for configuration, plus the EPMD error
// `DistTokioError::EpmdLookup` carries.
pub use erly_epmd::tokio::{EpmdClient, EpmdRegistration, EpmdTokioError};

// `local_node_name` and the handshake entry points hand back / take a
// `NodeName`.
pub use erly_symbols::NodeName;

// Re-export tokio stream / io traits so callers can name the bounds on `S`
// without adding tokio as a direct dependency when they only need the trait
// bounds.
pub use ::tokio::io::{AsyncRead, AsyncWrite};
// Re-export the default stream type so callers can write
// `DistConnection<TcpStream>` (or `TcpDistConnection`) without adding tokio
// as a direct dependency.
pub use ::tokio::net::TcpStream;

// Per-module public surface.
pub use connection::DistConnection;
pub use error::DistTokioError;
pub use events::{DistConnectionEvent, DistConnectionStats, TimeoutStage};
pub use handshake::{accept_with_stream, connect, connect_at, connect_with_stream};
pub use listener::{
    AcceptedDistHandshake, DistListener, DistListenerNoEpmd, bind, bind_without_epmd,
};
pub use options::{
    AcceptDecision, AcceptOptions, AliveResolution, ConnectOptions, DynamicNameAdmission,
    DynamicNameAdmissionError, DynamicNameAssigner, WaitPendingResolver,
};

/// The plaintext TCP instantiation of [`DistConnection`].
///
/// `DistConnection<TcpStream>` is what [`connect`] / [`connect_at`] return
/// and what [`DistListener::accept`] yields. The alias is provided for
/// callers that prefer an explicit name over the default type parameter
/// on [`DistConnection`].
///
/// [`DistListener::accept`]: DistListener::accept
pub type TcpDistConnection = DistConnection<TcpStream>;
