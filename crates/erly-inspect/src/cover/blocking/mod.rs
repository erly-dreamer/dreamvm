//! Drive BEAM code coverage from Rust: install instrumentation on a peer,
//! snapshot counters, reset, and tear down cleanly.
//!
//! The crate wraps OTP's coverage BIFs and a source-rewriting form-patch
//! pipeline behind a single session handle, so a Rust tool can ask "what code
//! ran on this node?" and get typed coverage data back without hand-assembling
//! RPC envelopes or managing peer-side cleanup.
//!
//! ## Quick start
//!
//! The session borrows a caller-owned transport (`Rpc` plus an
//! `Adapter`), so the caller is responsible for opening it first.
//! `CoverSession::begin` is generic over the adapter, so any
//! `erly_dist::Adapter` (blocking TCP, TLS, a pool worker, ...) plugs in.
//!
//! ```no_run
//! use erly_inspect::cover::blocking::{
//!     CoverClientError, CoverConfig, CoverPath, CoverageMode, CoverSession,
//! };
//! use erly_dist::Adapter;
//! use erly_dist::rpc::{LocalCaller, Rpc};
//! use erly_symbols::NodeName;
//! use std::num::NonZeroU32;
//! use std::time::Duration;
//!
//! fn run<A: Adapter>(rpc: &mut Rpc, adapter: &mut A) -> Result<(), CoverClientError> {
//!     let timeout = Duration::from_secs(5);
//!     let config = CoverConfig {
//!         path: CoverPath::Auto,
//!         mode: CoverageMode::Function,
//!         ..CoverConfig::default()
//!     };
//!
//!     let mut session = CoverSession::begin(rpc, adapter, config, timeout)?;
//!     let snapshot = session.snapshot(timeout)?;
//!     for module in &snapshot.modules {
//!         eprintln!("{}: {} functions", module.module.as_str(), module.functions.len());
//!     }
//!     session.end(timeout)?;
//!     Ok(())
//! }
//!
//! // Construct the transport the same way you would for any other dist client:
//! // a LocalCaller carrying the EPMD-negotiated node name + creation, plus an
//! // Adapter opened against the peer (e.g. erly_dist::blocking::DistConnection).
//! # fn _wire(rpc: &mut Rpc) {
//! let _local = LocalCaller::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     NonZeroU32::new(1).unwrap(),
//! );
//! // let mut rpc = Rpc::new(_local, true);
//! // let mut adapter: DistConnection = DistConnection::connect(...);
//! // run(&mut rpc, &mut adapter)
//! # }
//! ```
//!
//! ## Background
//!
//! OTP ships two ways to measure which code ran. The **native** path (OTP 27+)
//! flips a flag in the VM and reads per-function or per-line counters back via
//! `code:get_coverage/2`; no module is recompiled, so it is cheap but limited
//! to `Function`, `FunctionCounters`, `Line`, and `LineCounters` granularity.
//! The **form-patch** path works on OTP 26+ and Elixir modules: it reads a
//! module's debug-info forms, inserts `counters:add` calls via the
//! `erly-syntax` (`erl_rewrite`) `Instrument` pass, recompiles, and hot-loads the
//! instrumented module through an `erly_companion` helper on the peer. It also
//! covers `Branch` mode, which the native path has no hook for.
//!
//! [`CoverPath::Auto`] probes `code:coverage_support/0` and prefers native when
//! it is available, falling back to form-patch when the peer is older, the
//! requested mode needs it (e.g. `Branch`), or native line coverage is
//! unavailable.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! driving `cover`/`code:set_coverage_mode` from a script, except the counters
//! come back as typed [`CoverageSnapshot`] values and peer-side cleanup
//! (uncovering modules, dropping counter arrays) runs on `end()` or
//! best-effort on `Drop`.
//!
//! ## Main entry points
//!
//! - [`CoverSession`] - a single-peer session. Construct via
//!   [`CoverSession::begin`], which borrows a caller-owned `Rpc` and
//!   `Adapter`, resolves the path, installs the anchor, and instruments the
//!   filtered module set.
//! - [`ClusterCoverSession`] - the cluster-wide variant; fans the same
//!   lifecycle out over every healthy peer in a `Pool`.
//! - [`CoverageWatcher`] - interval-driven snapshots from a [`CoverSession`].
//! - [`CoverConfig`] - path, mode, anchor policy, and module filter.
//! - [`CoverClientError`] - the error surface; `BadRpc`, `NotCovered`, and
//!   `UnexpectedReply` carry the offending term for diagnostics.
//!
//! The coverage data model ([`CoverageSnapshot`] and its sub-types) is re-
//! exported from `erly_trace::cover` so renderers and analyzers can consume
//! it without pulling in the live stack.
//!
//! ## Related modules and crates
//!
//! - `erly_inspect::cover::tokio` - the async sibling. Same session shape,
//!   driven over a tokio adapter.
//! - `erly-trace` (`cover` feature) - the coverage data model shared by the
//!   live clients and offline renderers, plus a read-only parser for
//!   `.coverdata` files exported by OTP's `cover:export`. Use it to read
//!   previously captured coverage instead of driving a live session.
//!
//! ## Runtime stance and limitations
//!
//! Blocking. The session does not own a transport: it borrows an `Rpc` and an
//! `Adapter` for its lifetime, so the caller retains ownership and can reuse
//! them after `end()` completes. Each method call blocks until the reply
//! arrives or the configured timeout expires.
//!
//! The form-patch path needs the `erly_companion` helper loaded on the peer to
//! compile and hot-load instrumented modules; the native path needs OTP 27+.
//! Set [`CoverConfig::companion_required_for_form_patch`] to fail fast when the
//! companion is absent rather than discovering it mid-instrumentation.
//!
//! Form-patch coverage of a module belongs to one session at a time on a peer:
//! a second session that tries to cover it gets
//! [`CoverClientError::AlreadyCovered`], and reset and teardown never touch
//! another session's counters. Teardown reloads the module's object file from
//! the peer's code path, so a module whose loaded code differs from that file
//! (for example one hot-loaded with `code:load_binary/3`) is refused with
//! [`CoverClientError::LoadedCodeDiffers`] instead of being replaced by
//! different code at the end. In `Line` and `LineCounters` modes, a line
//! reached through several instrumented sites reports the sum of their
//! counts, saturating at `u64::MAX`.
#[cfg(feature = "blocking")]
mod cluster;
mod error;
#[cfg(feature = "blocking")]
mod form_patch;
mod native;
mod path;
#[cfg(feature = "blocking")]
mod recipe;
#[cfg(feature = "blocking")]
mod session;
mod types;

#[cfg(feature = "blocking")]
pub use cluster::ClusterCoverSession;
pub use error::{CoverClientError, TermDescription};
#[cfg(feature = "blocking")]
pub use recipe::CoverageWatcher;
#[cfg(feature = "blocking")]
pub use session::CoverSession;

// Re-export the term, identity, and rpc-marker types carried by public
// error variants (`InstrumentationFailed { module }`, `AlreadyCovered`,
// `NotCovered`, `BadRpc { reason }`, `SpawnNotNegotiated`) so callers
// need no direct `erly-etf` / `erly-symbols` / `erly-dist` dependency.
pub use crate::deps::erly_rpc::SpawnNotNegotiated;
pub use erly_etf::Term;
pub use erly_symbols::Atom;

// The adapter bound on `CoverSession`, the RPC handle its recipes take,
// and the cluster-survey vocabulary `ClusterCoverSession` is built over:
// `begin` takes a `Pool` and a `LocalCaller`, `survey` hands back a
// `FleetResult`, and `CoverClientError::ActionCountOverflow` carries the
// anchor's overflow marker.
pub use crate::anchor::ActionCountOverflow;
pub use crate::cluster::fanout::FleetResult;
#[cfg(feature = "blocking")]
pub use crate::deps::erly_dist_pool_blocking::Pool;
pub use crate::deps::erly_erldist::Adapter;
pub use crate::deps::erly_rpc::{LocalCaller, Rpc};
pub use types::{
    AnchorPolicy, BranchCoverage, BranchKind, BranchLabel, ClauseCoverage, CoverConfig, CoverPath,
    CoverageMode, CoverageSnapshot, FunctionCoverage, LineCoverage, ModuleCoverage, ModuleFilter,
};

/// Semi-public internals for `erly_inspect::cover::tokio` to reuse native-path parse
/// helpers without duplicating them.
///
/// Production callers should not depend on this module: shape and signatures
/// may change without notice.
#[doc(hidden)]
pub mod _internals {
    pub mod native {
        pub use crate::cover::blocking::native::{
            args_coverage_support, args_get_coverage, args_reset_coverage, args_set_coverage_mode,
            args_set_coverage_mode_none, is_instrumentation_invariant_skip, is_stdlib_module,
            parse_coverage_support, parse_get_coverage, parse_loaded_modules, parse_reset_coverage,
            parse_set_coverage_mode,
        };
    }
    pub mod path {
        pub use crate::cover::blocking::path::resolve_path;
    }
}
