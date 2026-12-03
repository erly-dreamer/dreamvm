//! Blocking client for OTP's call-time profiler (`eprof`).
//!
//! Connects to a remote BEAM node over the Erlang distribution
//! protocol and drives the profiling lifecycle with typed replies.
//! Owns the dist connection; each method is a synchronous round-trip.
//! `EprofClient::sample` runs a complete measurement window in one
//! call; the fine-grained controls cover interactive or longer
//! sessions.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_inspect::eprof::blocking::{
//!     ConnectOptions, DFlags, EprofClient, EprofPattern, EprofScope,
//!     HandshakeIdentity, HandshakeRole,
//! };
//! use erly_symbols::{Atom, NodeName};
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut client = EprofClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! // Sample: profile the `rex` registered process while it serves rpc
//! // traffic. `rex` is the registered name of the rpc gen_server; its
//! // functions live in the `rpc` module, so the pattern filters on
//! // `rpc` (the registered name is not a module). The report lists
//! // `rpc` calls served during the window; drive some rpc traffic from
//! // another client to collect rows.
//! let analysis = client.sample(
//!     &EprofScope::Named(vec![Atom::known("rex")]),
//!     &EprofPattern::module(Atom::known("rpc")),
//!     Duration::from_millis(200),
//! ).unwrap();
//! let (total_calls, total_us) = analysis.totals();
//! println!("total calls: {total_calls}, total time: {total_us}us");
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! `eprof` is Erlang/OTP's call-time profiler. It instruments the
//! runtime with `erlang:trace_pattern(_, _, [call_time])` and
//! accumulates per-function call counts and accrued time, then formats
//! the result as a text table via `eprof:analyze/1,2`. This crate
//! drives the full lifecycle over a dist connection: it starts the
//! gen_server, installs traces on a rootset of processes, opens a
//! measurement window, stops tracing, runs `analyze`, reads the
//! resulting text back over RPC, and parses it locally via
//! [`erly_trace::eprof::parse`] into typed rows.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent
//! of driving `eprof:start/0`, `eprof:log/1`, `eprof:start_profiling/2`,
//! `eprof:stop_profiling/0`, and `eprof:analyze/2` from an Erlang shell
//! over `rpc:call/4`, except the analysis comes back as an
//! [`EprofAnalysis`] value rather than text on stdout.
//!
//! ## Main entry points
//!
//! - `EprofClient` (feature `blocking`) - the client handle. Construct
//!   via `EprofClient::connect` (standalone TCP) or
//!   `EprofClient::with_adapter` (pre-existing transport).
//! - `EprofClient::sample` - the one-call measurement window.
//! - Fine-grained controls: `EprofClient::start`, `EprofClient::log`,
//!   `EprofClient::start_profiling`, `EprofClient::stop_profiling`,
//!   `EprofClient::analyze`, `EprofClient::analyze_procs`,
//!   `EprofClient::stop`.
//! - [`EprofScope`] / [`EprofPattern`] - the rootset and trace-pattern
//!   arguments to `start_profiling`.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`EprofAnalysis`], [`EprofProcess`], [`EprofRow`],
//! etc.) are re-exported so you do not need a separate `erly-eprof`
//! dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-eprof` - the sans-io parser for `eprof:analyze` text output.
//!   Use directly if you already have the analysis text and only need
//!   to parse it.
//! - `erly-eprof-tokio` - async sibling with the same API shape.
//!
//! ## Runtime stance
//!
//! Blocking. The client owns a TCP connection; each method call blocks
//! until the reply arrives or the configured timeout expires.
//! `EprofClient` is not `Clone`; share it via `Arc<Mutex<>>` if
//! multiple callers need access.
//!
//! `stop_profiling`'s collection sweep visits every loaded module on
//! the peer (`trace_info` per MFA, whatever the pattern was), and
//! `analyze` formats the collected table; both use a longer per-call
//! deadline (`ANALYZE_RPC_TIMEOUT`, 30s) than the other calls. Use
//! the `_with_timeout` variants on nodes with thousands of loaded
//! modules.
#[cfg(feature = "blocking")]
mod client;
#[cfg(feature = "blocking")]
mod error;
mod scope;
mod wire;

#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::Adapter;
#[cfg(feature = "blocking")]
pub use client::{ANALYZE_RPC_TIMEOUT, EprofClient};
#[cfg(feature = "blocking")]
pub use error::EprofClientError;
pub use scope::{EprofPattern, EprofScope, PatternArity, PatternPart, pattern_prefix_violation};

// Re-export erly-eprof public types so callers get the full typed
// output without needing a direct dep on erly-eprof.
pub use crate::deps::erly_eprof::{
    EprofAnalysis, EprofError, EprofMode, EprofPid, EprofProcess, EprofRow, EprofTotalRow,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::ConnectOptions;

// Re-export the term, identity, and rpc-marker types carried by public
// fields, variants, and signatures (`EprofScope::Pids`,
// `SetProcessTraceFailed { failed_pid }`, `BadRpc { reason }`,
// `UnexpectedReply { term }`, `probe` -> `Atom`, `SpawnNotNegotiated`,
// `ZeroCreation`) so callers need no direct `erly-etf` / `erly-symbols` /
// `erly-dist` dependency.
pub use crate::deps::erly_rpc::{SpawnNotNegotiated, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::{Atom, Mfa, Pid};

// The connection machinery a caller composes with, plus the file error
// `EprofClientError::FileRead` carries: `DistConnection` is
// `EprofClient`'s default adapter, `with_adapter` takes an `Rpc`, and
// `connect` a `NodeName`.
#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::{DistBlockingError, DistConnection};
pub use crate::deps::erly_rpc::Rpc;
pub use crate::file::FileError;
pub use erly_symbols::NodeName;

/// Internal encoding helpers and probe seams, exposed for tests only.
///
/// Production callers should not depend on this module: shape and
/// signatures may change without notice.
#[doc(hidden)]
pub mod _internals {
    #[cfg(feature = "blocking")]
    pub use crate::deps::erly_rpc_blocking::DEFAULT_RPC_TIMEOUT;
    pub use crate::eprof::blocking::wire::{
        RpcEnvelope, encode_analyze_call, encode_analyze_procs_call, encode_delete_file_call,
        encode_eprof_start_call, encode_eprof_stop_call, encode_erlang_processes_call,
        encode_log_call, encode_sleep_call, encode_start_profiling_call,
        encode_start_profiling_pids_call, encode_stop_profiling_call,
    };
    // file:read_file/1 encoder now lives in erly-file; re-exported here so
    // wire_encoding tests continue to reach it via _internals without
    // knowing which crate owns it.
    pub use crate::file::encode_read_file_call;

    /// Compute the per-call timeout for the `timer:sleep/1` leg of `sample`.
    pub fn sample_sleep_timeout(duration: std::time::Duration) -> std::time::Duration {
        std::time::Duration::from_secs(5).saturating_add(duration)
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
