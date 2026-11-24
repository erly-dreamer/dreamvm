//! Blocking TCP adapter for the Erlang distribution protocol.
//!
//! Drives the sans-io [`Connection`] state machine (and the `Handshake`
//! setup) from [`crate`] over a `std::net::TcpStream`. This crate
//! owns the socket lifetime, the framing buffer, the keepalive (tick) timer,
//! and write coalescing: no runtime, no async, no third-party socket
//! abstraction.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_dist::blocking::{
//!     ConnectOptions, DFlags, DistEvent, HandshakeIdentity, HandshakeRole,
//!     connect,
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
//! let mut conn = connect(&local, &peer, "cookie", &ConnectOptions::default())
//!     .unwrap();
//!
//! // Drive the connection: poll decodes inbound frames into events.
//! let events = conn.poll(Duration::from_secs(1)).unwrap();
//! for event in events {
//!     if let DistEvent::Message(msg) = &event {
//!         eprintln!("inbound message: {msg:?}");
//!     }
//! }
//!
//! conn.close().unwrap();
//! ```
//!
//! ## Background
//!
//! This crate is the blocking adapter in the distribution family. The wire
//! shapes and the [`Connection`] / `Handshake` state machines live in the
//! sans-io [`crate`] crate; this crate adds the TCP socket, the EPMD
//! lookup, the handshake driver, and the steady-state read/write loop with
//! keepalive ticks. "Blocking" means each call occupies the calling thread
//! until it completes, with no async runtime; the equivalent BEAM shape is a
//! process sitting in a `receive` loop over a gen_tcp socket.
//!
//! ## Main entry points
//!
//! - [`connect`] - establish an outbound connection (EPMD lookup, TCP
//!   connect, full handshake) and return a [`DistConnection`].
//! - [`bind`] - start a listening node registered with EPMD, returning a
//!   [`DistListener`] that [`DistListener::accept`]s inbound connections.
//! - [`DistConnection`] - an established connection. Drive it with
//!   [`DistConnection::poll`], send with [`DistConnection::send`] or
//!   [`DistConnection::send_blocking`], and probe liveness with
//!   [`DistConnection::health_check`].
//! - [`ConnectOptions`] / [`AcceptOptions`] / [`TickConfig`] - timeouts,
//!   keepalive, and address-family configuration.
//! - [`DistBlockingError`] - the error type returned across the surface.
//!
//! ## Related crates
//!
//! - `erly-erldist` - the sans-io distribution codec. Use it directly to
//!   drive your own transport.
//! - `erly-erldist-tls-blocking` - TLS sibling built on the same driver over
//!   rustls.
//! - `erly-epmd-blocking` - EPMD client used for node lookup and registration.
//! - BIF client crates (`erly-supervisor-blocking`, `erly-node-blocking`,
//!   ...) layer typed RPC on top of this adapter.
//!
//! ## Runtime stance and limitations
//!
//! Blocking and std-only. [`DistConnection`] owns a `TcpStream`; each
//! [`DistConnection::poll`] call blocks the calling thread until events
//! arrive or the timeout elapses. The type is `Send + Sync`, but its methods
//! take `&mut self`, so share it via `Arc<Mutex<DistConnection>>` when more
//! than one caller needs access.
//!
//! Unix-only: the wakeup mechanism uses `eventfd` (Linux / Android /
//! FreeBSD) or `socketpair` plus `select(2)` elsewhere, so interrupting a
//! blocked poll from another thread is cheap. For an async runtime, build on
//! a tokio-based adapter instead.

pub use crate::check_ip;
mod clock;
mod connection;
pub mod driver;
mod error;
mod events;
mod handshake;
mod internal;
mod listener;
mod options;
mod tick;
mod transport;
pub mod waker;

#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod rpc;
#[cfg(feature = "tls")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod tls;

// Re-export erly-erldist public types so callers do not need it as a direct
// dependency.
pub use crate::{
    Adapter, AdapterWaker, AsyncAdapter, AtomCacheStats, AuthStage, CloseReason, Connection, DFlag,
    DFlags, DistError, DistEvent, DistMessage, EnqueueError, HandshakeIdentity, HandshakeRole,
    LocalAsyncAdapter, MonitorTarget, NodeDownReason, PeerInfo, TrafficObserver,
};

// `local_node_name` and the handshake entry points hand back / take a
// `NodeName`.
pub use erly_symbols::NodeName;

// Re-export AddressFamily from erly-epmd-blocking, along with the EPMD
// connect options nested in this crate's own `ConnectOptions::epmd` and
// the EPMD error `DistBlockingError::EpmdLookup` sources. The options
// type is aliased because this crate binds `ConnectOptions` itself --
// a bare re-export would be `E0255`, and `EpmdConnectOptions` says which
// layer's options it is.
pub use erly_epmd::blocking::AddressFamily;
pub use erly_epmd::blocking::{ConnectOptions as EpmdConnectOptions, EpmdBlockingError};

// Per-module public surface.
pub use check_ip::{
    IfaceProvider, SharedIfaceProvider, SystemIfaceProvider, check_ip_for_peer,
    check_ip_for_peer_with_provider, is_same_subnet, system_iface_provider,
};
pub use clock::ClockSource;
pub use connection::DistConnection;
pub use driver::{BlockingDistState, DriverError};
pub use error::DistBlockingError;
pub use events::{DistConnectionEvent, DistConnectionStats, TimeoutStage};
pub use handshake::{connect, connect_at};
pub use internal::{
    accept_before_deadline, is_timeout_error, wait_readable_until, wait_writable_until,
};
pub use listener::{DistListener, DistListenerNoEpmd, bind, bind_without_epmd};
pub use options::{
    AcceptDecision, AcceptOptions, AliveResolution, ConnectOptions, DynamicNameAssigner,
    WaitPendingResolver,
};
pub use tick::TickConfig;
pub use transport::BlockingTransport;
pub use waker::PipeWaker;
