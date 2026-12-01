//! Async Tokio client for OTP port inspection.
//!
//! [`PortInfoTokioClient`] drives `erlang:ports/0` and
//! `erlang:port_info/1,2` over a Tokio distribution adapter. It shares
//! typed requests, replies, and OTP semantics with the sans-io
//! [`crate::port_info`] codec.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::port_info::tokio::{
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
mod client;
mod error;

pub use client::PortInfoTokioClient;
pub use error::PortInfoTokioClientError;

pub use crate::deps::erly_erldist::{
    AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo,
};
pub use crate::deps::erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};
pub use crate::port_info::{Item, Locking, PortInfo, PortInfoError, PortInfoItem, TermDescription};
pub use erly_etf::Term;
pub use erly_symbols::{NodeName, Port};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `SpawnNotNegotiated(_)` can name the type without adding `erly-dist` as a
// direct dep.
pub use crate::deps::erly_rpc::SpawnNotNegotiated;
