//! `dreamvm-persistent-term`: `persistent_term:` module BIFs (Chain S Phase 1).
//!
//! Per-VM store. No process-wide global singleton.

mod bifs;
pub mod dispatch;
mod helpers;
mod store;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
pub use store::PersistentTermTable;

/// Diagnostic-only: snapshot the entire store.
pub fn diag_snapshot(table: &PersistentTermTable) -> Vec<(dreamvm_term::Term, dreamvm_term::Term)> {
    table.all_pairs()
}

/// Look up a single key, returning `None` if absent.
pub fn diag_get(
    key: &dreamvm_term::Term,
    table: &PersistentTermTable,
) -> Option<dreamvm_term::Term> {
    table.get(key)
}

/// Clear the store (test-only).
pub fn reset_for_test(table: &PersistentTermTable) {
    table.erase_all();
}
