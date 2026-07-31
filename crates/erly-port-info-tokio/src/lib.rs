//! Async Tokio client for OTP port inspection.
//!
//! [`PortInfoTokioClient`] drives `erlang:ports/0` and
//! `erlang:port_info/1,2` over a Tokio distribution adapter. It shares
//! typed requests, replies, and OTP semantics with the sans-io
//! [`erly_port_info`] codec.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_port_info_tokio::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     Item, PortInfoTokioClient,
//! };
//! use erly_symbols::NodeName;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("inspector@127.0.0.1")?,
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1")?;
//! let client = PortInfoTokioClient::connect(
//!     &local,
//!     &peer,
//!     "cookie",
//!     &ConnectOptions::default(),
//! )
//! .await?;
//!
//! for port in client.ports().await? {
//!     let name = client.info_item(port, Item::Name).await?;
//!     eprintln!("{name:?}");
//! }
//! let _ = client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! `info` returns a typed `PortDead` error if its port has closed.
//! `info_item` returns `None` for a closed port. Public query futures
//! are cancellation-state-safe: dropping one leaves the shared driver
//! usable, although an already-sent peer request may still finish.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::PortInfoTokioClient;
pub use error::PortInfoTokioClientError;

pub use erly_erldist::{AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_port_info::{
    Item, Locking, PortInfo, PortInfoError, PortInfoItem, RpcEnvelope, TermDescription,
    encode_port_info_call_all, encode_port_info_call_item, encode_ports_call,
    parse_port_info_item_reply, parse_port_info_reply, parse_ports_reply,
};
pub use erly_rpc::{Rpc, ZeroCreation};
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};
pub use erly_symbols::{NodeName, Port};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `SpawnNotNegotiated(_)` can name the type without adding `erly-rpc` as a
// direct dep.
pub use erly_rpc::SpawnNotNegotiated;
