//! Per-VM persistent-term store (Chain S Phase 1).

use std::collections::HashMap;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_term::{Arena, ReprView, Term};

// ---------------------------------------------------------------------------
// Term heap-word estimator
// ---------------------------------------------------------------------------

/// Estimate the BEAM heap-word footprint of a term.
///
/// This mirrors OTP's `copy_shared_calculate` word-counting model
/// (`erts/emulator/beam/copy.c`): each term variant contributes a number
/// of heap words proportional to its content rather than a flat constant.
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
    let mut stack: Vec<&Term> = vec![term];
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

/// A persistent_term value guaranteed off-heap (table-owned `Box`-RAII cells,
/// not any process's collectable young `Region`).
///
/// The compile-time half of the store's ownership-boundary guard, mirroring
/// `dreamvm-ets::Stored`: the store holds `HashMap<Term, OffHeap>`, and an
/// `OffHeap` can ONLY be built by [`OffHeap::detach`] (`copy_into(off_heap)`),
/// so a value cannot be stored by a sharing `clone` that would dangle after the
/// putting process GCs. `Deref<Target = Term>` keeps read sites unchanged.
#[derive(Debug, Clone, PartialEq)]
struct OffHeap(Term);

impl OffHeap {
    /// Detach `t` into the table-owned off-heap arena. The only constructor.
    #[inline]
    fn detach(t: &Term) -> OffHeap {
        let off = t.copy_into(&mut Arena::off_heap());
        off.debug_assert_off_heap("persistent_term store");
        OffHeap(off)
    }

    /// Unwrap to the inner off-heap term (e.g. `put`'s returned previous value).
    #[inline]
    fn into_term(self) -> Term {
        self.0
    }
}

impl std::ops::Deref for OffHeap {
    type Target = Term;
    #[inline]
    fn deref(&self) -> &Term {
        &self.0
    }
}

impl PartialEq<Term> for OffHeap {
    #[inline]
    fn eq(&self, other: &Term) -> bool {
        &self.0 == other
    }
}

/// Per-VM persistent-term store.
///
/// Each `Scheduler` owns one `PersistentTermTable` via `Arc`. All
/// `persistent_term:*` BIF calls for that VM use this instance, so two VMs
/// in the same process never share persistent-term state. Values are stored as
/// [`OffHeap`], guaranteeing at compile time that no stored value shares a
/// process-collectable arena cell.
pub struct PersistentTermTable {
    inner: RwLock<HashMap<Term, OffHeap>>,
}

impl PersistentTermTable {
    /// Create a new, empty table.
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
        }
    }

    /// Acquire a shared (read) lock. Panics on lock poisoning.
    fn read(&self) -> RwLockReadGuard<'_, HashMap<Term, OffHeap>> {
        self.inner.read().expect("persistent-term RwLock poisoned")
    }

    /// Acquire an exclusive (write) lock. Panics on lock poisoning.
    fn write(&self) -> RwLockWriteGuard<'_, HashMap<Term, OffHeap>> {
        self.inner.write().expect("persistent-term RwLock poisoned")
    }

    /// Insert or replace `key -> value`. Returns the previous value if any.
    ///
    /// The key and value are deep-copied into the heap-independent, table-owned
    /// `Box`-RAII cons form (`Arena::off_heap`) BEFORE storage -- exactly as
    /// `ets:insert` does (`dreamvm-ets`, design section 3.3). persistent_term is
    /// off-heap w.r.t. any process's collectable arena: a process GC must never
    /// relocate or reclaim a stored cons cell out from under the table. Without
    /// this, a process that stores an arena-resident term and then GCs leaves the
    /// store pointing at a bulk-reclaimed young cell -- a use-after-free / value
    /// divergence (the `erl_features:keywords` failure the compiler hit). Under
    /// flip-OFF `copy_into` is behaviourally `clone`, so this is inert there.
    pub fn put(&self, key: Term, value: Term) -> Option<Term> {
        let key = key.copy_into(&mut Arena::off_heap());
        key.debug_assert_off_heap("persistent_term:put key");
        self.write()
            .insert(key, OffHeap::detach(&value))
            .map(OffHeap::into_term)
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
        // Off-heap before storage (see `put` -- same table-owned discipline).
        // The `=:=` compare against the incoming `value` is value-based, so
        // off-heaping first does not change the present-with-same-value branch.
        let key = key.copy_into(&mut Arena::off_heap());
        key.debug_assert_off_heap("persistent_term:put_new key");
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

    /// Look up `key`, returning a copy of the stored value into the looking-up
    /// process's arena, or `None`.
    ///
    /// The copy-OUT mirrors `ets:lookup` (design section 3.3): the reader owns
    /// an arena-resident copy it can GC as its own, and never holds a pointer
    /// into the table-owned store (which a later `erase` would dangle). Under
    /// flip-OFF `copy_into(current)` is behaviourally `clone`.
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

    /// Return `(count, memory_bytes)`.
    ///
    /// `memory` is a DREAM-side estimate of the heap memory occupied by all
    /// stored key-value pairs.  It walks each term via [`term_heap_words`]
    /// and sums word counts, then multiplies by the machine word size.  A
    /// per-entry overhead of [`ENTRY_OVERHEAD_WORDS`] is added to mirror
    /// OTP's `ErtsLiteralArea` bookkeeping overhead (`global.h:956`
    /// `ERTS_LITERAL_AREA_SIZE`).
    ///
    /// The figure is a DREAM-side estimate, not an exact byte count: DREAM's
    /// `Repr` is a Rust enum with a different memory layout from BEAM's
    /// boxed-pointer representation.  It is proportional to the real term
    /// content (large tuples, long binaries, and nested structures produce
    /// proportionally larger values), unlike the previous flat constant
    /// `count * size_of::<Term>() * 2` which was 10-100x lower than OTP for
    /// non-trivial terms.  Exact byte parity with OTP is not required; the map
    /// key/shape (`#{count => N, memory => Bytes}`) matches OTP 29.0.1.
    pub fn info(&self) -> (usize, usize) {
        let guard = self.read();
        let count = guard.len();
        let word_bytes = std::mem::size_of::<usize>();
        let memory: usize = guard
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
