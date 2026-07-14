//! `dreamvm-bif-lists`: `lists:*` BIF set on the `#[bif]` macro.
//!
//! ## What this crate is
//!
//! Native Rust implementations of the `lists:` module BIFs on the
//! `#[bif]` macro (ADR 0003). Covers the load-bearing subset for OTP
//! behaviours + Phoenix-readiness survey.
//!
//! 38 pure, non-higher-order BIFs in `BIF_REGISTRY` plus 7 higher-order
//! BIFs in `HO_BIF_REGISTRY` (see below).
//!
//! ## Higher-order surface
//!
//! Two disjoint sets of `lists:*` higher-order functions exist:
//!
//! 1. **List-iteration HO functions** (`map/2`, `filter/2`, `foldl/3`,
//!    `foldr/3`, `foreach/2`, `any/2`, `all/2`, `takewhile/2`,
//!    `dropwhile/2`, `partition/2`, `flatmap/2`) run via `lists.beam`'s
//!    user-module body -- the obvious cons-cell recursion
//!    (`fn(F, [H|T]) -> F(H), fn(F, T)`) that invokes `F(H[, Acc])` via
//!    the regular `CallFun` dispatch path. They are NOT implemented in
//!    this crate; the loaded `lists.beam` bytecode carries them, so funs
//!    that park on a receive inside the iteration unwind cleanly.
//!
//! 2. **Native HO BIFs** (`sort/2`, `usort/2`, `merge/3`, `umerge/3`,
//!    `filtermap/2`, `zipwith/3`, `zipwith3/4`) ARE implemented here in
//!    the private `higher_order` module and registered in `HO_BIF_REGISTRY` /
//!    `HoBifTable`. They invoke the user-supplied `Fun` via
//!    `BifProcess::setup_closure_entry`, which lays the closure out as a
//!    preemptible dispatch step and returns `NativeOutcome::ApplyFunCall {
//!    cont }`. Each item's result re-enters the matching `resume_*` hook
//!    ([`resume_lists_filtermap`], `resume_lists_sort`, ...),
//!    which sets up the next item the same way -- so a `.beam` callback
//!    that PARKS on a `receive` parks the process, a message resumes it,
//!    and the HO BIF continues across every item. The interp-side
//!    substrate (`ApplyFunContinuation` + `setup_closure_entry` +
//!    `handle_sentinel_with_pending_apply_fun`) carries this; `ets:foldl/foldr`
//!    and the maps combiners ride the same path. Proven by the real-fixture
//!    receive-park tests `dreamvm/tests/ho_bif_preempt.rs` and
//!    `dreamvm/tests/ets_foldl_receive_park.rs`.
//!
//!    The synchronous `apply_fun` fallback now applies only to callbacks
//!    `setup_closure_entry` cannot lay out -- an external `fun M:F/A` whose
//!    MFA is a native BIF (runs inline, non-blocking, cannot park) or whose
//!    target module is unloadable / missing the export (the sync path raises
//!    the OTP-faithful `badfun` / `undef`). A `.beam` fun that can park no
//!    longer trips the `apply_fun` fault.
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
mod ho_drivers;
mod key;
mod search;
mod sequence;
mod sort;

pub use dispatch::{
    BIF_REGISTRY, BifEntry, BifFn, BifTable, HO_BIF_REGISTRY, HoBifEntry, HoBifTable,
};
pub use higher_order::{
    resume_lists_filtermap, resume_lists_merge, resume_lists_sort, resume_lists_zipwith,
    resume_lists_zipwith3, start_resumable_sort,
};
