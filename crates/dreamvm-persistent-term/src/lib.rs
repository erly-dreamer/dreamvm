//! Process-shared term storage for one DREAM VM, backing Erlang's
//! [`persistent_term`] module.
//!
//! Each VM owns its own [`PersistentTermTable`]. Every process in that VM reads
//! and writes the same key-value store through the `persistent_term` BIFs, while
//! two VMs in the same OS process stay isolated. Application code sees OTP's
//! seven-function surface (`get/0`, `get/1`, `get/2`, `put/2`, `put_new/2`,
//! `erase/1`, `info/0`); the diagnostic and reset helpers below are Rust-only.
//!
//! # Example
//!
//! Direct table use from Rust. BEAM code reaches the same store through the
//! `persistent_term:` BIFs, dispatched per VM by [`dispatch::dispatch`].
//!
//! ```
//! use dreamvm_persistent_term::PersistentTermTable;
//! use dreamvm_term::Term;
//!
//! let table = PersistentTermTable::new();
//! let key = Term::tuple2(Term::int(1), Term::binary(b"config".to_vec()));
//!
//! // Stored once, readable by every process in this VM.
//! table.put(key.clone(), Term::int(7));
//! assert_eq!(table.get(&key), Some(Term::int(7)));
//!
//! // `info/0` reports the entry count and an estimated footprint.
//! let (count, _memory) = table.info();
//! assert_eq!(count, 1);
//! ```
//!
//! # Background: what `persistent_term` is
//!
//! On the BEAM, `persistent_term` is a process-shared store for terms that many
//! processes read frequently but few write. OTP keeps stored values in a shared
//! literal area so reads are a cheap pointer copy rather than a message send or
//! an ETS lookup; the tradeoff is that writes coordinate reclamation with
//! process heaps. This crate reproduces the observable behavior (per-VM
//! isolation, the seven BIFs, `badarg` on the documented failures) over a
//! sharded table: reads clone the stored value, so a process can never hold a
//! pointer into storage that a later write reclaims. The memory figure reported
//! by `info/0` is a DREAM-side estimate proportional to term content, not a byte
//! count, because DREAM's term layout differs from BEAM's boxed-pointer
//! representation.
//!
//! # Main entry points
//!
//! - [`PersistentTermTable`] is the per-VM store: `put`, `put_new`, `get`,
//!   `erase`, `info`, and `all_pairs`.
//! - [`dispatch::dispatch`] routes a `persistent_term:MFA` call through a VM's
//!   table and returns the outcome plus operation-observed reductions.
//! - [`dispatch::BIF_REGISTRY`] registers the seven BIFs for MFA discovery.
//!   The default composition also exposes `dispatch::BifTable` and its
//!   empty-table fallback. The selected composition uses lexical registrations
//!   and requires the per-VM intercept for execution.
//! - [`diag_snapshot`], [`diag_get`], and [`reset_for_test`] are Rust-only
//!   diagnostic and test helpers.
//!
//! # Related crates
//!
//! This is a runtime crate. Most application authors do not use it directly;
//! `dreamvm` wires each VM's table into the interpreter and the BIF registry.
//!
//! - `dreamvm-term` supplies the `Term` keys and values.
//! - `dreamvm-error` supplies native outcomes and BEAM exceptions.
//! - `dreamvm-bif-macro` and `dreamvm-bif-traits` supply BIF registration.
//! - `dreamvm-interp` calls [`dispatch::dispatch`] for each VM before consulting
//!   the BIF table.
//!
//! # Runtime stance
//!
//! Runtime-bound. The table is `Sync` (`Arc<PersistentTermTable>`) and uses
//! key-selected `RwLock` shards; it holds no scheduler or I/O of its own. Reads
//! clone stored terms into the caller's arena; writes detach them into
//! table-owned storage so a process garbage collection can never relocate or
//! reclaim a stored value. Methods that take a lock panic on lock poisoning,
//! matching the standard `RwLock` contract.
//!
//! [`persistent_term`]: https://www.erlang.org/doc/man/persistent_term.html

#[cfg(not(feature = "term-heap-kernel-migration"))]
mod bifs;
pub mod dispatch;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod helpers;
#[cfg(feature = "term-heap-kernel-migration")]
mod selected_store;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod store;

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dispatch::BifTable;
pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn};
#[cfg(feature = "term-heap-kernel-migration")]
pub use selected_store::{PersistentTermTable, ResidentPutNewOutcome};
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use store::PersistentTermTable;

/// Snapshot the entire store as owned `(key, value)` pairs.
///
/// Intended for diagnostics and tests; prefer [`PersistentTermTable::get`] for
/// single-key lookups in production paths.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn diag_snapshot(table: &PersistentTermTable) -> Vec<(dreamvm_term::Term, dreamvm_term::Term)> {
    table.all_pairs()
}

/// Look up a single key, returning `None` if absent.
///
/// This is a thin wrapper over [`PersistentTermTable::get`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn diag_get(
    key: &dreamvm_term::Term,
    table: &PersistentTermTable,
) -> Option<dreamvm_term::Term> {
    table.get(key)
}

/// Remove every entry from `table`.
///
/// Test-only convenience. OTP does not export a bulk `erase`, so this helper is
/// not reachable from BEAM code; Rust tests use it to start from an empty table.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn reset_for_test(table: &PersistentTermTable) {
    table.erase_all();
}
