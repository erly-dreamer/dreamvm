//! Blocking client for the OTP `fprof` trace and profile lifecycle.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and
//! drives `fprof:trace/1` (start, stop) and `fprof:profile/0,1` with
//! typed results. Owns the dist connection; each method is a
//! synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_inspect::fprof::blocking::{
//!     ConnectOptions, DFlags, FprofClient, FprofProcs, HandshakeIdentity, HandshakeRole,
//! };
//! use erly_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut client = FprofClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! // One-call sample: trace all processes for 200ms, then profile the
//! // trace file. The file is written on the remote node's filesystem.
//! client.sample("myapp.trace", &FprofProcs::All, Duration::from_millis(200))
//!     .unwrap();
//!
//! // Fine-grained: start trace (wallclock timestamps), run workload,
//! // stop, profile.
//! client.trace_start("myapp2.trace", &FprofProcs::All, false).unwrap();
//! // ... trigger work on the remote node ...
//! client.trace_stop().unwrap();
//! client.profile_file("myapp2.trace").unwrap();
//!
//! client.close();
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
//! locally with [`erly_trace::fprof::open`] or [`erly_trace::fprof::parse`]. This
//! crate does not transfer file contents.
//!
//! ## Main entry points
//!
//! - `FprofClient` (feature `blocking`) - the client handle. Construct
//!   via `FprofClient::connect` (standalone) or
//!   `FprofClient::with_adapter` (pre-existing transport).
//! - `FprofClient::sample` - one-call trace window plus profile. The
//!   ergonomic entry point for the common profiling pattern.
//! - **Fine-grained controls**: `FprofClient::trace_start`,
//!   `FprofClient::trace_stop`, `FprofClient::profile`,
//!   `FprofClient::profile_file`.
//! - **Server lifecycle**: `FprofClient::start` (returns a
//!   [`FprofStartOutcome`]) and `FprofClient::stop` (clears the fprof
//!   server's raw profile data between sessions).
//! - [`FprofProcs`] - selects which processes the trace covers.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! ## Related crates
//!
//! - `erly-fprof` - the sans-io trace-file parser. Use it to decode the
//!   trace file once you have retrieved it from the remote node.
//! - `erly-fprof-tokio` - async tokio sibling with the same API shape.
//!
//! ## Runtime stance
//!
//! Blocking. The client drives its dist connection synchronously on
//! the calling thread; each method call blocks until the reply arrives
//! or the configured timeout expires. `FprofClient` is not `Clone`;
//! share it via `Arc<Mutex<>>` if multiple callers need access. The
//! default per-call timeout (`FPROF_RPC_TIMEOUT`) is 30s to cover the
//! profile step, which reads potentially large trace files on the
//! remote node.
#[cfg(feature = "blocking")]
mod client;
#[cfg(feature = "blocking")]
mod error;
mod procs;
mod wire;

#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::Adapter;
#[cfg(feature = "blocking")]
pub use client::{FPROF_RPC_TIMEOUT, FprofClient};
#[cfg(feature = "blocking")]
pub use error::FprofClientError;
pub use procs::{FprofProcs, FprofServerIdentity, FprofStartOutcome};

// Re-export erly-fprof public types so callers get the full typed
// output without needing a direct dep on erly-fprof.
pub use crate::deps::erly_fprof::{
    FprofError, FprofEvent, FprofMfaArgs, FprofProfile, GcKind, Mfa,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::ConnectOptions;

// Re-export identity types that appear in public variant fields and
// method return types (`probe` -> `Atom`) so callers can name them
// without adding a direct dep on erly-symbols.
pub use erly_symbols::{Atom, Pid};

// Re-export the term and rpc-marker types carried by public error
// variants (`BadRpc { reason }`, `UnexpectedReply { term }`,
// `FprofError::Etf`, `SpawnNotNegotiated`, `ZeroCreation`) so callers
// need no direct `erly-etf` / `erly-dist` dependency.
pub use crate::deps::erly_rpc::{SpawnNotNegotiated, ZeroCreation};
pub use erly_etf::{DecodeError, Term};

// The connection machinery a caller composes with: `DistConnection` is
// `FprofClient`'s default adapter, `with_adapter` takes an `Rpc`,
// `connect` a `NodeName`, and `FprofClientError::Connect` carries the
// dist error.
#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::{DistBlockingError, DistConnection};
pub use crate::deps::erly_rpc::Rpc;
pub use erly_symbols::NodeName;

/// Internal encoding helpers and probe seams, exposed for tests only.
///
/// Production callers should not depend on this module: shape and
/// signatures may change without notice.
#[doc(hidden)]
pub mod _internals {
    #[cfg(feature = "blocking")]
    pub use crate::fprof::blocking::client::{
        DEFAULT_TRACE_FILE, FPROF_RPC_TIMEOUT, bootstrap_default_gleader,
    };
    pub use crate::fprof::blocking::procs::FprofProcs;
    pub use crate::fprof::blocking::wire::{
        RpcEnvelope, encode_profile0_call, encode_profile1_call, encode_sleep_call,
        encode_start_call, encode_stop_call, encode_trace_start_call, encode_trace_stop_call,
    };

    /// Compute the per-call timeout for the `timer:sleep/1` leg of `sample`.
    pub fn sample_sleep_timeout(duration: std::time::Duration) -> std::time::Duration {
        std::time::Duration::from_secs(30).saturating_add(duration)
    }

    /// Convert a `Duration` to milliseconds, rounding up so any non-zero
    /// duration produces a non-zero ms value.
    pub fn duration_to_ms(d: std::time::Duration) -> u64 {
        let ms_u128 = d.as_nanos().div_ceil(1_000_000);
        if ms_u128 > u64::MAX as u128 {
            u64::MAX
        } else {
            ms_u128 as u64
        }
    }
}
