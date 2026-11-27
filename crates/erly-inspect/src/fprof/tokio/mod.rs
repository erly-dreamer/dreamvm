//! Async tokio client for OTP's `fprof` trace and profile lifecycle.
//!
//! Drive `fprof:trace/1` (start, stop) and `fprof:profile/0,1` against a
//! remote BEAM node from a tokio application. The async counterpart of
//! `erly-fprof-blocking`; method-for-method the same surface, but each
//! call is `async fn` driven over a tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_inspect::fprof::tokio::{
//!     ConnectOptions, DFlags, FprofProcs, FprofTokioClient, HandshakeIdentity, HandshakeRole,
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
//! let client = FprofTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).await?;
//!
//! // Sample: trace all processes for 200ms, then profile the trace file.
//! // The file is written on the remote node's filesystem.
//! client
//!     .sample("myapp.trace", &FprofProcs::All, Duration::from_millis(200))
//!     .await?;
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! `fprof` is OTP's function-call profiler. It records a trace of calls
//! (which process, which function, how long), then collates the trace
//! into a call-tree summary of accrued time. The two stages are separate
//! RPC calls: a *trace* stage that writes a trace file on the remote
//! node's filesystem, and a *profile* stage that reads the file back and
//! builds the analysis tables in the fprof server's ETS.
//!
//! The trace file stays on the remote node. Retrieve it out of band
//! (NFS, scp, or another file-transfer mechanism), then decode it
//! locally with `erly_trace::fprof::open` or `erly_trace::fprof::parse`. This crate
//! does not transfer file contents.
//!
//! If you are coming from the BEAM side: this is like calling
//! `rpc:call/4` from inside a GenServer, where the caller's process is
//! free to handle other messages while the RPC is in flight.
//!
//! ## Main entry points
//!
//! - [`FprofTokioClient`] - the async client handle. Construct via
//!   [`FprofTokioClient::connect`] (standalone) or
//!   [`FprofTokioClient::with_adapter`] (pre-existing transport).
//! - [`FprofTokioClient::sample`] - one-call trace window plus profile.
//!   The ergonomic entry point for the common profiling pattern.
//! - **Fine-grained controls**: [`FprofTokioClient::trace_start`],
//!   [`FprofTokioClient::trace_stop`], [`FprofTokioClient::profile`],
//!   [`FprofTokioClient::profile_file`].
//! - **Server lifecycle**: [`FprofTokioClient::start`] (returns a
//!   [`FprofStartOutcome`]) and [`FprofTokioClient::stop`] (clears the
//!   fprof server's raw profile data between sessions).
//! - [`FprofProcs`] - selects which processes the trace covers.
//! - `close` - async shutdown.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! ## Related crates
//!
//! - `erly-fprof-blocking` - blocking sibling with the same API.
//! - `erly-fprof` - the sans-io trace-file parser. Use it to decode the
//!   trace file once you have retrieved it from the remote node.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. Dropping any
//! in-flight future leaves the client state consistent. The per-call
//! timeout bounds only the local reply wait after the driver admitted
//! the request: OTP fprof does not time out an active trace on its own
//! (`fprof.erl:1644`), so an unconfirmed start that reached the peer
//! can remain active until stopped out of band. `sample` has a
//! two-part cancellation contract: dropped before its start request is
//! acknowledged, it issues no fallback `fprof:trace(stop)`, leaving the
//! unresolved start untouched rather than blindly stopping a node-wide
//! tracer that could belong to another caller; each *acknowledged*
//! sample gets one best-effort node-wide `fprof:trace(stop)` attempt
//! (a runtime-owned cleanup task when dropped before the stop leg, or
//! the already-started attempt finishing without a duplicate stop when
//! dropped during or after the stop leg), and `close()` awaits any
//! still-running stop task before shutting the driver down. Because
//! that cleanup targets the node-wide tracer, a caller about to start a
//! replacement trace should coordinate with the abandoned window. See
//! `sample`'s cancel-safety section for the precise guarantees. The
//! default per-call timeout is 30s to cover the profile step, which
//! reads potentially large trace files on the remote node.
mod client;
mod error;

pub use crate::deps::erly_erldist::AsyncAdapter;
pub use client::FprofTokioClient;
pub use error::FprofTokioClientError;

// Re-export FprofProcs, FprofServerIdentity, and FprofStartOutcome from
// the blocking sibling so callers need only one dep for the live client,
// its argument vocabulary, the error-variant payload types, and the
// `start()` outcome type.
pub use crate::fprof::blocking::{FprofProcs, FprofServerIdentity, FprofStartOutcome};

// Re-export erly-fprof public types so callers get the full typed
// output without needing a direct dep on erly-fprof.
pub use crate::deps::erly_fprof::{
    FprofError, FprofEvent, FprofMfaArgs, FprofProfile, GcKind, Mfa,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use crate::deps::erly_erldist_tokio::ConnectOptions;

// Re-export identity types that appear in public error variant fields
// and method return types (`probe` -> `Atom`) so callers can name them
// without adding a direct dep on erly-symbols.
pub use erly_symbols::{Atom, Pid};

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export Term and the rpc identity types that appear in public error
// variants so callers can name them without adding direct deps.
pub use crate::deps::erly_rpc::{SpawnNotNegotiated, ZeroCreation};
pub use erly_etf::Term;

// The connection machinery a caller composes with.
pub use crate::deps::erly_erldist_tokio::DistTokioError;
pub use crate::deps::erly_rpc::Rpc;
pub use erly_symbols::NodeName;

// `FprofError::Etf` carries `DecodeError`; the sibling re-exports match.
pub use erly_etf::DecodeError;

/// Internal helpers, exposed for tests only.
#[doc(hidden)]
pub mod _internals {
    pub use crate::fprof::tokio::client::{
        DEFAULT_TRACE_FILE, FPROF_RPC_TIMEOUT, bootstrap_gleader_on_rpc,
    };
}
