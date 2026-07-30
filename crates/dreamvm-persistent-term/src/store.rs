//! Per-VM storage and memory accounting for `persistent_term`.

use std::collections::HashMap;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_term::{Arena, OffHeapTerm, ReprView, Term};
use smallvec::SmallVec;

// ---------------------------------------------------------------------------
// Term heap-word estimator
// ---------------------------------------------------------------------------

/// Estimate the BEAM heap-word footprint of a term.
///
/// This mirrors OTP's `copy_shared_calculate` word-counting model: each term
/// variant contributes a number of heap words proportional to its content
/// rather than a flat constant.
///
/// DREAM's `Repr` differs from BEAM's boxed-pointer model, so the counts
/// below are DREAM-side approximations of the OTP equivalents:
///
/// | BEAM term        | OTP heap words              | Estimator here          |
/// |------------------|-----------------------------|-------------------------|
/// | small integer    | 0 (immediate)               | 0                       |
/// | bignum           | 2 + ceil(limbs/1)           | 2 + limb_words          |
/// | float            | 3 (FLOAT_SIZE_OBJECT)       | 3                       |
/// | atom             | 0 (immediate)               | 0                       |
/// | nil              | 0 (immediate)               | 0                       |
/// | reference        | ERTS_REF_THING_SIZE = 5     | 5                       |
/// | pid / port       | 0 (immediate)               | 0                       |
/// | fun (closure)    | ~10 + env_len               | 10 + env.len()          |
/// | tuple of N       | N + 1 (header + elements)   | 1 + N                   |
/// | cons cell        | 2 (head + tail word)        | 2                       |
/// | heap binary ≤ 64 | 3 + ceil(B/8)               | 3 + ceil(B/8)           |
/// | resource         | 0 (opaque handle)           | 0                       |
///
/// `memory` in `info/0` is `sum_per_entry(key_words + value_words) * WORD_BYTES`
/// plus a small per-entry bookkeeping constant (`ENTRY_OVERHEAD_WORDS = 4`),
/// matching OTP's per-entry `ErtsLiteralArea` struct overhead.
fn term_heap_words(term: &Term) -> usize {
    // Use an explicit stack to avoid recursion-depth issues on deep terms
    // (same motivation as the iterative Drop impl for Repr::Cons in dreamvm-term).
    let mut stack: SmallVec<[&Term; 16]> = SmallVec::new();
    stack.push(term);
    let mut words: usize = 0;

    while let Some(t) = stack.pop() {
        match t.view() {
            // Immediates: no heap allocation in OTP.
            ReprView::Int(_)
            | ReprView::Atom(_)
            | ReprView::Nil
            | ReprView::Pid(_)
            | ReprView::Port(_) => {}

            // Float: FLOAT_SIZE_OBJECT = 3 words (header + 2 words for f64).
            // OTP: `erts/emulator/beam/erl_term.h` FLOAT_SIZE_OBJECT.
            ReprView::Float(_) => words += 3,

            // Bignum: 2-word header + limb words.
            // OTP: `big_thing_size(p)` = `1 + BIG_ARITY(p)` where each limb is
            // one machine word; plus 1 header word => ~2 + digits.
            // `num_bigint::BigInt` stores digits in u64 limbs.
            ReprView::BigInt(n) => {
                let limbs = (n.bits() as usize).div_ceil(64).max(1);
                words += 2 + limbs;
            }

            // Reference: ERTS_REF_THING_SIZE = 5 words.
            // OTP: `erts/emulator/beam/erl_term.h` ERTS_REF_THING_SIZE.
            ReprView::Ref(_) => words += 5,

            // Fun closure: ~10 words for the fun entry/header fields + env.
            // OTP: sizeof(ErlFunThing) / sizeof(Eterm) ~= 10 + num_free.
            ReprView::Fun(f) => {
                words += 10 + f.env.len();
                for e in &f.env {
                    stack.push(e);
                }
            }

            // Tuple of N: 1 header word + N element words.
            // OTP: `ERTS_TUPLE_SIZE(N) = N + 1`.
            ReprView::Tuple(elems) => {
                words += 1 + elems.len();
                for e in elems.iter() {
                    stack.push(e);
                }
            }

            // Cons cell: 2 words (head + tail), then recurse.
            // OTP: each cons cell = 2 machine words.
            ReprView::Cons(cell_h, cell_t) => {
                words += 2;
                stack.push(cell_h);
                stack.push(cell_t);
            }

            // Map (small, sorted-vec): header (1) + size (1) + keys-vec (N+1) +
            // values-vec (N+1) = 4 + 2*N, matching OTP's flatmap layout.
            // OTP: `flatmap_t` = arity_val + keys_ptr + N values; keys is a
            // tuple of N, adding N+1 words: total = 3 + (N+1) + N = 4 + 2*N.
            ReprView::Map(sm) => {
                let n = sm.len();
                words += 4 + 2 * n;
                for (k, v) in sm.iter() {
                    stack.push(k);
                    stack.push(v);
                }
            }

            // Large map (HAMT): treat each node as a fixed overhead.
            // OTP's hashmap nodes are ~5-9 words each; use 7 as an average.
            // For a count-N HAMT, the node count is O(N), so ~7*N words plus
            // the root overhead.
            ReprView::HamtMap(m) => {
                let n = m.len();
                words += 4 + 7 * n;
                for (k, v) in m.iter() {
                    stack.push(k);
                    stack.push(v);
                }
            }

            // Binary: 3-word header + ceil(byte_len / word_size) data words.
            // OTP heap binary: `PROC_BIN_SIZE` = 3 words header + data.
            ReprView::Binary(bytes) => {
                let word_bytes = std::mem::size_of::<usize>();
                words += 3 + bytes.len().div_ceil(word_bytes);
            }

            // Sub-byte bitstring: same heap shape as a binary -- 3-word header
            // + data words for ceil(bit_len / 8) bytes (OTP `NBYTES`). No
            // sub-byte BitBinary can exist as of bit-binary chunk 1 (canonical-
            // repr invariant), so this is currently unreachable; the estimate
            // is forward-correct for when chunks 2-3 land.
            ReprView::BitBinary(bb) => {
                let word_bytes = std::mem::size_of::<usize>();
                let byte_len = bb.bit_len().div_ceil(8) as usize;
                words += 3 + byte_len.div_ceil(word_bytes);
            }

            // Resource: opaque handle; no heap decomposition.
            ReprView::Resource(_) => {}

            // Native record instance: 2 header words (thing_word +
            // record_definition, `RECORD_INST_SIZE(0)`) + one value word per
            // field, then recurse into the field values (OTP `erl_record.h`).
            ReprView::NativeRecord(rec) => {
                words += 2 + rec.fields.len();
                for (_, v) in &rec.fields {
                    stack.push(v);
                }
            }

            // Internal sentinels: never stored in the persistent-term table.
            ReprView::NonValue | ReprView::MatchContext(_) => {}
        }
    }

    words
}

/// Per-entry bookkeeping overhead in words, mirroring OTP's `ErtsLiteralArea`
/// struct overhead.  OTP charges `offsetof(ErtsLiteralArea,start)` per entry
/// on top of the term word count; that struct contains a pointer + size field +
/// off-heap list pointer = ~4 words on a 64-bit system.
const ENTRY_OVERHEAD_WORDS: usize = 4;

/// Outcome of [`PersistentTermTable::put_new`], mirroring OTP's `put_common`
/// called with `am_true`.
///
/// OTP compares an existing value against the new one with `EQ` (`=:=`); the
/// [`PartialEq`] impl on [`Term`] is that same exact-equality, so the
/// same-vs-different decision is made by `==` here.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PutNewOutcome {
    /// Key was absent and the value was stored.
    Inserted,
    /// Key already held a value `=:=` the new one; nothing changed.
    AlreadyPresentSame,
    /// Key already held a *different* value; OTP raises `badarg`.
    AlreadyPresentDifferent,
}

/// A persistent_term value guaranteed off-heap (table-owned `Box`-RAII cells,
/// not any process's collectable young `Region`).
///
/// The compile-time half of the store's ownership-boundary guard. The store
/// holds `HashMap<Term, OffHeap>`, and an `OffHeap` can ONLY be built by
/// [`OffHeapTerm::detach`] (`copy_into(off_heap)` + the debug tripwire), so a
/// value cannot be stored by a sharing `clone` that would dangle after the
/// putting process GCs. `Deref<Target = Term>` keeps read sites unchanged.
///
/// This is the shared [`dreamvm_term::OffHeapTerm`] primitive (the same detach
/// ETS and the timer wheel use); the store has no value-specific behaviour
/// beyond `detach` / `into_term` / `Deref` / `PartialEq<Term>`, so it is a plain
/// alias rather than a wrapper.
type OffHeap = OffHeapTerm;
type InfoSnapshot = SmallVec<[(OffHeap, OffHeap); 8]>;

/// Per-VM persistent-term store.
///
/// Each `Scheduler` owns one `PersistentTermTable` via `Arc`. All
/// `persistent_term:*` BIF calls for that VM use this instance, so two VMs
/// in the same process never share persistent-term state. Values are stored as
/// [`OffHeapTerm`], guaranteeing at compile time that no stored value shares a
/// process-collectable arena cell.
pub struct PersistentTermTable {
    inner: RwLock<HashMap<OffHeap, OffHeap>>,
}

impl PersistentTermTable {
    /// Create a new, empty table.
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
        }
    }

    /// Acquire a shared (read) lock. Panics on lock poisoning.
    fn read(&self) -> RwLockReadGuard<'_, HashMap<OffHeap, OffHeap>> {
        self.inner.read().expect("persistent-term RwLock poisoned")
    }

    /// Acquire an exclusive (write) lock. Panics on lock poisoning.
    fn write(&self) -> RwLockWriteGuard<'_, HashMap<OffHeap, OffHeap>> {
        self.inner.write().expect("persistent-term RwLock poisoned")
    }

    /// Insert or replace the value for `key`, returning the previous value if
    /// any.
    ///
    /// Both key and value are detached into heap-independent, table-owned
    /// storage ([`OffHeapTerm::detach`]) before the map is updated, so a
    /// process garbage collection can never relocate or reclaim a stored cell
    /// out from under the table. A reader always receives its own copy (see
    /// [`PersistentTermTable::get`]), never an alias into this storage.
    pub fn put(&self, key: Term, value: Term) -> Option<Term> {
        let key = OffHeap::detach(&key);
        self.write()
            .insert(key, OffHeap::detach(&value))
            .map(OffHeap::into_term)
    }

    /// Atomically insert `key -> value` only if `key` is absent, mirroring
    /// OTP's `persistent_term:put_new/2` (`put_common` called with `am_true`).
    ///
    /// - Key absent: store and return [`PutNewOutcome::Inserted`].
    /// - Key present with a value `=:=` `value`: no-op, return
    ///   [`PutNewOutcome::AlreadyPresentSame`] (OTP's `EQ` branch returns `ok`).
    /// - Key present with a different value: leave the store untouched and
    ///   return [`PutNewOutcome::AlreadyPresentDifferent`] (OTP raises
    ///   `badarg`).
    ///
    /// The read, compare, and write happen under one write lock, so the
    /// insert-if-absent decision is race-free against a concurrent `put/2` or
    /// `erase/1`.
    pub(crate) fn put_new(&self, key: Term, value: Term) -> PutNewOutcome {
        use std::collections::hash_map::Entry;
        // Off-heap before storage (see `put` -- same table-owned discipline).
        // The `=:=` compare against the incoming `value` is value-based, so
        // off-heaping first does not change the present-with-same-value branch.
        let key = OffHeap::detach(&key);
        let value = OffHeap::detach(&value);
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

    /// Look up `key`, returning a fresh copy of the stored value, or `None` if
    /// the key is absent.
    ///
    /// The returned term is copied into the caller's arena and owned by the
    /// caller; it is never an alias into the table's storage, which a later
    /// [`erase`](Self::erase) could invalidate.
    pub fn get(&self, key: &Term) -> Option<Term> {
        let mut arena = Arena::current();
        self.read().get(key).map(|v| v.copy_into(&mut arena))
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

    /// Return `(count, memory_bytes)` for `persistent_term:info/0`.
    ///
    /// `memory` estimates the heap memory occupied by all stored key-value
    /// pairs: each term is walked by `term_heap_words`, the word counts are
    /// summed with a per-entry overhead (`ENTRY_OVERHEAD_WORDS`, mirroring
    /// OTP's `ErtsLiteralArea` bookkeeping), and the total is multiplied by
    /// the machine word size.
    ///
    /// The figure is a DREAM-side estimate, not an exact byte count. DREAM's
    /// `Repr` is a Rust enum with a different layout from BEAM's boxed-pointer
    /// representation, so the value is proportional to term content (large
    /// tuples, long binaries, and nested structures produce proportionally
    /// larger values) rather than identical to OTP. The returned shape
    /// (`#{count => N, memory => Bytes}`) matches OTP.
    pub fn info(&self) -> (usize, usize) {
        let snapshot = self.info_snapshot();
        Self::measure_info_snapshot(&snapshot)
    }

    /// Clone detached roots under the table lock so the structural walk can run
    /// after releasing it. The inline capacity keeps ordinary small tables from
    /// allocating their snapshot vector.
    fn info_snapshot(&self) -> InfoSnapshot {
        self.read()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    fn measure_info_snapshot(snapshot: &[(OffHeap, OffHeap)]) -> (usize, usize) {
        let count = snapshot.len();
        let word_bytes = std::mem::size_of::<usize>();
        let memory: usize = snapshot
            .iter()
            .map(|(k, v)| ENTRY_OVERHEAD_WORDS + term_heap_words(k) + term_heap_words(v))
            .sum::<usize>()
            * word_bytes;
        (count, memory)
    }

    /// Return all `(key, value)` pairs as deep copies.
    pub fn all_pairs(&self) -> Vec<(Term, Term)> {
        // Copy OUT into the reader's arena (see `get`): the returned terms are
        // the reader's to own/GC, never aliases into the table-owned store.
        let mut arena = Arena::current();
        self.read()
            .iter()
            .map(|(k, v)| (k.copy_into(&mut arena), v.copy_into(&mut arena)))
            .collect()
    }
}

impl Default for PersistentTermTable {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_snapshot_releases_the_lock_and_retains_detached_roots() {
        let table = PersistentTermTable::new();
        table.put(Term::int(1), Term::tuple2(Term::int(2), Term::int(3)));

        let snapshot = table.info_snapshot();
        let expected = PersistentTermTable::measure_info_snapshot(&snapshot);

        let write_guard = table
            .inner
            .try_write()
            .expect("info snapshot must release the table read lock");
        drop(write_guard);
        table.erase_all();

        assert_eq!(expected.0, 1);
        assert_eq!(
            PersistentTermTable::measure_info_snapshot(&snapshot),
            expected,
            "detached roots must outlive later table mutation"
        );
    }
}
