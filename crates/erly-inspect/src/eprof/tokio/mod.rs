//! Async tokio client for OTP call-time profiling via `eprof`.
//!
//! The async counterpart of `erly-eprof-blocking`. It wraps the same
//! eprof lifecycle as the blocking sibling; each method is an `async fn`
//! driven over a tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_inspect::eprof::tokio::{
//!     ConnectOptions, DFlags, EprofPattern, EprofScope, EprofTokioClient,
//!     HandshakeIdentity, HandshakeRole,
//! };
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
//! let client = EprofTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).await?;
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
//! ).await?;
//! let (total_calls, total_us) = analysis.totals();
//! println!("total calls: {total_calls}, total time: {total_us}us");
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! `eprof` is Erlang/OTP's call-time profiler. It instruments the
//! runtime with `erlang:trace_pattern(_, _, [call_time])` and
//! accumulates per-function call counts and accrued time, then formats
//! the result as a text table via `eprof:analyze/1,2`. This crate
//! drives the full profiling lifecycle over an async dist connection:
//! start the gen_server, install traces on a rootset of processes,
//! open a measurement window, stop tracing, run `analyze`, read the
//! resulting text back over RPC, and parse it locally via
//! [`erly_trace::eprof::parse`] into typed rows.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! driving `eprof:start/0`, `eprof:log/1`, `eprof:start_profiling/2`,
//! `eprof:stop_profiling/0`, and `eprof:analyze/2` from an Erlang shell
//! over `rpc:call/4`, except each step is `async` and the analysis comes
//! back as an [`EprofAnalysis`] value parsed from the report file that
//! `eprof:log/1` adds alongside the peer's ordinary output (peer stdout
//! keeps flowing; the file is not a redirection of it).
//!
//! ## Main entry points
//!
//! - [`EprofTokioClient`] - the async client handle. Construct via
//!   [`EprofTokioClient::connect`] (standalone TCP) or
//!   [`EprofTokioClient::with_adapter`] (pre-existing transport).
//! - [`EprofTokioClient::sample`] - the one-call measurement window.
//! - Fine-grained controls: [`EprofTokioClient::start`],
//!   [`EprofTokioClient::log`], [`EprofTokioClient::start_profiling`],
//!   [`EprofTokioClient::stop_profiling`], [`EprofTokioClient::analyze`],
//!   [`EprofTokioClient::analyze_procs`], [`EprofTokioClient::stop`].
//! - [`EprofScope`] / [`EprofPattern`] - the rootset and trace-pattern
//!   arguments to `start_profiling`.
//! - `close` - async shutdown.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`EprofAnalysis`], [`EprofProcess`], [`EprofRow`],
//! etc.) are re-exported so you do not need a separate `erly-eprof`
//! dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-eprof-blocking` - blocking sibling with the same API shape.
//! - `erly-eprof` - the sans-io parser for `eprof:analyze` text output.
//!   Use directly if you already have the analysis text and only need
//!   to parse it.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public
//! async methods are cancellation-safe: dropping the future leaves the
//! client state consistent, though a cancellation mid-call may leave
//! the peer-side eprof gen_server with an in-flight request that will
//! eventually time out.
//!
//! `stop_profiling`'s collection sweep visits every loaded module on
//! the peer (`trace_info` per MFA, whatever the pattern was), and
//! `analyze` formats the collected table; both use a longer per-call
//! deadline ([`ANALYZE_RPC_TIMEOUT`], 30s) than the other calls. Use
//! the `_with_timeout` variants on nodes with thousands of loaded
//! modules.
mod client;
mod error;

pub use crate::deps::erly_erldist::AsyncAdapter;
pub use client::{ANALYZE_RPC_TIMEOUT, EprofTokioClient};
pub use error::EprofTokioClientError;

// Re-export EprofScope and EprofPattern from the blocking sibling so
// callers need only one dep for the live client and its argument
// vocabulary.
pub use crate::eprof::blocking::{EprofPattern, EprofScope, PatternArity, PatternPart};

// Re-export erly-eprof public types so callers get the full typed
// output without needing a direct dep on erly-eprof.
pub use crate::deps::erly_eprof::{
    EprofAnalysis, EprofError, EprofMode, EprofPid, EprofProcess, EprofRow, EprofTotalRow,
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

// `probe` returns `Atom` and `SetProcessTraceFailed { failed_pid }`
// carries `Pid`; re-export both so callers need no direct `erly-symbols`
// dependency.
pub use erly_symbols::{Atom, Mfa, Pid};

// The connection machinery a caller composes with, plus the file error
// `EprofTokioClientError::FileRead` carries.
pub use crate::deps::erly_erldist_tokio::DistTokioError;
pub use crate::deps::erly_rpc::Rpc;
pub use crate::file::FileError;
pub use erly_symbols::NodeName;
