//! `erly-cover-blocking` -- blocking runtime control plane for BEAM coverage.
//!
//! Points a Rust-side tool at a connected BEAM peer (or a pool of peers) and
//! asks "what code is executing right now?"; handles instrumentation install,
//! counter survey, lifecycle, and cleanup.
//!
//! Two instrumentation paths sit underneath the same [`CoverSession`] handle:
//!
//! - **Native path** (OTP 27+): wraps `code:set_coverage_mode/1`,
//!   `code:get_coverage/2`, `code:reset_coverage/1`, and
//!   `code:coverage_support/0` via `erly-rpc`. No module recompilation.
//!   Supports `Function`, `FunctionCounters`, `Line`, `LineCounters` modes.
//!
//! - **Form-patch path** (OTP 26+ / Elixir): reads `Dbgi` forms via
//!   `erly-beam-format` + `erly-erl-ast`, runs them through
//!   `erly-erl-rewrite`'s `Instrument` pass, recompiles via
//!   `compile:forms/2`, and hot-loads the instrumented module via the
//!   `erly_companion` helper. Supports all modes including `Branch`.
//!
//! [`CoverPath::Auto`] falls back to form-patch when native is unavailable or
//! the requested mode requires it (e.g. `Branch`, Elixir line coverage).
//!
//! **Chunk A / chunk B:** The native path is fully operational in this release.
//! The form-patch path is scaffolded; method bodies return
//! [`CoverClientError::FormPatchDeferred`] until chunk B lands the companion
//! extension and implements the rewrite + reload pipeline.
//!
//! Layer 7 per `crates/xtask/src/main.rs::layer_map`. Lifecycle-oriented
//! single crate per ADR 0017 "phase-9.5 crates whose value-add is lifecycle
//! stay single-crate." The BIF codec lives in `erly-cover` (sans-io); the
//! value-add here is composition + lifecycle.
//!
//! See `docs/crates/erly-cover-blocking.md` for scope, path selection logic,
//! behavioural guarantees, and design notes.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod cluster;
mod error;
mod form_patch;
mod native;
mod path;
mod recipe;
mod session;
mod types;

pub use cluster::ClusterCoverSession;
pub use error::{CoverClientError, TermDescription};
pub use recipe::CoverageWatcher;
pub use session::CoverSession;
pub use types::{
    AnchorPolicy, BranchCoverage, BranchKind, BranchLabel, ClauseCoverage, CoverConfig, CoverPath,
    CoverageMode, CoverageSnapshot, FunctionCoverage, LineCoverage, ModuleCoverage, ModuleFilter,
};

/// Semi-public internals for `erly-cover-tokio` to reuse native-path parse
/// helpers without duplicating them.
///
/// Production consumers should not depend on this module: shape and signatures
/// may change without notice.
#[doc(hidden)]
pub mod _internals {
    pub mod native {
        pub use crate::native::{
            args_coverage_support, args_get_coverage, args_reset_coverage, args_set_coverage_mode,
            args_set_coverage_mode_none, is_instrumentation_invariant_skip, is_stdlib_module,
            parse_coverage_support, parse_get_coverage, parse_loaded_modules, parse_reset_coverage,
            parse_set_coverage_mode,
        };
    }
    pub mod path {
        pub use crate::path::resolve_path;
    }
}
