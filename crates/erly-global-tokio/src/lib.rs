//! Async tokio client for OTP `global` name-registry queries.
//!
//! The async counterpart of `erly-global-blocking`. Wraps the same
//! sans-io codec ([`erly_global`]) and exposes the same typed API,
//! but each method is `async fn` driven over a tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_global_tokio::{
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

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod error;

pub use client::GlobalClient;
pub use error::GlobalClientError;

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `GlobalClientError::SpawnNotNegotiated` can name the type without
// adding `erly-rpc` as a direct dep.
pub use erly_rpc::SpawnNotNegotiated;

// Re-export the sans-io sibling's public surface so async-client callers
// do not need a second dep just to name `GlobalError`, `RpcEnvelope`,
// `LockId`, `LockRetries`, or the encode/decode functions. Per ADR 0017's
// API-stability
// commitment.
pub use erly_global::{
    GlobalError, LockId, LockRetries, RpcEnvelope, encode_del_lock_call,
    encode_del_lock_nodes_call, encode_disconnect_call, encode_info_call,
    encode_re_register_name_call, encode_register_name_call, encode_registered_names_call,
    encode_set_lock_call, encode_set_lock_nodes_call, encode_set_lock_retries_call,
    encode_sync_call, encode_sync_nodes_call, encode_unregister_name_call,
    encode_whereis_name_call, parse_del_lock_reply, parse_disconnect_reply, parse_info_reply,
    parse_re_register_name_reply, parse_register_name_reply, parse_registered_names_reply,
    parse_set_lock_reply, parse_sync_reply, parse_unregister_name_reply, parse_whereis_name_reply,
};

// Re-export dist / connection types callers compose with, matching the
// blocking sibling's pattern.
pub use erly_erldist::{AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_rpc::{Rpc, ZeroCreation};
pub use erly_symbols::{NodeName, Pid};
