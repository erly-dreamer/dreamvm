//! Async tokio client for OTP `global` name-registry queries.
//!
//! The async counterpart of `erly-global-blocking`. Wraps the same
//! sans-io codec ([`crate::global`]) and exposes the same typed API,
//! but each method is `async fn` driven over a tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::global::tokio::{
//!     ConnectOptions, DFlags, GlobalClient, HandshakeIdentity, HandshakeRole,
//! };
//! use erly_etf::Term;
//! use erly_symbols::{Atom, NodeName};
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
//! let mut client = GlobalClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).await?;
//!
//! let names = client.registered_names().await?;
//! for name in &names {
//!     eprintln!("name: {name:?}");
//! }
//!
//! let name = Term::Atom(Atom::known("my_server"));
//! if let Some(pid) = client.whereis_name(name).await? {
//!     eprintln!("pid: {pid:?}");
//! }
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! This crate mirrors `erly-global-blocking` method-for-method.
//! The difference is runtime: the blocking client owns a thread and
//! blocks on each call; this client drives the same codec over a tokio
//! task and awaits each call. Use this when your application is already
//! tokio-based and you want non-blocking `global` introspection.
//!
//! If you are coming from the BEAM side: this is like calling
//! `rpc:call/4` from inside a GenServer, where the caller's process is
//! free to handle other messages while the RPC is in flight.
//!
//! ## Main entry points
//!
//! - [`GlobalClient`] - the async client handle. Construct via
//!   [`GlobalClient::connect`] (standalone) or
//!   [`GlobalClient::with_adapter`] (pre-existing transport).
//! - **Query methods** (all `async`): `registered_names`, `whereis_name`,
//!   `info`.
//! - **Mutation methods** (all `async`): `register_name`, `unregister_name`,
//!   `re_register_name`, `set_lock` / `set_lock_nodes` /
//!   `set_lock_retries`, `del_lock` / `del_lock_nodes`, `sync` /
//!   `sync_nodes`, `disconnect`.
//! - `close` - async shutdown.
//!
//! ## Related crates
//!
//! - `erly-global-blocking` - blocking sibling with the same API.
//! - `erly-global` - the sans-io codec shared by both clients.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public
//! async methods are cancellation-safe: dropping the future leaves the
//! client state consistent, though a cancellation mid-call may leave
//! the peer-side `global` registry with an in-flight request that will
//! eventually time out.
pub mod client;
pub mod error;

pub use client::GlobalClient;
pub use error::GlobalClientError;

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `GlobalClientError::SpawnNotNegotiated` can name the type without
// adding `erly-rpc` as a direct dep.
pub use crate::deps::erly_rpc::SpawnNotNegotiated;

// Re-export the sans-io sibling's typed shapes so async-client callers
// do not need a second dep just to name `GlobalError`, `LockId`, or
// `LockRetries`. Per ADR 0017's API-stability commitment. The codec's
// `encode_*` / `parse_*` functions are not forwarded: driving the codec by
// hand means taking the `erly-global` dependency deliberately.
pub use crate::global::{GlobalError, LockId, LockRetries};

// Re-export dist / connection types callers compose with, matching the
// blocking sibling's pattern.
pub use crate::deps::erly_erldist::{
    AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo,
};
pub use crate::deps::erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::{NodeName, Pid};
