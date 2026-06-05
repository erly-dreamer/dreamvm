//! `dreamvm-persistent-term`: `persistent_term:` module BIFs, v0.3.
//!
//! ## What this crate is
//!
//! DREAM's implementation of Erlang's `persistent_term` module: a global,
//! read-optimised key-value store. Implements `persistent_term:put/2`,
//! `get/0`, `get/1`, `get/2`, `erase/0`, `erase/1`, and `info/0`.
//!
//! ## Store design
//!
//! The global store is a `RwLock<HashMap<Term, Term>>`. Reads acquire a shared
//! guard; writes acquire the exclusive guard. At v0.3 process counts, reader
//! contention is negligible.
//!
//! ## Heap-scan-on-write deferral
//!
//! OTP's `persistent_term` uses a zero-copy read model: processes hold
//! references into the literal area rather than deep copies of stored terms.
//! When `put/2` displaces an existing key, OTP walks every process heap to
//! update references before reclaiming the old literal.
//!
//! v0.3 does NOT implement the heap-scan protocol. The deferral is safe
//! because DREAM's `Term::clone()` is a true deep copy: `Repr::Binary`,
//! `Repr::Map`, `Repr::Tuple`, and `Repr::Cons` all clone their owned
//! containers (`Vec<u8>`, `Vec<(Term, Term)>`, `Vec<Term>`, `Box<(Term, Term)>`)
//! rather than sharing `Arc` references. No process heap holds a pointer into
//! the store's allocation, so dropping the old value on overwrite is safe.
//!
//! The full heap-scan coordination defers to v0.5+ alongside the multi-tenant
//! primitives that introduce share-by-reference semantics. At v0.3 workload
//! scale the deep-copy overhead on `get/1` is invisible.
//!
//! ## BIF table
//!
//! All BIFs are in [`BIF_REGISTRY`], a static `&[BifEntry]`. At VM startup,
//! `BifTable::new()` indexes the registry by MFA. The top-level VM merges this
//! registry with those from `dreamvm-bif-erlang` and `dreamvm-bif-maps`.
//!
//! ## Layer
//!
//! Layer 6 (see ADR 0001 and `crates/xtask/src/main.rs::layer_map`). Depends
//! on `dreamvm-bif-macro` (proc-macro, exempt), `dreamvm-bif-traits` (layer 5),
//! `dreamvm-term` (layer 4), and `dreamvm-error` (layer 5). Does not depend on
//! `dreamvm-interp`; the dependency flows the other way.
//!
//! ## Runtime stance
//!
//! Sans-io at the BIF surface. The store itself uses a `RwLock` for internal
//! synchronisation but does not perform any I/O or async operations. Per ADR 0002.
//!
//! See `docs/crates/dreamvm-persistent-term.md` for the canonical scope doc.

mod bifs;
mod dispatch;
mod helpers;
mod store;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};

/// Diagnostic-only: take a snapshot of the entire store as `Vec<(Key, Value)>`.
///
/// Used by ad-hoc instrumentation (the Phase 3 probe's iter-11 seam reader,
/// for example). Not a stable surface; intended for test introspection where
/// running a `persistent_term:get/1` BIF from outside an interpreter frame
/// would be awkward.
pub fn diag_snapshot() -> Vec<(dreamvm_term::Term, dreamvm_term::Term)> {
    store::store_read()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Look up a single key in the store, returning `None` if absent.
///
/// Convenience wrapper for test code that checks whether an on_load
/// side effect (a `persistent_term:put/2` call) landed. Not a stable
/// production surface -- tests that need `persistent_term:get/1` semantics
/// in a running VM should call the BIF through the interpreter instead.
pub fn diag_get(key: &dreamvm_term::Term) -> Option<dreamvm_term::Term> {
    store::store_read().get(key).cloned()
}

/// Clear the entire store.
///
/// Test-only reset hook. The process-global store persists across test cases
/// in the same test binary; callers that write persistent_term entries in one
/// test must reset before the next test to avoid cross-test pollution.
///
/// Not a stable production surface (no OTP equivalent; DREAM's additive
/// `persistent_term:erase/0` BIF is the canonical public path).
pub fn reset_for_test() {
    store::erase_all();
}
