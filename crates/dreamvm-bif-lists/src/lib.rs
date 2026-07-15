//! Native `lists:*` operations used by DREAM.
//!
//! [`BIF_REGISTRY`] contains pure list operations for construction, search,
//! key tuples, sorting, sequences, reductions, and zip/unzip. Functions such
//! as `map/2`, `foldl/3`, and `partition/2` remain ordinary Erlang functions in
//! `lists.beam`.
//!
//! ## Higher-order surface
//!
//! [`HO_BIF_REGISTRY`] covers `sort/2`, `usort/2`, `merge/3`, `umerge/3`,
//! `filtermap/2`, `zipwith/3`, and `zipwith3/4`. These operations call a BEAM
//! closure through `BifProcess::setup_closure_entry` and return a resumable
//! `ApplyFunCall`. The exported `resume_lists_*` functions continue after the
//! callback returns. A callback may therefore yield or park on a receive
//! without forcing the list operation to run synchronously.
//!
//! ## Layer
//!
//! This is a layer-6, sans-I/O crate. It depends on terms, BIF traits, errors,
//! and the `#[bif]` macro. The interpreter depends on this crate and owns the
//! scheduler-side continuation dispatch; this crate does not depend back on
//! the interpreter.
//!
//! ## Compatibility
//!
//! Equality, stable ordering, improper-list handling, callback scrutiny, and
//! exception reasons must match the OTP version pinned in `mise.toml`.
//! Implementations cite the corresponding `lists.erl` or
//! `erl_bif_lists.c` behavior. Differential tests cover the pure table and
//! full-VM higher-order execution.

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
