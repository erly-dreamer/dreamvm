//! Async tokio client for OTP microstate accounting (`msacc`) snapshots.
//!
//! Connect to a BEAM node over the Erlang distribution protocol and call
//! `msacc:available/0`, `msacc:start/1`, and `msacc:stats/0` with typed
//! results. Each method is an async round-trip driven over a tokio dist
//! adapter; the client owns the background task.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_inspect::msacc::tokio::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole, MsaccTokioClient,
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
//! let client = MsaccTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).await?;
//!
//! if client.available().await? {
//!     let data = client.sample(Duration::from_millis(100)).await?;
//!     eprintln!("threads: {}", data.threads().len());
//!
//!     let snap = client.stats().await?;
//!     eprintln!("threads (snap): {}", snap.threads().len());
//! }
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! Microstate accounting (msacc) is an OTP feature that records, per
//! scheduler thread, how much time is spent in each low-level state
//! (allocation, garbage collection, port I/O, scheduler sleep, and so
//! on). `msacc:start(Tmo)` enables accounting, blocks the caller for
//! `Tmo` milliseconds, then disables it; `msacc:stats/0` returns the
//! counters accumulated so far as a list of per-thread maps. Useful for
//! profiling a BEAM workload from outside the VM.
//!
//! This crate is the async sibling in the msacc family. The sans-io
//! codec (`erly_trace::msacc`) owns the term-to-typed-value parser; this crate
//! owns the connection lifecycle and the request/reply round-trip. You
//! call [`MsaccTokioClient::connect`], await methods, and get typed
//! [`MsaccData`] values back without hand-assembling RPC envelopes.
//!
//! If you are coming from the BEAM side: this is like calling
//! `rpc:call(Node, msacc, start, [100])` followed by
//! `rpc:call(Node, msacc, stats, [])` from inside a GenServer, where the
//! caller's process is free to handle other messages while the RPC is in
//! flight, except the reply is typed ([`MsaccData`] rather than a raw
//! list of maps).
//!
//! ## Main entry points
//!
//! - [`MsaccTokioClient`] - the async client handle. Construct via
//!   [`MsaccTokioClient::connect`] (standalone) or
//!   [`MsaccTokioClient::with_adapter`] (pre-existing transport).
//! - `available` - probe whether the remote node has microstate
//!   accounting available.
//! - `sample(duration)` - run `msacc:start(duration)`, then read
//!   `msacc:stats/0`, and return the typed snapshot.
//! - `stats` - read the current counters without starting a window.
//! - `close` - async shutdown.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`MsaccData`], [`MsaccThread`], [`MsaccCounter`],
//! etc.) are re-exported so you do not need a separate `erly-msacc`
//! dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-msacc` - the sans-io codec that parses `msacc:stats/0` replies
//!   into typed values. Use directly if you drive your own transport.
//! - `erly-msacc-blocking` - blocking sibling with the same API shape.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public async
//! methods are cancellation-safe: dropping the future leaves the client
//! state consistent, though a cancellation mid-call may leave the peer
//! with an in-flight request that will eventually time out. For
//! `sample(duration)` the effective round-trip deadline is the configured
//! timeout plus `duration`, because the remote BIF blocks for that long.
mod client;
mod error;
mod wire;

pub use crate::deps::erly_erldist::AsyncAdapter;
pub use client::MsaccTokioClient;
pub use error::MsaccTokioClientError;

// Re-export erly-msacc public types so callers get the full typed
// output without needing a direct dep on erly-msacc.
pub use crate::deps::erly_msacc::{
    MsaccCounter, MsaccData, MsaccKind, MsaccState, MsaccThread, MsaccThreadType,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use crate::deps::erly_erldist_tokio::ConnectOptions;

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export Term and the rpc identity types that appear in public error
// variants so callers can name them without adding direct deps.
pub use crate::deps::erly_rpc::{SpawnNotNegotiated, ZeroCreation};
pub use erly_etf::Term;

// The connection machinery a caller composes with, plus the codec error
// `MsaccTokioClientError::Decode` sources.
pub use crate::deps::erly_erldist_tokio::DistTokioError;
pub use crate::deps::erly_msacc::MsaccError;
pub use crate::deps::erly_rpc::Rpc;
pub use erly_symbols::NodeName;

// `MsaccError::Etf` carries `DecodeError`; the sibling re-exports match.
pub use erly_etf::DecodeError;

/// Internal encoding helpers and probe seams, exposed for tests only.
///
/// Production callers should not depend on this module: shape and
/// signatures may change without notice.
#[doc(hidden)]
pub mod _internals {
    pub use crate::deps::erly_rpc_tokio::DEFAULT_RPC_TIMEOUT;
    pub use crate::msacc::tokio::client::{duration_to_ms, sample_start_timeout};
    pub use crate::msacc::tokio::wire::{
        RpcEnvelope, encode_available_call, encode_start_call, encode_stats_call,
    };
}
