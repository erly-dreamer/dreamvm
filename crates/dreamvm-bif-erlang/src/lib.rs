//! `dreamvm-bif-erlang`: `erlang:` module BIFs, v0.2.
//!
//! ## What this crate is
//!
//! Native Rust implementations of the 18 `erlang:` BIFs exercised by the
//! factorial run path: integer arithmetic, integer comparison, two type-test
//! guards, and the three exception-raising BIFs.
//!
//! v0.2: all BIF bodies are written via `#[dreamvm_bif_macro::bif]` (ADR 0003).
//! The macro generates:
//! - `<name>_inner(arg1, ...) -> Result<Term, Exception>` -- the raw body.
//! - `<name>_cost(&arg1, ...) -> u32` -- the cost function.
//! - `<name>_bif<P, Proc>(process: &mut Proc, args: &[Term]) -> Term` -- the
//!   per-pool generic wrapper (P: SchedulingPolicy, Proc: BifProcess).
//!
//! The [`BIF_REGISTRY`] stores thin per-arity shims over the `_inner`
//! functions. The `_bif` wrappers are available for direct use by callers
//! with a concrete `Proc` type.
//!
//! ## Dispatch model (v0.2)
//!
//! BIFs are registered in [`BIF_REGISTRY`], a static `&[BifEntry]`. At VM
//! startup, [`BifTable::new`] walks the registry and builds a [`HashMap`]
//! keyed by `(module, function, arity)` MFA. The returned [`BifRef`] is an
//! index into the registry; it is stable within a VM instance but re-resolved
//! on restart.
//!
//! ## Layer
//!
//! Layer 6 (see ADR 0001 and `crates/xtask/src/main.rs::layer_map`). Depends
//! on `dreamvm-bif-traits` (layer 5), `dreamvm-term` (layer 4), and
//! `dreamvm-error` (layer 5). Does not depend on `dreamvm-interp`; the
//! dependency flows the other way.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure function calls; no I/O, no async, no `tokio`. Per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod arith;
mod cmp;
mod dispatch;
mod exc;
pub mod process;
mod type_tests;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
pub use process::{
    PROCESS_BIF_REGISTRY, ProcessBifEntry, ProcessBifFn, ProcessBifTable, SELF_COST, SEND_COST,
    SPAWN_COST,
};
