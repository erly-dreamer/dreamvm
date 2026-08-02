//! Blocking client for OTP port introspection: `erlang:ports/0`,
//! `erlang:port_info/1`, and `erlang:port_info/2`.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and
//! calls the port-info BIFs with typed results. Owns the dist connection;
//! each method is a synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_port_info_blocking::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     PortInfoClient,
//! };
//! use erly_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let mut client = PortInfoClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! let ports = client.ports().unwrap();
//! for p in &ports {
//!     eprintln!("port: {p}");
//! }
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! A *port* in Erlang is a handle to an external channel: a driver
//! instance, an opened file, or a spawned OS process. The VM tracks
//! every live port and exposes its metadata through the `port_info`
//! BIFs. `ports()` lists every live port identifier on the node,
//! `port_info(Port)` returns the full property list for one port, and
//! `port_info(Port, Item)` queries a single key.
//!
//! This crate is the blocking sibling in the port-info family. The
//! sans-io codec ([`erly_port_info`]) owns the wire shapes and reply
//! parsers; this crate owns the connection lifecycle and the
//! request/reply round-trip. You call [`PortInfoClient::connect`],
//! invoke methods, and get typed values back without hand-assembling
//! RPC envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, erlang, ports, [])` and
//! `rpc:call(Node, erlang, port_info, [Port])` from an Erlang shell,
//! except the reply is typed (`Vec<Port>` and [`PortInfo`] rather than
//! raw terms).
//!
//! ## Main entry points
//!
//! - [`PortInfoClient`] - the client handle. Construct via
//!   [`PortInfoClient::connect`] (standalone) or
//!   [`PortInfoClient::with_adapter`] (pre-existing transport).
//! - [`PortInfoClient::ports`] - list every live port identifier.
//! - [`PortInfoClient::info`] - full property list for one port.
//! - [`PortInfoClient::info_item`] - a single key for one port.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`erly_port_info::Item`], [`PortInfo`],
//! [`PortInfoItem`], [`Locking`], etc.) are re-exported so you do not
//! need a separate `erly-port-info` dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-port-info` - the sans-io codec. Use directly if you drive
//!   your own transport.
//!
//! ## Runtime stance
//!
//! Blocking. The client owns a TCP connection thread. Each method call
//! blocks until the reply arrives or the configured timeout expires.
//! [`PortInfoClient`] is not `Clone`; share it via `Arc<Mutex<>>` if
//! multiple callers need access.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::PortInfoClient;
pub use erly_erldist_blocking::Adapter;
pub use error::PortInfoClientError;

// Re-export the sans-io sibling's typed shapes so blocking-client callers
// do not need a second dep just to name `PortInfoError`, `Item`, `PortInfo`,
// `PortInfoItem`, `Locking`, etc. Per ADR 0017's API-stability commitment.
// The codec's `encode_*` / `parse_*` functions are not forwarded: driving
// the codec by hand means taking the `erly-port-info` dependency
// deliberately.
pub use erly_port_info::{
    Item, Locking, PortInfo, PortInfoError, PortInfoItem, RpcEnvelope, TermDescription,
};

// Re-export upstream dist / connection types callers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_rpc::{Rpc, ZeroCreation};
pub use erly_symbols::{NodeName, Port};
