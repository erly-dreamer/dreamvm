//! Drive BEAM native-path code coverage from Rust over a tokio connection:
//! install instrumentation on a peer, snapshot counters, reset, and tear down
//! cleanly.
//!
//! The async counterpart of `erly_inspect::cover::blocking`. Wraps OTP 27+'s
//! JIT-level coverage BIFs -- `code:coverage_support/0`,
//! `code:set_coverage_mode/1`, `code:get_coverage/2`,
//! `code:reset_coverage/1` -- and exposes them as an async session driven
//! over a tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::cover::tokio::{
//!     ConnectOptions, CoverConfig, CoverPath, CoverTokioClient, CoverageMode,
//!     DFlags, HandshakeIdentity, HandshakeRole,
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
//! let mut client = CoverTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).await?;
//!
//! client.begin(CoverConfig {
//!     path: CoverPath::Auto,
//!     mode: CoverageMode::Function,
//!     ..CoverConfig::default()
//! }).await?;
//!
//! let snapshot = client.snapshot().await?;
//! for module in &snapshot.modules {
//!     eprintln!("{}: {} functions", module.module.as_str(), module.functions.len());
//! }
//!
//! client.end().await?;
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! OTP 27+ can flip a flag in the VM and read per-function or per-line
//! coverage counters back via `code:get_coverage/2`, without recompiling
//! any module. This is the **native** coverage path: cheap to install,
//! scoped to `Function`, `FunctionCounters`, `Line`, and `LineCounters`
//! granularity. This crate exposes that surface as an async session.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! driving `code:set_coverage_mode` from inside a GenServer, except the
//! counters come back as typed [`CoverageSnapshot`] values and the
//! peer-side cleanup (setting the peer's coverage mode to `none` so
//! subsequent code loads are not instrumented) runs on
//! [`CoverTokioClient::end`]; [`CoverTokioClient::close`] only shuts
//! down the RPC driver and performs no peer coverage cleanup.
//!
//! ## Main entry points
//!
//! - [`CoverTokioClient`] - the async client handle. Construct via
//!   [`CoverTokioClient::connect`] (standalone TCP) or
//!   [`CoverTokioClient::with_adapter`] (pre-existing transport, e.g. TLS
//!   or a shared connection).
//! - **Lifecycle** (all `async`): [`begin`] probes capability and installs
//!   coverage mode; [`snapshot`] reads counters without resetting; [`reset`]
//!   zeroes counters in place; [`snapshot_and_reset`] does both; [`end`]
//!   takes a final snapshot and sets the peer's coverage mode to `none`.
//! - [`between`] - convenience wrapper for the common "what executed during
//!   this async closure?" pattern; runs `begin -> closure -> end` and
//!   returns the closure result plus the final snapshot.
//! - [`coverage_support`] - standalone probe for `code:coverage_support/0`.
//!
//! The coverage data model ([`CoverageSnapshot`] and its sub-types) is
//! re-exported from `erly_inspect::cover::blocking`, which in turn re-exports
//! it from `erly-trace` (`erly_trace::cover`). Renderers and analyzers can
//! depend on `erly-trace` directly without pulling in the live stack.
//!
//! ## Related modules and crates
//!
//! - `erly_inspect::cover::blocking` - blocking sibling. Same native-path
//!   surface, plus the form-patch path (OTP 26+, Elixir modules, `Branch` mode).
//! - `erly-trace` (`cover` feature) - the sans-io `.coverdata` codec and data
//!   model shared by both clients.
//!
//! ## Runtime stance and limitations
//!
//! Tokio. The client spawns a per-peer driver task and is `Send`: no
//! lifetime parameters, no `Rc`/`RefCell`. All public async methods are
//! cancellation-safe; dropping the future leaves the client state
//! consistent, though a cancellation mid-`end` may leave the peer with
//! coverage mode still active until the next session or a peer restart.
//!
//! Only the native path is implemented. The form-patch path and the
//! multi-peer `ClusterCoverSession` fan-out are not wired through this
//! async client; requesting [`CoverPath::FormPatch`] (or a [`CoverPath::Auto`]
//! that resolves to it, e.g. `Branch` mode) returns
//! [`CoverTokioClientError::FormPatchDeferred`]. Use
//! `erly_inspect::cover::blocking` for form-patch coverage today.
//!
//! [`begin`]: CoverTokioClient::begin
//! [`snapshot`]: CoverTokioClient::snapshot
//! [`reset`]: CoverTokioClient::reset
//! [`snapshot_and_reset`]: CoverTokioClient::snapshot_and_reset
//! [`end`]: CoverTokioClient::end
//! [`between`]: CoverTokioClient::between
//! [`coverage_support`]: CoverTokioClient::coverage_support
mod client;
mod error;

pub use client::CoverTokioClient;
pub use error::CoverTokioClientError;

// Re-export the shared types so callers don't need separate imports from
// `erly_inspect::cover::blocking` or `erly-trace`.
pub use crate::cover::blocking::{
    AnchorPolicy, BranchCoverage, BranchKind, BranchLabel, ClauseCoverage, CoverConfig, CoverPath,
    CoverageMode, CoverageSnapshot, FunctionCoverage, LineCoverage, ModuleCoverage, ModuleFilter,
    TermDescription,
};

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-dist`
// as a direct dep.
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export dist / connection types callers compose with, matching the
// blocking sibling's pattern.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use crate::deps::erly_erldist_tokio::ConnectOptions;

// Re-export Term and the rpc identity types that appear in public error
// variants so callers can name them without adding direct deps.
// TermDescription is already re-exported via `crate::cover::blocking` above.
pub use crate::deps::erly_rpc::{SpawnNotNegotiated, ZeroCreation};
pub use erly_etf::Term;

// `CoverTokioClientError::NotCovered { module }` and its siblings carry
// `Atom`; re-export it so callers need no direct `erly-symbols` dep.
pub use erly_symbols::Atom;

// The adapter bound on `CoverTokioClient`, the RPC handle `with_adapter`
// takes, the peer name `connect` takes, and the dist error
// `CoverTokioClientError::Connect` carries.
pub use crate::deps::erly_erldist::AsyncAdapter;
pub use crate::deps::erly_erldist_tokio::DistTokioError;
pub use crate::deps::erly_rpc::Rpc;
pub use erly_symbols::NodeName;
