//! `dreamvm-bif-lists`: `lists:*` BIF set on the `#[bif]` macro.
//!
//! ## What this crate is
//!
//! Native Rust implementations of the `lists:` module BIFs on the
//! `#[bif]` macro (ADR 0003). Covers the load-bearing subset for OTP
//! behaviours + Phoenix-readiness survey.
//!
//! v0.3: 38 pure, non-higher-order BIFs.
//! v0.4 A4: 11 higher-order BIFs (`map/2`, `filter/2`, `foldl/3`,
//! `foldr/3`, `foreach/2`, `any/2`, `all/2`, `takewhile/2`,
//! `dropwhile/2`, `partition/2`, `flatmap/2`) that call user-supplied
//! `Fun` terms via `BifProcess::apply_fun`.
//!
//! ## Higher-order functions -- all dropped at v0.5
//!
//! The 11 lists:* HO intercepts (`map/2`, `filter/2`, `foldl/3`,
//! `foldr/3`, `foreach/2`, `any/2`, `all/2`, `takewhile/2`,
//! `dropwhile/2`, `partition/2`, `flatmap/2`) were apply_fun-bound and
//! have been removed in favour of `lists.beam`'s user-module body for
//! each. The body of each is the obvious cons-cell recursion
//! (`fn(F, [H|T]) -> F(H), fn(F, T)`) that invokes `F(H[, Acc])` via
//! the regular CallFun dispatch path -- not BIF-internal `apply_fun` --
//! so funs that park on a receive inside the iteration unwind cleanly.
//! `HO_BIF_REGISTRY` and `HoBifTable` are still present in `dispatch`
//! as empty seams (a future HO BIF that genuinely needs the
//! apply_fun-from-BIF path can register there).
//!
//! ## Layer
//!
//! Layer 6. Depends on `dreamvm-bif-traits` (layer 5, indirect via `#[bif]`
//! macro expansion), `dreamvm-term` (layer 4), and `dreamvm-error` (layer 5).
//! Does not depend on `dreamvm-interp`; the dependency flows the other way.
//! Pure data transforms; no I/O, no async, no tokio. Per ADR 0002.
//!
//! ## OTP citation density
//!
//! Every non-trivial BIF carries a `// OTP:` comment citing the specific
//! line in `lib/stdlib/src/lists.erl` (Erlang-implemented functions) or
//! `erts/emulator/beam/erl_bif_lists.c` (C BIFs). The OTP source is
//! pinned at the version in `mise.toml`; do not fabricate from memory.

mod construction;
mod dispatch;
mod higher_order;
mod key;
mod search;
mod sequence;
mod sort;

pub use dispatch::{
    BIF_REGISTRY, BifEntry, BifFn, BifTable, HO_BIF_REGISTRY, HoBifEntry, HoBifTable,
};
