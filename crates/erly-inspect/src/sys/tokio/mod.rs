//! Async tokio client for OTP `sys` queries and mutations.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and calls
//! `sys` module operations with typed results. Each method is an `async fn`
//! driven over a tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::sys::tokio::{
//!     SysTokioClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//! };
//! use erly_inspect::sys::name_local;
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
//! let mut client = SysTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).await?;
//!
//! // `kernel_sup` is a stock OTP gen_server implementing both `get_status`
//! // and `get_state` (special processes like `code_server` reject `get_state`).
//! let name = name_local(Atom::known("kernel_sup"));
//!
//! let status = client.get_status(name.clone()).await?;
//! eprintln!("module={} state={:?}", status.module.as_str(), status.sys_state);
//!
//! let state = client.get_state(name).await?;
//! eprintln!("state={state:?}");
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! This crate mirrors `crate::sys::blocking` method-for-method. The difference
//! is runtime: the blocking client drives the dist connection synchronously
//! on the calling thread; this client drives the same codec ([`crate::sys`])
//! over a tokio task and awaits each call. Use this when your application is
//! already tokio-based and you want non-blocking BEAM introspection.
//!
//! If you are coming from the BEAM side: this is like calling
//! `rpc:call(Node, sys, get_status, [Name])` from inside a GenServer, where
//! the caller's process is free to handle other messages while the RPC is in
//! flight, and the reply is typed (a [`SysStatus`] struct rather than a
//! nested proplist).
//!
//! ## Main entry points
//!
//! - [`SysTokioClient`] - the async client handle. Construct via
//!   [`SysTokioClient::connect`] (standalone) or
//!   [`SysTokioClient::with_adapter`] (pre-existing transport).
//! - **Query methods** (all `async`): `get_status`, `get_status_many`,
//!   `get_state`, `get_log`, `log`, `trace`, `trace_with_timeout`,
//!   `statistics`.
//! - **Mutation methods** (all `async`): `suspend`, `resume`, `terminate`,
//!   `no_debug`, `change_code`, `remove`.
//! - `close` - async shutdown.
//!
//! The codec types ([`SysStatus`], [`Statistics`], etc.) are re-exported from
//! [`crate::sys`] so you do not need a separate dependency for the common cases.
//!
//! ## Related modules
//!
//! - `erly_inspect::sys::blocking` - blocking sibling with the same API.
//! - [`crate::sys`] - the sans-io codec shared by both clients.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public async
//! methods are cancellation-safe: dropping the future leaves the client state
//! consistent, though a cancellation mid-call may leave the peer with an
//! in-flight request that will eventually time out.
pub mod client;
pub mod error;

pub use client::SysTokioClient;
pub use error::SysTokioClientError;

// Re-export the sans-io sibling's typed shapes so tokio-client callers do
// not need a second dep just to name the codec types. Per ADR 0017's
// API-stability commitment. The codec's `encode_*` / `parse_*` functions
// and the `name_local` / `name_pid` term builders are not forwarded:
// reaching for them means using the `crate::sys` codec module
// deliberately.
//
// `DateTime` is here because it is the type of `Statistics::start_time`
// and `Statistics::current_time`: without it a caller cannot name a
// field of the `StatisticsReply` this crate hands back.
pub use crate::sys::{
    DateTime, LogFlag, LogReply, Statistics, StatisticsFlag, StatisticsReply, SysError, SysState,
    SysStatus, SysTimeout, TermDescription, TraceFlag,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{
    AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo,
};
pub use crate::deps::erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName};

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-dist`
// as a direct dep.
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `SpawnNotNegotiated(_)` can name the type without adding `erly-dist` as a
// direct dep.
pub use crate::deps::erly_rpc::SpawnNotNegotiated;
