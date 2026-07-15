//! Native `maps:*` operations and map-iterator primitives used by DREAM.
//!
//! The pure surface covers construction/sizing, access/update, iteration
//! (`keys/1`, `values/1`, `iterator/1`, `iterator/2` non-fun order, `next/1`),
//! and combination (`merge/2`), alongside the `erts_internal:map_next/3`,
//! `mc_iterator/1`, and `mc_refill/1` primitives.
//!
//! [`HO_BIF_REGISTRY`] contains `update_with/{3,4}`, `merge_with/3`,
//! `intersect_with/3`, and the fun-comparator form of `iterator/2`. These enter
//! BEAM closures through a resumable `BifProcess` continuation. `map/2`,
//! `filter/2`, `fold/3`, `foreach/2`, and `filtermap/2` remain ordinary
//! functions in `maps.beam` and use the `erts_internal:map_next/3` protocol.
//!
//! ## Map representation
//!
//! Maps with at most `MAP_SMALL_MAP_LIMIT` entries use a key-sorted
//! `SortedMap`; larger maps use a persistent `HamtMap`. Point operations use
//! the active representation directly. Operations that expose ordered keys
//! materialize sorted pairs from a HAMT when needed.
//!
//! `iterator/2 ordered` materialises the observable `[Keys | Map]` key-list
//! form (not `[0 | Map]`), since the iterator term is pattern-matchable from
//! Erlang. The fun-order form is routed to the higher-order table before the
//! regular `iterator/2` entry.
//!
//! ## BIF table
//!
//! Pure BIFs are in [`BIF_REGISTRY`]; callback BIFs are in
//! [`HO_BIF_REGISTRY`].
//! At VM startup, `BifTable::new()` and `HoBifTable::new()` build the
//! dispatch tables. See `dispatch.rs` for the registry exports.
//!
//! ## Layer
//!
//! Layer 6 (see ADR 0001). The interpreter owns scheduler-side continuation
//! dispatch and depends on this crate; this crate does not depend back on it.
//!
//! ## Runtime stance
//!
//! Sans-I/O. No async runtime or host I/O.

mod access;
mod combination;
mod construction;
mod dispatch;
mod erts_internal;
mod helpers;
mod higher_order;
mod iteration;

pub use dispatch::{
    BIF_REGISTRY, BifEntry, BifFn, BifTable, HO_BIF_REGISTRY, HoBifEntry, HoBifTable,
};
pub use higher_order::{
    resume_maps_intersect_with, resume_maps_merge_with, resume_maps_update_with_3,
    resume_maps_update_with_4,
};
