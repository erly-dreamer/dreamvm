//! Async tokio client for OTP `sys` queries and mutations.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and calls
//! `sys` BIFs with typed results. Each method is an `async fn` driven over a
//! tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_sys_tokio::{
//!     SysTokioClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//! };
//! use erly_sys::name_local;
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
//! let name = name_local(Atom::known("code_server"));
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
//! This crate mirrors `erly-sys-blocking` method-for-method. The difference
//! is runtime: the blocking client owns a thread and blocks on each call;
//! this client drives the same codec ([`erly_sys`]) over a tokio task and
//! awaits each call. Use this when your application is already tokio-based
//! and you want non-blocking BEAM introspection.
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
//! [`erly_sys`] so you do not need a separate dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-sys-blocking` - blocking sibling with the same API.
//! - `erly-sys` - the sans-io codec shared by both clients.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public async
//! methods are cancellation-safe: dropping the future leaves the client state
//! consistent, though a cancellation mid-call may leave the peer with an
//! in-flight request that will eventually time out.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod client;
pub mod error;

pub use client::SysTokioClient;
pub use error::SysTokioClientError;

// Re-export the sans-io sibling's public surface so tokio-client callers do
// not need a second dep just to name the codec types. Per ADR 0017's
// API-stability commitment.
//
// `DateTime` is here because it is the type of `Statistics::start_time`
// and `Statistics::current_time`: without it a caller cannot name a
// field of the `StatisticsReply` this crate hands back.
pub use erly_sys::{
    DateTime, LogFlag, LogReply, RpcEnvelope, Statistics, StatisticsFlag, StatisticsReply,
    SysError, SysState, SysStatus, SysTimeout, TermDescription, TraceFlag, encode_change_code_call,
    encode_change_code_with_timeout_call, encode_get_log_call, encode_get_state_call,
    encode_get_state_with_timeout_call, encode_get_status_call,
    encode_get_status_with_timeout_call, encode_log_call, encode_log_with_timeout_call,
    encode_no_debug_call, encode_no_debug_with_timeout_call, encode_remove_call,
    encode_remove_with_timeout_call, encode_resume_call, encode_resume_with_timeout_call,
    encode_statistics_call, encode_statistics_with_timeout_call, encode_suspend_call,
    encode_suspend_with_timeout_call, encode_terminate_call, encode_terminate_with_timeout_call,
    encode_trace_call, encode_trace_with_timeout_call, name_local, name_pid,
    parse_change_code_reply, parse_get_log_reply, parse_get_state_reply, parse_get_status_reply,
    parse_log_reply, parse_no_debug_reply, parse_remove_reply, parse_resume_reply,
    parse_statistics_reply, parse_suspend_reply, parse_terminate_reply, parse_trace_reply,
};

// Re-export upstream dist / connection types callers compose with.
pub use erly_erldist::{AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_rpc::{Rpc, ZeroCreation};
pub use erly_symbols::{Atom, NodeName};

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `SpawnNotNegotiated(_)` can name the type without adding `erly-rpc` as a
// direct dep.
pub use erly_rpc::SpawnNotNegotiated;
