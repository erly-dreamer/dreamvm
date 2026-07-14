//! Async tokio adapter for the Erlang distribution protocol.
//!
//! Drives the sans-io `Handshake` and [`Connection`] state machines from
//! [`erly_erldist`] over `tokio::net::TcpStream`, owning the socket lifetime,
//! the framing buffer, the keepalive (tick) timer, and write coalescing. No
//! blocking I/O, no `std::net` socket types.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_erldist_tokio::{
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
//! sans-io [`erly_erldist`] crate; this crate adds the tokio TCP socket, the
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
//! ## Main entry points
//!
//! - [`connect`] - establish an outbound connection (EPMD lookup, TCP
//!   connect, full handshake) and return a [`DistConnection`].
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
//! from [`erly_erldist`] so the common cases need no separate dependency.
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
//! Tokio, plain TCP only. [`DistConnection`] owns a `tokio::net::TcpStream`;
//! each [`DistConnection::poll`] call awaits inbound bytes for up to one tick
//! interval and returns the decoded events. The type is `Send` but not
//! `Sync`; share it via `tokio::sync::Mutex<DistConnection>` when more than
//! one task needs access.
//!
//! For TLS distribution, use `erly-erldist-tls-tokio`, the rustls sibling.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod connection;
mod error;
mod events;
mod handshake;
mod listener;
mod options;
mod transport;

// Re-export erly-erldist public types so consumers do not need it as a direct
// dependency.
pub use erly_erldist::{
    AsyncAdapter, AtomCacheStats, AuthStage, CloseReason, Connection, DFlag, DFlags, DistError,
    DistEvent, DistMessage, HandshakeIdentity, HandshakeRole, LocalAsyncAdapter, MonitorTarget,
    NodeDownReason, PeerInfo, TrafficObserver,
};

// Re-export epmd types useful for configuration.
pub use erly_epmd_tokio::{EpmdClient, EpmdRegistration};

// Per-module public surface.
pub use connection::DistConnection;
pub use error::DistTokioError;
pub use events::{DistConnectionEvent, DistConnectionStats};
pub use handshake::{connect, connect_at};
pub use listener::{
    AcceptedDistHandshake, DistListener, DistListenerNoEpmd, bind, bind_without_epmd,
};
pub use options::{
    AcceptDecision, AcceptOptions, AliveResolution, ConnectOptions, DynamicNameAssigner,
    WaitPendingResolver,
};
