//! `dreamvm-bif-erlang`: hand-written BIFs from the `erlang:` module.
//!
//! ## What this crate is
//!
//! Native Rust implementations of the 16 `erlang:` BIFs exercised by the
//! factorial run path: integer arithmetic, integer comparison, two type-test
//! guards, and the three exception-raising BIFs.
//!
//! v0.1 is hand-written to avoid the `#[bif]` proc-macro from
//! `dreamvm-bif-macro` becoming a critical-path v0.1 dependency. The
//! hand-written shape mirrors exactly what the macro will generate at v0.2,
//! so the rewrite is a mechanical search-and-replace. Per ADR 0003, all BIFs
//! from v0.2 onward are written via `#[bif]`; the v0.1 set is the explicit
//! exception documented in `docs/crates/dreamvm-bif-erlang.md`.
//!
//! ## Dispatch model (v0.1)
//!
//! BIFs are registered in [`BIF_REGISTRY`], a static `&[BifEntry]`. At VM
//! startup, [`BifTable::new`] walks the registry and builds a [`HashMap`]
//! keyed by `(module, function, arity)` MFA. The returned [`BifRef`] is an
//! index into the registry; it is stable within a VM instance but re-resolved
//! on restart. At v0.2 this hand-rolled dispatch is replaced by
//! `inventory`-based registration from the `#[bif]` macro; the [`BifRef`]
//! shape is unchanged.
//!
//! ## Reduction-cost annotation (v0.1)
//!
//! Each [`BifEntry`] carries a `cost: u32` field. v0.1 values:
//! - Arithmetic BIFs (`+/2`, `-/2`, `*/2`, `div/2`, `rem/2`): `cost = 2`.
//! - Comparison, type-test, exception-raising: `cost = 1`.
//!
//! At v0.1, the cost is **metadata only** -- no scheduler exists yet to
//! deduct it. The interpreter (B5 chunk) will deduct `cost` from
//! `process.fcalls` before the BIF body runs, using the same field layout.
//! At v0.2, the `#[bif(cost = N)]` attribute annotation takes over and the
//! cost is applied inside the macro-generated dispatch wrapper.
//!
//! ## BIF function signature
//!
//! Each BIF body has the shape:
//!
//! ```text
//! fn(args: &[Term], interner: &dyn AtomInterner) -> Result<Term, Exception>
//! ```
//!
//! The `interner` parameter is needed by any BIF that produces atom-valued
//! exception reasons (e.g. `badarg`, `badarith`). The interpreter (B5) holds
//! the `AtomTable` and passes it through as `&dyn AtomInterner` at dispatch
//! time. v0.2's `#[bif]` macro-generated wrapper retains the same shape.
//!
//! ## Layer
//!
//! Layer 6 (see ADR 0001 and `crates/xtask/src/main.rs::layer_map`). Depends
//! on `dreamvm-term` (layer 4) and `dreamvm-error` (layer 5). Does not depend
//! on `dreamvm-interp`; the dependency flows the other way.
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
mod interner;
mod type_tests;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
