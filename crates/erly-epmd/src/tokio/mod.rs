//! Async tokio client for the Erlang Port Mapper Daemon (EPMD).
//!
//! Drives the sans-io [`crate`] codec over `tokio::net::TcpStream` for
//! each of the four EPMD transactions: register a node, look up a peer's
//! distribution port, list registered nodes, and shut the daemon down. Owns
//! per-transaction connection lifecycle and a per-reply deadline.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_epmd::tokio::{EpmdClient, PortResponse, RegisterRequest};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let client = EpmdClient::new("127.0.0.1:4369".parse()?);
//!
//! // Ask the daemon where a peer node is listening.
//! match client.port_please("peer").await? {
//!     PortResponse::Found(node) => eprintln!("peer dist port: {}", node.port),
//!     PortResponse::NotFound { .. } => eprintln!("peer not registered"),
//! }
//!
//! // List every node the daemon knows about.
//! let nodes = client.names().await?;
//! for entry in &nodes.entries {
//!     eprintln!("{} at port {}", entry.name, entry.port);
//! }
//!
//! // Register this node and hold the connection alive.
//! let request = RegisterRequest::new("mynode", 12345);
//! let registration = client.register(&request).await?;
//! eprintln!("registered with creation {}", registration.creation());
//!
//! // Dropping the handle closes the socket, which unregisters the node.
//! drop(registration);
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! EPMD is the Erlang Port Mapper Daemon: a small name service every BEAM
//! node registers with on startup. Peers consult it to discover another
//! node's distribution port by name. This module is the async Rust
//! equivalent of OTP's `erl_epmd` client functions, returning typed replies
//! ([`NamesResponse`], [`PortResponse`], an [`EpmdRegistration`] handle)
//! rather than raw bytes.
//!
//! If you need blocking I/O, use `erly_epmd::blocking` (`feature =
//! "blocking"`). If you want to drive the wire shapes yourself over a
//! custom transport, use the [`crate`] codec directly.
//!
//! ## Main entry points
//!
//! - [`EpmdClient`] - the async client handle. Construct with
//!   [`EpmdClient::new`] using the daemon's socket address; each method
//!   opens its own connection.
//! - [`EpmdClient::port_please`] - look up a named node's distribution port.
//! - [`EpmdClient::names`] - list all nodes registered with a daemon.
//! - [`EpmdClient::kill`] - ask the daemon to shut down (it refuses while
//!   any node is registered).
//! - [`EpmdClient::register`] - register a node and receive an
//!   [`EpmdRegistration`] handle that keeps the registration alive.
//! - [`EpmdRegistration`] - the live registration handle; dropping it
//!   unregisters the node.
//!
//! The codec types are re-exported from [`crate`] so you do not need a
//! separate dependency for the common cases.
//!
//! ## Related crates
//!
//! - [`crate`] - the sans-io codec this module drives. Use it directly if
//!   you own the transport.
//! - `erly_epmd::blocking` (`feature = "blocking"`) - blocking sibling with
//!   the same transactions over `std::net`.
//!
//! ## Runtime stance
//!
//! Tokio. No `std::net` socket types, no blocking I/O. Each one-shot
//! transaction (`port_please`, `names`, `kill`) opens a fresh connection,
//! completes, and closes; only [`EpmdClient::register`] returns an
//! [`EpmdRegistration`] handle that holds a socket open between calls. Every
//! method enforces a per-reply deadline (10 seconds by default, matching
//! OTP's `after 10000` guards) on both the TCP connect and the reply reads,
//! and all public async methods are cancellation-safe: dropping a future in
//! flight leaves no background tasks and does not corrupt protocol state.

mod client;
mod error;
#[cfg(feature = "host")]
#[allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]
pub mod host;
#[cfg(feature = "host")]
mod host_error;

pub use client::{EpmdClient, EpmdRegistration};
pub use error::{CloseStage, EpmdTokioError, TimeoutStage};
#[cfg(feature = "host")]
pub use host::{EpmdHost, EpmdHostError, WallClock};

// Re-export wire types so callers do not need to reach back to crate root
// just to work with typed responses.
pub use crate::{
    EpmdError, KillResponse, NameLimitKind, NamesEntry, NamesResponse, NodeRegistration, NodeType,
    OUR_DIST_HIGH, OUR_DIST_LOW, PortResponse, Protocol, RegisterRequest, RegisterResponse,
};
