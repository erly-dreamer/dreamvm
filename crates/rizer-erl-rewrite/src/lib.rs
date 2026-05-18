//! Erlang abstract-format AST rewriter framework.
//!
//! Takes a [`rizer_erl_ast::Module`] and produces a new `Module`
//! shaped by a sequence of [`Pass`]es. Pure functions over typed AST
//! values; sans-io.
//!
//! See `docs/crates/rizer-erl-rewrite.md` for scope, performance budget,
//! test strategy, and the open questions whose resolution will be
//! reflected in the type bodies below.
//!
//! Layer 3 per ADR 0001; sans-io per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod desugar;
mod error;
mod instrument;
mod pass;
mod renumber;
mod uninstrument;
mod walk;

pub use desugar::DesugarBooleanOps;
pub use error::RewriteError;
pub use instrument::{BumpArgsTemplate, BumpCall, Instrument, InstrumentContext, InstrumentSite};
pub use pass::{Pass, run_passes};
pub use renumber::{BranchEntry, BranchLabel, BranchMap, RenumberForBranches, RenumberStrategy};
pub use uninstrument::Uninstrument;
