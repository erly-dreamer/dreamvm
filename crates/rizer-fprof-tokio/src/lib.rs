//! Async tokio client for OTP's fprof trace lifecycle.
//!
//! A tool builder calls [`FprofTokioClient::sample`] to run a controlled
//! trace window -- start tracing, sleep remotely, stop tracing, profile
//! the trace file -- in one async call; or uses the fine-grained
//! [`FprofTokioClient::trace_start`] / [`FprofTokioClient::trace_stop`] /
//! [`FprofTokioClient::profile_file`] controls for multi-step profiling passes.
//!
//! The async counterpart of `rizer-fprof-blocking`. Wire encoding is shared
//! via `rizer-fprof-blocking::_internals`; only the drive loop differs
//! (`AsyncClient` from `rizer-rpc-tokio` instead of `BlockingClient`).
//!
//! The gleader bootstrap runs at `connect` time before the `AsyncClient` driver
//! task is spawned: `erlang:whereis(user)` is issued directly against the raw
//! async adapter, and the returned pid is installed on the `Rpc` state machine.
//! See [`FprofTokioClient`] struct-level doc for the rationale.
//!
//! See `docs/crates/rizer-fprof-tokio.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-tokio` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use rizer_fprof_tokio::{
//!     ConnectOptions, DFlags, FprofProcs, FprofTokioClient, HandshakeIdentity, HandshakeRole,
//! };
//! use rizer_symbols::NodeName;
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let client = FprofTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).await?;
//!
//! // Sample: trace all processes for 200ms, then profile the trace file.
//! client.sample("myapp.trace", &FprofProcs::All, Duration::from_millis(200)).await?;
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::FprofTokioClient;
pub use error::FprofTokioClientError;
pub use rizer_erldist::AsyncAdapter;

// Re-export FprofProcs from the blocking sibling so consumers need only
// one dep for the live client and its argument vocabulary.
pub use rizer_fprof_blocking::FprofProcs;

// Re-export rizer-fprof public types so consumers get the full typed
// output without needing a direct dep on rizer-fprof.
pub use rizer_fprof::{FprofError, FprofEvent, FprofMfa, FprofMfaArgs, FprofProfile, GcKind};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_tokio::ConnectOptions;

/// Internal helpers, exposed for tests only.
#[doc(hidden)]
pub mod _internals {
    pub use crate::client::{DEFAULT_RPC_TIMEOUT, DEFAULT_TRACE_FILE, fprof_sample_sleep_timeout};
}
