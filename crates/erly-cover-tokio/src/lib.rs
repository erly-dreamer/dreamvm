//! `erly-cover-tokio` -- async tokio client for BEAM native-path coverage.
//!
//! Points a Rust-side tool at a connected BEAM peer and asks "what code is
//! executing right now?" via async I/O. The native path wraps OTP 27+'s
//! JIT-level coverage BIFs -- `code:coverage_support/0`,
//! `code:set_coverage_mode/1`, `code:get_coverage/2`,
//! `code:reset_coverage/1` -- via `erly-rpc-tokio`.
//!
//! **v0.1 scope:** the native-path single-peer async session only.
//! The form-patch path and `ClusterCoverSession` multi-peer fan-out are
//! deferred. See `docs/crates/erly-cover-tokio.md` for the deferred triggers.
//!
//! Layer 7 per `crates/xtask/src/main.rs::layer_map`. Lifecycle-oriented
//! single crate per ADR 0017 "phase-9.5 crates whose value-add is lifecycle
//! stay single-crate." The BIF codec lives in `erly-cover` (sans-io); the
//! blocking sibling is `erly-cover-blocking`. This crate is the async half
//! of the `erly-cover` capability triplet (ADR 0029).
//!
//! See `docs/crates/erly-cover-tokio.md` for scope, behavioural guarantees,
//! path selection logic, and design notes.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::CoverTokioClient;
pub use error::CoverTokioClientError;

// Re-export the shared types so this crate's consumers don't need a separate
// dep on erly-cover-blocking or erly-cover-types.
pub use erly_cover_blocking::{
    AnchorPolicy, BranchCoverage, BranchKind, BranchLabel, ClauseCoverage, CoverConfig, CoverPath,
    CoverageMode, CoverageSnapshot, FunctionCoverage, LineCoverage, ModuleCoverage, ModuleFilter,
    TermDescription,
};

// Re-export `ShutdownResult` and `ClosedReason` so consumers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};
