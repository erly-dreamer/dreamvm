//! Native implementations of the Erlang `lists` module's list-processing BIFs.
//!
//! This crate provides the subset of `lists:*` that DREAM implements natively:
//! pure construction and traversal, search and lookup, key-tuple operations,
//! sequence generation, sorting and merging, and the higher-order operations
//! that invoke a caller-supplied fun. The remaining `lists` functions (such as
//! `map/2`, `foldl/3`, and `partition/2`) stay as ordinary Erlang code in
//! `lists.beam` and run through the interpreter's bytecode path.
//!
//! ## Quick start
//!
//! The default dispatch tables are pure data structures built from static
//! registries:
//!
//! ```
//! # #[cfg(not(feature = "term-heap-kernel-migration"))]
//! # {
//! use dreamvm_bif_lists::BifTable;
//!
//! let table = BifTable::new();
//! // `lists:reverse/2` is a native BIF; `lists:map/2` lives in `lists.beam`.
//! assert!(table.lookup("lists", "reverse", 2).is_some());
//! assert!(table.lookup("lists", "map", 2).is_none());
//! # }
//! ```
//!
//! ## Background: the `lists` module
//!
//! OTP's stdlib `lists` module is the workhorse for list manipulation. Some of
//! its functions are implemented as native BIFs (in C, inside the emulator) for
//! speed and so they can yield to the scheduler over long inputs; the rest are
//! plain Erlang. DREAM mirrors that split: this crate holds the native BIF
//! bodies and their dispatch tables. Equality relations, stable ordering,
//! improper-list handling, and exception reasons match the pinned OTP version.
//!
//! ## Main entry points
//!
//! - `BifTable` / `BIF_REGISTRY`: the default pure-list registry. The selected
//!   stateless composition resolves those MFAs through canonical macro
//!   inventory instead.
//! - [`HoBifTable`] / [`HO_BIF_REGISTRY`]: the higher-order BIFs (`sort/2`,
//!   `usort/2`, `merge/3`, `umerge/3`, `filtermap/2`, `zipwith/3`,
//!   `zipwith3/4`) that call a BEAM closure and return a resumable
//!   continuation.
//! - `resume_lists_*`: the continuation hooks the interpreter calls after each
//!   closure returns, so a callback can yield or park on a `receive` without
//!   forcing the list operation to run synchronously.
//!
//! ## Related crates
//!
//! - `dreamvm-term`: `Term` and the BEAM ordering and equality relations.
//! - `dreamvm-error`: BIF outcomes, resumable continuations, and exceptions.
//! - `dreamvm-bif-traits`: the `BifProcess` trait the higher-order BIFs use to
//!   invoke a closure.
//! - `dreamvm-bif-macro`: the `#[bif]` macro that generates each BIF's argument
//!   shim and reduction-cost metadata.
//! - `erly-symbols`: canonical atom identity.
//! - `dreamvm-interp` (consumer): performs the scheduler-side continuation
//!   dispatch for the higher-order and yielding BIFs.
//!
//! ## Runtime stance
//!
//! Sans-I/O. The crate transforms `Term` values and describes resumable
//! callback work; it owns no scheduler, runtime, loader, or code server, and
//! adds no I/O or async dependency. Long-running BIFs (`reverse/1,2`,
//! `subtract/2`, `member/2`, the key-search family) carry their progress in
//! process-owned continuations so they can yield between scheduler turns; the
//! interpreter drives those continuations.
//!
//! These Rust exports are runtime integration seams, not an application SDK.
//! Application code reaches `lists` through BEAM source.

mod construction;
mod dispatch;
mod higher_order;
mod ho_drivers;
mod key;
mod search;
mod sequence;
mod sort;

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
pub use dispatch::{HO_BIF_REGISTRY, HoBifEntry, HoBifTable};
pub use higher_order::{
    resume_lists_filtermap, resume_lists_merge, resume_lists_sort, resume_lists_zipwith,
    resume_lists_zipwith3, start_resumable_sort,
};
