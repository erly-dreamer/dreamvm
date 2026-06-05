//! `dreamvm-bif-maps`: `maps:` module BIFs.
//!
//! ## What this crate is
//!
//! Native Rust implementations of the `maps:` BIFs needed for OTP behaviours
//! and Phoenix-readiness. All pure BIF bodies are written via
//! `#[dreamvm_bif_macro::bif]` (ADR 0003).
//!
//! v0.3: 18 pure BIFs.
//! v0.4 A4: 5 higher-order BIFs (`map/2`, `filter/2`, `fold/3`, `foreach/2`,
//! `filtermap/2`) that call user-supplied `Fun` terms via
//! `BifProcess::apply_fun`.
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
//! HAMT-transition (maps larger than MAP_SMALL_MAP_LIMIT = 32) and iterator
//! BIFs (`iterator/1`, `iterator/2`, `next/1`) are deferred: they require
//! `erts_internal:map_next` which has no layer-6 equivalent. The interp
//! returns `undef` for those MFAs.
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
pub use higher_order::{resume_maps_update_with_3, resume_maps_update_with_4};
