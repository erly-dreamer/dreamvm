//! Per-VM persistent-term store (Chain S Phase 1).

use std::collections::HashMap;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_term::Term;

/// Outcome of [`PersistentTermTable::put_new`], mirroring OTP's `put_common`
/// when called with `am_true` (`erl_bif_persistent.c:726-734`).
///
/// OTP compares an existing value against the new one with `EQ` (`=:=`); the
/// `PartialEq` impl on [`Term`] is exactly that exact-equality, so the
/// same-vs-different decision is made by `==` here.
#[derive(Debug, PartialEq, Eq)]
pub enum PutNewOutcome {
    /// Key was absent and the value was stored.
    Inserted,
    /// Key already held a value `=:=` the new one; nothing changed.
    AlreadyPresentSame,
    /// Key already held a *different* value; OTP raises `badarg`.
    AlreadyPresentDifferent,
}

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

    /// Atomically insert `key -> value` only if `key` is absent, mirroring
    /// OTP 28.4's `persistent_term:put_new/2` (`erl_bif_persistent.c:319-322`
    /// dispatching `put_common(..., am_true)`).
    ///
    /// - Key absent: store and return [`PutNewOutcome::Inserted`].
    /// - Key present with a value `=:=` `value`: no-op, return
    ///   [`PutNewOutcome::AlreadyPresentSame`] (OTP's `EQ` branch returns `ok`).
    /// - Key present with a different value: leave the store untouched and
    ///   return [`PutNewOutcome::AlreadyPresentDifferent`] (OTP raises `badarg`).
    ///
    /// The read + compare + write happen under one write lock, so the
    /// insert-if-absent decision is race-free vs concurrent `put/2`/`erase/1`.
    pub fn put_new(&self, key: Term, value: Term) -> PutNewOutcome {
        use std::collections::hash_map::Entry;
        let mut guard = self.write();
        match guard.entry(key) {
            Entry::Vacant(e) => {
                e.insert(value);
                PutNewOutcome::Inserted
            }
            Entry::Occupied(e) => {
                if *e.get() == value {
                    PutNewOutcome::AlreadyPresentSame
                } else {
                    PutNewOutcome::AlreadyPresentDifferent
                }
            }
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
