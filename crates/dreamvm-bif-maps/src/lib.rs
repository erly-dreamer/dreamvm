//! Native `maps:*` BIFs and the `erts_internal` map-iterator primitives that
//! back DREAM's `maps` module.
//!
//! Most application code calls `maps:get/2`, `maps:put/3`, `maps:merge/2`, and
//! the rest through BEAM source (Erlang, Elixir, or Gleam). This crate supplies
//! the Rust implementations those calls resolve to, plus the dispatch tables
//! the interpreter installs at VM startup. It is a runtime integration seam,
//! not the API an embedded application calls directly.
//!
//! ```no_run
//! # #[cfg(not(feature = "term-heap-kernel-migration"))]
//! # {
//! use dreamvm_bif_maps::{BifTable, HoBifTable};
//!
//! // The interpreter builds both tables once at startup.
//! let pure = BifTable::new();
//! let higher_order = HoBifTable::new();
//!
//! let bif = pure.lookup("maps", "get", 2).expect("maps:get/2 is registered");
//! let entry = pure.entry(bif).expect("entry present");
//! # let _ = (higher_order, entry);
//! # }
//! ```
//!
//! ## What an Erlang map is
//!
//! An Erlang map is an associative collection from arbitrary keys to arbitrary
//! values, comparable to a Rust `HashMap` whose key and value share a single
//! dynamic `Term` type. Keys are compared by BEAM term order (numbers by
//! magnitude, atoms by name, and so on), so two maps with the same pairs are
//! equal regardless of insertion order. OTP represents small maps (at most 32
//! entries) as a key-sorted array and larger maps as a persistent HAMT. This
//! crate follows the same split, so point reads stay O(log n) without sorting
//! the whole map.
//!
//! Undefined-order iteration does not promise sorted keys. Small maps naturally
//! visit their stored key order; large maps visit an unspecified HAMT order,
//! just as OTP permits. Use `maps:iterator(Map, ordered)` when order is part of
//! the result. Large undefined-order traversals return bounded batches and may
//! yield while DREAM lazily prepares a reusable representation-order snapshot,
//! so one `maps:next/1` call cannot allocate a chain proportional to the whole
//! map.
//!
//! ## Which BIFs this crate implements
//!
//! The default pure table (`BIF_REGISTRY`) covers construction and sizing (`new/0`,
//! `from_list/1`, `from_keys/2`, `size/1`, `is_key/2`), access and update
//! (`get/{2,3}`, `find/2`, `put/3`, `update/3`, `remove/2`, `take/2`,
//! `without/2`, `with/2`), iteration (`keys/1`, `values/1`, `iterator/{1,2}`,
//! `next/1`, `to_list/1`), combination (`merge/2`), and the
//! `erts_internal:map_next/3`, `mc_iterator/1`, and `mc_refill/1` primitives
//! that the `maps` module lowers `map/2`, `filter/2`, `fold/3`, `foreach/2`,
//! and `filtermap/2` onto.
//!
//! The higher-order table ([`HO_BIF_REGISTRY`]) covers the BIFs that invoke a
//! caller-supplied closure: `update_with/{3,4}`, `merge_with/3`,
//! `intersect_with/3`, and the fun-comparator form of `iterator/2`. A closure
//! entered this way can yield, raise, or park on a receive; the interpreter
//! drives it through a resumable continuation rather than running the whole
//! operation synchronously.
//!
//! ## Main entry points
//!
//! - `BifTable` and `BIF_REGISTRY`: default pure map BIFs, looked up by
//!   module, function, and arity. Selected stateless builds use lexical macro
//!   inventory instead.
//! - [`HoBifTable`] and [`HO_BIF_REGISTRY`]: callback-bearing map BIFs.
//! - [`resume_maps_update_with_3`] and its siblings: continuation resume hooks
//!   the scheduler calls after a callback returns.
//!
//! ## Related crates
//!
//! `dreamvm-interp` installs both tables and performs scheduler-side callback
//! dispatch; this crate does not depend back on it. `dreamvm-term` supplies the
//! map representations, terms, and ordering. `dreamvm-bif-traits` supplies the
//! `BifProcess` trait the higher-order BIFs call back through.
//!
//! ## Runtime stance
//!
//! Sans-I/O: the crate transforms `Term` values and describes continuation
//! work, and owns no scheduler, loader, or async runtime. Behavior matches the
//! `maps` module from the OTP version pinned in `mise.toml`. Non-map arguments
//! raise `{badmap, M}`; a missing key raises `{badkey, K}` for `get/2` and
//! `update/3`; list-taking constructors retain their OTP `badarg` cases.

mod access;
mod combination;
mod construction;
mod dispatch;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod erts_internal;
mod helpers;
mod higher_order;
mod iteration;
#[cfg(feature = "term-heap-kernel-migration")]
mod snapshot;

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
pub use dispatch::{HO_BIF_REGISTRY, HoBifEntry, HoBifTable};
pub use higher_order::{
    resume_maps_intersect_with, resume_maps_merge_with, resume_maps_update_with_3,
    resume_maps_update_with_4,
};

/// Retain selected lexical map providers in the final binary.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        access::maps_get_2_selected_shim as *const (),
        access::maps_put_selected_shim as *const (),
        access::maps_update_selected_shim as *const (),
        access::maps_remove_selected_shim as *const (),
        iteration::maps_keys_selected_shim as *const (),
        iteration::maps_values_selected_shim as *const (),
    ];
    core::hint::black_box(providers).len()
}
