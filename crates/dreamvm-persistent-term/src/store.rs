//! Per-VM storage and memory accounting for `persistent_term`.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_term::{Arena, OffHeapTerm, ReprView, Term};
use rustc_hash::FxHasher;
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
/// The compile-time half of the store's ownership-boundary guard. Every shard
/// holds `HashMap<OffHeap, OffHeap>`, and an `OffHeap` can only be built by
/// [`OffHeapTerm::detach`] (`copy_into(off_heap)` plus the debug tripwire), so
/// no stored root can share a cell that dangles after the putting process GCs.
/// `Deref<Target = Term>` keeps read sites unchanged.
///
/// This is the shared [`dreamvm_term::OffHeapTerm`] primitive (the same detach
/// ETS and the timer wheel use); the store has no value-specific behaviour
/// beyond `detach` / `into_term` / `Deref` / `PartialEq<Term>`, so it is a plain
/// alias rather than a wrapper.
type OffHeap = OffHeapTerm;
type StoreMap = HashMap<OffHeap, OffHeap>;
type ReadGuards<'a> = SmallVec<[RwLockReadGuard<'a, StoreMap>; SHARD_COUNT]>;
type WriteGuards<'a> = SmallVec<[RwLockWriteGuard<'a, StoreMap>; SHARD_COUNT]>;
type InfoSnapshot = SmallVec<[(OffHeap, OffHeap); 8]>;

/// Number of independent point-operation locks. Must remain a power of two.
const SHARD_COUNT: usize = 16;
const SHARD_MASK: u64 = (SHARD_COUNT as u64) - 1;

fn shard_index(key: &Term) -> usize {
    let mut hasher = FxHasher::default();
    key.hash(&mut hasher);
    (hasher.finish() & SHARD_MASK) as usize
}

/// Per-VM persistent-term store.
///
/// Each `Scheduler` owns one `PersistentTermTable` via `Arc`. All
/// `persistent_term:*` BIF calls for that VM use this instance, so two VMs
/// in the same process never share persistent-term state. Values are stored as
/// [`OffHeapTerm`], guaranteeing at compile time that no stored value shares a
/// process-collectable arena cell.
pub struct PersistentTermTable {
    shards: [RwLock<StoreMap>; SHARD_COUNT],
}

impl PersistentTermTable {
    /// Create a new, empty table.
    pub fn new() -> Self {
        Self {
            shards: core::array::from_fn(|_| RwLock::new(HashMap::new())),
        }
    }

    /// Acquire one key's shared shard lock. Panics on lock poisoning.
    fn read(&self, key: &Term) -> RwLockReadGuard<'_, StoreMap> {
        self.shards[shard_index(key)]
            .read()
            .expect("persistent-term shard poisoned")
    }

    /// Acquire one key's exclusive shard lock. Panics on lock poisoning.
    fn write(&self, key: &Term) -> RwLockWriteGuard<'_, StoreMap> {
        self.shards[shard_index(key)]
            .write()
            .expect("persistent-term shard poisoned")
    }

    /// Acquire every shared lock in shard order for a coherent VM-wide view.
    fn read_all(&self) -> ReadGuards<'_> {
        self.shards
            .iter()
            .map(|shard| shard.read().expect("persistent-term shard poisoned"))
            .collect()
    }

    /// Acquire every exclusive lock in shard order for an atomic VM-wide edit.
    fn write_all(&self) -> WriteGuards<'_> {
        self.shards
            .iter()
            .map(|shard| shard.write().expect("persistent-term shard poisoned"))
            .collect()
    }

    /// Insert or replace the value for `key`, returning the previous value if
    /// any.
    ///
    /// Both key and value are detached into heap-independent, table-owned
    /// storage ([`OffHeapTerm::detach`]) before the map is updated, so a
    /// process garbage collection can never relocate or reclaim a stored cell
    /// out from under the table. A reader always receives its own copy (see
    /// [`PersistentTermTable::get`]), never an alias into this storage.
    ///
    /// # Panics
    ///
    /// Panics if `key`'s shard [`RwLock`](std::sync::RwLock) is poisoned,
    /// i.e. another thread panicked while holding that shard's write lock.
    /// The table has no recovery path for a poisoned shard: a torn insert
    /// left the map in an unknown state, so continuing would risk handing
    /// back a stale or partially-written value.
    pub fn put(&self, key: Term, value: Term) -> Option<Term> {
        let shard_index = shard_index(&key);
        let key = OffHeap::detach(&key);
        self.shards[shard_index]
            .write()
            .expect("persistent-term shard poisoned")
            .insert(key, OffHeap::detach(&value))
            .map(OffHeap::into_term)
    }

    /// Atomically insert or replace `key -> value` only when the stored value
    /// is not exactly equal to `value`.
    ///
    /// Returns `true` after publishing an insertion or replacement and
    /// `false` when the key already held the exact value. The equality check
    /// and possible publication share one shard write lock, so concurrent
    /// callers cannot publish duplicate no-op replacements.
    ///
    /// # Panics
    ///
    /// Panics if `key`'s shard [`RwLock`](std::sync::RwLock) is poisoned.
    pub fn put_if_changed(&self, key: Term, value: Term) -> bool {
        use std::collections::hash_map::Entry;

        let shard_index = shard_index(&key);
        let key = OffHeap::detach(&key);
        let value = OffHeap::detach(&value);
        let mut guard = self.shards[shard_index]
            .write()
            .expect("persistent-term shard poisoned");
        match guard.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(value);
                true
            }
            Entry::Occupied(mut entry) if entry.get() != &value => {
                entry.insert(value);
                true
            }
            Entry::Occupied(_) => false,
        }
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
        // Off-heap before storage, following `put`'s table-owned discipline.
        // The `=:=` compare against the incoming `value` is value-based, so
        // off-heaping first does not change the present-with-same-value branch.
        let shard_index = shard_index(&key);
        let key = OffHeap::detach(&key);
        let value = OffHeap::detach(&value);
        let mut guard = self.shards[shard_index]
            .write()
            .expect("persistent-term shard poisoned");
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
        self.read(key).get(key).map(|v| v.copy_into(&mut arena))
    }

    /// Remove the entry for `key`. Returns `true` if it was present.
    pub fn erase(&self, key: &Term) -> bool {
        self.write(key).remove(key).is_some()
    }

    /// Remove all entries. Returns the count removed.
    pub fn erase_all(&self) -> usize {
        let mut guards = self.write_all();
        let count = guards.iter().map(|shard| shard.len()).sum();
        for shard in &mut guards {
            shard.clear();
        }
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
        let guards = self.read_all();
        guards
            .iter()
            .flat_map(|shard| shard.iter())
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
        let guards = self.read_all();
        guards
            .iter()
            .flat_map(|shard| shard.iter())
            .map(|(key, value)| (key.copy_into(&mut arena), value.copy_into(&mut arena)))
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
    use std::sync::{Arc, Barrier, mpsc};
    use std::time::Duration;

    #[test]
    fn info_snapshot_releases_the_lock_and_retains_detached_roots() {
        let table = PersistentTermTable::new();
        table.put(Term::int(1), Term::tuple2(Term::int(2), Term::int(3)));

        let snapshot = table.info_snapshot();
        let expected = PersistentTermTable::measure_info_snapshot(&snapshot);

        for shard in &table.shards {
            let write_guard = shard
                .try_write()
                .expect("info snapshot must release every shard read lock");
            drop(write_guard);
        }
        table.erase_all();

        assert_eq!(expected.0, 1);
        assert_eq!(
            PersistentTermTable::measure_info_snapshot(&snapshot),
            expected,
            "detached roots must outlive later table mutation"
        );
    }

    #[test]
    fn point_reads_on_distinct_shards_do_not_share_a_lock() {
        let first = Term::int(0);
        let second_value = (1..)
            .find(|candidate| shard_index(&Term::int(*candidate)) != shard_index(&first))
            .expect("integer keys must cover multiple shards");
        let second = Term::int(second_value);

        let table = Arc::new(PersistentTermTable::new());
        table.put(first.clone(), Term::int(10));
        table.put(second, Term::int(20));

        let blocked_shard = shard_index(&first);
        let write_guard = table.shards[blocked_shard]
            .write()
            .expect("persistent-term shard poisoned");
        let reader_table = Arc::clone(&table);
        let (sender, receiver) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            sender
                .send(
                    reader_table
                        .get(&Term::int(second_value))
                        .and_then(|term| term.as_int()),
                )
                .expect("test receiver remains live");
        });

        let result = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("another shard's point read must not wait for this write lock");
        drop(write_guard);
        reader.join().expect("persistent-term reader panicked");

        assert_eq!(result, Some(20));
    }

    #[test]
    fn concurrent_put_new_keeps_one_exact_duplicate_key_winner() {
        let table = Arc::new(PersistentTermTable::new());
        let start = Arc::new(Barrier::new(3));
        let (sender, receiver) = mpsc::channel();
        let mut writers = Vec::new();

        for value in [10, 20] {
            let table = Arc::clone(&table);
            let start = Arc::clone(&start);
            let sender = sender.clone();
            writers.push(std::thread::spawn(move || {
                start.wait();
                sender
                    .send(table.put_new(Term::int(7), Term::int(value)))
                    .expect("test receiver remains live");
            }));
        }

        start.wait();
        let first = receiver.recv().expect("first writer reports");
        let second = receiver.recv().expect("second writer reports");
        for writer in writers {
            writer.join().expect("persistent-term writer panicked");
        }

        assert!(
            matches!(
                (first, second),
                (
                    PutNewOutcome::Inserted,
                    PutNewOutcome::AlreadyPresentDifferent
                ) | (
                    PutNewOutcome::AlreadyPresentDifferent,
                    PutNewOutcome::Inserted
                )
            ),
            "one same-key insert must win atomically"
        );
        assert!(matches!(
            table.get(&Term::int(7)).and_then(|term| term.as_int()),
            Some(10 | 20)
        ));
    }

    #[test]
    fn put_if_changed_is_atomic_and_skips_exact_no_op_publication() {
        let table = Arc::new(PersistentTermTable::new());
        let start = Arc::new(Barrier::new(3));
        let (sender, receiver) = mpsc::channel();
        let mut writers = Vec::new();

        for _ in 0..2 {
            let table = Arc::clone(&table);
            let start = Arc::clone(&start);
            let sender = sender.clone();
            writers.push(std::thread::spawn(move || {
                start.wait();
                sender
                    .send(table.put_if_changed(Term::int(7), Term::int(10)))
                    .expect("test receiver remains live");
            }));
        }

        start.wait();
        let first = receiver.recv().expect("first writer reports");
        let second = receiver.recv().expect("second writer reports");
        for writer in writers {
            writer.join().expect("persistent-term writer panicked");
        }
        assert_ne!(first, second, "only one identical candidate may publish");
        assert_eq!(table.get(&Term::int(7)), Some(Term::int(10)));

        assert!(!table.put_if_changed(Term::int(7), Term::int(10)));
        assert!(table.put_if_changed(Term::int(7), Term::int(11)));
        assert_eq!(table.get(&Term::int(7)), Some(Term::int(11)));
    }

    #[test]
    fn vm_wide_operations_cover_every_shard() {
        let table = PersistentTermTable::new();
        let mut keys = [None; SHARD_COUNT];
        for candidate in 0..10_000 {
            let key = Term::int(candidate);
            keys[shard_index(&key)].get_or_insert(candidate);
            if keys.iter().all(Option::is_some) {
                break;
            }
        }
        assert!(keys.iter().all(Option::is_some));

        for key in keys.into_iter().flatten() {
            table.put(Term::int(key), Term::int(key + 1));
        }

        assert_eq!(table.info().0, SHARD_COUNT);
        assert_eq!(table.all_pairs().len(), SHARD_COUNT);
        assert_eq!(table.erase_all(), SHARD_COUNT);
        assert_eq!(table.info().0, 0);
    }
}
