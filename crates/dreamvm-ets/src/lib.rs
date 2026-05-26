//! Four logical ETS table types over Hash + AVL backends with table-level rwlock; match-spec compiler; heir/give_away protocol; owner-exit signaling.
//!
//! See `docs/crates/dreamvm-ets.md` for the canonical scope doc.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
