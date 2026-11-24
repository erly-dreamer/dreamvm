//! Async tokio client for OTP's call-count profiling API (`cprof`).
//!
//! Drive a controlled measurement window against a remote BEAM node:
//! call [`CprofTokioClient::sample`] to start breakpoints, sleep on the
//! remote, analyse, and stop in a single round-trip sequence, returning
//! a typed [`CprofAnalysis`]. For longer profiling passes, use the
//! fine-grained [`CprofTokioClient::start`], [`CprofTokioClient::analyse`],
//! [`CprofTokioClient::stop`], and [`CprofTokioClient::restart`] controls
//! directly.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_cprof_tokio::{
//!     ConnectOptions, CprofTokioClient, CprofScope, DFlags, HandshakeIdentity,
//!     HandshakeRole,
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
//! let client = CprofTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).await?;
//!
//! // Sample: start, sleep 200ms on remote, analyse, stop.
//! let analysis = client.sample(
//!     &CprofScope::All,
//!     Duration::from_millis(200),
//! ).await?;
//! println!("total calls: {}", analysis.total_call_count());
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! `cprof` is OTP's call-count profiler. It instruments selected modules
//! or functions with cheap breakpoints that count calls and returns the
//! counts on demand. Unlike `fprof` or `eprof` it adds near-zero overhead
//! and does not capture timing, so it suits "which functions are called
//! most often" workloads rather than "where is time spent."
//!
//! This crate is the async sibling of [`erly_cprof_blocking`]; both wrap
//! the same codec and differ only in runtime. Use this crate when your
//! application is already tokio-based and you want non-blocking profiling
//! calls. If you are coming from the BEAM side: this is like calling
//! `rpc:call/4` from inside a GenServer, where the caller's process is
//! free to handle other messages while the RPC is in flight.
//!
//! ## Main entry points
//!
//! - [`CprofTokioClient`] - the async client handle. Construct via
//!   [`CprofTokioClient::connect`] (standalone TCP) or
//!   [`CprofTokioClient::with_adapter`] (pre-existing transport).
//! - [`CprofTokioClient::sample`] - one-shot measurement window: start,
//!   remote sleep, analyse, stop.
//! - Fine-grained controls (all `async`): [`CprofTokioClient::start`],
//!   [`CprofTokioClient::pause`], [`CprofTokioClient::analyse`],
//!   [`CprofTokioClient::analyse_limit`],
//!   [`CprofTokioClient::analyse_module`], [`CprofTokioClient::stop`],
//!   [`CprofTokioClient::restart`].
//! - `close` - async shutdown.
//!
//! The typed reply types ([`CprofAnalysis`], [`CprofModule`],
//! [`CprofFunction`]) are re-exported from `erly-cprof` so callers do
//! not need a separate dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-cprof-blocking` - blocking sibling with the same API.
//! - `erly-cprof` - the sans-io codec shared by both clients.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public async
//! methods are cancellation-safe: dropping the future leaves the client
//! state consistent. A cancellation mid-`sample` may leave the remote
//! `cprof` with breakpoints still installed; callers who need guaranteed
//! cleanup should let the future run to completion or follow up with an
//! explicit [`CprofTokioClient::stop`].

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::CprofTokioClient;
pub use erly_dist::AsyncAdapter;
pub use error::CprofTokioClientError;

// Re-export CprofScope from the blocking sibling so callers need only
// one dep for the live client and its argument vocabulary.
pub use erly_cprof_blocking::{CprofScope, WireEncodeError};

// Re-export erly-cprof public types so callers get the full typed
// output without needing a direct dep on erly-cprof.
pub use erly_trace::cprof::{CprofAnalysis, CprofError, CprofFunction, CprofModule};

// Re-export upstream dist / connection types callers compose with.
pub use erly_dist::tokio::ConnectOptions;
pub use erly_dist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_dist::tokio::rpc::{ClosedReason, ShutdownResult};

// Re-export the term, identity, and rpc-marker types carried by public
// fields and error variants (`BadRpc { reason }`, `UnexpectedReply
// { term }`, `CprofError::Etf`, `CprofScope::Module`,
// `CprofFunction::mfa`, `SpawnNotNegotiated`, `ZeroCreation`) so callers
// pattern-matching them need no direct `erly-etf` / `erly-symbols` /
// `erly-rpc` dependency.
pub use erly_dist::rpc::{SpawnNotNegotiated, ZeroCreation};
pub use erly_etf::{DecodeError, Term};
pub use erly_symbols::{Atom, Mfa};

// The connection machinery a caller composes with: `with_adapter` takes
// an `Rpc`, `connect` a `NodeName`, and
// `CprofTokioClientError::Connect` carries the dist error.
pub use erly_dist::rpc::Rpc;
pub use erly_dist::tokio::DistTokioError;
pub use erly_symbols::NodeName;
