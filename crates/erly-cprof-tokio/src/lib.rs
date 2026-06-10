//! Async tokio wrapper over OTP's call-count profiling API.
//!
//! A tool builder calls [`CprofTokioClient::sample`] to run a controlled
//! measurement window -- start breakpoints, sleep remotely, analyse,
//! stop -- and get back a [`CprofAnalysis`] value; or uses the
//! fine-grained [`CprofTokioClient::start`] / [`CprofTokioClient::analyse`] /
//! [`CprofTokioClient::stop`] / [`CprofTokioClient::restart`] controls for
//! longer profiling passes.
//!
//! The async counterpart of `erly-cprof-blocking`. Wire encoding is
//! shared via `erly-cprof-blocking::_internals`; only the drive loop
//! differs (`AsyncClient` instead of `BlockingClient`).
//!
//! See `docs/crates/erly-cprof-tokio.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-erldist-tokio` (also layer 5) per ADR 0009.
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
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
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

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::CprofTokioClient;
pub use erly_erldist::AsyncAdapter;
pub use error::CprofTokioClientError;

// Re-export CprofScope from the blocking sibling so consumers need only
// one dep for the live client and its argument vocabulary.
pub use erly_cprof_blocking::{CprofScope, WireEncodeError};

// Re-export erly-cprof public types so consumers get the full typed
// output without needing a direct dep on erly-cprof.
pub use erly_cprof::{CprofAnalysis, CprofError, CprofFunction, CprofMfa, CprofModule};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::ConnectOptions;

// Re-export `ShutdownResult` and `ClosedReason` so consumers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export Term so consumers pattern-matching on BadRpc { reason } or
// UnexpectedReply { term } variants do not need a direct erly-etf dep.
pub use erly_etf::Term;
