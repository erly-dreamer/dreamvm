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
//! ## Higher-order functions
//!
//! The 11 HO BIFs live in `higher_order.rs` and are exported via
//! `HO_BIF_REGISTRY` / `HoBifTable`. Each is generic over `P: BifProcess`
//! so the body can call `process.apply_fun()` with the `P::Ctx<'_>` context;
//! `HoBifTable::dispatch::<P>` maps the registry index to the matching
//! generic function. The interpreter's `dispatch_loop` checks `HoBifTable`
//! as a third fallback after `BifTable` (erlang BIFs) and `ProcessBifTable`.
//!
//! Note: `sort/2`, `usort/2`, `merge/3`, `umerge/3`, `filtermap/2`,
//! `zipwith/3`, `zipwith3/4` remain deferred to a later chunk (require
//! a richer process model or are low-priority for the gen_server
//! load-bearing set).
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
