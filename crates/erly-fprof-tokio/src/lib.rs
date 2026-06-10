//! Async tokio client for OTP's fprof trace lifecycle.
//!
//! A tool builder calls [`FprofTokioClient::sample`] to run a controlled
//! trace window -- start tracing, sleep remotely, stop tracing, profile
//! the trace file -- in one async call; or uses the fine-grained
//! [`FprofTokioClient::trace_start`] / [`FprofTokioClient::trace_stop`] /
//! [`FprofTokioClient::profile_file`] controls for multi-step profiling passes.
//!
//! The async counterpart of `erly-fprof-blocking`. Wire encoding is shared
//! via `erly-fprof-blocking::_internals`; only the drive loop differs
//! (`AsyncClient` from `erly-rpc-tokio` instead of `BlockingClient`).
//!
//! The gleader bootstrap runs at `connect` time before the `AsyncClient` driver
//! task is spawned: `erlang:whereis(user)` is issued directly against the raw
//! async adapter, and the returned pid is installed on the `Rpc` state machine.
//! See [`FprofTokioClient`] struct-level doc for the rationale.
//!
//! See `docs/crates/erly-fprof-tokio.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-erldist-tokio` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_fprof_tokio::{
//!     ConnectOptions, DFlags, FprofProcs, FprofTokioClient, HandshakeIdentity, HandshakeRole,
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
pub use erly_erldist::AsyncAdapter;
pub use error::FprofTokioClientError;

// Re-export FprofProcs and FprofServerIdentity from the blocking sibling
// so consumers need only one dep for the live client, its argument
// vocabulary, and the error-variant payload types.
pub use erly_fprof_blocking::{FprofProcs, FprofServerIdentity};

// Re-export erly-fprof public types so consumers get the full typed
// output without needing a direct dep on erly-fprof.
pub use erly_fprof::{FprofError, FprofEvent, FprofMfa, FprofMfaArgs, FprofProfile, GcKind};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::ConnectOptions;

// Re-export identity types that appear in public error variant fields so
// consumers can name them without adding a direct dep on erly-symbols.
pub use erly_symbols::Pid;

// Re-export `ShutdownResult` and `ClosedReason` so consumers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};

/// Internal helpers, exposed for tests only.
#[doc(hidden)]
pub mod _internals {
    pub use crate::client::{
        DEFAULT_TRACE_FILE, FPROF_RPC_TIMEOUT, bootstrap_gleader_on_rpc, fprof_sample_sleep_timeout,
    };
}
