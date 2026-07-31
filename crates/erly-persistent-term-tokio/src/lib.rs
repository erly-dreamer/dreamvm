//! Async tokio client for querying OTP `persistent_term` state.
//!
//! The async counterpart of `erly-persistent-term-blocking`. Wraps the same
//! sans-io codec ([`erly_persistent_term`]) and exposes the same typed API,
//! but each method is `async fn` driven over a tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_persistent_term_tokio::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     PersistentTermTokioClient,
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
//! let client = PersistentTermTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).await?;
//!
//! let info = client.info().await?;
//! eprintln!("count={} memory={}", info.count, info.memory);
//!
//! for (key, _value) in client.get_all().await? {
//!     eprintln!("key: {:?}", key);
//! }
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! This crate mirrors `erly-persistent-term-blocking` method-for-method.
//! The difference is runtime: the blocking client owns a thread and blocks
//! on each call; this client drives the same codec over a tokio task and
//! awaits each call. Use this when your application is already tokio-based
//! and you want non-blocking access to `persistent_term`.
//!
//! If you are coming from the BEAM side: this is like calling
//! `rpc:call/4` from inside a GenServer, where the caller's process is
//! free to handle other messages while the RPC is in flight.
//!
//! ## Main entry points
//!
//! - [`PersistentTermTokioClient`] - the async client handle. Construct via
//!   [`PersistentTermTokioClient::connect`] (standalone) or
//!   [`PersistentTermTokioClient::with_adapter`] (pre-existing transport).
//! - **Query methods** (all `async`): `get_all`, `get`, `get_with_default`,
//!   `info`.
//! - **Mutation methods** (all `async`): `put`, `put_new`, `erase`.
//! - `close` - async shutdown.
//!
//! The codec types are re-exported from [`erly_persistent_term`] so you do
//! not need a separate dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-persistent-term-blocking` - blocking sibling with the same API.
//! - `erly-persistent-term` - the sans-io codec shared by both clients.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public async
//! methods are cancellation-safe: dropping the future leaves the client
//! state consistent, though a cancellation mid-call may leave the peer-side
//! node with an in-flight request that will eventually time out.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod error;

pub use client::PersistentTermTokioClient;
pub use error::PersistentTermTokioClientError;

// Re-export the sans-io sibling's public surface so tokio-client callers
// do not need a second dep just to name the codec types. Per ADR 0017's
// API-stability commitment.
pub use erly_persistent_term::{
    PersistentTermError, PersistentTermInfo, RpcEnvelope, encode_erase_call, encode_get_all_call,
    encode_get_call, encode_get_default_call, encode_info_call, encode_put_call,
    encode_put_new_call, parse_erase_reply, parse_get_all_reply, parse_get_default_reply,
    parse_get_reply, parse_info_reply, parse_put_new_reply, parse_put_reply,
};

// Re-export upstream dist / connection types callers compose with.
pub use erly_erldist::{AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_rpc::{Rpc, ZeroCreation};
pub use erly_symbols::NodeName;

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `PersistentTermTokioClientError::SpawnNotNegotiated` can name the type without
// adding `erly-rpc` as a direct dep.
pub use erly_rpc::SpawnNotNegotiated;
