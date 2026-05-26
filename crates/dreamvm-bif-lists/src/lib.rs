//! `dreamvm-bif-lists`: `lists:*` BIF set on the `#[bif]` macro.
//!
//! ## What this crate is
//!
//! Native Rust implementations of the `lists:` module BIFs on the
//! `#[bif]` macro (ADR 0003). Covers the load-bearing subset for OTP
//! behaviours + Phoenix-readiness survey: 38 pure, non-higher-order
//! functions (count matches `dispatch::BIF_REGISTRY`).
//!
//! ## Higher-order functions (deferred)
//!
//! `lists:foldl/3`, `map/2`, `filter/2`, `foldr/3`, `foreach/2`,
//! `flatmap/2`, `filtermap/2`, `partition/2`, `all/2`, `any/2`,
//! `zipwith/3`, `zipwith3/4` require calling a `Fun` term back into the
//! DREAM interpreter. The `#[bif]` macro currently generates wrappers with
//! the signature `fn(process, args) -> Term`; there is no surface for a BIF
//! to re-enter the dispatch loop with a Term-fun. Engineering reason for
//! deferral: fun-invocation requires a `Dispatcher::apply_fun` surface on
//! the interpreter (layer 7), which cannot be called from a layer-6 BIF
//! without a circular dependency. This will be resolved in a future chunk
//! alongside the existing `dreamvm-interp` opcode-coverage gap.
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

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod construction;
mod dispatch;
mod key;
mod search;
mod sequence;
mod sort;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
