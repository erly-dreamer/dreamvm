//! Per-VM implementation of OTP's `persistent_term` BIFs.
//!
//! Each VM owns its table. Application code sees OTP's seven-function surface;
//! test and diagnostic helpers remain Rust-only.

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
