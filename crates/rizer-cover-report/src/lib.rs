//! Coverage report renderer for the rizer toolbox.
//!
//! Consumes typed coverage data from [`rizer_cover`] (on-disk
//! `.coverdata`) or [`rizer_cover_types`] (the live `CoverageSnapshot`
//! model, produced by `rizer-cover-blocking`) and renders the standard report
//! formats a tool builder expects to hand to CI, a coverage service, or a
//! human. Note it depends on the snapshot *model*, not the live client, so
//! a coverdata-only consumer does not pull in the dist / RPC stack.
//!
//! ## Entry points
//!
//! Build the input-agnostic model with one of the three adapter constructors
//! on [`CoverageReport`], then pass it to any renderer:
//!
//! - [`to_lcov`] -- lcov tracefile (`geninfo(1)` format).
//! - [`to_cobertura`] -- Cobertura XML (`coverage-04.dtd`).
//! - [`to_coveralls`] -- Coveralls JSON API (`source_files`).
//! - [`to_html`] -- self-contained HTML summary.
//!
//! ## Why no differential oracle
//!
//! lcov, Cobertura, and Coveralls are non-OTP tool-interchange formats;
//! OTP emits none of them and there is no reference implementation to
//! differential against. ADR 0008 is therefore not applicable. Correctness
//! is validated by golden-file tests over real coverage inputs plus
//! round-trip validity checks. See `docs/crates/rizer-cover-report.md`.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Sans-io, no async,
//! no salsa. Pure functions over typed inputs.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod cobertura;
mod coveralls;
mod html;
mod lcov;
pub mod model;

pub use cobertura::to_cobertura;
pub use coveralls::to_coveralls;
pub use html::to_html;
pub use lcov::to_lcov;
pub use model::{BranchCount, CoverageReport, FileCoverage, FunctionCount, LineCount};
pub use rizer_cover_types::{BranchKind, CoverPath, CoverageMode};
