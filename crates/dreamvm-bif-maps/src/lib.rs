//! `dreamvm-bif-maps`: `maps:` module BIFs.
//!
//! ## What this crate is
//!
//! Native Rust implementations of the `maps:` BIFs (plus the
//! `erts_internal:*` map iterator-protocol primitives that back them) needed
//! for OTP behaviours and Phoenix-readiness. Pure BIF bodies are written via
//! `#[dreamvm_bif_macro::bif]` (ADR 0003).
//!
//! The pure surface covers construction/sizing, access/update, iteration
//! (`keys/1`, `values/1`, `iterator/1`, `iterator/2` non-fun order, `next/1`),
//! and combination (`merge/2`), alongside the `erts_internal:map_next/3`,
//! `mc_iterator/1`, and `mc_refill/1` primitives.
//!
//! The higher-order BIFs (`HO_BIF_REGISTRY`) take a `Fun` and call it via
//! `BifProcess::apply_fun`: `update_with/{3,4}`, `merge_with/3`,
//! `intersect_with/3`, and the fun-comparator form of `iterator/2`. The
//! earlier `map/2`, `filter/2`, `fold/3`, `foreach/2`, `filtermap/2`
//! intercepts were dropped -- they run through `maps.beam`'s user-module body
//! via the `erts_internal:map_next/3` iterator protocol.
//!
//! ## Map representation
//!
//! DREAM's `Repr::Map` carries a `Vec<(Term, Term)>` sorted by BEAM term order
//! (matching C BEAM's flatmap layout for <= 32 entries). All BIF bodies maintain
//! the sorted-key invariant: keys are always ordered by `Term::cmp` (BEAM canonical
//! term ordering). BTreeMap is used as an intermediate for set-union operations
//! that merge two sorted sequences; the final result is always stored as a
//! sorted Vec.
//!
//! `iterator/2 ordered` materialises the observable `[Keys | Map]` key-list
//! form (not `[0 | Map]`), since the iterator term is pattern-matchable from
//! Erlang. The HAMT transition (maps larger than `MAP_SMALL_MAP_LIMIT` = 32)
//! is not yet a distinct representation; large maps use the same sorted-Vec
//! layout.
//!
//! ## BIF table
//!
//! Pure BIFs are in [`BIF_REGISTRY`]; HO BIFs are in [`HO_BIF_REGISTRY`].
//! At VM startup, `BifTable::new()` and `HoBifTable::new()` build the
//! dispatch tables. See `dispatch.rs` for the registry exports.
//!
//! ## Layer
//!
//! Layer 6 (see ADR 0001). Depends on `dreamvm-bif-macro` (proc-macro, exempt),
//! `dreamvm-bif-traits` (layer 5), `dreamvm-term` (layer 4), and
//! `dreamvm-error` (layer 5). Does not depend on `dreamvm-interp`; the
//! dependency flows the other way.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure function calls; no I/O, no async, no `tokio`. Per ADR 0002.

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
