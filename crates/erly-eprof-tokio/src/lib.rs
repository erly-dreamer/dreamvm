//! Async tokio wrapper over OTP's call-time profiling API.
//!
//! A tool builder calls [`EprofTokioClient::sample`] to run a controlled
//! measurement window -- start the gen_server, log to file,
//! start_profiling, sleep remotely, stop_profiling, analyze, read
//! the file, parse -- and get back an [`EprofAnalysis`] value; or
//! uses the fine-grained [`EprofTokioClient::start`] /
//! [`EprofTokioClient::start_profiling`] /
//! [`EprofTokioClient::stop_profiling`] /
//! [`EprofTokioClient::analyze`] / [`EprofTokioClient::stop`] controls
//! for longer profiling passes.
//!
//! The async counterpart of `erly-eprof-blocking`. Wire encoding is
//! shared via `erly-eprof-blocking::_internals`; only the drive loop
//! differs (`AsyncClient` instead of `BlockingClient`).
//!
//! At connect time, `EprofTokioClient::connect` bootstraps the default
//! group leader via `erlang:whereis(user)`. This is mandatory for
//! correct operation: eprof's gen_server inherits the rex worker's
//! group leader, and without a real group leader, `io:format/2` calls
//! inside the gen_server block forever on the dead synthesised pid.
//! See `docs/upstream-footguns.md` for the full rationale.
//!
//! See `docs/crates/erly-eprof-tokio.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-erldist-tokio` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_eprof_tokio::{
//!     ConnectOptions, EprofPattern, EprofScope, EprofTokioClient,
//!     DFlags, HandshakeIdentity, HandshakeRole,
//! };
//! use erly_symbols::{Atom, NodeName};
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
//! let client = EprofTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).await?;
//!
//! // Sample: start gen_server, log to file, start_profiling rex with a
//! // module-restricted pattern, sleep 200ms, stop_profiling, analyze.
//! let rex = Atom::from_utf8(b"rex").unwrap();
//! let analysis = client.sample(
//!     &EprofScope::Named(vec![rex.clone()]),
//!     &EprofPattern::module(rex),
//!     Duration::from_millis(200),
//! ).await?;
//! let (total_calls, total_us) = analysis.totals();
//! println!("total calls: {total_calls}, total time: {total_us}us");
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::{ANALYZE_RPC_TIMEOUT, EprofTokioClient};
pub use erly_erldist::AsyncAdapter;
pub use error::EprofTokioClientError;

// Re-export EprofScope and EprofPattern from the blocking sibling so
// consumers need only one dep for the live client and its argument
// vocabulary.
pub use erly_eprof_blocking::{EprofPattern, EprofScope, PatternArity, PatternPart};

// Re-export erly-eprof public types so consumers get the full typed
// output without needing a direct dep on erly-eprof.
pub use erly_eprof::{
    EprofAnalysis, EprofError, EprofMfa, EprofMode, EprofPid, EprofProcess, EprofRow, EprofTotalRow,
};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::ConnectOptions;

// Re-export `ShutdownResult` and `ClosedReason` so consumers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};
