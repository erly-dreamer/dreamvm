//! Global persistent-term store.
//!
//! The store is a single process-wide `RwLock<HashMap<Term, Term>>`.
//!
//! ## Heap-scan-on-write design call (v0.3)
//!
//! OTP's `persistent_term` defers reclamation of a displaced value until every
//! running process has GC'd through its heap and dropped any references into the
//! old literal area. The C BEAM implements this by walking every process heap on
//! each `put/2` that displaces an existing key.
//!
//! v0.3 does NOT implement the heap-scan protocol. The deferral is sound because
//! DREAM's `Term` type uses deep-copy semantics: `Term::clone()` recursively
//! clones `Vec<u8>` (Binary), `Vec<Term>` (Tuple), `Vec<(Term, Term)>` (Map),
//! and `Box<(Term, Term)>` (Cons). There is no `Arc` sharing; no process heap
//! holds a pointer into the store's allocation. When `get/1` returns a value,
//! the caller receives an independent deep copy of the stored term; the store
//! retains its own copy. Dropping the store's copy on `put/2`-replace or `erase`
//! is therefore safe -- no live process references dangle.
//!
//! The heap-scan coordination required by OTP's zero-copy read model (processes
//! hold references into the literal area rather than copies) defers to v0.5+
//! alongside the multi-tenant primitives that share-by-reference. At v0.3
//! workload scale the deep-copy overhead on `get/1` is invisible.
//!
//! ## Concurrency
//!
//! Reads acquire a shared `RwLock` reader guard. Writes acquire the exclusive
//! guard. This is correct and safe; the lock is held only for the duration of the
//! HashMap operation. At v0.3 process count, reader contention is negligible.
//!
//! OTP source reference: `erts/emulator/beam/erl_bif_persistent.c`.

use std::collections::HashMap;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Global store
// ---------------------------------------------------------------------------

/// The global persistent-term store.
///
/// Initialised once at process start via `std::sync::OnceLock`. All BIF
/// bodies go through [`store()`] / [`store_write()`] to obtain a guard.
static STORE: std::sync::OnceLock<RwLock<HashMap<Term, Term>>> = std::sync::OnceLock::new();

fn init_store() -> &'static RwLock<HashMap<Term, Term>> {
    STORE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Acquire a shared (read) lock on the store.
///
/// Panics if the lock is poisoned (an earlier writer panicked mid-write,
/// which is a framework-level invariant violation; fail-fast is correct
/// here per the resilience policy).
pub(crate) fn store_read() -> RwLockReadGuard<'static, HashMap<Term, Term>> {
    init_store()
        .read()
        .expect("persistent-term store RwLock poisoned -- BIF writer panicked mid-write")
}

/// Acquire an exclusive (write) lock on the store.
///
/// Panics on poison for the same reason as `store_read`.
pub(crate) fn store_write() -> RwLockWriteGuard<'static, HashMap<Term, Term>> {
    init_store()
        .write()
        .expect("persistent-term store RwLock poisoned -- BIF writer panicked mid-write")
}

// ---------------------------------------------------------------------------
// `erase_all` helper (used by `erase/0`)
// ---------------------------------------------------------------------------

/// Remove every entry from the store and return how many were removed.
///
/// Called by `erase/0`. Acquires the write lock once.
pub(crate) fn erase_all() -> usize {
    let mut guard = store_write();
    let count = guard.len();
    guard.clear();
    count
}

// ---------------------------------------------------------------------------
// `info` helper
// ---------------------------------------------------------------------------

/// Return `(count, memory_bytes)` for the current store contents.
///
/// `memory_bytes` is a v0.3 approximation: each entry is counted as
/// `std::mem::size_of::<Term>() * 2` (one key, one value). The actual
/// allocation size includes heap-allocated Vecs inside complex terms.
/// OTP's `memory` field reflects the literal-allocator footprint; DREAM's
/// approximation is honest for v0.3 workloads (small terms only).
///
/// OTP source: `erl_bif_persistent.c` `erts_persistent_term_info`.
pub(crate) fn store_info() -> (usize, usize) {
    let guard = store_read();
    let count = guard.len();
    let memory = count * std::mem::size_of::<Term>() * 2;
    (count, memory)
}
