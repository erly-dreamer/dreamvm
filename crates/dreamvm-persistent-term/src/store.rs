//! Per-VM persistent-term store (Chain S Phase 1).

use std::collections::HashMap;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_term::Term;

/// Per-VM persistent-term store.
///
/// Each `Scheduler` owns one `PersistentTermTable` via `Arc`. All
/// `persistent_term:*` BIF calls for that VM use this instance, so two VMs
/// in the same process never share persistent-term state.
pub struct PersistentTermTable {
    inner: RwLock<HashMap<Term, Term>>,
}

impl PersistentTermTable {
    /// Create a new, empty table.
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
        }
    }

    /// Acquire a shared (read) lock. Panics on lock poisoning.
    pub fn read(&self) -> RwLockReadGuard<'_, HashMap<Term, Term>> {
        self.inner.read().expect("persistent-term RwLock poisoned")
    }

    /// Acquire an exclusive (write) lock. Panics on lock poisoning.
    pub fn write(&self) -> RwLockWriteGuard<'_, HashMap<Term, Term>> {
        self.inner.write().expect("persistent-term RwLock poisoned")
    }

    /// Insert or replace `key -> value`. Returns the previous value if any.
    pub fn put(&self, key: Term, value: Term) -> Option<Term> {
        self.write().insert(key, value)
    }

    /// Atomically insert `key -> value` only if `key` is absent. Returns
    /// `true` on success, `false` if the key already exists. Mirrors OTP
    /// 28.4's `persistent_term:put_new/2` semantics.
    pub fn put_new(&self, key: Term, value: Term) -> bool {
        use std::collections::hash_map::Entry;
        let mut guard = self.write();
        if let Entry::Vacant(e) = guard.entry(key) {
            e.insert(value);
            true
        } else {
            false
        }
    }

    /// Look up `key`, returning a deep copy of the stored value or `None`.
    pub fn get(&self, key: &Term) -> Option<Term> {
        self.read().get(key).cloned()
    }

    /// Remove the entry for `key`. Returns `true` if it was present.
    pub fn erase(&self, key: &Term) -> bool {
        self.write().remove(key).is_some()
    }

    /// Remove all entries. Returns the count removed.
    pub fn erase_all(&self) -> usize {
        let mut guard = self.write();
        let count = guard.len();
        guard.clear();
        count
    }

    /// Return `(count, memory_bytes)` (memory is an approximation).
    pub fn info(&self) -> (usize, usize) {
        let guard = self.read();
        let count = guard.len();
        let memory = count * std::mem::size_of::<Term>() * 2;
        (count, memory)
    }

    /// Return all `(key, value)` pairs as deep copies.
    pub fn all_pairs(&self) -> Vec<(Term, Term)> {
        self.read()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

impl Default for PersistentTermTable {
    fn default() -> Self {
        Self::new()
    }
}
