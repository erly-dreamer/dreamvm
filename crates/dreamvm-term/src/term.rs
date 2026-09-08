//! `Term`, the foundational BEAM value type.
//!
//! `Term` is the universal currency across every BEAM-facing surface in DREAM:
//! a single tagged `u64` machine word (see [`Term`]). Immediate values (small
//! integers, atoms, nil, the internal non-value sentinel) ride inline in the
//! word; cons cells and other heap-backed payloads use tagged pointers. The
//! representation-shaped match surface is the borrowed and owned projections
//! produced by `view` / `view_mut` / `into_repr_owned`.
//!
//! ## BEAM term ordering
//!
//! BEAM imposes a total order across all term types:
//!
//! ```text
//! number < atom < ref < fun < port < pid < tuple < record < map < nil < list < binary
//! ```
//!
//! This ordering is implemented on `PartialOrd` / `Ord`. The integer rank of
//! each variant is returned by `term_rank`; cross-type comparisons compare
//! ranks first, then the values within a rank.
//!
//! ## Bignums
//!
//! Integers outside the small-immediate range box as bignums. Arithmetic BIFs
//! promote a small integer to a bignum on overflow and demote back to a small
//! integer when the result fits, matching OTP's normalize-to-small behaviour
//! (`IS_SSMALL` check).
//!
//! ## Formatting
//!
//! [`Term`]'s [`std::fmt::Display`] and [`std::fmt::Debug`] implementations
//! walk compound terms iteratively. Formatting an accepted nested term does
//! not depend on the native thread stack. Flat tuples, maps, records, and list
//! spines keep constant traversal state with respect to width; deterministic
//! display of a HAMT map still sorts one borrowed pair vector. Output remains
//! proportional to the formatted value, and formatter errors are returned to
//! the caller without completing the traversal.
//!
//! ## `BifRef`
//!
//! `BifRef` is a sibling type in `dreamvm-term`, not a `Term` variant. It is an
//! IR-internal operand handle, not a BEAM term; the IR layer wraps it in its
//! own operand enum.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use erly_symbols::Atom;
use num_bigint::{BigInt as NumBigInt, BigUint as NumBigUint};
use num_traits::ToPrimitive;
use smallvec::SmallVec;

use crate::binary_data::{BinaryData, ON_HEAP_BINARY_LIMIT};
use crate::binary_storage::BinaryStorage;
use crate::bit_binary::{self, BitBinary, ON_HEAP_BITS_LIMIT};
use crate::match_context::BinaryMatchContext;
use crate::resource::ResourceRef;
use crate::tagged::{self, Boxed};
use crate::{AtomIndex, MagicPayload, NativeResourceBinaryLease, Pid, Port, Ref, ReprView};

/// The maximum entry count for a `Repr::Map` (sorted-Vec representation).
/// Maps with more entries use `Repr::HamtMap`. Matches OTP's `MAP_SMALL_MAP_LIMIT`
/// (`erts/emulator/beam/erl_map.h`, line 96: `#define MAP_SMALL_MAP_LIMIT (32)`).
const MAP_SMALL_MAP_LIMIT: usize = 32;

/// The `BuildHasher` that routes keys through DREAM's large-map trie.
///
/// Deliberately **not** `RandomState`. A per-process random seed would make a
/// large map's representation order differ between runs of the same program,
/// and that order is directly observable through `maps:keys/1`,
/// `maps:values/1`, `maps:to_list/1`, `maps:iterator/1`, `maps:fold/3`, and
/// map comprehensions. BEAM leaves the order unspecified, but an order that
/// changes run to run also makes DREAM's own recorded baselines unstable.
pub type MapKeyBuildHasher = std::hash::BuildHasherDefault<crate::otp_hamt::MapKeyHasher64>;

/// The persistent hash-array-mapped trie backing a `Repr::HamtMap` (>32
/// entries).
///
/// Keys route through [`MapKeyBuildHasher`], so the trie shape -- and with it
/// the enumeration order every undefined-order map surface reports -- is a
/// deterministic function of the map's contents.
pub type HamtStore =
    imbl::GenericHashMap<Term, Term, MapKeyBuildHasher, imbl::shared_ptr::DefaultSharedPtr>;

/// Shared storage for a large map and its lazily-built iteration snapshot.
///
/// HAMT entries are recursively detached at construction, so both the
/// persistent root and snapshots cloned from it are stable across process
/// collection and destination-aware copying. The snapshot is deliberately not
/// part of map identity: equality, ordering, and hashing inspect only `map`
/// through `ReprView`. When an [`crate::OffHeapTerm`] shares this storage
/// across threads, `OnceLock` is the sole mutation point: racing builders
/// publish one complete immutable snapshot and every loser reuses the winner.
#[derive(Debug)]
pub(crate) struct HamtMapStorage {
    pub(crate) map: HamtStore,
    iteration: OnceLock<Arc<HamtIterationSnapshotData>>,
    canonical_order: OnceLock<Option<Arc<HamtCanonicalOrder>>>,
}

impl HamtMapStorage {
    // `Term` is structurally !Send to prevent process-local words crossing a
    // thread boundary directly. Large-map entries are recursively detached
    // before this constructor, so the shared storage follows the same
    // intentional atomic-owner discipline as `tagged::boxed_alloc`'s detached
    // `Arc<Boxed>` path. `OffHeapTerm`, not this private Arc, remains the typed
    // cross-thread boundary.
    #[allow(clippy::arc_with_non_send_sync)]
    fn new(map: HamtStore) -> Arc<Self> {
        Arc::new(Self {
            map,
            iteration: OnceLock::new(),
            canonical_order: OnceLock::new(),
        })
    }

    fn canonical_order(&self) -> Option<Arc<HamtCanonicalOrder>> {
        self.canonical_order
            .get_or_init(|| HamtCanonicalOrder::build(&self.map))
            .clone()
    }
}

/// The ascending-term-order key schedule shared by repeated HAMT comparison
/// and hashing.
///
/// Map comparison and map hashing both need the entries in ascending key term
/// order, which a HAMT's own traversal does not provide. Building the sorted
/// key list once per map amortises that across every later comparison of the
/// same map. A map holding a VM-local identity key (internal pid / port / ref)
/// gets no schedule: its key order can change when the node's distribution
/// identity changes, so a cached order could go stale.
#[derive(Debug)]
struct HamtCanonicalOrder {
    keys: Box<[Term]>,
}

impl HamtCanonicalOrder {
    fn build(map: &HamtStore) -> Option<Arc<Self>> {
        if !map.keys().all(term_order_is_stable) {
            return None;
        }

        let mut keys: Vec<_> = map.keys().cloned().collect();
        keys.sort_unstable();

        // Keys come exclusively from recursively detached HAMT storage. As
        // with the iteration snapshot, OffHeapTerm remains the public
        // cross-thread boundary for this intentionally atomic owner.
        #[allow(clippy::arc_with_non_send_sync)]
        Some(Arc::new(Self {
            keys: keys.into_boxed_slice(),
        }))
    }
}

/// State of the lazy, representation-order snapshot used by large-map
/// iterators.
///
/// This is a VM-internal scheduling seam. The snapshot retains one cloned
/// key/value handle per entry after the first traversal. Those handles are
/// safe to share because every HAMT entry is recursively detached before the
/// HAMT can be constructed.
#[doc(hidden)]
pub enum HamtIterationSnapshot {
    /// Another traversal already published the immutable snapshot.
    Ready(Arc<HamtIterationSnapshotData>),
    /// The snapshot must be assembled in bounded scheduler slices.
    Building(HamtIterationSnapshotBuilder),
}

/// Incremental builder for a large-map iteration snapshot.
///
/// Callers choose a finite `limit` for each [`advance`](Self::advance) call.
/// The iterator can retain `Term`s without reporting GC roots because its
/// source is exclusively the HAMT's recursively detached interior.
#[doc(hidden)]
pub struct HamtIterationSnapshotBuilder {
    storage: Arc<HamtMapStorage>,
    entries: Box<dyn Iterator<Item = (Term, Term)>>,
    chunks: imbl::Vector<Arc<[(Term, Term)]>>,
    chunk_size: Option<usize>,
    total: usize,
    remaining: usize,
}

/// Immutable chunked view of a large map's representation-order associations.
///
/// Chunked storage keeps both construction and publication bounded: completing
/// a very large snapshot never copies all associations into one final
/// contiguous allocation.
#[doc(hidden)]
#[derive(Debug)]
pub struct HamtIterationSnapshotData {
    chunks: imbl::Vector<Arc<[(Term, Term)]>>,
    chunk_size: usize,
    len: usize,
}

impl HamtIterationSnapshotData {
    /// Number of associations in this snapshot.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the snapshot contains no associations.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Borrow one association by its opaque linear continuation index.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&(Term, Term)> {
        if index >= self.len {
            return None;
        }
        self.chunks
            .get(index / self.chunk_size)
            .and_then(|chunk| chunk.get(index % self.chunk_size))
    }

    /// Iterate over every association in representation order.
    pub fn iter(&self) -> impl Iterator<Item = &(Term, Term)> {
        self.chunks.iter().flat_map(|chunk| chunk.iter())
    }
}

impl HamtIterationSnapshotBuilder {
    /// Copy at most `limit` detached associations into the snapshot.
    ///
    /// Returns the published snapshot when construction completes. Publication
    /// is once-only and race-safe: if another builder won the race, its
    /// snapshot is returned. A builder's caller must use the same positive
    /// `limit` for every slice; that value becomes the immutable chunk width.
    ///
    /// # Panics
    ///
    /// Panics if `limit` is `0` (a slice must make progress toward
    /// completion), or if `limit` differs from the value an earlier call on
    /// this same builder used (the first call's `limit` fixes the chunk
    /// width for the whole snapshot; every later call must reuse it).
    #[must_use]
    pub fn advance(&mut self, limit: usize) -> Option<Arc<HamtIterationSnapshotData>> {
        assert!(limit > 0, "a snapshot slice must make progress");
        // A competing traversal may have published while this continuation
        // was parked. Reuse its result immediately instead of completing a
        // redundant candidate snapshot.
        if let Some(snapshot) = self.storage.iteration.get() {
            return Some(snapshot.clone());
        }
        match self.chunk_size {
            Some(chunk_size) => assert_eq!(
                chunk_size, limit,
                "one snapshot builder must use a stable slice bound"
            ),
            None => self.chunk_size = Some(limit),
        }
        let count = self.remaining.min(limit);
        let mut chunk = Vec::with_capacity(count);
        chunk.extend(self.entries.by_ref().take(count));
        self.chunks.push_back(Arc::from(chunk.into_boxed_slice()));
        self.remaining -= count;
        if self.remaining != 0 {
            return None;
        }

        debug_assert!(self.entries.next().is_none());
        // Snapshot handles come exclusively from the recursively detached
        // HAMT above. As with `HamtMapStorage::new`, the Arc is deliberately
        // atomic because detached boxed graphs may cross through OffHeapTerm;
        // raw `Term` remains !Send at the public type boundary.
        #[allow(clippy::arc_with_non_send_sync)]
        let snapshot = Arc::new(HamtIterationSnapshotData {
            chunks: std::mem::take(&mut self.chunks),
            chunk_size: self
                .chunk_size
                .expect("advance establishes a positive chunk size"),
            len: self.total,
        });
        let _ = self.storage.iteration.set(snapshot);
        Some(
            self.storage
                .iteration
                .get()
                .expect("this builder or a racing builder published the snapshot")
                .clone(),
        )
    }

    /// Number of associations not yet copied into the candidate snapshot.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.remaining
    }
}

/// Convert an unsigned bignum magnitude with OTP's target-word-sized limb algorithm.
///
/// OTP's `big_to_double` does not convert the mathematical integer in one
/// correctly-rounded operation. It walks the bignum from its most-significant
/// machine-word digit to its least-significant digit, performing a separate
/// floating-point multiply and add for every digit. Reproduce that sequence so
/// values near a rounding boundary have the same bits as C BEAM.
///
/// Returns `None` as soon as the magnitude becomes non-finite, matching
/// `big_to_double`'s overflow result. Signed callers apply the sign only after
/// this complete magnitude conversion.
///
/// The 64-bit path is differentially pinned against OTP 29.0.5. The 32-bit
/// path mirrors OTP's `D_EXP == 32` source branch, but needs a 32-bit OTP
/// oracle before it is release-qualified.
#[must_use]
#[inline]
pub fn biguint_to_f64(value: &NumBigUint) -> Option<f64> {
    let mut converted = 0.0;

    #[cfg(target_pointer_width = "64")]
    {
        // OTP: D_EXP == 64, D_BASE == 2^64.
        const DIGIT_BASE: f64 = 18_446_744_073_709_551_616.0;
        for digit in value.iter_u64_digits().rev() {
            // Keep these as distinct operations. OTP performs one rounded
            // multiply followed by one rounded addition for every digit.
            converted *= DIGIT_BASE;
            converted += digit as f64;
            if !converted.is_finite() {
                return None;
            }
        }
    }

    #[cfg(target_pointer_width = "32")]
    {
        // OTP: D_EXP == 32, D_BASE == 2^32.
        const DIGIT_BASE: f64 = 4_294_967_296.0;
        for digit in value.iter_u32_digits().rev() {
            converted *= DIGIT_BASE;
            converted += f64::from(digit);
            if !converted.is_finite() {
                return None;
            }
        }
    }

    Some(converted)
}

/// Convert a signed bignum with OTP's target-word-sized limb algorithm.
///
/// The magnitude is converted by [`biguint_to_f64`], and the sign is applied
/// only after the complete finite magnitude has been produced, matching
/// `big_to_double`.
#[must_use]
#[inline]
pub fn bigint_to_f64(value: &NumBigInt) -> Option<f64> {
    let converted = biguint_to_f64(value.magnitude())?;
    Some(if value.sign() == num_bigint::Sign::Minus {
        -converted
    } else {
        converted
    })
}

/// Build a [`HamtStore`] HAMT interior, copying every key and value into
/// heap-independent storage when process arenas are enabled. A HAMT is
/// structurally shared (`Arc`-backed); the in-place boxed-interior trace skips
/// it (a rewrite of a shared node would alias every clone, in this process and
/// in others / ETS / persistent_term -- a UAF), so its interior cons MUST be the
/// heap-independent form, never arena-resident. `copy_into(off_heap)` is
/// value-preserving, so the map's value-based
/// `Hash`/`Eq`/ordering are unchanged.
///
/// Without process arenas this is an ordinary collection because every term is
/// already independently owned.
#[inline]
fn hamt_from_sorted_pairs(pairs: Vec<(Term, Term)>) -> HamtStore {
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    {
        let mut off = crate::Arena::off_heap();
        pairs
            .into_iter()
            .map(|(k, v)| (k.copy_into(&mut off), v.copy_into(&mut off)))
            .collect()
    }
    #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
    {
        pairs.into_iter().collect()
    }
}

/// Off-heap every key/value of an already-built HamtMap (the `hamt_map`
/// direct-construction path). See [`hamt_from_sorted_pairs`].
#[inline]
fn hamt_off_heap(hamt: HamtStore) -> HamtStore {
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    {
        let mut off = crate::Arena::off_heap();
        hamt.into_iter()
            .map(|(k, v)| (k.copy_into(&mut off), v.copy_into(&mut off)))
            .collect()
    }
    #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
    {
        hamt
    }
}

// ---------------------------------------------------------------------------
// SortedMap -- compile-time sorted-key invariant for Repr::Map
// ---------------------------------------------------------------------------

/// A flat-map key-value vector, sorted in strictly ascending BEAM term order
/// with no duplicate keys when constructed.
///
/// `SortedMap::new` sorts and de-duplicates, while
/// `SortedMap::from_sorted_unchecked` asserts the construction-time invariant
/// in every build. OTP Internal pid/port/ref ordering can later change when the
/// VM's distribution identity changes. OTP preserves a retained flat map's
/// physical slots in that case rather than repairing it; DREAM does the same.
/// The private preserved-order constructor carries an already-existing
/// lifecycle-stale layout through mutation without silently sorting it.
///
/// ## OTP-compatible ordering
///
/// Keys are stored in BEAM term order (`Term: Ord`), which uses lexicographic
/// string order for atoms. That is also the order BEAM compares two maps in:
/// size first, then the key sets in ascending term order, then the values in
/// ascending key order. OTP's flat map physically stores its atom run in
/// atom-table-index order instead, but that is a C BEAM storage detail its
/// comparator resolves away (`compare_flatmap_atom_keys` picks the smallest
/// differing atom by `erts_cmp_atoms`, i.e. by name), so DREAM's stored order
/// is directly the comparison order.
///
/// An internal identity key can change its visible node incarnation while
/// retaining identity, making an existing map's order stale. Point operations
/// therefore validate a binary-search candidate by exact equality and fall back
/// to a bounded equality scan when the physical order is stale. Map equality,
/// hashing, and `<`/`>` comparison all consume that retained physical pair
/// stream, exactly as OTP consumes a stale flat map's preserved slots.
#[derive(Debug, Clone)]
pub struct SortedMap(Vec<(Term, Term)>);

impl SortedMap {
    /// Build a `SortedMap` from unsorted, potentially-duplicate pairs.
    ///
    /// Stable-sorts the input in ascending BEAM term order by key, then
    /// de-duplicates in place, keeping the last value (matching
    /// `maps:from_list/1` semantics). The returned map retains the input
    /// vector's backing allocation.
    ///
    /// OTP source: `maps:from_list/1`, later value for a duplicate key wins;
    /// `cmp_term` is the sort predicate.
    pub fn new(mut pairs: Vec<(Term, Term)>) -> Self {
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        pairs.dedup_by(|later, earlier| {
            if later.0 == earlier.0 {
                // `dedup_by` removes `later`; move its winning value into the
                // retained first key slot before it does.
                std::mem::swap(&mut later.1, &mut earlier.1);
                true
            } else {
                false
            }
        });
        SortedMap(pairs)
    }

    /// Build a `SortedMap` from pairs that the caller guarantees are already
    /// in strictly-ascending BEAM term order with no duplicate keys.
    ///
    /// # Caller contract
    ///
    /// The caller asserts that `pairs` is already sorted by key in strictly
    /// ascending BEAM term order with no duplicate keys. A hard `assert!` fires
    /// in both debug and release builds when the invariant is violated, so a
    /// bug at the call site produces an immediate panic rather than silent map
    /// corruption. Call sites that hold the invariant by construction (e.g. a
    /// `binary_search_by`-driven insert into a pre-sorted Vec, or a literal
    /// sequence in known lexicographic order) must document the reason in a
    /// `// SAFETY:` comment.
    ///
    /// Use `SortedMap::new` when the ordering is not already established.
    ///
    /// # Naming
    ///
    /// The `_unchecked` suffix signals that *correctness is the caller's
    /// responsibility* (analogous to `std` unsafe APIs), not that the function
    /// skips all checks -- in fact it asserts in both build modes.
    #[inline]
    pub(crate) fn from_sorted_unchecked(pairs: Vec<(Term, Term)>) -> Self {
        assert!(
            pairs.windows(2).all(|w| w[0].0 < w[1].0),
            "SortedMap::from_sorted_unchecked: keys must be strictly-ascending in BEAM \
             term order (use SortedMap::new if order is unknown)"
        );
        SortedMap(pairs)
    }

    /// Rebuild a flat map while preserving its existing enumeration order.
    ///
    /// An internal pid/ref/port key compares through the VM's current node
    /// incarnation. Starting or stopping distribution can therefore make a
    /// previously sorted flat-map order stale without changing any key's
    /// identity. OTP preserves that stored order and still finds keys by exact
    /// equality. Mutation paths use this constructor after a validated binary
    /// search with a bounded equality fallback so update/remove do not silently
    /// recanonicalize enumeration.
    pub(crate) fn from_preserved_order(pairs: Vec<(Term, Term)>) -> Self {
        SortedMap(pairs)
    }

    /// The number of key-value pairs.
    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Returns `true` iff the map has no entries.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Borrow the underlying sorted pairs.
    #[inline]
    pub fn as_slice(&self) -> &[(Term, Term)] {
        &self.0
    }

    /// Consume the `SortedMap`, returning the owned pairs in stored order.
    ///
    /// A retained map can be lifecycle-stale, so the returned vector is not
    /// necessarily sorted by the keys' current visible identities. Callers
    /// that require canonical current order must sort explicitly.
    #[inline]
    pub fn into_vec(self) -> Vec<(Term, Term)> {
        self.0
    }

    /// Iterate over the sorted key-value pairs.
    #[inline]
    pub fn iter(&self) -> std::slice::Iter<'_, (Term, Term)> {
        self.0.iter()
    }

    /// Mutably borrow the underlying sorted pairs for a collector-controlled
    /// boxed-interior trace. The live copying collector evacuates each interior
    /// key/value cons cell into to-space and rewrites the slot in place. The
    /// migration bridge uses the same slots to prove future rewrite coverage.
    ///
    /// # Why this does NOT break the sort invariant
    ///
    /// A copying GC relocates a cons cell to a new address but does not change
    /// the *logical term* it represents; `Term: Ord` projects through `view()`
    /// and walks the spine by value, never reading a cell address. A key rewrite
    /// performed by the collector is therefore
    /// value-preserving -- it cannot reorder keys, and the strictly-ascending
    /// invariant `from_sorted_unchecked` asserts is preserved. The boxed-interior
    /// traces are the only intended callers; a general public mutable accessor
    /// would invite a non-value-preserving edit, so this is scoped `pub(crate)`.
    ///
    /// Gated to the mutually exclusive live arena or migration proof features
    /// so it is not dead code in the default build.
    #[cfg(any(feature = "unsafe-arena", feature = "term-heap-kernel-migration"))]
    #[inline]
    pub(crate) fn entries_mut(&mut self) -> &mut [(Term, Term)] {
        &mut self.0
    }
}

impl PartialEq for SortedMap {
    fn eq(&self, other: &Self) -> bool {
        if self.len() != other.len() {
            return false;
        }
        self.iter()
            .zip(other.iter())
            .all(|((left_key, left_value), (right_key, right_value))| {
                compare_terms_iterative(left_key, right_key, true) == Ordering::Equal
                    && compare_terms_iterative(left_value, right_value, true) == Ordering::Equal
            })
    }
}

impl Eq for SortedMap {}

impl Hash for SortedMap {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.len().hash(state);
        for (key, value) in self.iter() {
            hash_term_iterative(key, state);
            hash_term_iterative(value, state);
        }
    }
}

impl std::ops::Deref for SortedMap {
    type Target = [(Term, Term)];
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'a> IntoIterator for &'a SortedMap {
    type Item = &'a (Term, Term);
    type IntoIter = std::slice::Iter<'a, (Term, Term)>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl IntoIterator for SortedMap {
    type Item = (Term, Term);
    type IntoIter = std::vec::IntoIter<(Term, Term)>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

// ---------------------------------------------------------------------------
// FunClosure
// ---------------------------------------------------------------------------

/// Distinguishes a local closure from an external `fun M:F/A` reference.
///
/// OTP stores this as a bit in the `ErlFunThing` header word read by the
/// `is_local_fun` / `is_external_fun` macros. The kind drives three observable
/// behaviours:
///
/// - **`erlang:fun_info/2` `type` key**: `local` vs `external`.
/// - **Display**: local funs print `#Fun<module.index.old_uniq>`; external
///   funs print `fun module:function/arity` (the `FUN_DEF` print case).
/// - **Term ordering and `=:=`**: external funs are compared by
///   module -> function -> arity (not index/old_uniq/env), local funs by
///   module -> index -> old_uniq -> env, and external funs sort *after*
///   local funs. Local and external funs are never `=:=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FunKind {
    /// A closure created by `make_fun3` (NEW_FUN_EXT on the wire).
    Local,
    /// An external `fun M:F/A` reference (EXPORT_EXT on the wire), produced
    /// by an `Export` literal or `erlang:make_fun/3`.
    External,
}

/// A BEAM closure term, produced by `make_fun3` and called by `call_fun` /
/// `call_fun2`.
///
/// `FunClosure` carries the minimum data the interpreter needs to:
/// 1. Locate the function body via `fun_label` (entry label in the module).
/// 2. Check arity on call (`arity`).
/// 3. Bind captured free variables (`env`) into the callee's X-register file
///    above the call arguments at the time of the call.
///
/// The legacy `old_index` field is observation and wire metadata only. The
/// remaining fields retain the loaded or decoded closure state used by
/// introspection, serialization, identity, and call resolution as documented
/// on each field below.
///
/// OTP source: OTP's `ErlFunThing` / `ErlFunEntry` structures.
#[derive(Debug, Clone)]
pub struct FunClosure {
    /// Module that defines this fun.
    pub module: AtomIndex,
    /// Compiler-generated function name (e.g. `'-make_adder/1-fun-0-'`).
    pub function: AtomIndex,
    /// The retained MFA arity (does NOT include free vars).
    ///
    /// This equals the callable arity for local and well-formed external funs.
    /// A malformed-but-accepted wide `EXPORT_EXT` retains its truncated `u32`
    /// MFA here while [`Self::callable_arity`] exposes the low header byte.
    pub arity: u32,
    /// Entry label in the owning `DreamModule::label_offsets` table.
    ///
    /// The interpreter resolves this label to an instruction-pointer offset at
    /// call time via `resolve_label`. A `None` value means the module was
    /// unloaded after the closure was created; calls raise `badfun`.
    pub fun_label: u32,
    /// Captured free variables (the environment vector).
    ///
    /// Bound into X-registers starting at `X[arity]` on call entry, following
    /// OTP's `call_fun` convention:
    /// `for i in 0..num_free: reg[i + arity] = funp->env[i]`.
    pub env: Vec<Term>,
    /// Per-module index in the lambda table (`FunT` chunk): the `fun_index`
    /// word of the entry, stored as `ErlFunEntry.index`. Used for loaded-lambda
    /// resolution and exposed as `new_index` by `erlang:fun_info/2`.
    pub index: u32,
    /// Legacy `OldIndex` metadata exposed by ETF, `fun_info(index)`, and fun
    /// display. For loaded code this is the zero-based position of the entry
    /// in the `FunT` table. ETF may carry any signed legacy value DREAM's
    /// decoder already accepts. It does not participate in fun identity,
    /// ordering, hashing, portable hashing, or dispatch.
    pub old_index: i32,
    /// Compiler-assigned uniqueness tag (`OldUniq`), the `old_uniq` word of
    /// the `FunT` entry. Carried for `fun_info` and `Display`.
    ///
    /// OTP also computes a 16-byte MD5 `uniq` over the fun's bytecode
    /// (`ErlFunEntry.uniq`), but `#Fun<>` Display uses `old_uniq`, not the
    /// MD5, so DREAM does not need to compute the MD5 for display.
    pub old_uniq: u32,
    /// Module MD5 checksum, used as the `new_uniq` value by `erlang:fun_info/2`.
    ///
    /// OTP computes this as the MD5 of the module's significant chunks
    /// (AtU8/Atom, Code, StrT, ImpT, ExpT, FunT with OldUniq zeroed, LitT,
    /// Meta, Recs, DbgB). It is the same 16-byte value for all funs in the
    /// same compiled module. Stored as `Box<[u8; 16]>` to keep the hot-path
    /// `FunClosure` size from growing by 16 bytes; `None` for closures
    /// constructed without a loaded module (tests, make_fun/3, ETF-decoded
    /// funs), in which case `fun_info/2` returns `undefined`.
    ///
    /// OTP source: `erlang:fun_info/2` `new_uniq` case returns the 16-byte
    /// `fe->uniq` as a binary.
    pub new_uniq: Option<Box<[u8; 16]>>,
    /// Whether this is a local closure or an external `fun M:F/A` reference.
    ///
    /// Drives `fun_info/2` `type`, Display, and term ordering / `=:=`. See
    /// [`FunKind`]. OTP source: the `is_external_fun` header-word macro.
    pub kind: FunKind,
    /// VM identity used to emit the init pid in `NEW_FUN_EXT`.
    ///
    /// OTP does not retain the process that formed a local closure. Its
    /// encoder writes the VM-local init pid and its decoder validates, then
    /// discards, the wire creator. DREAM keeps this provenance-bearing init
    /// identity so ordinary ETF, `LOCAL_EXT`, and distribution can project the
    /// right node incarnation without an ambient VM lookup. Encoders normalize
    /// the numeric fields to `(0, 0)`.
    ///
    /// `None` is used by external `fun M:F/A` values and by incomplete
    /// hand-constructed local closures. A local fun without this VM identity
    /// cannot be ETF-encoded.
    pub creator: Option<Pid>,
}

impl PartialEq for FunClosure {
    fn eq(&self, other: &Self) -> bool {
        self.module == other.module
            && self.function == other.function
            && self.arity == other.arity
            && self.fun_label == other.fun_label
            && self.env == other.env
            && self.index == other.index
            && self.old_uniq == other.old_uniq
            && self.new_uniq == other.new_uniq
            && self.kind == other.kind
            && self.creator == other.creator
    }
}

impl FunClosure {
    /// Return the arity carried by the callable fun header.
    ///
    /// A well-formed external fun has an arity in `0..=255`, so this normally
    /// equals [`Self::arity`]. OTP's `EXPORT_EXT` decoder nevertheless accepts
    /// a larger non-negative integer, retains its truncated `u32` value for
    /// the MFA, and stores only its low byte in the callable fun header.
    /// Local funs already carry the header arity directly.
    #[inline]
    pub fn callable_arity(&self) -> u32 {
        match self.kind {
            FunKind::Local => self.arity,
            FunKind::External => u32::from(self.arity as u8),
        }
    }
}

/// A native-record instance (OTP 29 typed records, opcodes 186-191).
///
/// OTP's runtime native record (`ErtsRecordInstance`) is a boxed term with a
/// `RECORD` header tag holding a pointer to a per-module `ErtsRecordDefinition`
/// plus the field values. DREAM stores a **self-describing** instance: the
/// module, name, export flag, and the field values paired with their field-name
/// atoms, all inline. Every observation except construction (field read,
/// update-copy, pattern match, `is_record`, accessibility) answers from the
/// instance alone with no registry lookup (OTP reaches the definition through
/// the instance's `record_definition` pointer for the same reads; DREAM inlines
/// the small slice of the definition each read needs). Only `put_record`
/// creation (`Src == nil`) consults the per-VM record-definition registry, for
/// the full field set, defaults, and mandatory-field (`novalue`) semantics.
///
/// Fields are stored in record-definition order, matching `RECORD_EXT` and the
/// order reconstructed by OTP's `field_order` mapping over its atom-index-
/// sorted `ErtsRecordDefinition::keys` / instance values. A linear field scan
/// therefore mirrors `erl_get_record_elements` / `erl_get_record_field` while
/// retaining the user-visible definition order for encoding and comparison.
///
/// GC: the `value` half of each field pair is an interior `Term` slot the
/// moving collector must trace (see `arena_kernel::visit_boxed_interior_slots`
/// and `tagged::deep_copy_boxed`). The `field` atoms are immediates.
#[derive(Debug, Clone, PartialEq)]
pub struct NativeRecord {
    /// The module that defines this record.
    pub module: AtomIndex,
    /// The record name.
    pub name: AtomIndex,
    /// Whether the record is exported (`-export_record`), i.e. accessible from
    /// other modules. Read by `is_record_accessible` and cross-module reads.
    pub is_exported: bool,
    /// Field values in record-definition order (the order the `-record`
    /// declaration lists the fields, which is the order `put_record` creation
    /// fills them and the order OTP's `term_to_binary` / `~p` emit them), each
    /// paired with its field-name atom. Field reads are by atom name and so are
    /// order-independent. The `Term` half is a GC-traced interior slot.
    pub fields: Vec<(AtomIndex, Term)>,
}

impl NativeRecord {
    /// The value of `field`, if present. Linear scan (records are small).
    pub fn field(&self, field: &AtomIndex) -> Option<&Term> {
        self.fields.iter().find(|(k, _)| k == field).map(|(_, v)| v)
    }
}

// ---------------------------------------------------------------------------
// Repr (deleted as storage -- narrow-Term N3 step 4)
// ---------------------------------------------------------------------------
//
// The boxed `Repr` enum that used to BE `Term`'s storage is gone. `Term` is
// now a tagged `u64` word (see the `Term` struct below + `tagged.rs`). The
// `Repr`-shaped match surface lives on as the borrowed/owned projections
// `ReprView` / `ReprViewMut` / `ReprOwned` (`repr_view.rs`), produced by
// `view()` / `view_mut()` / `into_repr_owned()`. Every former `match &t.0 {
// Repr::X => }` site reads `match t.view() { ReprView::X => }`; the heap
// payload variants live behind the word as `tagged::Boxed` arms.
// ---------------------------------------------------------------------------
// Term -- the tagged u64 word
// ---------------------------------------------------------------------------

/// The universal BEAM value type: a single tagged `u64` machine word.
///
/// All BEAM-facing surfaces in DREAM (BIFs, interpreter, mailbox,
/// distribution) pass values as `Term`. The storage is a tagged word.
/// Immediate small integers, atoms, nil, and the internal non-value sentinel
/// live in the word. Cons cells and other heap-backed values use tagged
/// pointers. The representation-shaped
/// match surface is the [`ReprView`](crate::ReprView) /
/// [`ReprViewMut`](crate::ReprViewMut) / [`ReprOwned`](crate::ReprOwned)
/// projections produced by [`view`](Self::view) / [`view_mut`](Self::view_mut)
/// / [`into_repr_owned`](Self::into_repr_owned).
///
/// ## BEAM term ordering / Equality / Ord tie-break
///
/// `PartialOrd` / `Ord` implement BEAM's total term ordering (rank table in
/// the module docs). `PartialEq` / `Eq` match `=:=` (same type AND value):
/// `Float` compares bit-exact (`Float(-0.0) != Float(0.0)`); `Int(_) ==
/// Float(_)` is always false; `Ref`/`Pid`/`Port` equality is `cmp() ==
/// Equal`. Within the number rank an `Int`/`Float` numeric tie orders
/// `Int < Float` (DREAM's sound-Rust-`Ord` tie-break, consistent with `Eq`).
///
/// ## Layout contract (`#[repr(transparent)]`)
///
/// `Term` is guaranteed to have the same size, alignment, and ABI as its inner
/// `u64` tagged word. The Tier-2 JIT (`dreamvm-jit-cranelift`) relies on this:
/// it loads an operand's tagged word directly out of the X-register slab with a
/// native `load.i64` at an 8-byte stride (bypassing the shim) to test the fixnum
/// tag and extract the value. `#[repr(transparent)]` makes that a language
/// guarantee rather than an incidental property of a single-field newtype.
///
/// A raw VM term is process-local and cannot cross a thread boundary:
///
/// ```compile_fail
/// # use dreamvm_term::Term;
/// fn assert_send<T: Send>() {}
/// assert_send::<Term>();
/// ```
///
/// Nor can a raw term be shared across threads:
///
/// ```compile_fail
/// # use dreamvm_term::Term;
/// fn assert_sync<T: Sync>() {}
/// assert_sync::<Term>();
/// ```
#[repr(transparent)]
pub struct Term(u64, PhantomData<Rc<()>>);

// ---------------------------------------------------------------------------
// Term / word size assertion -- narrow-Term N3 step 4 (ADR 0013).
// ---------------------------------------------------------------------------
//
// N3 flips `Term` from the N0 boxed enum (32 bytes) to a single tagged `u64`
// (8 bytes): the width of OTP's own `Eterm`. This locks the win in -- a
// future change that re-widens `Term` past 8 bytes fails the build instead of
// silently regressing the per-process memory budget (X-register file, young-
// heap floor, mailbox/pdict/literal slots).
const _: () = assert!(
    std::mem::size_of::<Term>() == 8,
    "Term must be a single 8-byte tagged word (narrow-Term N3). See ADR 0013."
);

/// The result of one [`Term::append_writable_bitstring`] step.
#[doc(hidden)]
#[derive(Debug)]
pub struct WritableAppend {
    /// The accumulator's new value.
    pub term: Term,
    /// Accumulated bits that had to be copied to a larger allocation. Zero
    /// when the bits went straight into the room the accumulator already had.
    pub copied_bits: u64,
}

/// Legacy owning-Term phase-1 writable append result.
///
/// The growth/copy effect and full logical extent are committed, but the new
/// suffix is held only by this move-only value and is not published through a
/// BEAM register. Dropping it retires the current writer while preserving the
/// cohort's committed capacity and apparent-size observations.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[doc(hidden)]
#[must_use = "a staged writable append must finish or retire"]
pub struct StagedWritableAppend {
    state: StagedWritableAppendState,
    copied_bits: u64,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
enum StagedWritableAppendState {
    CheckedZero(Term),
    Growth {
        storage: BinaryStorage,
        source_bits: u64,
        total_bits: u64,
    },
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl StagedWritableAppend {
    /// Source payload copied by phase 1, before any later put validates.
    #[must_use]
    pub const fn copied_bits(&self) -> u64 {
        self.copied_bits
    }

    /// Fill the unpublished suffix and return the exact current writer.
    ///
    /// Phase 1 already reserved capacity and fixed the logical extent. This
    /// copy cannot allocate; failure would be an internal staged-transaction
    /// invariant rather than a BEAM construction result.
    ///
    /// # Panics
    ///
    /// Panics if the supplied tail does not match the exact suffix fixed by
    /// the staged append, or if that allocation-free suffix fill violates its
    /// internal transaction invariant.
    #[must_use]
    pub fn finish(self, tail: &[u8], tail_bits: u64) -> WritableAppend {
        match self.state {
            StagedWritableAppendState::CheckedZero(term) => {
                assert_eq!(tail_bits, 0, "checked zero has no writable suffix");
                assert!(tail.is_empty(), "checked zero has no writable bytes");
                WritableAppend {
                    term,
                    copied_bits: self.copied_bits,
                }
            }
            StagedWritableAppendState::Growth {
                storage,
                source_bits,
                total_bits,
            } => {
                assert_eq!(
                    source_bits.checked_add(tail_bits),
                    Some(total_bits),
                    "staged writable tail extent remains exact"
                );
                let storage = match storage.finish_writable_tail(source_bits, tail, tail_bits) {
                    Ok(storage) => storage,
                    Err(_) => panic!("staged writable tail finish remains allocation-free"),
                };
                let term = if total_bits.is_multiple_of(8) {
                    Term::from_boxed(Boxed::Binary(BinaryData::from_writable(
                        storage,
                        usize::try_from(total_bits / 8)
                            .expect("the binary system limit fits a host byte extent"),
                    )))
                } else {
                    Term::from_boxed(Boxed::BitBinary(BitBinary::new_legacy_writable(
                        storage, 0, total_bits,
                    )))
                };
                WritableAppend {
                    term,
                    copied_bits: self.copied_bits,
                }
            }
        }
    }
}

/// Opcode-selected writable append behavior.
///
/// OTP's checked append preserves an exact zero-length source. Its compiler-
/// proven private append instead pins a writable owner at the current used
/// extent, even when that extent is zero.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WritableAppendMode {
    /// `erts_bs_append_checked` semantics.
    Checked,
    /// `erts_bs_private_append_checked` semantics.
    Private,
}

/// Why an opcode-selected writable append could not proceed.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WritableAppendRejection {
    /// The consumed source is not a bitstring.
    NotBitstring,
    /// The accumulated source plus tail exceeds the binary system limit.
    SystemLimit,
}

/// Failure that returns the exact consumed append source.
#[doc(hidden)]
#[derive(Debug)]
pub struct WritableAppendFailure {
    /// Exact source term supplied to the append segment.
    pub source: Term,
    /// Typed reason the append did not proceed.
    pub rejection: WritableAppendRejection,
}

#[inline]
fn checked_writable_total(used_bits: u64, tail_bits: u64, limit: u64) -> Option<u64> {
    used_bits
        .checked_add(tail_bits)
        .filter(|total| *total <= limit)
}

impl Term {
    /// Wrap a raw tagged word. The word MUST be a valid `Term` encoding
    /// (a `tagged::*_alloc` output or an immediate); the resulting `Term`
    /// owns any heap payload the word points to.
    #[inline]
    pub(crate) fn from_raw_word(w: u64) -> Term {
        Term(w, PhantomData)
    }

    /// The raw tagged word, by copy. The borrow does NOT transfer ownership;
    /// the `Term` keeps owning any heap payload.
    #[inline]
    pub(crate) fn raw_word(&self) -> u64 {
        self.0
    }

    /// Whether `self` and `other` are the same tagged BEAM word.
    ///
    /// Equal immediate values have the same word. Heap-backed terms have the
    /// same word only when they refer to the same cell; distinct cells with
    /// structurally equal contents return `false`. This is the narrow identity
    /// predicate used by OTP-compatible debug inspection.
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub fn has_same_tagged_word(&self, other: &Self) -> bool {
        self.0 == other.0
    }

    /// Returns `true` when this term is encoded entirely in its tagged word.
    ///
    /// Small integers, atoms, nil, and the internal non-value sentinel are
    /// immediate. Cons cells and boxed values are not. This predicate inspects
    /// only the primary tag: it does not dereference a pointer, resolve an atom
    /// index, or inspect a boxed payload.
    #[must_use]
    #[inline]
    pub fn is_immediate(&self) -> bool {
        !tagged::is_heap_word(self.0)
    }

    /// Take the raw word and forget `self`, so its `Drop` does not free the
    /// payload. The caller becomes responsible for the word's heap payload.
    #[inline]
    pub(crate) fn into_raw_forget(self) -> u64 {
        let w = self.0;
        std::mem::forget(self);
        w
    }

    /// Construct a `Term` from a boxed heap payload (the `0b000` tag).
    #[inline]
    pub(crate) fn from_boxed(b: tagged::Boxed) -> Term {
        Term(tagged::boxed_alloc(b), PhantomData)
    }

    /// Leak diagnostic: `true`
    /// when this term's transitive cons+boxed closure reaches a cell holding the
    /// `Slab::drop` poison sentinel -- i.e. a dangling pointer into a reclaimed-
    /// and-leaked (poisoned) region. Walks raw words, never panicking on poison.
    /// Used at inter-process delivery boundaries to find the path that leaked a
    /// foreign-region pointer into a receiver.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    pub fn contains_poison(&self) -> bool {
        tagged::contains_poison_word(self)
    }

    /// Return the first `(owner, freed, addr)` in this
    /// term's cons closure that is a dangling cross-process pointer relative to
    /// `self_id` (a LIVE foreign region or an already-freed one). `None` when
    /// fully self-owned (live) or off-heap.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    pub fn first_foreign_cons(&self, self_id: u64) -> Option<(u64, bool, usize)> {
        tagged::first_foreign_cons(self, self_id)
    }

    /// Store-site off-heap invariant checker (the ownership-boundary escape audit's
    /// debug guard). The address of the first cell in this term's closure that is
    /// resident in a collectable young `Region` (a process-GC'd arena cell), or
    /// `None` when the term is fully off-heap (`Box`-RAII / literal). Every ETS /
    /// `persistent_term` write must store an off-heap term (via
    /// `copy_into(Arena::off_heap())`); a `Some` here at a store site names a path
    /// that shared a collectable cell into long-lived storage -- the
    /// use-after-free class.
    ///
    /// A cell counts as resident if the currently-installed process arena owns it
    /// (the registry-free signal that arms the guard in every debug/test build) OR
    /// it falls in a `DREAMVM_GC_LEAK_POISON` cross-process registry range (the
    /// diagnostic's foreign / freed-region signal). See `tagged::cell_is_arena_resident`.
    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    pub fn first_arena_resident(&self) -> Option<usize> {
        tagged::first_arena_resident(self)
    }

    /// Debug guard for the ownership-boundary escape audit: panic if any
    /// reachable cons is process-arena-owned or any reachable box has a
    /// process-local refcount.
    ///
    /// Call at every ETS / `persistent_term` write on the term being stored. A
    /// table / persistent store must hold fully detached, atomically-owned cells; a
    /// write that shared a process-collectable young-`Region` cell dangles after
    /// that process GCs (the use-after-free class the ETS object-writer and
    /// heir-data bugs were). This turns a forgotten `copy_into(Arena::off_heap())`
    /// into a deterministic, pinpointed failure AT THE STORE -- instead of a later
    /// use-after-free far from the cause.
    ///
    /// Armed whenever `debug_assertions` are on (every debug / test build), so a
    /// forgotten detach trips the whole suite -- a permanent regression guard for
    /// the recurring flip-ON ownership-boundary escape class -- and additionally
    /// whenever `DREAMVM_GC_LEAK_POISON` is set (the diagnostic the poison tooling
    /// already uses), so a release-mode poison run still exercises it. Compiles to
    /// nothing in release builds with the flag unset, and is a no-op under flip-OFF
    /// (`copy_into == clone`, no collectable arena so the walk is vacuous), so zero
    /// hot-path cost on the shipped default build.
    ///
    /// # Panics
    ///
    /// Panics when the term still reaches arena-owned storage, naming `ctx` and
    /// the offending address and storage kind. That is the invariant this
    /// function exists to enforce: a write path stored a term without routing
    /// it through `copy_into(Arena::off_heap())`, so the store now points into
    /// memory a process GC may reclaim underneath it. Only active in debug
    /// builds or under `DREAMVM_GC_LEAK_POISON`, and only under
    /// `unsafe-arena` without `safe-cons-box`; it compiles to nothing
    /// otherwise.
    #[inline]
    pub fn debug_assert_off_heap(&self, ctx: &str) {
        #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
        if (cfg!(debug_assertions) || crate::arena::leak_poison_enabled())
            && let Some((addr, kind)) = tagged::first_non_detached_storage(self)
        {
            panic!(
                "off-heap store invariant violated at {ctx}: stored term reaches \
                 {kind} at {addr:#x} -- a write path skipped \
                 copy_into(Arena::off_heap())"
            );
        }
        #[cfg(not(all(not(feature = "safe-cons-box"), feature = "unsafe-arena")))]
        let _ = ctx;
    }

    /// The number of `Term` references that share this term's boxed heap cell --
    /// the count of outer holders.
    ///
    /// Under the default and `safe-cons-box` builds this is always `1` because
    /// cloning deep-copies each boxed payload. With `unsafe-arena`, boxed
    /// payloads use `Arc`; this returns that outer strong count. It also returns
    /// `1` for immediate and cons terms.
    ///
    /// The resource close hook uses this so a resource destructor runs only
    /// when the last term reference to its box is collected.
    #[inline]
    pub fn boxed_strong_count(&self) -> usize {
        // `boxed_strong_count` is a safe facade: it reads the count without
        // consuming the reference (it `forget`s its transient handle), and
        // returns `1` for non-boxed words. See `tagged::boxed_strong_count`.
        tagged::boxed_strong_count(self.0)
    }

    /// Internal sentinel used by `#[bif]`-generated wrappers to signal that
    /// the BIF raised an exception.
    ///
    /// The dispatch loop checks `Term::is_non_value()` after every BIF call
    /// and routes to the process's pending exception when true. `NON_VALUE`
    /// must never appear in a mailbox, a live register, or ETF-encoded output.
    ///
    /// Corresponds conceptually to BEAM's `THE_NON_VALUE` sentinel
    /// (`0xFFFFFFFFFFFFFFC0` on 64-bit BEAM). DREAM uses its own reserved
    /// immediate word.
    pub const NON_VALUE: Term = Term(tagged::NON_VALUE_WORD, PhantomData);

    /// Returns `true` iff this term is the internal `NON_VALUE` sentinel.
    ///
    /// Call sites that accept a `Term` returned by a BIF wrapper must gate
    /// on this before using the value.
    #[inline]
    pub fn is_non_value(&self) -> bool {
        self.0 == tagged::NON_VALUE_WORD
    }

    /// Construct an immediate atom `Term`.
    ///
    /// The name is interned into the process-global [`crate::atom_registry`],
    /// and the term stores that canonical index. Equal names therefore produce
    /// equal terms across VM instances in the same process.
    ///
    /// This low-level constructor does not apply a VM's configured atom limit.
    /// Code accepting dynamic or untrusted names should use the atom-table API,
    /// which reports `system_limit` instead of exhausting the global registry.
    #[inline]
    pub fn atom(a: Atom) -> Term {
        Term::from_raw_word(tagged::atom_encode(
            crate::atom_registry::intern_atom(&a).index(),
        ))
    }

    /// Construct an integer `Term` from a `num_bigint::BigInt`, eagerly
    /// demoting to `Int(i64)` when the value fits.
    ///
    /// OTP normalises bignum results back to small integers eagerly (the
    /// `IS_SSMALL` check after every big-integer operation). DREAM enforces
    /// the same invariant at the constructor: the heap bignum representation
    /// only holds values outside the `i64` range. This preserves `Ord` / `Eq`
    /// consistency; without it, `Term::bigint(BigInt::from(5))` would cmp-equal
    /// but not eq-equal to `Term::int(5)`, violating the `Ord` contract that
    /// `a.cmp(&b) == Equal => a == b`.
    ///
    /// The demote is unconditional: the `to_i64()` branch runs in every build
    /// mode, so a heap bignum produced here can never hold an `i64`-range
    /// value. No assert is needed -- the invariant is enforced by construction.
    #[inline]
    pub fn bigint(n: NumBigInt) -> Term {
        match n.to_i64() {
            Some(i) => Term::int(i),
            None => Term::from_boxed(Boxed::BigInt(n)),
        }
    }

    /// Alias preserved for callers that explicitly document the
    /// demote-when-fits semantic. Identical to `bigint`.
    #[inline]
    pub fn bigint_or_int(n: NumBigInt) -> Term {
        Term::bigint(n)
    }

    /// Returns `true` if this term uses the heap bignum representation.
    ///
    /// Note: BEAM's `is_integer/1` BIF returns `true` for both `Int` and
    /// `BigInt`. Use `is_integer()` for that test; `is_bigint()` is for
    /// internal use where the representation distinction matters.
    #[inline]
    pub fn is_bigint(&self) -> bool {
        matches!(self.view(), ReprView::BigInt(_))
    }

    /// Returns `true` iff this term's outer storage is safe to `clone`/`drop`
    /// from more than one scheduler thread: an immediate, an atomically-owned
    /// off-heap cons cell, or a boxed payload with an ATOMIC (`Arc`) refcount
    /// (built through [`OffHeapTerm`](crate::OffHeapTerm)). A process-local,
    /// process-arena cons or non-atomically (`Rc`) refcounted box returns
    /// `false` -- such a value must
    /// never be cached in a cross-thread-shared `static`, put in ETS /
    /// `persistent_term`, or staged cross-scheduler without a detach, or its
    /// non-atomic refcount races and double-frees.
    ///
    /// This check is deliberately shallow: an atomically owned tuple could
    /// still contain process-local children. Use [`OffHeapTerm::detach`](crate::OffHeapTerm::detach)
    /// to prepare a complete graph for storage or transfer.
    #[inline]
    pub fn is_atomically_owned(&self) -> bool {
        tagged::is_atomically_owned_word(self.raw_word())
    }

    /// Returns `true` iff this term is an integer (either `Int` or `BigInt`).
    ///
    /// This matches BEAM's `is_integer/1` BIF semantics: both small integers
    /// and bignums are integers.
    ///
    /// OTP source: `is_integer_1`, where `is_integer` covers both `is_small`
    /// and `is_big`.
    #[inline]
    pub fn is_integer(&self) -> bool {
        matches!(self.view(), ReprView::Int(_) | ReprView::BigInt(_))
    }

    /// Returns `true` iff this term is a number (`Int`, `BigInt`, or `Float`).
    ///
    /// Matches BEAM's `is_number/1` BIF semantics: integers (both small and
    /// bignum) and floats are all numbers.
    ///
    /// OTP source: `is_number_1`, where `is_number` covers `is_small`,
    /// `is_big`, and `is_float`.
    #[inline]
    pub fn is_number(&self) -> bool {
        matches!(
            self.view(),
            ReprView::Int(_) | ReprView::BigInt(_) | ReprView::Float(_)
        )
    }

    /// Returns `true` if this term is a float.
    ///
    /// Matches BEAM's `is_float/1` BIF semantics: only IEEE 754 double-precision
    /// floats; integers do not qualify.
    ///
    /// OTP source: `is_float_1`.
    #[inline]
    pub fn is_float(&self) -> bool {
        matches!(self.view(), ReprView::Float(_))
    }

    /// Returns `true` if this term is an atom.
    ///
    /// Matches BEAM's `is_atom/1` BIF semantics. The atom `'true'`, `'false'`,
    /// and `'undefined'` are atoms; they do not have a separate boolean type.
    ///
    /// OTP source: `is_atom_1`.
    #[inline]
    pub fn is_atom(&self) -> bool {
        matches!(self.view(), ReprView::Atom(_))
    }

    /// Returns `true` iff this term's bit length is divisible by eight.
    ///
    /// Matches BEAM's `is_binary/1` BIF. The backing offset is not observable;
    /// an eight-bit value extracted at an unaligned offset is still a binary.
    ///
    /// [`Term::bitstring`] canonicalizes whole-byte-length values to ordinary
    /// binaries, so `BitBinary` values always have a partial final byte.
    ///
    /// OTP source: `is_binary_1`.
    #[inline]
    pub fn is_binary(&self) -> bool {
        matches!(self.view(), ReprView::Binary(_))
    }

    /// Returns `true` iff this term is a bitstring -- a binary OR a sub-byte
    /// bitstring.
    ///
    /// Matches BEAM's `is_bitstring/1` BIF: `true` for both whole-byte
    /// binaries and sub-byte bitstrings. This is the superset of
    /// [`is_binary`](Self::is_binary).
    ///
    /// OTP source: `is_bitstring_1`.
    #[inline]
    pub fn is_bitstring(&self) -> bool {
        matches!(self.view(), ReprView::Binary(_) | ReprView::BitBinary(_))
    }

    /// Returns the number of significant bits in a bitstring term.
    ///
    /// Mirrors BEAM's `bit_size/1` BIF (`bit_size_1`):
    /// - `Repr::Binary(bytes)` -> `bytes.len() * 8` (byte-aligned; exact).
    /// - `Repr::BitBinary(bb)` -> `bb.bit_len()` (sub-byte; exact).
    ///
    /// Returns `None` for any non-bitstring term (the BIF raises `badarg`
    /// in that case; the caller decides what to do).
    ///
    /// OTP source: `bit_size_1`; OTP's `bitstring_size` returns bits directly.
    #[inline]
    pub fn bit_size(&self) -> Option<u64> {
        match self.view() {
            ReprView::Binary(bytes) => Some((bytes.len() as u64) * 8),
            ReprView::BitBinary(bb) => Some(bb.bit_len()),
            _ => None,
        }
    }

    /// Returns the number of bytes required to hold a bitstring term.
    ///
    /// Mirrors BEAM's `byte_size/1` BIF (`byte_size_1`):
    /// - `Repr::Binary(bytes)` -> `bytes.len()` (byte-aligned; exact).
    /// - `Repr::BitBinary(bb)` -> `(bb.bit_len() + 7) / 8` (ceiling).
    ///
    /// The ceiling matches OTP's `NBYTES(bitstring_size(...))` macro,
    /// `(x + 7) >> 3`.
    ///
    /// Returns `None` for any non-bitstring term (the BIF raises `badarg`).
    ///
    /// OTP source: `byte_size_1`; OTP's `NBYTES` macro.
    #[inline]
    pub fn byte_size(&self) -> Option<u64> {
        match self.view() {
            ReprView::Binary(bytes) => Some(bytes.len() as u64),
            ReprView::BitBinary(bb) => Some(bb.bit_len().div_ceil(8)),
            _ => None,
        }
    }

    /// Returns `true` iff this term is a list (either `Nil` or `Cons`).
    ///
    /// Matches BEAM's `is_list/1` BIF semantics: both `[]` (nil) and cons
    /// cells (including improper lists) return `true`.
    ///
    /// OTP source: `is_list_1`, true for both cons cells and `[]`.
    #[inline]
    pub fn is_list(&self) -> bool {
        matches!(self.view(), ReprView::Nil | ReprView::Cons(_, _))
    }

    /// Returns `true` if this term is a tuple.
    ///
    /// Matches BEAM's `is_tuple/1` BIF semantics. The empty tuple `{}` and
    /// tuples of any arity qualify.
    ///
    /// OTP source: `is_tuple_1`.
    #[inline]
    pub fn is_tuple(&self) -> bool {
        matches!(self.view(), ReprView::Tuple(_))
    }

    /// Returns `true` iff this term is a tuple whose first element is `tag`.
    ///
    /// This is the tuple-record predicate used by `erlang:is_record/2` after
    /// its caller has performed the OTP-mandated tag validation. The empty
    /// tuple never matches because it has no tag element.
    ///
    /// OTP source: `is_record_2`.
    #[inline]
    pub fn is_tuple_record(&self, tag: &Term) -> bool {
        match self.view() {
            ReprView::Tuple(elems) => elems.first().is_some_and(|first| first == tag),
            _ => false,
        }
    }

    /// Returns `true` iff this term is a tuple record with exact `arity`.
    ///
    /// This is the tuple-record arm of `erlang:is_record/3`, shared by the
    /// `erlang` BIF surface and ETS match-spec guard evaluation. The caller is
    /// responsible for OTP's argument-class rules: tag must be an atom, and
    /// the third argument must have selected the small-integer arity arm.
    /// Negative arities return `false`, matching OTP because no tuple can have
    /// negative size.
    ///
    /// OTP source: `is_record_3`.
    #[inline]
    pub fn is_tuple_record_with_arity(&self, tag: &Term, arity: i64) -> bool {
        match self.view() {
            ReprView::Tuple(elems) => {
                i64::try_from(elems.len()).is_ok_and(|len| len == arity)
                    && elems.first().is_some_and(|first| first == tag)
            }
            _ => false,
        }
    }

    /// Returns `true` if this term is a map.
    ///
    /// Matches BEAM's `is_map/1` BIF semantics. The empty map `#{}` qualifies.
    ///
    /// OTP source: `is_map_1`.
    #[inline]
    pub fn is_map(&self) -> bool {
        matches!(self.view(), ReprView::Map(_) | ReprView::HamtMap(_))
    }

    /// Returns `true` if this term is a pid.
    ///
    /// Matches BEAM's `is_pid/1` BIF semantics.
    ///
    /// OTP source: `is_pid_1`.
    #[inline]
    pub fn is_pid(&self) -> bool {
        matches!(self.view(), ReprView::Pid(_))
    }

    /// Returns `true` if this term is a reference.
    ///
    /// Matches BEAM's `is_reference/1` BIF semantics. This includes DREAM's
    /// legacy [`ResourceRef`] representation: OTP exposes NIF resources as
    /// magic references, so they are reference-shaped even though DREAM keeps
    /// the native-resource close lifecycle in a separate term variant.
    ///
    /// OTP source: `is_reference_1` and `is_ref_thing_header`.
    #[inline]
    pub fn is_reference(&self) -> bool {
        matches!(self.view(), ReprView::Ref(_) | ReprView::Resource(_))
    }

    /// Returns `true` if this term is a port.
    ///
    /// Matches BEAM's `is_port/1` BIF semantics.
    ///
    /// OTP source: `is_port_1`.
    #[inline]
    pub fn is_port(&self) -> bool {
        matches!(self.view(), ReprView::Port(_))
    }

    /// Returns `true` if this term is a fun or closure.
    ///
    /// Matches BEAM's `is_function/1` BIF semantics. Both local closures and
    /// external `fun M:F/A` references qualify.
    ///
    /// OTP source: `is_function_1`.
    ///
    /// The shorter internal `is_fun()` predicate is an alias. Prefer this name
    /// where the BEAM BIF correspondence should be obvious.
    #[inline]
    pub fn is_function(&self) -> bool {
        matches!(self.view(), ReprView::Fun(_))
    }

    /// Construct a resource Term from a `ResourceRef`.
    ///
    /// Called by BIF implementations that return a resource handle to
    /// Erlang code. The `ResourceRef` must be produced by
    /// `dreamvm_resources::Resource<T>::as_resource_ref()`.
    #[inline]
    pub fn resource(r: ResourceRef) -> Term {
        Term::from_boxed(Boxed::Resource(r))
    }

    /// Returns `true` iff this term is a resource term.
    ///
    /// Resource terms are opaque handles to Rust values; they compare by
    /// identity only and are not ETF-serialisable.
    #[inline]
    pub fn is_resource(&self) -> bool {
        matches!(self.view(), ReprView::Resource(_))
    }

    /// Construct a fun (closure) `Term` from a `FunClosure`.
    ///
    /// Called by the `make_fun3` opcode dispatch arm in `dreamvm-interp`.
    #[inline]
    pub fn fun(closure: FunClosure) -> Term {
        Term::from_boxed(Boxed::Fun(Box::new(closure)))
    }

    /// Returns `true` iff this term is a fun (closure).
    #[inline]
    pub fn is_fun(&self) -> bool {
        matches!(self.view(), ReprView::Fun(_))
    }

    /// Construct a native-record instance `Term` (OTP 29 typed records).
    ///
    /// `fields` must be in record-definition order, each paired with its
    /// field-name atom. This is the order OTP reconstructs through the record
    /// definition's `field_order` mapping and emits in `RECORD_EXT`.
    pub fn native_record(record: NativeRecord) -> Term {
        Term::from_boxed(Boxed::NativeRecord(Box::new(record)))
    }

    /// Borrow this term as a native record, or `None` for any other shape.
    #[inline]
    pub fn as_native_record(&self) -> Option<&NativeRecord> {
        match self.view() {
            ReprView::NativeRecord(rec) => Some(rec),
            _ => None,
        }
    }

    /// Returns `true` iff this term is a native record (`erlang:is_record/1`).
    #[inline]
    pub fn is_native_record(&self) -> bool {
        matches!(self.view(), ReprView::NativeRecord(_))
    }

    /// Construct the empty-list (`[]`) `Term`.
    ///
    /// Corresponds to BEAM's `NIL_EXT` (tag 106) and the Erlang literal `[]`.
    /// Every proper list terminates with `nil()`.
    #[inline]
    pub fn nil() -> Term {
        Term(tagged::NIL_WORD, PhantomData)
    }

    /// Construct an integer `Term` from an `i64`.
    ///
    /// An `i64` in the `i61` immediate range `[-2^60, 2^60-1]` rides inline in
    /// the tagged word (the arithmetic hot path). An `i64` outside that range
    /// cannot be an immediate, so it boxes as a `BigInt`: a value-identical
    /// integer term whose Display / `cmp` / `eq` / `Hash` / ETF are
    /// indistinguishable from a small int (the small/big boundary is not
    /// observable to Erlang). Every `i64` is representable and
    /// `Term::int(i64::MAX)` is still an integer.
    #[inline]
    pub fn int(n: i64) -> Term {
        match tagged::small_encode(n) {
            Some(w) => Term(w, PhantomData),
            // Out of i61 range: box as a bignum carrying the exact i64 value.
            None => Term::from_boxed(Boxed::BigInt(NumBigInt::from(n))),
        }
    }

    /// Construct a map `Term` from owned key-value pairs, sorted into
    /// OTP map-key order.
    ///
    /// Sorts the input in ascending BEAM term order by key and de-duplicates
    /// by key (later value wins, matching `maps:from_list/1`). Maps with
    /// <= `MAP_SMALL_MAP_LIMIT` (32) entries become `Repr::Map(SortedMap)`;
    /// larger maps become `Repr::HamtMap` over a [`HamtStore`].
    ///
    /// OTP source: `maps:from_list/1`, later value for a duplicate key wins;
    /// the BEAM-internal sort uses `cmp_term` (`compare_terms`), which is what
    /// `Term: Ord` implements. `MAP_SMALL_MAP_LIMIT` is 32.
    #[inline]
    pub fn map_from_pairs(pairs: Vec<(Term, Term)>) -> Term {
        let sm = SortedMap::new(pairs);
        if sm.len() > MAP_SMALL_MAP_LIMIT {
            Term::from_boxed(Boxed::HamtMap(HamtMapStorage::new(hamt_from_sorted_pairs(
                sm.into_vec(),
            ))))
        } else {
            Term::from_boxed(Boxed::Map(sm))
        }
    }

    /// Construct a map `Term` from key-value pairs whose key order the
    /// caller asserts is already correct (strictly-ascending, no duplicates).
    ///
    /// # Caller contract
    ///
    /// The caller asserts that `pairs` is already sorted in strictly ascending
    /// BEAM term order with no duplicate keys.  A hard `assert!` fires in both
    /// debug and release builds on violation, so a bug at the call site panics
    /// immediately rather than producing a silently corrupt map.  The `_unchecked`
    /// suffix signals caller responsibility (it does not skip the assert).
    ///
    /// Call sites must document *why* the invariant holds with a `// SAFETY:`
    /// comment -- for example: "binary_search_by + insert preserves sort" or
    /// "literal pairs are in lexicographic atom order by inspection."
    ///
    /// Prefer [`Self::map_from_pairs`] when order is not already established.
    ///
    /// Maps with <= `MAP_SMALL_MAP_LIMIT` (32) entries become
    /// `Repr::Map(SortedMap)`; larger maps become `Repr::HamtMap`.
    #[inline]
    pub fn map_from_sorted_unchecked(pairs: Vec<(Term, Term)>) -> Term {
        let sm = SortedMap::from_sorted_unchecked(pairs);
        if sm.len() > MAP_SMALL_MAP_LIMIT {
            Term::from_boxed(Boxed::HamtMap(HamtMapStorage::new(hamt_from_sorted_pairs(
                sm.into_vec(),
            ))))
        } else {
            Term::from_boxed(Boxed::Map(sm))
        }
    }

    /// Construct a map `Term` from an already-built [`SortedMap`].
    ///
    /// Maps with at most 32 entries use the compact sorted representation;
    /// larger maps are promoted to a HAMT. Use this constructor instead of
    /// selecting a representation directly.
    #[inline]
    pub fn map_from_sorted_map(sm: SortedMap) -> Term {
        if sm.len() > MAP_SMALL_MAP_LIMIT {
            Term::from_boxed(Boxed::HamtMap(HamtMapStorage::new(hamt_from_sorted_pairs(
                sm.into_vec(),
            ))))
        } else {
            Term::from_boxed(Boxed::Map(sm))
        }
    }

    /// Rebuild a flat map without changing its stored enumeration order.
    ///
    /// Used after an existing small map is updated or has a key removed. The
    /// order may be lifecycle-stale after distribution activation, but remains
    /// BEAM-observable and must not be globally recanonicalized.
    #[doc(hidden)]
    pub fn map_from_preserved_pairs(pairs: Vec<(Term, Term)>) -> Term {
        assert!(
            pairs
                .iter()
                .enumerate()
                .all(|(index, (key, _))| pairs[..index].iter().all(|(other, _)| other != key)),
            "a preserved map order must not contain duplicate keys"
        );
        if pairs.len() > MAP_SMALL_MAP_LIMIT {
            Term::from_boxed(Boxed::HamtMap(HamtMapStorage::new(hamt_from_sorted_pairs(
                pairs,
            ))))
        } else {
            Term::from_boxed(Boxed::Map(SortedMap::from_preserved_order(pairs)))
        }
    }

    /// Construct a large-map `Term` directly from a HAMT, without the
    /// flat-vs-HAMT promotion check.
    ///
    /// Unlike [`Self::map_from_pairs`], this does not demote small maps. The
    /// caller is explicitly choosing to preserve the HAMT representation.
    #[inline]
    pub fn hamt_map(hamt: HamtStore) -> Term {
        Term::from_boxed(Boxed::HamtMap(HamtMapStorage::new(hamt_off_heap(hamt))))
    }

    /// Apply persistent updates to an existing large map without re-copying
    /// every surviving entry.
    ///
    /// The source must be a HAMT term. Its entries are already detached by the
    /// representation invariant, and every new key/value arrives as an
    /// [`OffHeapTerm`](crate::OffHeapTerm), so the structurally shared result
    /// cannot acquire a process-arena pointer. Returns `None` for another term
    /// shape.
    ///
    #[inline]
    pub fn hamt_map_with_updates(
        &self,
        updates: impl IntoIterator<Item = (crate::OffHeapTerm, crate::OffHeapTerm)>,
    ) -> Option<Term> {
        let ReprView::HamtMap(source) = self.view() else {
            return None;
        };
        let mut result = source.clone();
        for (key, value) in updates {
            result.insert(key.into_term(), value.into_term());
        }
        Some(Term::from_boxed(Boxed::HamtMap(HamtMapStorage::new(
            result,
        ))))
    }

    /// Apply every entry from another large map as persistent updates.
    ///
    /// Both terms must use the HAMT representation. Their entries already
    /// satisfy the detached-interior invariant. The result shares the source
    /// map's unchanged nodes; each insertion clones the update map's detached
    /// key and value terms and replaces only the affected source path. Later
    /// entries win when a key exists in both maps. Returns `None` when either
    /// term has another shape.
    #[inline]
    pub fn hamt_map_with_shared_updates(&self, updates: &Term) -> Option<Term> {
        let ReprView::HamtMap(source) = self.view() else {
            return None;
        };
        let ReprView::HamtMap(updates) = updates.view() else {
            return None;
        };
        let mut result = source.clone();
        for (key, value) in updates {
            result.insert(key.clone(), value.clone());
        }
        Some(Term::from_boxed(Boxed::HamtMap(HamtMapStorage::new(
            result,
        ))))
    }

    /// Remove a key from an existing large map while preserving its detached
    /// persistent representation. Returns `None` for another term shape.
    #[inline]
    pub fn hamt_map_without(&self, key: &Term) -> Option<Term> {
        let ReprView::HamtMap(source) = self.view() else {
            return None;
        };
        Some(Term::from_boxed(Boxed::HamtMap(HamtMapStorage::new(
            source.without(key),
        ))))
    }

    /// Borrow or begin building the immutable iteration-order snapshot used by
    /// large-map iteration.
    ///
    /// The snapshot is in the trie's own traversal order, the SAME order
    /// [`Term::hamt_enumeration_order`] yields and therefore the same order
    /// `maps:keys/1`, `maps:values/1`, and `maps:to_list/1` report. BEAM
    /// leaves a map's iteration order unspecified but requires it to be
    /// *consistent*: `maps_SUITE:t_order_consistency` asserts that `keys/1`,
    /// `values/1`, `to_list/1`, `maps:iterator/1`, and a `K := V <- Map`
    /// comprehension all agree on one map.
    ///
    /// It must also be hash-*distributed* rather than sorted. `ets_SUITE`
    /// grows a map until an atom key lands between integer keys in iteration
    /// order (`make_lm_with_dollar/3`); under an ascending-term order that
    /// never happens and the helper cannot terminate.
    ///
    /// Returns `None` for a non-HAMT term. Every builder starts exclusively
    /// from the HAMT's detached interior; callers cannot publish arbitrary
    /// process-owned terms into the cache.
    #[doc(hidden)]
    pub fn hamt_iteration_snapshot(&self) -> Option<HamtIterationSnapshot> {
        let storage = tagged::hamt_storage(self)?;
        if let Some(snapshot) = storage.iteration.get() {
            return Some(HamtIterationSnapshot::Ready(snapshot.clone()));
        }

        // Materialised eagerly rather than per chunk: the builder outlives the
        // borrow of `storage.map`, and a chunk boundary must not be able to
        // emit a key a later chunk would also place, so the sequence has to be
        // fixed before the first slice is published. Cloning the entries in
        // trie order is O(n) with no comparison work.
        let entries: Vec<(Term, Term)> = storage
            .map
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let remaining = entries.len();
        Some(HamtIterationSnapshot::Building(
            HamtIterationSnapshotBuilder {
                storage: storage.clone(),
                entries: Box::new(entries.into_iter()),
                chunks: imbl::Vector::new(),
                chunk_size: None,
                total: remaining,
                remaining,
            },
        ))
    }

    /// Enumerate a large map's associations in representation order.
    ///
    /// This is the single authority for DREAM's undefined-order map
    /// enumeration. Every surface that reports "some order" -- `maps:keys/1`,
    /// `maps:values/1`, `maps:to_list/1`, the `erts_internal:map_next/3`
    /// iterator, `maps:fold/3`, and map comprehensions -- must derive its
    /// sequence from this one call (directly, or through the snapshot
    /// [`Term::hamt_iteration_snapshot`] builds from it), so they cannot drift
    /// apart. Ordered surfaces (`maps:iterator/2` with `ordered`/`reversed`,
    /// map comparison, `term_to_binary`) sort for themselves and do not come
    /// through here.
    ///
    /// Returns `None` for a term that is not a large map.
    #[doc(hidden)]
    pub fn hamt_enumeration_order(&self) -> Option<impl Iterator<Item = (&Term, &Term)>> {
        let ReprView::HamtMap(map) = self.view() else {
            return None;
        };
        Some(map.iter())
    }

    /// Construct a binary `Term` from owned bytes.
    ///
    /// Used for fresh owned byte values. Binary pattern matching and checked
    /// subranges retain shared windows when OTP would use refcounted backing.
    #[inline]
    pub fn binary(bytes: Vec<u8>) -> Term {
        // arc B: `Vec<u8>` -> `Arc<[u8]>` (one copy at construction, where the
        // bytes already arrive owned); every subsequent op shares the `Arc`.
        Term::from_boxed(Boxed::Binary(BinaryData::from_vec(bytes)))
    }

    /// Construct a binary whose immutable bytes retain one exact native
    /// resource allocation and owner-local binary lease.
    ///
    /// This is an internal cross-crate seam for the native-resource layer.
    /// Ordinary DREAM code should use [`Term::binary`]. The initial binary
    /// retains its lease at every size, including zero bytes; checked derived
    /// values still apply OTP's ordinary small-copy threshold.
    #[doc(hidden)]
    #[inline]
    pub fn native_resource_binary(lease: NativeResourceBinaryLease) -> Term {
        Term::from_boxed(Boxed::Binary(BinaryData::from_native_resource(lease)))
    }

    /// Construct an empty binary accumulator holding `capacity` bytes of room.
    ///
    /// This is `bs_init_writable`: the value is `<<>>`, but the allocation
    /// behind it is already `capacity` bytes, so the appends that follow fill
    /// it in rather than building a right-sized binary each time.
    /// `binary:referenced_byte_size/1` reports the allocation, matching OTP.
    ///
    /// This is an internal seam for the binary-construction opcodes. Ordinary
    /// DREAM code should use [`Term::binary`].
    #[doc(hidden)]
    #[inline]
    pub fn writable_binary(capacity: usize) -> Term {
        Term::from_boxed(Boxed::Binary(BinaryData::from_writable(
            BinaryStorage::writable(capacity),
            0,
        )))
    }

    /// Append `bit_len` bits of `tail` to this bitstring accumulator.
    ///
    /// `tail` holds its bits offset-zero and MSB-first, the layout
    /// [`crate::BinaryBuilder`] produces. This is the `append` and
    /// `private_append` construction segments: when this value is the only
    /// owner of an accumulator allocation with room to spare, the bits go
    /// straight into that allocation and no existing byte moves; otherwise a
    /// larger allocation is taken and the accumulated value copied across, the
    /// way OTP's `erts_bs_append_checked` seeds a writable binary from an
    /// ordinary one.
    ///
    /// Growth is geometric, so a loop that appends a fixed-size chunk N times
    /// copies O(total) bytes across O(log N) allocations rather than O(N)
    /// copies of a growing accumulator.
    ///
    /// Returns the new accumulator together with the accumulated bits that had
    /// to be copied, which is what OTP charges reductions for. A non-bitstring
    /// source or cumulative construction-limit failure returns a typed
    /// [`WritableAppendFailure`] that still owns the exact consumed source.
    ///
    /// This is an internal seam for the binary-construction opcodes.
    #[doc(hidden)]
    pub fn append_writable_bitstring(
        self,
        tail: &[u8],
        bit_len: u64,
        mode: WritableAppendMode,
    ) -> Result<WritableAppend, WritableAppendFailure> {
        self.append_writable_bitstring_with_limit(
            tail,
            bit_len,
            mode,
            crate::binary_storage::BINARY_SYSTEM_LIMIT_BITS,
        )
    }

    /// Commit raw writable growth before validating later construction puts.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[doc(hidden)]
    pub fn stage_writable_bitstring(
        self,
        bit_len: u64,
        mode: WritableAppendMode,
    ) -> Result<StagedWritableAppend, WritableAppendFailure> {
        self.stage_writable_bitstring_with_limit(
            bit_len,
            mode,
            crate::binary_storage::BINARY_SYSTEM_LIMIT_BITS,
        )
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn stage_writable_bitstring_with_limit(
        self,
        bit_len: u64,
        mode: WritableAppendMode,
        limit: u64,
    ) -> Result<StagedWritableAppend, WritableAppendFailure> {
        let Some(used_bits) = self.bit_size() else {
            return Err(WritableAppendFailure {
                source: self,
                rejection: WritableAppendRejection::NotBitstring,
            });
        };
        let Some(total_bits) = checked_writable_total(used_bits, bit_len, limit) else {
            return Err(WritableAppendFailure {
                source: self,
                rejection: WritableAppendRejection::SystemLimit,
            });
        };
        if bit_len == 0 && mode == WritableAppendMode::Checked {
            return Ok(StagedWritableAppend {
                state: StagedWritableAppendState::CheckedZero(self),
                copied_bits: 0,
            });
        }

        let (storage, bit_offset, used_bits, writer_qualified) = match self.view() {
            ReprView::Binary(_) => {
                let binary = tagged::binary_data(&self)
                    .expect("bit-size preflight proved one binary source");
                let writer_qualified = binary.is_legacy_writer_qualified();
                let (storage, byte_offset, byte_len) = binary.match_parts();
                (
                    storage,
                    (byte_offset as u64) * 8,
                    (byte_len as u64) * 8,
                    writer_qualified,
                )
            }
            ReprView::BitBinary(bitstring) => (
                bitstring.storage(),
                bitstring.bit_offset(),
                bitstring.bit_len(),
                bitstring.is_legacy_writer_qualified(),
            ),
            _ => unreachable!("bit-size preflight accepts exactly the two bitstring families"),
        };
        let source_was_writable = storage.is_writable();
        let current_writable_capacity = if writer_qualified && bit_offset == 0 {
            storage.current_legacy_writable_capacity()
        } else {
            None
        };
        drop(self);

        let (storage, copied_bits) = if writer_qualified && bit_offset == 0 {
            match storage.continue_writable_growth(used_bits, bit_len, total_bits) {
                Ok(grown) => (grown, 0),
                Err(source) if mode == WritableAppendMode::Private && source_was_writable => {
                    let copied_bits = current_writable_capacity.map_or(used_bits, |capacity| {
                        let needed = usize::try_from(total_bits.div_ceil(8))
                            .expect("the binary system limit fits a host byte extent");
                        if needed > capacity { used_bits } else { 0 }
                    });
                    (
                        source
                            .seed_private_writable_growth(0, used_bits, bit_len, total_bits, true),
                        copied_bits,
                    )
                }
                Err(source) => {
                    let copied_bits = current_writable_capacity.map_or(used_bits, |capacity| {
                        let needed = usize::try_from(total_bits.div_ceil(8))
                            .expect("the binary system limit fits a host byte extent");
                        if needed > capacity { used_bits } else { 0 }
                    });
                    (
                        source.seed_writable_growth(0, used_bits, bit_len, total_bits, true),
                        copied_bits,
                    )
                }
            }
        } else {
            let storage = if mode == WritableAppendMode::Private && source_was_writable {
                storage
                    .seed_private_writable_growth(bit_offset, used_bits, bit_len, total_bits, false)
            } else {
                storage.seed_writable_growth(bit_offset, used_bits, bit_len, total_bits, false)
            };
            (storage, used_bits)
        };

        Ok(StagedWritableAppend {
            state: StagedWritableAppendState::Growth {
                storage,
                source_bits: used_bits,
                total_bits,
            },
            copied_bits,
        })
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn append_writable_bitstring_with_limit(
        self,
        tail: &[u8],
        bit_len: u64,
        mode: WritableAppendMode,
        limit: u64,
    ) -> Result<WritableAppend, WritableAppendFailure> {
        self.stage_writable_bitstring_with_limit(bit_len, mode, limit)
            .map(|staged| staged.finish(tail, bit_len))
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn append_writable_bitstring_with_limit(
        self,
        tail: &[u8],
        bit_len: u64,
        mode: WritableAppendMode,
        limit: u64,
    ) -> Result<WritableAppend, WritableAppendFailure> {
        let Some(used_bits) = self.bit_size() else {
            return Err(WritableAppendFailure {
                source: self,
                rejection: WritableAppendRejection::NotBitstring,
            });
        };
        let Some(total_bits) = checked_writable_total(used_bits, bit_len, limit) else {
            return Err(WritableAppendFailure {
                source: self,
                rejection: WritableAppendRejection::SystemLimit,
            });
        };
        if bit_len == 0 && mode == WritableAppendMode::Checked {
            return Ok(WritableAppend {
                term: self,
                copied_bits: 0,
            });
        }
        // Project the accumulator's window, then drop the term so an unshared
        // allocation really is unshared when the append asks for it.
        let (storage, bit_offset, used_bits) = match self.view() {
            ReprView::Binary(_) => {
                let (storage, byte_offset, byte_len) = tagged::binary_data(&self)
                    .expect("bit-size preflight proved one binary source")
                    .match_parts();
                (storage, (byte_offset as u64) * 8, (byte_len as u64) * 8)
            }
            ReprView::BitBinary(bitstring) => (
                bitstring.storage(),
                bitstring.bit_offset(),
                bitstring.bit_len(),
            ),
            _ => unreachable!("bit-size preflight accepts exactly the two bitstring families"),
        };
        let source_was_writable = storage.is_writable();
        drop(self);

        let (storage, copied_bits) = if bit_offset == 0 {
            match storage.continue_writable(used_bits, tail, bit_len, total_bits) {
                Ok(grown) => (grown, 0),
                Err(source) if mode == WritableAppendMode::Private && source_was_writable => (
                    source.seed_private_writable(0, used_bits, tail, bit_len, total_bits),
                    used_bits,
                ),
                Err(source) => (
                    source.seed_writable(0, used_bits, tail, bit_len, total_bits),
                    used_bits,
                ),
            }
        } else {
            (
                storage.seed_writable(bit_offset, used_bits, tail, bit_len, total_bits),
                used_bits,
            )
        };

        let term = if total_bits.is_multiple_of(8) {
            Term::from_boxed(Boxed::Binary(BinaryData::from_writable(
                storage,
                (total_bits / 8) as usize,
            )))
        } else {
            Term::from_boxed(Boxed::BitBinary(BitBinary::new(storage, 0, total_bits)))
        };
        Ok(WritableAppend { term, copied_bits })
    }

    /// Test-observability seam for a reachable construction-limit boundary.
    ///
    /// Production always uses [`crate::binary_storage::BINARY_SYSTEM_LIMIT_BITS`].
    /// A small explicit limit lets the interpreter prove moved-source rollback
    /// without attempting a physically impossible allocation.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn append_writable_bitstring_with_limit_for_test(
        self,
        tail: &[u8],
        bit_len: u64,
        mode: WritableAppendMode,
        limit: u64,
    ) -> Result<WritableAppend, WritableAppendFailure> {
        self.append_writable_bitstring_with_limit(tail, bit_len, mode, limit)
    }

    /// Test-observability seam for staged construction-limit rejection.
    #[cfg(all(
        feature = "test-observability",
        not(feature = "term-heap-kernel-migration")
    ))]
    #[doc(hidden)]
    pub fn stage_writable_bitstring_with_limit_for_test(
        self,
        bit_len: u64,
        mode: WritableAppendMode,
        limit: u64,
    ) -> Result<StagedWritableAppend, WritableAppendFailure> {
        self.stage_writable_bitstring_with_limit(bit_len, mode, limit)
    }

    /// Construct a bitstring `Term` from a bit-granular view.
    ///
    /// `data` is the shared backing bytes; `bit_offset` is the first
    /// significant bit (MSB-first from `data[0]`); `bit_len` is the number of
    /// significant bits. Mirrors OTP's `ErlSubBits`: `bit_offset` is `start`,
    /// `bit_len` is `end - start`.
    ///
    /// ## Canonical representation
    ///
    /// A value whose bit length is divisible by eight is a BEAM binary,
    /// regardless of its offset into the backing storage. Aligned views can
    /// reuse or slice the backing bytes directly; unaligned views are repacked
    /// into offset-zero value bytes while retaining the original root above
    /// OTP's 64-byte small-binary threshold. Only a value with a partial final
    /// byte uses `Repr::BitBinary`.
    ///
    /// This keeps `Eq`, `Ord`, `Hash`, and `is_binary/1` independent of the
    /// hidden storage layout.
    ///
    /// # Panics
    ///
    /// Panics if the requested view extends beyond `data`. Use
    /// [`Term::try_bitstring`] when the bounds are not already validated.
    #[inline]
    pub fn bitstring(data: Arc<[u8]>, bit_offset: u64, bit_len: u64) -> Term {
        Self::try_bitstring(data, bit_offset, bit_len)
            .expect("bitstring offset and length must fit within the backing bytes")
    }

    /// Construct a bitstring after checking its view against the backing bytes.
    ///
    /// This has the same canonicalization behavior as [`Term::bitstring`], but
    /// reports malformed offset/length pairs instead of panicking.
    ///
    /// # Errors
    ///
    /// Returns [`crate::BitstringBoundsError`] when `bit_offset + bit_len`
    /// extends past the end of `data` (measured in bits, `data.len() * 8`).
    #[inline]
    pub fn try_bitstring(
        data: Arc<[u8]>,
        bit_offset: u64,
        bit_len: u64,
    ) -> Result<Term, crate::BitstringBoundsError> {
        Self::try_bitstring_impl(BinaryStorage::ordinary(data), bit_offset, bit_len, false)
    }

    /// Construct an extracted bitstring while carrying the original root of an
    /// earlier unaligned whole-byte repack.
    ///
    /// Match contexts and checked bit subranges use this private path so a
    /// subsequent extraction larger than OTP's small-bitstring threshold keeps
    /// the same original allocation. Whole-byte results use `BinaryData`;
    /// partial-byte results use `BitBinary`, and both preserve the earlier root
    /// above 512 bits while releasing it at or below that threshold.
    pub(crate) fn try_extracted_bitstring_with_storage(
        data: BinaryStorage,
        bit_offset: u64,
        bit_len: u64,
    ) -> Result<Term, crate::BitstringBoundsError> {
        Self::try_bitstring_impl(data, bit_offset, bit_len, true)
    }

    fn try_bitstring_impl(
        data: BinaryStorage,
        bit_offset: u64,
        bit_len: u64,
        copy_small_extraction: bool,
    ) -> Result<Term, crate::BitstringBoundsError> {
        // u128 avoids overflow in both the requested end and backing bit size.
        let requested_end = u128::from(bit_offset) + u128::from(bit_len);
        let available_bits = (data.len() as u128) * 8;
        if requested_end > available_bits {
            return Err(crate::BitstringBoundsError {
                bit_offset,
                bit_len,
                backing_bytes: data.len(),
            });
        }

        if bit_len.is_multiple_of(8) {
            let bytes = if bit_offset.is_multiple_of(8) {
                let start = (bit_offset / 8) as usize;
                let end = start
                    .checked_add((bit_len / 8) as usize)
                    .expect("validated byte-aligned bitstring range must not overflow");
                let byte_len = end - start;
                if copy_small_extraction && byte_len <= ON_HEAP_BINARY_LIMIT {
                    BinaryData::from_vec(data.as_slice()[start..end].to_vec())
                } else {
                    BinaryData::from_storage_range(data, start, byte_len)
                }
            } else {
                let byte_len = (bit_len / 8) as usize;
                let view = BitBinary::new(data.clone(), bit_offset, bit_len);
                let canonical = view.to_canonical_bytes().0;
                if byte_len > ON_HEAP_BINARY_LIMIT {
                    BinaryData::from_repacked(canonical, data)
                } else {
                    BinaryData::from_vec(canonical)
                }
            };
            Ok(Term::from_boxed(Boxed::Binary(bytes)))
        } else if bit_len <= ON_HEAP_BITS_LIMIT {
            // OTP's `erts_build_sub_bitstring` copies every extracted value
            // through 512 bits into ErlHeapBits, releasing a potentially huge
            // parent. A fresh constructor may reuse an already offset-zero,
            // right-sized allocation; extraction always produces an
            // independent allocation, including for a whole-value subrange.
            let value_bytes = bit_len.div_ceil(8) as usize;
            let (data, bit_offset) =
                if !copy_small_extraction && bit_offset == 0 && data.len() == value_bytes {
                    (data, 0)
                } else {
                    let canonical = BitBinary::new(data, bit_offset, bit_len)
                        .to_canonical_bytes()
                        .0;
                    (BinaryStorage::ordinary(Arc::from(canonical)), 0)
                };
            Ok(Term::from_boxed(Boxed::BitBinary(BitBinary::new(
                data, bit_offset, bit_len,
            ))))
        } else {
            Ok(Term::from_boxed(Boxed::BitBinary(BitBinary::new_retained(
                data, bit_offset, bit_len,
            ))))
        }
    }

    /// Construct a binary match-context `Term` from a [`BinaryMatchContext`].
    ///
    /// Produced by `bs_start_match3`/`bs_start_match4`. This is an internal
    /// interpreter value, not a user-visible BEAM term: it must never escape
    /// the binary-matching opcode sequence into a mailbox, an ETF-encoded
    /// term, or any comparison. See [`BinaryMatchContext`] for the OTP model.
    #[inline]
    pub fn match_context(ctx: BinaryMatchContext) -> Term {
        Term::from_boxed(Boxed::MatchContext(ctx))
    }

    /// Borrow the inner [`BinaryMatchContext`], if this term is one.
    #[inline]
    pub fn as_match_context(&self) -> Option<&BinaryMatchContext> {
        match self.view() {
            ReprView::MatchContext(c) => Some(c),
            _ => None,
        }
    }

    /// Mutably borrow the inner [`BinaryMatchContext`], if this term is one.
    #[inline]
    pub fn as_match_context_mut(&mut self) -> Option<&mut BinaryMatchContext> {
        match self.view_mut() {
            crate::ReprViewMut::MatchContext(c) => Some(c),
            _ => None,
        }
    }

    /// Mutably borrow the inner [`BinaryMatchContext`] if this term is one and
    /// its boxed payload is uniquely owned.
    ///
    /// This is the safety gate for advancing a match context IN PLACE across a
    /// `bs_match` command list instead of cloning it and re-boxing the advanced
    /// copy per field (the binary-parse hot path). Under the `unsafe-arena`
    /// feature a boxed `Term` is a refcounted `Rc`/`Arc<Boxed>`, so a shared
    /// box (`clone_word` bumped it into a sibling register) must NOT be mutated
    /// through this borrow, since the mutation would alias into the sibling.
    /// Returning `None` for a shared box (or a non-match-context term) forces
    /// the caller onto the clone path, which is always correct; the in-place
    /// path is a pure allocation-elision fast path taken only when uniqueness
    /// is proven.
    ///
    /// The projection preserves the outer allocation and does not use generic
    /// [`Self::view_mut`], whose arena behavior intentionally copy-isolates a
    /// shared term. Arena uniqueness includes both strong and weak ownership.
    /// Only `bit_pos` is ever mutated through this borrow (`base`/`bit_len` are
    /// invariant across a match), so a caller that saves `bit_pos` before the
    /// command list and restores it on a mismatch reproduces BEAM's
    /// commit-nothing-on-failure contract exactly, with no clone or re-box.
    #[inline]
    pub fn match_context_mut_unique(&mut self) -> Option<&mut BinaryMatchContext> {
        crate::tagged::match_context_mut_unique(self)
    }

    /// Borrow the inner bytes if this term is a binary.
    ///
    /// Returns `None` for a partial-byte bitstring or non-binary term. Callers
    /// that accept all bitstrings must also handle [`Self::as_bit_binary`].
    #[inline]
    pub fn as_binary(&self) -> Option<&[u8]> {
        match self.view() {
            ReprView::Binary(b) => Some(b),
            _ => None,
        }
    }

    /// Start a binary match context over this binary's exact value window.
    ///
    /// Large sub-binaries retain their shared root and offset. Returns `None`
    /// for a partial-byte bitstring or non-binary term.
    #[inline]
    pub fn binary_match_context(&self) -> Option<BinaryMatchContext> {
        let binary = tagged::binary_data(self)?;
        let (backing, byte_offset, byte_len) = binary.match_parts();
        Some(BinaryMatchContext::from_byte_window(
            backing,
            byte_offset,
            byte_len,
        ))
    }

    /// Return a checked bit subrange as another BEAM bitstring.
    ///
    /// The range is relative to this value, not its private backing offset.
    /// Results through 512 bits receive independent right-sized storage;
    /// larger results retain the original shared allocation. A whole-byte
    /// result is canonicalized to a binary even when its source starts at an
    /// unaligned bit offset. Returns `None` for a non-bitstring, integer
    /// overflow, or an out-of-bounds range.
    ///
    /// This is DREAM's safe counterpart to OTP's
    /// `erts_make_sub_bitstring`/`erts_build_sub_bitstring`; there is no
    /// unchecked public constructor.
    #[inline]
    pub fn bitstring_subrange(&self, bit_offset: usize, bit_length: usize) -> Option<Term> {
        let range_end = bit_offset.checked_add(bit_length)?;
        match self.view() {
            ReprView::Binary(_) => {
                let binary = tagged::binary_data(self)?;
                let (backing, byte_offset, byte_len) = binary.match_parts();
                let source_bits = byte_len.checked_mul(8)?;
                if range_end > source_bits {
                    return None;
                }
                let absolute_start = byte_offset.checked_mul(8)?.checked_add(bit_offset)?;
                Self::try_extracted_bitstring_with_storage(
                    backing,
                    u64::try_from(absolute_start).ok()?,
                    u64::try_from(bit_length).ok()?,
                )
                .ok()
            }
            ReprView::BitBinary(bitstring) => {
                let source_bits = usize::try_from(bitstring.bit_len()).ok()?;
                if range_end > source_bits {
                    return None;
                }
                let absolute_start = bitstring
                    .bit_offset()
                    .checked_add(u64::try_from(bit_offset).ok()?)?;
                Self::try_extracted_bitstring_with_storage(
                    bitstring.storage(),
                    absolute_start,
                    u64::try_from(bit_length).ok()?,
                )
                .ok()
            }
            _ => None,
        }
    }

    /// Return a checked byte subrange as another BEAM binary.
    ///
    /// The range is relative to this binary value, including when it is
    /// already a sub-binary. Values up to 64 bytes are copied, matching OTP's
    /// on-heap binary threshold. Larger values retain the original shared
    /// allocation, which is observable through
    /// [`binary_referenced_byte_size`](Self::binary_referenced_byte_size).
    /// Returns `None` for a non-binary, integer overflow, or an out-of-bounds
    /// range. There is deliberately no unchecked counterpart.
    #[inline]
    pub fn binary_subrange(&self, offset: usize, length: usize) -> Option<Term> {
        let binary = tagged::binary_data(self)?;
        binary
            .subrange(offset, length)
            .map(|binary| Term::from_boxed(Boxed::Binary(binary)))
    }

    /// Return the number of bytes retained by this binary's backing storage.
    ///
    /// This is equal to the value's byte length for an ordinary or small
    /// on-heap-style binary. A large sub-binary can report its larger root
    /// allocation, matching `binary:referenced_byte_size/1` on OTP.
    #[inline]
    pub fn binary_referenced_byte_size(&self) -> Option<usize> {
        Some(tagged::binary_data(self)?.referenced_byte_size())
    }

    /// Return the bytes retained by any bitstring's backing storage.
    ///
    /// This extends [`Self::binary_referenced_byte_size`] to partial-byte
    /// values for callers that already accept the bitstring superset. A small
    /// partial value deliberately rounds its complete-byte count down,
    /// matching OTP's `BYTE_SIZE`; a large sub-bitstring reports its retained
    /// root allocation. Returns `None` for a non-bitstring.
    #[inline]
    pub fn bitstring_referenced_byte_size(&self) -> Option<usize> {
        match self.view() {
            ReprView::Binary(_) => Some(tagged::binary_data(self)?.referenced_byte_size()),
            ReprView::BitBinary(bitstring) => Some(bitstring.referenced_byte_size()),
            _ => None,
        }
    }

    /// Pin one top-level legacy writable leaf before an owner-boundary copy.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn pin_legacy_writable_leaf_for_escape(&self) {
        if let Some(binary) = tagged::binary_data(self) {
            binary.match_parts().0.pin_legacy_writable();
        } else if let Some(bitstring) = self.as_bit_binary() {
            bitstring.storage().pin_legacy_writable();
        }
    }

    /// Borrow the exact native-resource binary lease retained by this root.
    ///
    /// This internal query never affects binary equality, ordering, hashing,
    /// ETF encoding, or byte projections. Small copied subranges and
    /// materialized binaries have no lease and therefore return `None`.
    #[doc(hidden)]
    #[inline]
    pub fn native_resource_binary_lease(&self) -> Option<&NativeResourceBinaryLease> {
        if let Some(binary) = tagged::binary_data(self) {
            return binary.native_resource_lease();
        }
        self.as_bit_binary()?.native_resource_lease()
    }

    /// Borrow the inner [`BitBinary`] if this term has a partial final byte.
    ///
    /// Returns `None` for a binary or any non-bitstring term.
    #[inline]
    pub fn as_bit_binary(&self) -> Option<&BitBinary> {
        match self.view() {
            ReprView::BitBinary(bb) => Some(bb),
            _ => None,
        }
    }

    // -----------------------------------------------------------------------
    // Keep construction and projection behind this facade so no dependent
    // crate needs to know the tagged-word representation.
    // -----------------------------------------------------------------------

    /// Construct an IEEE 754 double `Term`.
    ///
    /// Corresponds to BEAM's `NEW_FLOAT_EXT` (tag 70).
    #[inline]
    pub fn float(v: f64) -> Term {
        Term::from_boxed(Boxed::Float(v))
    }

    /// Construct a list cons cell `Term` from a head and a tail.
    ///
    /// Corresponds to BEAM's `LIST_EXT` (tag 108). Proper lists are a chain
    /// of cons cells terminated by [`Term::nil`]; an improper list terminates
    /// with a non-nil tail.
    #[inline]
    pub fn cons(head: Term, tail: Term) -> Term {
        Term(tagged::cons_alloc(head, tail), PhantomData)
    }

    /// Construct a tuple `Term` from its elements.
    ///
    /// Corresponds to BEAM's `SMALL_TUPLE_EXT` and `LARGE_TUPLE_EXT`.
    #[inline]
    pub fn tuple(elems: Vec<Term>) -> Term {
        Term::from_boxed(Boxed::Tuple(elems.into()))
    }

    /// Construct a tuple `Term` from an iterator of elements, with no
    /// transient `Vec<Term>` heap allocation.
    ///
    /// [`Term::tuple`] takes an owned `Vec<Term>`, so a caller that already
    /// holds the elements in some other container pays a malloc/free to route
    /// them through a `Vec` (see [`Term::tuple2`] for the arity-2 form of the
    /// same observation). This constructor builds the `SmallVec<[Term; 4]>`
    /// store straight from the iterator: arities up to four stay inline and
    /// allocate nothing, and wider arities take the single spill allocation
    /// the tuple needs anyway.
    ///
    /// Reserve from the iterator's lower size hint, so pass an
    /// [`ExactSizeIterator`] (a `drain` or an `into_iter`) when the arity is
    /// known.
    ///
    /// Additive over [`Term::tuple`]; storage is the same `Boxed::Tuple`.
    #[inline]
    pub fn tuple_from_iter<I: IntoIterator<Item = Term>>(elems: I) -> Term {
        let elems: tagged::TupleElems = elems.into_iter().collect();
        Term::from_boxed(Boxed::Tuple(elems))
    }

    /// Construct a 1-tuple `{A}` directly into the inline `TupleElems` store,
    /// with no transient `Vec<Term>` heap allocation.
    ///
    /// See [`Term::tuple2`] for the rationale. The jiffy EJSON object form
    /// `{[{K, V}, ...]}` is a 1-tuple wrapping the member list, built once per
    /// decoded object; this skips the `Term::tuple(vec![list])` Vec.
    ///
    /// Additive over [`Term::tuple`]; storage is the same `Boxed::Tuple`.
    #[inline]
    pub fn tuple1(a: Term) -> Term {
        let mut elems: tagged::TupleElems = smallvec::SmallVec::new();
        elems.push(a);
        Term::from_boxed(Boxed::Tuple(elems))
    }

    /// Construct a 2-tuple `{A, B}` directly into the inline `TupleElems`
    /// store, with no transient `Vec<Term>` heap allocation.
    ///
    /// The general [`Term::tuple`] takes a `Vec<Term>`: callers writing
    /// `Term::tuple(vec![a, b])` pay a malloc/free per tuple (the Vec is
    /// built, then `SmallVec::from(Vec)` copies it inline and drops the Vec).
    /// For arity-2 tuples built in a tight loop (`maps:to_list/1`,
    /// `erts_internal:map_next/3`'s fold primitive), this constructor skips
    /// the Vec: it builds the `SmallVec<[Term; 4]>` inline from two pushes
    /// (2 <= the inline capacity of 4), so no heap traffic occurs.
    ///
    /// Additive over [`Term::tuple`]; storage is the same `Boxed::Tuple`.
    #[inline]
    pub fn tuple2(a: Term, b: Term) -> Term {
        let mut elems: tagged::TupleElems = smallvec::SmallVec::new();
        elems.push(a);
        elems.push(b);
        Term::from_boxed(Boxed::Tuple(elems))
    }

    /// Construct a 3-tuple `{A, B, C}` directly into the inline `TupleElems`
    /// store, with no transient `Vec<Term>` heap allocation.
    ///
    /// See [`Term::tuple2`] for the rationale. Used on the
    /// `erts_internal:map_next/3` iterator-chain hot path (each step emits
    /// `{K, V, NextIter}`), which backs `maps:fold/3` / `map/2` /
    /// `filter/2` via `maps.beam`'s user-module body.
    ///
    /// Additive over [`Term::tuple`]; storage is the same `Boxed::Tuple`.
    #[inline]
    pub fn tuple3(a: Term, b: Term, c: Term) -> Term {
        let mut elems: tagged::TupleElems = smallvec::SmallVec::new();
        elems.push(a);
        elems.push(b);
        elems.push(c);
        Term::from_boxed(Boxed::Tuple(elems))
    }

    /// Construct a 4-tuple `{A, B, C, D}` directly into inline tuple storage,
    /// with no transient `Vec<Term>` heap allocation.
    ///
    /// The inline tuple capacity is four elements, so this is the last arity
    /// where the direct constructor avoids both the temporary Vec and any
    /// SmallVec spill allocation.
    #[inline]
    pub fn tuple4(a: Term, b: Term, c: Term, d: Term) -> Term {
        let mut elems: tagged::TupleElems = smallvec::SmallVec::new();
        elems.push(a);
        elems.push(b);
        elems.push(c);
        elems.push(d);
        Term::from_boxed(Boxed::Tuple(elems))
    }

    /// Construct a pid `Term` from an in-VM [`Pid`].
    ///
    /// Corresponds to BEAM's `NEW_PID_EXT` (tag 88).
    #[inline]
    pub fn pid(pid: Pid) -> Term {
        Term::from_boxed(Boxed::Pid(pid))
    }

    /// Construct a port `Term` from an in-VM [`Port`].
    ///
    /// Corresponds to BEAM's `V4_PORT_EXT` (tag 120).
    #[inline]
    pub fn port(port: Port) -> Term {
        Term::from_boxed(Boxed::Port(port))
    }

    /// Construct a reference `Term` from an in-VM [`Ref`].
    ///
    /// Corresponds to BEAM's `NEWER_REFERENCE_EXT` (tag 90).
    #[inline]
    pub fn reference(r: Ref) -> Term {
        Term::from_boxed(Boxed::Ref(r))
    }

    /// Construct a MAGIC reference `Term`: a real `reference()` (is_reference-
    /// true, ref-ordered, prints as `#Ref<...>`) that ALSO carries an opaque
    /// compiled `program`.
    ///
    /// OTP returns magic refs from `ets:match_spec_compile/1` (the ref itself),
    /// `re:compile/1` (as `element(5, {re_pattern, ...})`), and
    /// `binary:compile_pattern/1` (as `element(2, {bm|ac, Ref})`). The consumer
    /// BIF recovers `program` via [`Term::magic_payload`]; every term observable
    /// (is_reference, ordering, hashing, printing, ETF) sees only the `Ref`
    /// identity.
    #[inline]
    pub fn magic_reference(r: Ref, program: MagicPayload) -> Term {
        Term::from_boxed(Boxed::MagicRef(Box::new((r, program))))
    }

    /// Borrow the opaque magic payload if this term is a MAGIC reference.
    ///
    /// Returns `None` for an ordinary reference (or any non-reference). A magic
    /// ref and an ordinary ref are indistinguishable as Erlang values -- both
    /// are `is_reference/1`-true and order/print identically -- but only a magic
    /// ref carries a compiled program.
    #[inline]
    pub fn magic_payload(&self) -> Option<&MagicPayload> {
        crate::tagged::magic_payload(self)
    }

    /// Construct an immediate atom `Term` from an in-VM [`AtomIndex`].
    ///
    /// The caller's `idx` carries the canonical `Atom`; its per-table packed
    /// index is **re-canonicalized** through the process-global
    /// [`crate::atom_registry`] (the atom's identity is the string, not the
    /// table slot, so the immediate word always encodes the one
    /// canonical registry index regardless of which `dreamvm-atom-table`
    /// instance produced `idx`).
    #[inline]
    pub fn atom_indexed(idx: AtomIndex) -> Term {
        Term::from_raw_word(tagged::atom_encode(
            crate::atom_registry::intern_atom(idx.atom()).index(),
        ))
    }

    /// Return the `i64` value if this term is a small integer.
    ///
    /// Returns `None` for a bignum, a float, or any non-integer term. A bignum
    /// in `i64` range cannot exist under the [`Term::bigint`] demote invariant,
    /// so the `Some` case is exactly the small-integer fast path.
    #[inline]
    pub fn as_int(&self) -> Option<i64> {
        // The dedicated tag probe, not `view()`: it inlines to a single tag
        // compare and skips building a `ReprView` / re-classifying the boxed
        // shapes. Byte-identical to the old `match self.view()` here.
        tagged::small_int(self)
    }

    /// Return the `f64` value if this term is a float.
    #[inline]
    pub fn as_float(&self) -> Option<f64> {
        match self.view() {
            ReprView::Float(v) => Some(v),
            _ => None,
        }
    }

    /// Coerce a BEAM number to `f64` using OTP's integer conversion.
    ///
    /// Floats pass through, small integers use the native integer-to-double
    /// conversion, and bignums use [`bigint_to_f64`]. Returns `None` for a
    /// non-number or a bignum whose magnitude overflows the finite `f64`
    /// range.
    #[inline]
    pub fn as_number_f64(&self) -> Option<f64> {
        match self.view() {
            ReprView::Float(value) => Some(value),
            ReprView::Int(value) => Some(value as f64),
            ReprView::BigInt(value) => bigint_to_f64(value),
            _ => None,
        }
    }

    /// Borrow the [`NumBigInt`] if this term is a bignum.
    ///
    /// Returns `None` for a small integer or any non-integer term.
    #[inline]
    pub fn as_bigint(&self) -> Option<&NumBigInt> {
        match self.view() {
            ReprView::BigInt(n) => Some(n),
            _ => None,
        }
    }

    /// Borrow the [`AtomIndex`] if this term is an atom.
    #[inline]
    pub fn as_atom(&self) -> Option<&AtomIndex> {
        match self.view() {
            ReprView::Atom(a) => Some(a),
            _ => None,
        }
    }

    /// Returns `true` if this term is the empty list.
    ///
    /// Matches BEAM's `is_nil` / the `[]` literal. Distinct from
    /// [`is_list`](Self::is_list), which is also `true` for cons cells.
    #[inline]
    pub fn is_nil(&self) -> bool {
        matches!(self.view(), ReprView::Nil)
    }

    /// Borrow the head and tail if this term is a cons cell.
    #[inline]
    pub fn as_cons(&self) -> Option<(&Term, &Term)> {
        match self.view() {
            ReprView::Cons(head, tail) => Some((head, tail)),
            _ => None,
        }
    }

    /// Borrow the elements if this term is a tuple.
    #[inline]
    pub fn as_tuple(&self) -> Option<&[Term]> {
        match self.view() {
            ReprView::Tuple(elems) => Some(elems),
            _ => None,
        }
    }

    /// Borrow the [`Pid`] if this term is a pid.
    #[inline]
    pub fn as_pid(&self) -> Option<&Pid> {
        match self.view() {
            ReprView::Pid(p) => Some(p),
            _ => None,
        }
    }

    /// Borrow the [`Port`] if this term is a port.
    #[inline]
    pub fn as_port(&self) -> Option<&Port> {
        match self.view() {
            ReprView::Port(p) => Some(p),
            _ => None,
        }
    }

    /// Borrow the [`Ref`] if this term is a reference.
    #[inline]
    pub fn as_reference(&self) -> Option<&Ref> {
        match self.view() {
            ReprView::Ref(r) => Some(r),
            _ => None,
        }
    }

    /// Borrow the [`ResourceRef`] if this term is a resource.
    #[inline]
    pub fn as_resource(&self) -> Option<&ResourceRef> {
        match self.view() {
            ReprView::Resource(r) => Some(r),
            _ => None,
        }
    }

    /// Borrow the [`FunClosure`] if this term is a fun.
    #[inline]
    pub fn as_fun(&self) -> Option<&FunClosure> {
        match self.view() {
            ReprView::Fun(c) => Some(c),
            _ => None,
        }
    }

    /// BEAM `==` (loose equality, with numeric coercion).
    ///
    /// Returns `true` iff `self` and `other` are equal under BEAM's `==`
    /// operator. This differs from Rust `==` (which maps to BEAM `=:=`,
    /// strict equality) in one case: cross-type numeric comparison.
    ///
    /// - `Int(1) == Float(1.0)` returns **`true`** under BEAM `==`.
    /// - `Int(1) == Float(1.0)` returns **`false`** under BEAM `=:=`.
    /// - All other pairs: identical to `=:=` (same as Rust `==` on `Term`).
    ///
    /// ## When to use this
    ///
    /// Use `cmp_equiv_eq` in BIF bodies that must match OTP's `==` semantics.
    /// The key-lookup BIFs (`keyfind`, `keysearch`, `keymember`, `keydelete`,
    /// `keyreplace`, `keystore`, `keytake`, `member`) use `==` in OTP:
    ///
    /// OTP source: `key_element_matches` tests
    /// `db_is_variable(key) || CMP_EQ(key, element)`, where `CMP_EQ` is the
    /// loose `==` with numeric coercion (`erts_cmp_proc(P, A, B, 0) == 0`).
    ///
    /// OTP source: `lists:member/2` uses `E =:= Elem` in its pure-Erlang
    /// fallback, but the C BIF uses `==` semantics.
    ///
    /// ## Behaviour vs `==`
    ///
    /// `cmp_equiv_eq` differs from `Eq` (`=:=`) only on cross-type numeric
    /// pairs: `Int(1).cmp_equiv_eq(&Float(1.0))` returns `true` while
    /// `Int(1) == Float(1.0)` returns `false`. As in OTP, this numeric
    /// coercion is ambient: it also applies to numeric leaves nested inside
    /// tuples, lists, map values, fun environments, and native records. Map
    /// keys remain exact.
    ///
    #[inline]
    pub fn cmp_equiv_eq(&self, other: &Self) -> bool {
        self.cmp_with_exact(other, false) == Ordering::Equal
    }

    /// Comparison for the `<`, `>`, `=<`, `>=` operators (BEAM `is_lt` /
    /// `is_ge`). Identical to the standard term order ([`Ord::cmp`]) EXCEPT
    /// that a numerically-equal integer and float compare `Equal`.
    ///
    /// The operators use ARITHMETIC comparison for numbers, so `1 < 1.0` is
    /// `false` and `1 >= 1.0` is `true` (verified against OTP 29.0.5). The
    /// total term order ([`Ord::cmp`]) instead sorts every integer before
    /// every float, which is the correct behaviour for map key ordering and
    /// the `term_to_binary` canonical form but WRONG for the comparison
    /// operators.
    ///
    /// OTP source: `CMP(A,B)` expands to `erts_cmp(A,B,0,0)`, the arithmetic
    /// `exact==0` path used by `CMP_LT`/`CMP_GE`, whereas `erts_cmp_compound`
    /// (sort / maps / term_to_binary) uses `exact==1` where the
    /// integer-vs-float tie-break applies.
    ///
    /// The arithmetic flag is AMBIENT: OTP threads `exact==0` recursively
    /// through tuples, list spines, and map values, so a numerically-equal
    /// integer and float nested inside a compound term also compare `Equal`.
    /// Only map KEYS are forced to exact; the private `cmp_with_exact`
    /// comparator threads the flag through the recursion.
    #[inline]
    pub fn cmp_arith(&self, other: &Self) -> Ordering {
        self.cmp_with_exact(other, false)
    }

    /// Shared comparator threading OTP's `exact` flag through compound terms.
    ///
    /// `exact == true` is the total term order ([`Ord::cmp`]): integers and
    /// floats are segregated BY TYPE rather than interleaved by value, so
    /// every integer sorts before every float regardless of magnitude
    /// (`cmp_term(2, 1.5)` is `Less`), and floats use OTP's exact
    /// sortable-bit ordering so `cmp == Equal` iff bits are equal (required
    /// for `Ord`/`Eq` consistency, map-key storage, and the `term_to_binary`
    /// canonical form). Note that ETS `ordered_set` is NOT on this path: OTP
    /// keys it with `CMP` (`erl_db_tree.c`), the arithmetic order.
    ///
    /// `exact == false` is the arithmetic order ([`Term::cmp_arith`], used by
    /// `< > =< >=`, `min`/`max`, guards, `lists:sort`): a numerically-equal
    /// integer and float compare `Equal`, and floats use IEEE order (so
    /// `+0.0 == -0.0`). This flag is AMBIENT -- threaded recursively through
    /// tuple elements, list spines, map values, native-record field values,
    /// and fun env -- so the coercion applies at every nesting depth, not just
    /// the top level. Map KEYS are always compared in exact mode.
    ///
    /// OTP source: `erts/emulator/beam/utils.c` `erts_cmp_compound`
    /// (line 1658) threads the `exact` argument through the tuple / list
    /// recursion. The flatmap case forces `exact = 1` for keys and pushes
    /// `SWITCH_EXACT_OFF_OP` (line 2046) to restore the ambient flag for values
    /// (the op is handled at line 2505); the exact-only integer/float type
    /// segregation lives at `exact_fall_through` (line 2457, reached from the
    /// `if (exact)` guards at lines 2367/2394/2402/2432), which is
    /// `j = b_tag - a_tag` over the `erl_term.h` type tags.
    fn cmp_with_exact(&self, other: &Self, exact: bool) -> Ordering {
        compare_terms_iterative(self, other, exact)
    }

    /// Compare two literal map keys in OTP loader order.
    ///
    /// This is a purpose-only projection for the BEAM loader's
    /// `map_key_sort` transform. Two root atoms compare by their runtime atom
    /// registry indices. Every other root uses OTP exact ordering, including
    /// the physical key-tuple and value-array comparison leaked by nested flat
    /// maps. General [`Ord`] and user-visible map enumeration deliberately do
    /// not use this storage-sensitive order.
    #[doc(hidden)]
    pub fn cmp_otp_loader_map_key(&self, other: &Self) -> Ordering {
        compare_otp_loader_map_key(self, other)
    }
}

/// A HAMT's associations in ascending key term order, the order BEAM both
/// compares and hashes two maps in.
///
/// A HAMT has no ordered traversal of its own, so an ordered walk needs a key
/// schedule. A lifecycle-stable map reuses the sorted schedule cached on its
/// storage and reads each pair back by key, which costs nothing after the
/// first walk. A map holding a VM-local identity key gets no cache -- an
/// internal pid, port, or ref changes its visible node when distribution
/// activates, so a cached order could go stale -- and sorts borrowed pairs
/// once per walk instead. That is one buffer per walked map and `O(n log n)`
/// key comparisons, against the `O(n^2)` a per-step rescan of the trie costs.
enum HamtOrderedPairs<'a> {
    Cached {
        map: &'a HamtStore,
        order: Arc<HamtCanonicalOrder>,
    },
    Sorted(Box<[(&'a Term, &'a Term)]>),
}

#[cfg(test)]
std::thread_local! {
    /// Key comparisons spent deriving an uncached ascending-key schedule.
    ///
    /// A map holding a VM-local identity key cannot cache its schedule, so
    /// every ordered walk of it derives one afresh. This counter is the
    /// ratchet that keeps the derivation `O(n log n)`; the rescanning cursor
    /// it replaced spent `O(n)` comparisons on every single step.
    static HAMT_ORDERED_WALK_KEY_COMPARISONS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

impl<'a> HamtOrderedPairs<'a> {
    fn new(term: &'a Term, map: &'a HamtStore) -> Self {
        let storage = tagged::hamt_storage(term).expect("HAMT view has HAMT storage");
        match storage.canonical_order() {
            Some(order) => Self::Cached { map, order },
            None => {
                let mut pairs: Vec<(&'a Term, &'a Term)> = map.iter().collect();
                pairs.sort_unstable_by(|(left, _), (right, _)| {
                    #[cfg(test)]
                    HAMT_ORDERED_WALK_KEY_COMPARISONS
                        .with(|comparisons| comparisons.set(comparisons.get() + 1));
                    left.cmp(right)
                });
                Self::Sorted(pairs.into_boxed_slice())
            }
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Cached { map, .. } => map.len(),
            Self::Sorted(pairs) => pairs.len(),
        }
    }

    fn pair(&self, index: usize) -> (&'a Term, &'a Term) {
        match self {
            Self::Cached { map, order } => map
                .get_key_value(&order.keys[index])
                .expect("cached HAMT key belongs to its source map"),
            Self::Sorted(pairs) => pairs[index],
        }
    }
}

/// Borrowed map pairs in ascending key term order, the order BEAM compares
/// two maps in.
///
/// A flat map is already stored in ascending key order, so it streams its
/// physical slots. It keeps streaming them even when an identity lifecycle
/// change has made that stored order stale: OTP preserves a retained flat
/// map's physical slots rather than repairing them, and DREAM does the same.
/// A HAMT walks its [`HamtOrderedPairs`] schedule, which both comparison
/// phases -- keys then values -- address by index and therefore share.
enum ComparisonMapPairs<'a> {
    Flat(&'a [(Term, Term)]),
    Hamt(HamtOrderedPairs<'a>),
}

impl<'a> ComparisonMapPairs<'a> {
    fn flat(pairs: &'a [(Term, Term)]) -> Self {
        debug_assert!(pairs.len() <= MAP_SMALL_MAP_LIMIT);
        Self::Flat(pairs)
    }

    fn hamt(term: &'a Term, map: &'a HamtStore) -> Self {
        Self::Hamt(HamtOrderedPairs::new(term, map))
    }

    fn len(&self) -> usize {
        match self {
            Self::Flat(pairs) => pairs.len(),
            Self::Hamt(pairs) => pairs.len(),
        }
    }

    fn pair(&self, index: usize) -> (&'a Term, &'a Term) {
        match self {
            Self::Flat(pairs) => {
                let (key, value) = &pairs[index];
                (key, value)
            }
            Self::Hamt(pairs) => pairs.pair(index),
        }
    }
}

/// One suspended step in the non-recursive compound-term comparator.
enum CompareTask<'a> {
    Terms(&'a Term, &'a Term, bool),
    Elements {
        left: &'a [Term],
        right: &'a [Term],
        index: usize,
        exact: bool,
    },
    MapPairs {
        left: ComparisonMapPairs<'a>,
        right: ComparisonMapPairs<'a>,
        index: usize,
        values: bool,
        exact: bool,
    },
    RecordFields {
        left: &'a [(AtomIndex, Term)],
        right: &'a [(AtomIndex, Term)],
        index: usize,
        values: bool,
        exact: bool,
    },
}

/// Resolve the canonical immediate and shared-identity fast paths without
/// constructing a continuation stack.
fn compare_fast_path(left: &Term, right: &Term) -> Option<Ordering> {
    if left.0 == right.0 && !matches!(left.view(), ReprView::NonValue | ReprView::MatchContext(_)) {
        return Some(Ordering::Equal);
    }
    if tagged::is_heap_word(left.0) || tagged::is_heap_word(right.0) {
        return None;
    }

    let left = left.view();
    let right = right.view();
    let rank_cmp = term_rank(&left).cmp(&term_rank(&right));
    if rank_cmp != Ordering::Equal {
        return Some(rank_cmp);
    }
    Some(match (left, right) {
        (ReprView::Int(left), ReprView::Int(right)) => left.cmp(&right),
        (ReprView::Atom(left), ReprView::Atom(right)) => left.cmp(right),
        (ReprView::Nil, ReprView::Nil) => Ordering::Equal,
        _ => unreachable!("same-rank canonical immediates must have the same representation"),
    })
}

/// Compare two terms without using the Rust call stack for structural depth.
fn compare_terms_iterative(left: &Term, right: &Term, exact: bool) -> Ordering {
    if let Some(ordering) = compare_fast_path(left, right) {
        return ordering;
    }

    let mut pending = SmallVec::<[CompareTask<'_>; 8]>::new();
    pending.push(CompareTask::Terms(left, right, exact));

    while let Some(task) = pending.pop() {
        let ordering = match task {
            CompareTask::Terms(left, right, exact) => {
                if let Some(ordering) = compare_fast_path(left, right) {
                    if ordering != Ordering::Equal {
                        return ordering;
                    }
                    continue;
                }
                let a = left.view();
                let b = right.view();
                let rank_cmp = term_rank(&a).cmp(&term_rank(&b));
                if rank_cmp != Ordering::Equal {
                    rank_cmp
                } else {
                    match (a, b) {
                        (ReprView::Int(a), ReprView::Int(b)) => a.cmp(&b),
                        (ReprView::BigInt(a), ReprView::BigInt(b)) => a.cmp(b),
                        (ReprView::Int(a), ReprView::BigInt(b)) => NumBigInt::from(a).cmp(b),
                        (ReprView::BigInt(a), ReprView::Int(b)) => a.cmp(&NumBigInt::from(b)),
                        (ReprView::Float(a), ReprView::Float(b)) => {
                            if exact {
                                compare_float_terms(a, b)
                            } else {
                                compare_floats(a, b)
                            }
                        }
                        // Exact mode segregates by NUMBER TYPE, not by value:
                        // every integer sorts before every float, however
                        // large. `erts_internal:cmp_term(2, 1.5)` is -1 on
                        // OTP 29.0.5 even though 2 > 1.5 arithmetically.
                        //
                        // OTP source: `utils.c` `erts_cmp_compound`, the
                        // `SMALL_FLOAT` / `FLOAT_SMALL` / `BIG_FLOAT` /
                        // `FLOAT_BIG` cases each `goto exact_fall_through`
                        // whenever `exact` is set, and `exact_fall_through`
                        // (line 2457) is `j = b_tag - a_tag` -- a pure type-tag
                        // comparison that never inspects the values. The tags
                        // are `FLOAT_DEF 0x0e` < `BIG_DEF 0x0f` < `SMALL_DEF
                        // 0x10` (`erl_term.h:1454`), and a NEGATIVE `j` means
                        // `a < b`, so the higher-tagged integers sort first.
                        //
                        // Only the value ordering WITHIN each type is
                        // arithmetic, which is why `compare_i64_to_float` is
                        // still the arithmetic-mode answer here.
                        (ReprView::Int(a), ReprView::Float(b)) => {
                            if exact {
                                Ordering::Less
                            } else {
                                compare_i64_to_float(a, b)
                            }
                        }
                        (ReprView::Float(a), ReprView::Int(b)) => {
                            if exact {
                                Ordering::Greater
                            } else {
                                compare_i64_to_float(b, a).reverse()
                            }
                        }
                        (ReprView::BigInt(a), ReprView::Float(b)) => {
                            if exact {
                                Ordering::Less
                            } else {
                                compare_bigint_to_float(a, b)
                            }
                        }
                        (ReprView::Float(a), ReprView::BigInt(b)) => {
                            if exact {
                                Ordering::Greater
                            } else {
                                compare_bigint_to_float(b, a).reverse()
                            }
                        }
                        (ReprView::Atom(a), ReprView::Atom(b)) => a.cmp(b),
                        (ReprView::Ref(a), ReprView::Ref(b)) => compare_refs(a, b),
                        (ReprView::Ref(_), ReprView::Resource(_)) => Ordering::Less,
                        (ReprView::Resource(_), ReprView::Ref(_)) => Ordering::Greater,
                        (ReprView::Fun(a), ReprView::Fun(b)) => match (a.kind, b.kind) {
                            (FunKind::Local, FunKind::Local) => {
                                let metadata_cmp = a
                                    .module
                                    .cmp(&b.module)
                                    .then_with(|| a.index.cmp(&b.index))
                                    .then_with(|| a.old_uniq.cmp(&b.old_uniq))
                                    .then_with(|| a.env.len().cmp(&b.env.len()));
                                if metadata_cmp == Ordering::Equal {
                                    pending.push(CompareTask::Elements {
                                        left: &a.env,
                                        right: &b.env,
                                        index: 0,
                                        exact,
                                    });
                                }
                                metadata_cmp
                            }
                            (FunKind::External, FunKind::External) => a
                                .module
                                .cmp(&b.module)
                                .then_with(|| a.function.cmp(&b.function))
                                .then_with(|| a.arity.cmp(&b.arity)),
                            (FunKind::Local, FunKind::External) => Ordering::Less,
                            (FunKind::External, FunKind::Local) => Ordering::Greater,
                        },
                        (ReprView::Port(a), ReprView::Port(b)) => compare_ports(a, b),
                        (ReprView::Resource(a), ReprView::Resource(b)) => {
                            if a.ptr_eq(b) {
                                Ordering::Equal
                            } else {
                                (a.as_ptr() as usize).cmp(&(b.as_ptr() as usize))
                            }
                        }
                        (ReprView::Pid(a), ReprView::Pid(b)) => compare_pids(a, b),
                        (ReprView::Tuple(a), ReprView::Tuple(b)) => {
                            let arity_cmp = a.len().cmp(&b.len());
                            if arity_cmp == Ordering::Equal {
                                pending.push(CompareTask::Elements {
                                    left: a,
                                    right: b,
                                    index: 0,
                                    exact,
                                });
                            }
                            arity_cmp
                        }
                        (ReprView::Map(a), ReprView::Map(b)) => {
                            let size_cmp = a.len().cmp(&b.len());
                            if size_cmp == Ordering::Equal {
                                schedule_map_comparison(
                                    ComparisonMapPairs::flat(a.as_slice()),
                                    ComparisonMapPairs::flat(b.as_slice()),
                                    exact,
                                    &mut pending,
                                );
                            }
                            size_cmp
                        }
                        (ReprView::HamtMap(a), ReprView::HamtMap(b)) => {
                            let size_cmp = a.len().cmp(&b.len());
                            if size_cmp == Ordering::Equal {
                                schedule_map_comparison(
                                    ComparisonMapPairs::hamt(left, a),
                                    ComparisonMapPairs::hamt(right, b),
                                    exact,
                                    &mut pending,
                                );
                            }
                            size_cmp
                        }
                        (ReprView::Map(a), ReprView::HamtMap(b)) => {
                            let size_cmp = a.len().cmp(&b.len());
                            if size_cmp == Ordering::Equal {
                                schedule_map_comparison(
                                    ComparisonMapPairs::flat(a.as_slice()),
                                    ComparisonMapPairs::hamt(right, b),
                                    exact,
                                    &mut pending,
                                );
                            }
                            size_cmp
                        }
                        (ReprView::HamtMap(a), ReprView::Map(b)) => {
                            let size_cmp = a.len().cmp(&b.len());
                            if size_cmp == Ordering::Equal {
                                schedule_map_comparison(
                                    ComparisonMapPairs::hamt(left, a),
                                    ComparisonMapPairs::flat(b.as_slice()),
                                    exact,
                                    &mut pending,
                                );
                            }
                            size_cmp
                        }
                        (ReprView::Nil, ReprView::Nil) => Ordering::Equal,
                        (ReprView::Cons(_, _), ReprView::Cons(_, _)) => {
                            // Keep the common immediate-headed proper-list path
                            // as a tight spine loop. A compound head suspends
                            // the tail and returns to the general continuation
                            // stack, which is what makes nested list heads safe.
                            let mut left = left;
                            let mut right = right;
                            loop {
                                match (left.view(), right.view()) {
                                    (
                                        ReprView::Cons(left_head, left_tail),
                                        ReprView::Cons(right_head, right_tail),
                                    ) => {
                                        if let Some(head_cmp) =
                                            compare_fast_path(left_head, right_head)
                                        {
                                            if head_cmp != Ordering::Equal {
                                                return head_cmp;
                                            }
                                            left = left_tail;
                                            right = right_tail;
                                        } else {
                                            pending.push(CompareTask::Terms(
                                                left_tail, right_tail, exact,
                                            ));
                                            pending.push(CompareTask::Terms(
                                                left_head, right_head, exact,
                                            ));
                                            break;
                                        }
                                    }
                                    _ => {
                                        pending.push(CompareTask::Terms(left, right, exact));
                                        break;
                                    }
                                }
                            }
                            Ordering::Equal
                        }
                        (ReprView::NativeRecord(a), ReprView::NativeRecord(b)) => {
                            let metadata_cmp = a
                                .module
                                .cmp(&b.module)
                                .then_with(|| a.name.cmp(&b.name))
                                .then_with(|| a.is_exported.cmp(&b.is_exported))
                                .then_with(|| a.fields.len().cmp(&b.fields.len()));
                            if metadata_cmp == Ordering::Equal {
                                pending.push(CompareTask::RecordFields {
                                    left: &a.fields,
                                    right: &b.fields,
                                    index: 0,
                                    values: false,
                                    exact,
                                });
                            }
                            metadata_cmp
                        }
                        (ReprView::Binary(a), ReprView::Binary(b)) => compare_binaries(a, b),
                        (ReprView::BitBinary(a), ReprView::BitBinary(b)) => {
                            bit_binary::compare_bits(
                                a.data(),
                                a.bit_offset(),
                                a.bit_len(),
                                b.data(),
                                b.bit_offset(),
                                b.bit_len(),
                            )
                        }
                        (ReprView::Binary(a), ReprView::BitBinary(b)) => bit_binary::compare_bits(
                            a,
                            0,
                            (a.len() as u64) * 8,
                            b.data(),
                            b.bit_offset(),
                            b.bit_len(),
                        ),
                        (ReprView::BitBinary(a), ReprView::Binary(b)) => bit_binary::compare_bits(
                            a.data(),
                            a.bit_offset(),
                            a.bit_len(),
                            b,
                            0,
                            (b.len() as u64) * 8,
                        ),
                        _ => unreachable!("same rank but unhandled variant pair"),
                    }
                }
            }
            CompareTask::Elements {
                left,
                right,
                index,
                exact,
            } => {
                if index < left.len() {
                    pending.push(CompareTask::Elements {
                        left,
                        right,
                        index: index + 1,
                        exact,
                    });
                    pending.push(CompareTask::Terms(&left[index], &right[index], exact));
                }
                Ordering::Equal
            }
            CompareTask::MapPairs {
                left,
                right,
                index,
                values,
                exact,
            } => {
                if index == left.len() {
                    if !values {
                        pending.push(CompareTask::MapPairs {
                            left,
                            right,
                            index: 0,
                            values: true,
                            exact,
                        });
                    }
                    Ordering::Equal
                } else {
                    let (a_key, a_value) = left.pair(index);
                    let (b_key, b_value) = right.pair(index);
                    // Keys are always compared in the exact order: OTP forces
                    // `exact = 1` for the key phase and restores the ambient
                    // flag through `SWITCH_EXACT_OFF_OP` before the values, so
                    // a numerically-equal integer key sorts before the float
                    // while values inherit the caller's mode.
                    let (a_step, b_step, step_exact) = if values {
                        (a_value, b_value, exact)
                    } else {
                        (a_key, b_key, true)
                    };
                    match compare_fast_path(a_step, b_step) {
                        // An immediate difference decides the whole comparison.
                        Some(ordering) if ordering != Ordering::Equal => ordering,
                        resolved => {
                            pending.push(CompareTask::MapPairs {
                                left,
                                right,
                                index: index + 1,
                                values,
                                exact,
                            });
                            if resolved.is_none() {
                                pending.push(CompareTask::Terms(a_step, b_step, step_exact));
                            }
                            Ordering::Equal
                        }
                    }
                }
            }
            CompareTask::RecordFields {
                left,
                right,
                index,
                values,
                exact,
            } => {
                if index == left.len() {
                    if !values {
                        pending.push(CompareTask::RecordFields {
                            left,
                            right,
                            index: 0,
                            values: true,
                            exact,
                        });
                    }
                    Ordering::Equal
                } else if values {
                    pending.push(CompareTask::RecordFields {
                        left,
                        right,
                        index: index + 1,
                        values,
                        exact,
                    });
                    pending.push(CompareTask::Terms(&left[index].1, &right[index].1, exact));
                    Ordering::Equal
                } else {
                    let key_cmp = left[index].0.cmp(&right[index].0);
                    if key_cmp == Ordering::Equal {
                        pending.push(CompareTask::RecordFields {
                            left,
                            right,
                            index: index + 1,
                            values,
                            exact,
                        });
                    }
                    key_cmp
                }
            }
        };

        if ordering != Ordering::Equal {
            return ordering;
        }
    }

    Ordering::Equal
}

/// One map's pairs plus its virtual OTP loader order.
///
/// DREAM keeps flat maps in user-visible term order. OTP keeps the physical
/// key tuple in `erts_cmp_flatmap_keys` order instead. The loader comparator
/// derives that physical schedule without changing either map.
struct OtpLoaderMapPairs<'a> {
    pairs: Box<[(&'a Term, &'a Term)]>,
    order: Box<[usize]>,
    scratch: Box<[usize]>,
    sort: OtpLoaderMapPairSort,
}

#[derive(Clone, Copy)]
enum OtpLoaderMapPairSort {
    FlatPhysical,
    HamtMinimumKey,
}

impl<'a> OtpLoaderMapPairs<'a> {
    fn new(term: &'a Term) -> Self {
        let (pairs, sort): (Box<[(&'a Term, &'a Term)]>, OtpLoaderMapPairSort) = match term.view() {
            ReprView::Map(map) => (
                map.as_slice()
                    .iter()
                    .map(|(key, value)| (key, value))
                    .collect(),
                OtpLoaderMapPairSort::FlatPhysical,
            ),
            ReprView::HamtMap(map) => (map.iter().collect(), OtpLoaderMapPairSort::HamtMinimumKey),
            _ => unreachable!("map pair schedule requires a map"),
        };
        let order = (0..pairs.len()).collect::<Vec<_>>().into_boxed_slice();
        let scratch = vec![0; pairs.len()].into_boxed_slice();
        Self {
            pairs,
            order,
            scratch,
            sort,
        }
    }

    fn key(&self, position: usize) -> &'a Term {
        self.pairs[self.order[position]].0
    }

    fn value(&self, position: usize) -> &'a Term {
        self.pairs[self.order[position]].1
    }
}

struct OtpLoaderMapCompare<'a> {
    left: OtpLoaderMapPairs<'a>,
    right: OtpLoaderMapPairs<'a>,
}

#[derive(Clone, Copy)]
enum OtpLoaderMapSide {
    Left,
    Right,
}

/// One suspended operation in the storage-sensitive loader comparator.
///
/// Map schedule derivation is part of this explicit stack. A nested map key
/// therefore adds work items rather than another Rust call frame.
enum OtpLoaderCompareTask<'a> {
    LoaderKey(&'a Term, &'a Term),
    Exact(&'a Term, &'a Term),
    Elements {
        left: &'a [Term],
        right: &'a [Term],
        index: usize,
    },
    ElementsAfter {
        left: &'a [Term],
        right: &'a [Term],
        index: usize,
    },
    ConsAfterHead {
        left_tail: &'a Term,
        right_tail: &'a Term,
    },
    RecordKeys {
        left: &'a [(AtomIndex, Term)],
        right: &'a [(AtomIndex, Term)],
        index: usize,
    },
    RecordValues {
        left: &'a [(AtomIndex, Term)],
        right: &'a [(AtomIndex, Term)],
        index: usize,
    },
    RecordValueAfter {
        left: &'a [(AtomIndex, Term)],
        right: &'a [(AtomIndex, Term)],
        index: usize,
    },
    MapSchedule {
        map: Box<OtpLoaderMapCompare<'a>>,
        side: OtpLoaderMapSide,
    },
    MapSort {
        map: Box<OtpLoaderMapCompare<'a>>,
        side: OtpLoaderMapSide,
        next: usize,
        position: usize,
    },
    MapMergePass {
        map: Box<OtpLoaderMapCompare<'a>>,
        side: OtpLoaderMapSide,
        width: usize,
        start: usize,
    },
    MapMerge {
        map: Box<OtpLoaderMapCompare<'a>>,
        side: OtpLoaderMapSide,
        width: usize,
        start: usize,
        middle: usize,
        end: usize,
        left: usize,
        right: usize,
        output: usize,
    },
    MapMergeAfter {
        map: Box<OtpLoaderMapCompare<'a>>,
        side: OtpLoaderMapSide,
        width: usize,
        start: usize,
        middle: usize,
        end: usize,
        left: usize,
        right: usize,
        output: usize,
    },
    MapSortAfter {
        map: Box<OtpLoaderMapCompare<'a>>,
        side: OtpLoaderMapSide,
        next: usize,
        position: usize,
    },
    MapKeys {
        map: Box<OtpLoaderMapCompare<'a>>,
        index: usize,
    },
    MapKeyAfter {
        map: Box<OtpLoaderMapCompare<'a>>,
        index: usize,
    },
    MapValues {
        map: Box<OtpLoaderMapCompare<'a>>,
        index: usize,
    },
    MapValueAfter {
        map: Box<OtpLoaderMapCompare<'a>>,
        index: usize,
    },
}

fn compare_otp_loader_map_key(left: &Term, right: &Term) -> Ordering {
    compare_otp_loader_terms(OtpLoaderCompareTask::LoaderKey(left, right))
}

fn compare_otp_loader_terms<'a>(initial: OtpLoaderCompareTask<'a>) -> Ordering {
    let mut pending = SmallVec::<[OtpLoaderCompareTask<'a>; 8]>::new();
    pending.push(initial);
    let mut result = Ordering::Equal;

    while let Some(task) = pending.pop() {
        match task {
            OtpLoaderCompareTask::LoaderKey(left, right) => match (left.view(), right.view()) {
                (ReprView::Atom(left), ReprView::Atom(right)) => {
                    result = left.index().cmp(&right.index());
                }
                _ => pending.push(OtpLoaderCompareTask::Exact(left, right)),
            },
            OtpLoaderCompareTask::Exact(left, right) => {
                if left.has_same_tagged_word(right) {
                    result = Ordering::Equal;
                    continue;
                }
                match (left.view(), right.view()) {
                    (ReprView::Tuple(left), ReprView::Tuple(right)) => {
                        result = left.len().cmp(&right.len());
                        if result == Ordering::Equal {
                            pending.push(OtpLoaderCompareTask::Elements {
                                left,
                                right,
                                index: 0,
                            });
                        }
                    }
                    (
                        ReprView::Cons(left_head, left_tail),
                        ReprView::Cons(right_head, right_tail),
                    ) => {
                        pending.push(OtpLoaderCompareTask::ConsAfterHead {
                            left_tail,
                            right_tail,
                        });
                        pending.push(OtpLoaderCompareTask::Exact(left_head, right_head));
                    }
                    (ReprView::Map(left_map), ReprView::Map(right_map)) => {
                        result = left_map.len().cmp(&right_map.len());
                        if result == Ordering::Equal && !left_map.is_empty() {
                            let map = Box::new(OtpLoaderMapCompare {
                                left: OtpLoaderMapPairs::new(left),
                                right: OtpLoaderMapPairs::new(right),
                            });
                            pending.push(OtpLoaderCompareTask::MapSchedule {
                                map,
                                side: OtpLoaderMapSide::Left,
                            });
                        }
                    }
                    (ReprView::HamtMap(left_map), ReprView::HamtMap(right_map)) => {
                        result = left_map.len().cmp(&right_map.len());
                        if result == Ordering::Equal && !left_map.is_empty() {
                            let map = Box::new(OtpLoaderMapCompare {
                                left: OtpLoaderMapPairs::new(left),
                                right: OtpLoaderMapPairs::new(right),
                            });
                            pending.push(OtpLoaderCompareTask::MapSchedule {
                                map,
                                side: OtpLoaderMapSide::Left,
                            });
                        }
                    }
                    (ReprView::Map(left_map), ReprView::HamtMap(right_map)) => {
                        result = left_map.len().cmp(&right_map.len());
                        if result == Ordering::Equal {
                            result = compare_terms_iterative(left, right, true);
                        }
                    }
                    (ReprView::HamtMap(left_map), ReprView::Map(right_map)) => {
                        result = left_map.len().cmp(&right_map.len());
                        if result == Ordering::Equal {
                            result = compare_terms_iterative(left, right, true);
                        }
                    }
                    (ReprView::Fun(left), ReprView::Fun(right)) => {
                        result = match (left.kind, right.kind) {
                            (FunKind::Local, FunKind::Local) => left
                                .module
                                .cmp(&right.module)
                                .then_with(|| left.index.cmp(&right.index))
                                .then_with(|| left.old_uniq.cmp(&right.old_uniq))
                                .then_with(|| left.env.len().cmp(&right.env.len())),
                            (FunKind::External, FunKind::External) => left
                                .module
                                .cmp(&right.module)
                                .then_with(|| left.function.cmp(&right.function))
                                .then_with(|| left.arity.cmp(&right.arity)),
                            (FunKind::Local, FunKind::External) => Ordering::Less,
                            (FunKind::External, FunKind::Local) => Ordering::Greater,
                        };
                        if result == Ordering::Equal && left.kind == FunKind::Local {
                            pending.push(OtpLoaderCompareTask::Elements {
                                left: &left.env,
                                right: &right.env,
                                index: 0,
                            });
                        }
                    }
                    (ReprView::NativeRecord(left), ReprView::NativeRecord(right)) => {
                        result = left
                            .module
                            .cmp(&right.module)
                            .then_with(|| left.name.cmp(&right.name))
                            .then_with(|| left.is_exported.cmp(&right.is_exported))
                            .then_with(|| left.fields.len().cmp(&right.fields.len()));
                        if result == Ordering::Equal {
                            pending.push(OtpLoaderCompareTask::RecordKeys {
                                left: &left.fields,
                                right: &right.fields,
                                index: 0,
                            });
                        }
                    }
                    _ => result = compare_terms_iterative(left, right, true),
                }
            }
            OtpLoaderCompareTask::Elements { left, right, index } => {
                if index == left.len() {
                    result = Ordering::Equal;
                } else {
                    pending.push(OtpLoaderCompareTask::ElementsAfter { left, right, index });
                    pending.push(OtpLoaderCompareTask::Exact(&left[index], &right[index]));
                }
            }
            OtpLoaderCompareTask::ElementsAfter { left, right, index } => {
                if result == Ordering::Equal {
                    pending.push(OtpLoaderCompareTask::Elements {
                        left,
                        right,
                        index: index + 1,
                    });
                }
            }
            OtpLoaderCompareTask::ConsAfterHead {
                left_tail,
                right_tail,
            } => {
                if result == Ordering::Equal {
                    pending.push(OtpLoaderCompareTask::Exact(left_tail, right_tail));
                }
            }
            OtpLoaderCompareTask::RecordKeys { left, right, index } => {
                if index == left.len() {
                    pending.push(OtpLoaderCompareTask::RecordValues {
                        left,
                        right,
                        index: 0,
                    });
                } else {
                    result = left[index].0.cmp(&right[index].0);
                    if result == Ordering::Equal {
                        pending.push(OtpLoaderCompareTask::RecordKeys {
                            left,
                            right,
                            index: index + 1,
                        });
                    }
                }
            }
            OtpLoaderCompareTask::RecordValues { left, right, index } => {
                if index == left.len() {
                    result = Ordering::Equal;
                } else {
                    pending.push(OtpLoaderCompareTask::RecordValueAfter { left, right, index });
                    pending.push(OtpLoaderCompareTask::Exact(&left[index].1, &right[index].1));
                }
            }
            OtpLoaderCompareTask::RecordValueAfter { left, right, index } => {
                if result == Ordering::Equal {
                    pending.push(OtpLoaderCompareTask::RecordValues {
                        left,
                        right,
                        index: index + 1,
                    });
                }
            }
            OtpLoaderCompareTask::MapSchedule { map, side } => {
                let sort = match side {
                    OtpLoaderMapSide::Left => map.left.sort,
                    OtpLoaderMapSide::Right => map.right.sort,
                };
                match sort {
                    OtpLoaderMapPairSort::FlatPhysical => {
                        pending.push(OtpLoaderCompareTask::MapSort {
                            map,
                            side,
                            next: 1,
                            position: 1,
                        });
                    }
                    OtpLoaderMapPairSort::HamtMinimumKey => {
                        pending.push(OtpLoaderCompareTask::MapMergePass {
                            map,
                            side,
                            width: 1,
                            start: 0,
                        });
                    }
                }
            }
            OtpLoaderCompareTask::MapSort {
                map,
                side,
                next,
                position,
            } => {
                let len = match side {
                    OtpLoaderMapSide::Left => map.left.order.len(),
                    OtpLoaderMapSide::Right => map.right.order.len(),
                };
                if next == len {
                    match side {
                        OtpLoaderMapSide::Left => {
                            pending.push(OtpLoaderCompareTask::MapSchedule {
                                map,
                                side: OtpLoaderMapSide::Right,
                            });
                        }
                        OtpLoaderMapSide::Right => {
                            pending.push(OtpLoaderCompareTask::MapKeys { map, index: 0 });
                        }
                    }
                } else if position == 0 {
                    pending.push(OtpLoaderCompareTask::MapSort {
                        map,
                        side,
                        next: next + 1,
                        position: next + 1,
                    });
                } else {
                    let pairs = match side {
                        OtpLoaderMapSide::Left => &map.left,
                        OtpLoaderMapSide::Right => &map.right,
                    };
                    let current = pairs.key(position);
                    let prior = pairs.key(position - 1);
                    let sort = pairs.sort;
                    pending.push(OtpLoaderCompareTask::MapSortAfter {
                        map,
                        side,
                        next,
                        position,
                    });
                    match sort {
                        OtpLoaderMapPairSort::FlatPhysical => {
                            pending.push(OtpLoaderCompareTask::LoaderKey(current, prior));
                        }
                        OtpLoaderMapPairSort::HamtMinimumKey => {
                            pending.push(OtpLoaderCompareTask::Exact(current, prior));
                        }
                    }
                }
            }
            OtpLoaderCompareTask::MapSortAfter {
                mut map,
                side,
                next,
                position,
            } => {
                if result == Ordering::Less {
                    let order = match side {
                        OtpLoaderMapSide::Left => &mut map.left.order,
                        OtpLoaderMapSide::Right => &mut map.right.order,
                    };
                    order.swap(position, position - 1);
                    pending.push(OtpLoaderCompareTask::MapSort {
                        map,
                        side,
                        next,
                        position: position - 1,
                    });
                } else {
                    pending.push(OtpLoaderCompareTask::MapSort {
                        map,
                        side,
                        next: next + 1,
                        position: next + 1,
                    });
                }
            }
            OtpLoaderCompareTask::MapMergePass {
                mut map,
                side,
                width,
                start,
            } => {
                let pairs = match side {
                    OtpLoaderMapSide::Left => &mut map.left,
                    OtpLoaderMapSide::Right => &mut map.right,
                };
                let len = pairs.order.len();
                if width >= len {
                    match side {
                        OtpLoaderMapSide::Left => {
                            pending.push(OtpLoaderCompareTask::MapSchedule {
                                map,
                                side: OtpLoaderMapSide::Right,
                            });
                        }
                        OtpLoaderMapSide::Right => {
                            pending.push(OtpLoaderCompareTask::MapKeys { map, index: 0 });
                        }
                    }
                } else if start >= len {
                    std::mem::swap(&mut pairs.order, &mut pairs.scratch);
                    pending.push(OtpLoaderCompareTask::MapMergePass {
                        map,
                        side,
                        width: width.saturating_mul(2),
                        start: 0,
                    });
                } else {
                    let middle = start.saturating_add(width).min(len);
                    let end = middle.saturating_add(width).min(len);
                    pending.push(OtpLoaderCompareTask::MapMerge {
                        map,
                        side,
                        width,
                        start,
                        middle,
                        end,
                        left: start,
                        right: middle,
                        output: start,
                    });
                }
            }
            OtpLoaderCompareTask::MapMerge {
                mut map,
                side,
                width,
                start,
                middle,
                end,
                left,
                right,
                output,
            } => {
                if output == end {
                    pending.push(OtpLoaderCompareTask::MapMergePass {
                        map,
                        side,
                        width,
                        start: end,
                    });
                    continue;
                }

                let pairs = match side {
                    OtpLoaderMapSide::Left => &mut map.left,
                    OtpLoaderMapSide::Right => &mut map.right,
                };
                if left == middle || right == end {
                    let (chosen, next_left, next_right) = if left == middle {
                        (right, left, right + 1)
                    } else {
                        (left, left + 1, right)
                    };
                    pairs.scratch[output] = pairs.order[chosen];
                    pending.push(OtpLoaderCompareTask::MapMerge {
                        map,
                        side,
                        width,
                        start,
                        middle,
                        end,
                        left: next_left,
                        right: next_right,
                        output: output + 1,
                    });
                } else {
                    let left_key = pairs.pairs[pairs.order[left]].0;
                    let right_key = pairs.pairs[pairs.order[right]].0;
                    pending.push(OtpLoaderCompareTask::MapMergeAfter {
                        map,
                        side,
                        width,
                        start,
                        middle,
                        end,
                        left,
                        right,
                        output,
                    });
                    pending.push(OtpLoaderCompareTask::Exact(left_key, right_key));
                }
            }
            OtpLoaderCompareTask::MapMergeAfter {
                mut map,
                side,
                width,
                start,
                middle,
                end,
                left,
                right,
                output,
            } => {
                let pairs = match side {
                    OtpLoaderMapSide::Left => &mut map.left,
                    OtpLoaderMapSide::Right => &mut map.right,
                };
                let take_left = result != Ordering::Greater;
                let chosen = if take_left { left } else { right };
                pairs.scratch[output] = pairs.order[chosen];
                pending.push(OtpLoaderCompareTask::MapMerge {
                    map,
                    side,
                    width,
                    start,
                    middle,
                    end,
                    left: left + usize::from(take_left),
                    right: right + usize::from(!take_left),
                    output: output + 1,
                });
            }
            OtpLoaderCompareTask::MapKeys { map, index } => {
                if index == map.left.order.len() {
                    pending.push(OtpLoaderCompareTask::MapValues { map, index: 0 });
                } else {
                    let left = map.left.key(index);
                    let right = map.right.key(index);
                    pending.push(OtpLoaderCompareTask::MapKeyAfter { map, index });
                    pending.push(OtpLoaderCompareTask::Exact(left, right));
                }
            }
            OtpLoaderCompareTask::MapKeyAfter { map, index } => {
                if result == Ordering::Equal {
                    pending.push(OtpLoaderCompareTask::MapKeys {
                        map,
                        index: index + 1,
                    });
                }
            }
            OtpLoaderCompareTask::MapValues { map, index } => {
                if index == map.left.order.len() {
                    result = Ordering::Equal;
                } else {
                    let left = map.left.value(index);
                    let right = map.right.value(index);
                    pending.push(OtpLoaderCompareTask::MapValueAfter { map, index });
                    pending.push(OtpLoaderCompareTask::Exact(left, right));
                }
            }
            OtpLoaderCompareTask::MapValueAfter { map, index } => {
                if result == Ordering::Equal {
                    pending.push(OtpLoaderCompareTask::MapValues {
                        map,
                        index: index + 1,
                    });
                }
            }
        }
    }

    result
}

fn schedule_map_comparison<'a>(
    left: ComparisonMapPairs<'a>,
    right: ComparisonMapPairs<'a>,
    exact: bool,
    pending: &mut SmallVec<[CompareTask<'a>; 8]>,
) {
    debug_assert_eq!(left.len(), right.len());
    pending.push(CompareTask::MapPairs {
        left,
        right,
        index: 0,
        values: false,
        exact,
    });
}

/// Manual `Drop` for [`Term`] that destroys arbitrarily deep term graphs with
/// bounded Rust stack use.
///
/// The auto-derived `Drop` on `Repr::Cons(Box<(Term, Term)>)` recurses
/// on the boxed tail: a list of N elements would unwind N nested Drop
/// frames on the Rust thread stack, and ~50k elements overflows the
/// default 8MB stack on cleanup. The same valid-input crash class is
/// what `resilience.md` rules out ("no VM crashes on valid input").
///
/// The tagged kernel still walks ordinary cons tails directly. When generated
/// field drop reaches a nested `Term` in a cons head, tuple, map, fun
/// environment, HAMT entry, or native record, a thread-local destruction
/// worklist defers that child instead of recursing. Reference-counted arena
/// payloads keep the same rule: a non-final `Rc`/`Arc` owner only decrements its
/// count; the final owner feeds its interior terms into the active worklist.
impl Drop for Term {
    fn drop(&mut self) {
        // Delegate to the tagged kernel: immediates no-op and heap graphs are
        // destroyed through its iterative per-thread worklist.
        tagged::drop_word(self.0);
    }
}

impl std::fmt::Debug for Term {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Debug formats through `view()` over the tagged word, reproducing the
        // pre-N3 `Repr` Debug shape byte-for-byte (the frozen golden oracle
        // pins these strings).
        debug_term(self, f)
    }
}

enum DebugFrame<'a> {
    Term(&'a Term),
    TupleRest {
        elems: &'a [Term],
        next: usize,
    },
    MapKey {
        pairs: &'a [(Term, Term)],
        index: usize,
    },
    MapAfterKey {
        pairs: &'a [(Term, Term)],
        index: usize,
    },
    MapAfterValue {
        pairs: &'a [(Term, Term)],
        index: usize,
    },
    ListTail(&'a Term),
    End(&'static str),
}

/// `Debug` helper for [`Term`], projecting through [`Term::view`].
///
/// The explicit continuation stack reproduces the exact compact output of the
/// former recursive implementation while making nested tuples, flat maps, and
/// list heads independent of the native thread stack. Flat tuples, maps, and
/// list spines retain one continuation regardless of width.
fn debug_term(root: &Term, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    let mut pending = SmallVec::<[DebugFrame<'_>; 16]>::new();
    pending.push(DebugFrame::Term(root));

    while let Some(frame) = pending.pop() {
        match frame {
            DebugFrame::Term(term) => match term.view() {
                ReprView::Int(n) => write!(f, "Int({n})")?,
                ReprView::BigInt(n) => write!(f, "BigInt({n})")?,
                ReprView::Float(v) => write!(f, "Float({v})")?,
                ReprView::Atom(a) => write!(f, "Atom({:?})", a.atom())?,
                ReprView::Ref(r) => write!(f, "Ref({r:?})")?,
                ReprView::Fun(c) => write!(
                    f,
                    "Fun({:?}/{}/env_len={})",
                    c.function.atom(),
                    c.arity,
                    c.env.len()
                )?,
                ReprView::Port(p) => write!(f, "Port({p:?})")?,
                ReprView::Resource(r) => write!(f, "Resource({})", r.type_name())?,
                ReprView::Pid(p) => write!(f, "Pid({p:?})")?,
                ReprView::Tuple(elems) => {
                    f.write_str("Tuple([")?;
                    if let Some(first) = elems.first() {
                        pending.push(DebugFrame::TupleRest { elems, next: 1 });
                        pending.push(DebugFrame::Term(first));
                    } else {
                        f.write_str("])")?;
                    }
                }
                ReprView::Map(map) => {
                    let pairs = map.as_slice();
                    f.write_str("Map([")?;
                    if pairs.is_empty() {
                        f.write_str("])")?;
                    } else {
                        pending.push(DebugFrame::MapKey { pairs, index: 0 });
                    }
                }
                ReprView::HamtMap(map) => write!(f, "HamtMap(size={})", map.len())?,
                ReprView::Nil => f.write_str("Nil")?,
                ReprView::Cons(head, tail) => {
                    f.write_str("[")?;
                    pending.push(DebugFrame::ListTail(tail));
                    pending.push(DebugFrame::Term(head));
                }
                ReprView::Binary(bytes) => write!(f, "Binary({bytes:?})")?,
                ReprView::BitBinary(binary) => write!(f, "{binary:?}")?,
                ReprView::NonValue => f.write_str("NonValue")?,
                ReprView::MatchContext(context) => write!(
                    f,
                    "MatchContext(pos={}/{})",
                    context.bit_pos(),
                    context.end_bit_pos()
                )?,
                ReprView::NativeRecord(record) => write!(
                    f,
                    "NativeRecord({:?}:{:?}/{})",
                    record.module.atom(),
                    record.name.atom(),
                    record.fields.len()
                )?,
            },
            DebugFrame::TupleRest { elems, next } => {
                if next == elems.len() {
                    f.write_str("])")?;
                } else {
                    f.write_str(", ")?;
                    pending.push(DebugFrame::TupleRest {
                        elems,
                        next: next + 1,
                    });
                    pending.push(DebugFrame::Term(&elems[next]));
                }
            }
            DebugFrame::MapKey { pairs, index } => {
                if index > 0 {
                    f.write_str(", ")?;
                }
                f.write_str("(")?;
                pending.push(DebugFrame::MapAfterKey { pairs, index });
                pending.push(DebugFrame::Term(&pairs[index].0));
            }
            DebugFrame::MapAfterKey { pairs, index } => {
                f.write_str(", ")?;
                pending.push(DebugFrame::MapAfterValue { pairs, index });
                pending.push(DebugFrame::Term(&pairs[index].1));
            }
            DebugFrame::MapAfterValue { pairs, index } => {
                f.write_str(")")?;
                if index + 1 == pairs.len() {
                    f.write_str("])")?;
                } else {
                    pending.push(DebugFrame::MapKey {
                        pairs,
                        index: index + 1,
                    });
                }
            }
            DebugFrame::ListTail(tail) => match tail.view() {
                ReprView::Cons(head, next) => {
                    f.write_str(", ")?;
                    pending.push(DebugFrame::ListTail(next));
                    pending.push(DebugFrame::Term(head));
                }
                ReprView::Nil => f.write_str("]")?,
                _ => {
                    f.write_str(" | ")?;
                    pending.push(DebugFrame::End("]"));
                    pending.push(DebugFrame::Term(tail));
                }
            },
            DebugFrame::End(text) => f.write_str(text)?,
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Display -- OTP `io_lib:format("~p", [T])` output shape
// ---------------------------------------------------------------------------

impl std::fmt::Display for Term {
    /// Format a `Term` as OTP's `io_lib:format("~p", [T])` would.
    ///
    /// This is the canonical user-visible printer. It matches the output
    /// of OTP's `~p` (pretty-print) format for each term variant.
    ///
    /// Compound terms are traversed iteratively. Accepted nesting depth does
    /// not consume one native call frame per child, and formatter failures are
    /// returned immediately.
    ///
    /// ## Atom quoting
    ///
    /// Atoms that start with a lowercase letter (or a latin-1 lowercase
    /// letter >= 0xDF other than 0xF7 ÷) and contain only alphanumeric,
    /// `_`, or `@` characters are printed unquoted. All others are
    /// single-quoted, matching `io_lib:write_atom/1`:
    /// OTP source: `lib/stdlib/src/io_lib.erl` `quote_atom/2` (line ~977).
    ///
    /// ## List-as-string detection
    ///
    /// A proper list whose every element is a printable character code
    /// (32..=126 or `\n \r \t \v \b \f \e`) is printed as a
    /// double-quoted string, matching OTP's `is_printable_string` check:
    /// OTP source: `erts/emulator/beam/erl_printf_term.c`
    /// `is_printable_string` (line ~540).
    ///
    /// ## Pid format
    ///
    /// `<channel_no.id.serial>`, where `channel_no` is `0` for a local pid
    /// (`pid_channel_no` -> `ERST_INTERNAL_CHANNEL_NO`, NOT the creation),
    /// `id` = pid number, `serial` = pid serial. See `display_channel_no`.
    /// OTP source: `erts/emulator/beam/erl_printf_term.c` PID_DEF case
    /// (line ~509): `<channel_no.pid_number.pid_serial>`.
    ///
    /// ## Ref format
    ///
    /// `#Ref<channel_no.ids[n-1]...ids[0]>` -- channel number first (`0` for a
    /// local ref, NOT the creation; see `display_channel_no`), then ids in
    /// high-to-low order.
    /// OTP source: `erts/emulator/beam/erl_printf_term.c` REF_DEF case
    /// (line ~498).
    ///
    /// ## Port format
    ///
    /// `#Port<channel_no.id>` -- `channel_no` is `0` for a local port (NOT the
    /// creation; see `display_channel_no`).
    /// OTP source: `erts/emulator/beam/erl_printf_term.c` PORT_DEF case
    /// (line ~521).
    ///
    /// ## Fun format
    ///
    /// Local funs: `#Fun<module.OldIndex.OldUniq>`.
    /// OTP source: `erts/emulator/beam/erl_printf_term.c` FUN_DEF case
    /// (line ~682): `#Fun<module_atom.old_index.old_uniq>`.
    ///
    /// ## Map format
    ///
    /// `#{key => value, ...}` with pairs in sorted key order
    /// (BEAM map ordering). OTP source: `lib/stdlib/src/io_lib.erl`
    /// `write_map/4` (line ~882).
    ///
    /// ## Binary format
    ///
    /// `<<b0,b1,...>>` (decimal byte values comma-separated).
    /// OTP source: `erts/emulator/beam/erl_printf_term.c`
    /// `write_binary_body` (line ~916).
    ///
    /// ## Resource format
    ///
    /// Resources are opaque NIF handles. OTP stores them as magic
    /// references and prints them as `#Ref<...>`. DREAM prints them as
    /// `#Resource<type_name>` which is unambiguous and informative.
    /// This is an additive extension; pure-BEAM code does not inspect
    /// resource printing.
    ///
    /// ## NonValue
    ///
    /// Internal sentinel -- not a valid BEAM term. Prints as
    /// `#NonValue<sentinel>` to aid debugging; this form is never
    /// produced by OTP.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        display_term_iterative(self, f)
    }
}

/// The OTP shell channel number for a pid / port / ref in the **table-free**
/// `Display` path.
///
/// OTP's printer (`erts/emulator/beam/erl_printf_term.c` REF_DEF / PID_DEF /
/// PORT_DEF) emits `ref_channel_no(wobj)` / `pid_channel_no` / `port_channel_no`
/// in the leading slot, **not** the term's creation. For an internal (local)
/// term those macros resolve to `internal_channel_no(x)` ==
/// `ERST_INTERNAL_CHANNEL_NO` == `0` regardless of the node's creation
/// (`erl_node_container_utils.h:114`, `erl_node_tables.h:71`). A distributed
/// node keeps a non-zero creation (`erts_this_node->creation`) yet its own
/// local terms still print channel `0` -- confirmed against OTP 29.0.5:
/// `make_ref()` on `name@host` (creation != 0) prints `#Ref<0....>`.
///
/// The earlier code printed `creation` here on the false premise
/// "channel_no == creation"; that diverges from OTP the moment a local term
/// carries a non-zero creation (any distributed node).
///
/// `Term`'s `Display` is a **table-free** trait impl, so it can only recognise
/// the local node via the
/// `nonode@nohost` sentinel -- which is exactly every term a non-distributed
/// VM can construct, and the only case Display renders in practice. The dense
/// node slot for a *remote* term is recovered from the VM atom table by
/// `erlang:ref_to_list/1` / `pid_to_list/1` /
/// `port_to_list/1` BIFs, which are the authoritative user-facing forms; the
/// table-free fallback for a non-sentinel node is the raw creation (best-effort
/// debug output, never claimed to match OTP for remote terms).
fn display_channel_no(node: &erly_symbols::Atom, creation: u32) -> u32 {
    if node.as_str() == "nonode@nohost" {
        0
    } else {
        creation
    }
}

enum DisplayMapPairs<'a> {
    Flat(&'a [(Term, Term)]),
    Hamt(Vec<(&'a Term, &'a Term)>),
}

impl<'a> DisplayMapPairs<'a> {
    fn len(&self) -> usize {
        match self {
            Self::Flat(pairs) => pairs.len(),
            Self::Hamt(pairs) => pairs.len(),
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Self::Flat(pairs) => pairs.is_empty(),
            Self::Hamt(pairs) => pairs.is_empty(),
        }
    }

    fn pair(&self, index: usize) -> (&'a Term, &'a Term) {
        match self {
            Self::Flat(pairs) => (&pairs[index].0, &pairs[index].1),
            Self::Hamt(pairs) => pairs[index],
        }
    }
}

enum DisplayFrame<'a> {
    Term(&'a Term),
    TupleRest {
        elems: &'a [Term],
        next: usize,
    },
    MapKey {
        pairs: DisplayMapPairs<'a>,
        index: usize,
    },
    MapAfterKey {
        pairs: DisplayMapPairs<'a>,
        index: usize,
    },
    MapAfterValue {
        pairs: DisplayMapPairs<'a>,
        index: usize,
    },
    ListTail(&'a Term),
    RecordField {
        record: &'a NativeRecord,
        index: usize,
    },
    RecordAfterValue {
        record: &'a NativeRecord,
        index: usize,
    },
    End(&'static str),
}

/// Format a term without using the native thread stack for term nesting.
///
/// Flat tuples, maps, records, and list spines retain one continuation while
/// advancing by index. Large HAMTs still need their sorted pair vector because
/// deterministic key order is part of DREAM's documented display contract.
fn display_term_iterative(root: &Term, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    let mut pending = SmallVec::<[DisplayFrame<'_>; 16]>::new();
    pending.push(DisplayFrame::Term(root));

    while let Some(frame) = pending.pop() {
        match frame {
            DisplayFrame::Term(term) => match term.view() {
                ReprView::Int(n) => write!(f, "{n}")?,
                ReprView::BigInt(n) => write!(f, "{n}")?,
                ReprView::Float(value) => write!(f, "{}", crate::float_fmt::format_float(value))?,
                ReprView::Atom(atom) => display_atom(atom.atom().as_str(), f)?,
                ReprView::Nil => f.write_str("[]")?,
                ReprView::Cons(head, tail) => {
                    if is_printable_list(head, tail) {
                        display_printable_list(head, tail, f)?;
                    } else {
                        f.write_str("[")?;
                        pending.push(DisplayFrame::ListTail(tail));
                        pending.push(DisplayFrame::Term(head));
                    }
                }
                ReprView::Tuple(elems) => {
                    f.write_str("{")?;
                    if let Some(first) = elems.first() {
                        pending.push(DisplayFrame::TupleRest { elems, next: 1 });
                        pending.push(DisplayFrame::Term(first));
                    } else {
                        f.write_str("}")?;
                    }
                }
                ReprView::Map(map) => {
                    let pairs = DisplayMapPairs::Flat(map.as_slice());
                    f.write_str("#{")?;
                    if pairs.is_empty() {
                        f.write_str("}")?;
                    } else {
                        pending.push(DisplayFrame::MapKey { pairs, index: 0 });
                    }
                }
                ReprView::HamtMap(map) => {
                    let mut pairs: Vec<(&Term, &Term)> = map.iter().collect();
                    pairs.sort_by_key(|(left, _)| *left);
                    f.write_str("#{")?;
                    if pairs.is_empty() {
                        f.write_str("}")?;
                    } else {
                        pending.push(DisplayFrame::MapKey {
                            pairs: DisplayMapPairs::Hamt(pairs),
                            index: 0,
                        });
                    }
                }
                ReprView::Binary(bytes) => {
                    f.write_str("<<")?;
                    for (index, byte) in bytes.iter().enumerate() {
                        if index > 0 {
                            f.write_str(",")?;
                        }
                        write!(f, "{byte}")?;
                    }
                    f.write_str(">>")?;
                }
                ReprView::BitBinary(binary) => {
                    f.write_str("<<")?;
                    bit_binary::display_bits(
                        f,
                        binary.data(),
                        binary.bit_offset(),
                        binary.bit_len(),
                    )?;
                    f.write_str(">>")?;
                }
                ReprView::Pid(pid) => {
                    pid.with_erly_parts(|node, id, serial, creation| {
                        let channel = display_channel_no(node, creation);
                        write!(f, "<{channel}.{id}.{serial}>")
                    })?;
                }
                ReprView::Ref(reference) => {
                    reference.with_erly_parts(|node, creation, ids| {
                        let channel = display_channel_no(node, creation);
                        write!(f, "#Ref<{channel}")?;
                        for id_word in ids.iter().rev() {
                            write!(f, ".{id_word}")?;
                        }
                        f.write_str(">")
                    })?;
                }
                ReprView::Port(port) => {
                    port.with_erly_parts(|node, id, creation| {
                        let channel = display_channel_no(node, creation);
                        write!(f, "#Port<{channel}.{id}>")
                    })?;
                }
                ReprView::Fun(closure) => match closure.kind {
                    FunKind::Local => {
                        f.write_str("#Fun<")?;
                        display_atom(closure.module.atom().as_str(), f)?;
                        write!(f, ".{}.{}>", closure.old_index, closure.old_uniq)?;
                    }
                    FunKind::External => {
                        f.write_str("fun ")?;
                        display_atom(closure.module.atom().as_str(), f)?;
                        f.write_str(":")?;
                        display_atom(closure.function.atom().as_str(), f)?;
                        write!(f, "/{}", closure.arity)?;
                    }
                },
                ReprView::Resource(resource) => write!(f, "#Resource<{}>", resource.type_name())?,
                ReprView::NonValue => f.write_str("#NonValue<sentinel>")?,
                ReprView::MatchContext(context) => write!(
                    f,
                    "#MatchContext<{}/{}>",
                    context.bit_pos(),
                    context.end_bit_pos()
                )?,
                ReprView::NativeRecord(record) => {
                    f.write_str("#")?;
                    display_atom(record.module.atom().as_str(), f)?;
                    f.write_str(":")?;
                    display_atom(record.name.atom().as_str(), f)?;
                    f.write_str("{")?;
                    if record.fields.is_empty() {
                        f.write_str("}")?;
                    } else {
                        pending.push(DisplayFrame::RecordField { record, index: 0 });
                    }
                }
            },
            DisplayFrame::TupleRest { elems, next } => {
                if next == elems.len() {
                    f.write_str("}")?;
                } else {
                    f.write_str(",")?;
                    pending.push(DisplayFrame::TupleRest {
                        elems,
                        next: next + 1,
                    });
                    pending.push(DisplayFrame::Term(&elems[next]));
                }
            }
            DisplayFrame::MapKey { pairs, index } => {
                if index > 0 {
                    f.write_str(",")?;
                }
                let (key, _) = pairs.pair(index);
                pending.push(DisplayFrame::MapAfterKey { pairs, index });
                pending.push(DisplayFrame::Term(key));
            }
            DisplayFrame::MapAfterKey { pairs, index } => {
                f.write_str(" => ")?;
                let (_, value) = pairs.pair(index);
                pending.push(DisplayFrame::MapAfterValue { pairs, index });
                pending.push(DisplayFrame::Term(value));
            }
            DisplayFrame::MapAfterValue { pairs, index } => {
                if index + 1 == pairs.len() {
                    f.write_str("}")?;
                } else {
                    pending.push(DisplayFrame::MapKey {
                        pairs,
                        index: index + 1,
                    });
                }
            }
            DisplayFrame::ListTail(tail) => match tail.view() {
                ReprView::Cons(head, next) => {
                    f.write_str(",")?;
                    pending.push(DisplayFrame::ListTail(next));
                    pending.push(DisplayFrame::Term(head));
                }
                ReprView::Nil => f.write_str("]")?,
                _ => {
                    f.write_str("|")?;
                    pending.push(DisplayFrame::End("]"));
                    pending.push(DisplayFrame::Term(tail));
                }
            },
            DisplayFrame::RecordField { record, index } => {
                if index > 0 {
                    f.write_str(",")?;
                }
                display_atom(record.fields[index].0.atom().as_str(), f)?;
                f.write_str(" = ")?;
                pending.push(DisplayFrame::RecordAfterValue { record, index });
                pending.push(DisplayFrame::Term(&record.fields[index].1));
            }
            DisplayFrame::RecordAfterValue { record, index } => {
                if index + 1 == record.fields.len() {
                    f.write_str("}")?;
                } else {
                    pending.push(DisplayFrame::RecordField {
                        record,
                        index: index + 1,
                    });
                }
            }
            DisplayFrame::End(text) => f.write_str(text)?,
        }
    }

    Ok(())
}

/// Determine whether an atom name needs single-quoting per OTP rules.
///
/// An atom is printed unquoted iff:
/// 1. It is not a reserved word (`true`, `false`, `not`, `and`, `or`, etc.).
/// 2. It starts with a lowercase ASCII letter or a latin-1 lowercase letter
///    in `0xDF..=0xFF` (excluding `0xF7` = `÷`).
/// 3. All remaining characters are alphanumeric, `_`, or `@`.
///
/// OTP source: `lib/stdlib/src/io_lib.erl` `quote_atom/2` (line ~977):
/// `case erl_scan:reserved_word(Atom) of true -> true; false -> [C|Cs] when
/// C >= $a, C =< $z -> not name_chars(Cs)`.
///
/// `name_char/1` (line ~991): `C >= $a, C =< $z | C >= $ß, C =< $ÿ, C =/=
/// $÷ | C >= $A, C =< $Z | C >= $À, C =< $Þ, C =/= $× | C >= $0, C =< $9 |
/// $_ | $@`.
fn atom_needs_quoting(name: &str) -> bool {
    if name.is_empty() {
        return true;
    }
    // Check for Erlang reserved words that must be quoted.
    // OTP source: `lib/stdlib/src/erl_scan.erl` `reserved_word/1`.
    if is_erlang_reserved_word(name) {
        return true;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    // First char: must be lowercase ASCII or latin-1 lowercase (0xDF..=0xFF
    // except 0xF7). OTP source: io_lib.erl `quote_atom/2` line ~982.
    if !is_atom_start_char(first) {
        return true;
    }
    // Remaining chars: alphanumeric, _, @, or latin-1 name char.
    // OTP source: io_lib.erl `name_char/1` line ~991.
    for c in chars {
        if !is_atom_name_char(c) {
            return true;
        }
    }
    false
}

/// Returns true iff `c` is a valid atom-starting character.
///
/// OTP: `[C|Cs] when is_integer(C), C >= $a, C =< $z` OR
/// `[C|Cs] when is_integer(C), C >= $ß, C =< $ÿ, C =/= $÷`.
/// Source: `lib/stdlib/src/io_lib.erl` `quote_atom/2` lines 982-985.
#[inline]
fn is_atom_start_char(c: char) -> bool {
    c.is_ascii_lowercase() || (c as u32 >= 0xDF && c as u32 <= 0xFF && c != '\u{00F7}')
}

/// Returns true iff `c` is a valid non-first atom character.
///
/// OTP source: `lib/stdlib/src/io_lib.erl` `name_char/1` lines 991-998.
#[inline]
fn is_atom_name_char(c: char) -> bool {
    matches!(c, 'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '@')
        || (c as u32 >= 0xDF && c as u32 <= 0xFF && c != '\u{00F7}')
        || (c as u32 >= 0xC0 && c as u32 <= 0xDE && c != '\u{00D7}')
}

/// Erlang reserved words that must always be quoted.
///
/// OTP source: `lib/stdlib/src/erl_scan.erl` `f_reserved_word/1`
/// (lines 2288-2316, OTP 28.3). These are the statically reserved words;
/// `erl_features:keywords()` may add more at runtime, but we use the
/// static set for portability.
fn is_erlang_reserved_word(s: &str) -> bool {
    matches!(
        s,
        "after"
            | "and"
            | "andalso"
            | "band"
            | "begin"
            | "bnot"
            | "bor"
            | "bsl"
            | "bsr"
            | "bxor"
            | "case"
            | "catch"
            | "cond"
            | "div"
            | "end"
            | "fun"
            | "if"
            | "let"
            | "not"
            | "of"
            | "or"
            | "orelse"
            | "receive"
            | "rem"
            | "try"
            | "when"
            | "xor"
    )
}

/// Format an atom name, quoting with single-quotes if required.
///
/// Escape table for characters inside single-quoted atoms matches the OTP C
/// implementation's `write_string1` loop:
///
/// - `'` -> `\'`
/// - `\\` -> `\\\\`
/// - `\n` (LF, 10) -> `\\n`
/// - `\r` (CR, 13) -> `\\r`
/// - `\t` (TAB, 9) -> `\\t`
/// - `\v` (VT, 11) -> `\\v`
/// - `\f` (FF, 12) -> `\\f`
/// - `\b` (BS, 8) -> `\\b`
/// - Any other byte `< 32` (other ASCII control) or `128..=159`
///   (extended ASCII control) -> `\<3-digit-octal>`.
///
/// OTP source: `erts/emulator/beam/erl_printf_term.c`
/// `write_string1` loop, lines 307-322 (OTP 28.x).
/// An atom's printed spelling, quoted and escaped when it needs to be.
///
/// The same rendering `~p` and `erlang:display/1` produce, as an owned string
/// for callers that are building text rather than writing to a `Formatter`.
#[must_use]
pub fn atom_display_string(name: &str) -> String {
    struct Displayed<'a>(&'a str);
    impl std::fmt::Display for Displayed<'_> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            display_atom(self.0, f)
        }
    }
    Displayed(name).to_string()
}

fn display_atom(name: &str, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    if atom_needs_quoting(name) {
        write!(f, "'")?;
        for c in name.chars() {
            let cp = c as u32;
            match c {
                '\'' => write!(f, "\\'")?,
                '\\' => write!(f, "\\\\")?,
                '\n' => write!(f, "\\n")?,
                '\r' => write!(f, "\\r")?,
                '\t' => write!(f, "\\t")?,
                '\x0B' => write!(f, "\\v")?, // VT
                '\x0C' => write!(f, "\\f")?, // FF
                '\x08' => write!(f, "\\b")?, // BS
                _ if cp < 32 || (128..=159).contains(&cp) => {
                    // Other ASCII control chars (0-31) or extended control (128-159).
                    // OTP source: erl_printf_term.c line 315-318: PRINT_UWORD 'o' 1 3
                    // emits a zero-padded 3-digit octal number.
                    write!(f, "\\{:03o}", cp)?
                }
                _ => write!(f, "{c}")?,
            }
        }
        write!(f, "'")
    } else {
        write!(f, "{name}")
    }
}

/// Returns true iff every element of a proper list is a "printable" char code
/// (an integer in the ASCII printable range or common escape codes).
///
/// Only checks the subset needed for safe v0.4 output: ASCII printable (32..=126)
/// plus `\n` (10), `\r` (13), `\t` (9), `\v` (11), `\b` (8), `\f` (12),
/// `\e` (27). Higher codepoints require runtime locale context (OTP's `+pc`
/// flag); we conservatively treat them as non-printable here to avoid
/// misidentifying binary data as a string.
///
/// OTP source: `erts/emulator/beam/erl_printf_term.c` `is_printable_string`
/// (line ~540) and `lib/stdlib/src/io_lib.erl` `printable_latin1_list/1`
/// (line ~1370).
fn is_printable_char_code(n: i64) -> bool {
    (32..=126).contains(&n) || matches!(n, 8 | 9 | 10 | 11 | 12 | 13 | 27)
}

/// Return whether this nonempty cons chain is a printable proper string.
///
/// The scan carries only the current cons pair. The formatter performs a
/// second pass to emit a confirmed string, avoiding the former `Vec<&Term>`
/// whose auxiliary memory grew with a flat list's width.
fn is_printable_list(head: &Term, tail: &Term) -> bool {
    let mut head = head;
    let mut tail = tail;
    loop {
        if !matches!(head.view(), ReprView::Int(value) if is_printable_char_code(value)) {
            return false;
        }
        match tail.view() {
            ReprView::Nil => return true,
            ReprView::Cons(next_head, next_tail) => {
                head = next_head;
                tail = next_tail;
            }
            _ => return false,
        }
    }
}

fn display_printable_list(
    head: &Term,
    tail: &Term,
    f: &mut std::fmt::Formatter<'_>,
) -> std::fmt::Result {
    f.write_str("\"")?;
    let mut head = head;
    let mut tail = tail;
    loop {
        let ReprView::Int(value) = head.view() else {
            unreachable!("printable-list validation fixes every element as an integer");
        };
        match value as u8 {
            b'\n' => f.write_str("\\n")?,
            b'\r' => f.write_str("\\r")?,
            b'\t' => f.write_str("\\t")?,
            b'\\' => f.write_str("\\\\")?,
            b'"' => f.write_str("\\\"")?,
            other => write!(f, "{}", other as char)?,
        }
        match tail.view() {
            ReprView::Nil => break,
            ReprView::Cons(next_head, next_tail) => {
                head = next_head;
                tail = next_tail;
            }
            _ => unreachable!("printable-list validation fixes a proper tail"),
        }
    }
    f.write_str("\"")
}

#[cfg(test)]
mod deep_format_tests {
    use std::fmt::Write as _;

    use super::*;

    const DEEP: usize = 20_000;
    const WIDE: usize = 250_000;

    #[derive(Default)]
    struct CountingSink {
        bytes: usize,
    }

    impl std::fmt::Write for CountingSink {
        fn write_str(&mut self, value: &str) -> std::fmt::Result {
            self.bytes += value.len();
            Ok(())
        }
    }

    struct FailingSink {
        remaining: usize,
    }

    impl std::fmt::Write for FailingSink {
        fn write_str(&mut self, value: &str) -> std::fmt::Result {
            if value.len() > self.remaining {
                return Err(std::fmt::Error);
            }
            self.remaining -= value.len();
            Ok(())
        }
    }

    fn atom(name: &str) -> AtomIndex {
        AtomIndex::pack(name.parse().expect("valid test atom"), 0, 0)
    }

    fn small_stack(name: &str, test: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .name(name.into())
            .stack_size(128 * 1024)
            .spawn(test)
            .expect("spawn deep term formatter")
            .join()
            .expect("term formatter must not overflow or panic");
    }

    fn deep_display_term() -> Term {
        let mut term = Term::int(0);
        for index in 0..DEEP {
            term = match index % 4 {
                0 => Term::tuple(vec![term]),
                1 => Term::map_from_pairs(vec![(Term::int(0), term)]),
                2 => Term::cons(term, Term::nil()),
                _ => Term::native_record(NativeRecord {
                    module: atom("deep_format"),
                    name: atom("wrapper"),
                    is_exported: true,
                    fields: vec![(atom("value"), term)],
                }),
            };
        }
        term
    }

    fn deep_debug_term() -> Term {
        let mut term = Term::int(0);
        for index in 0..DEEP {
            term = match index % 3 {
                0 => Term::tuple(vec![term]),
                1 => Term::map_from_pairs(vec![(Term::int(0), term)]),
                _ => Term::cons(term, Term::nil()),
            };
        }
        term
    }

    #[test]
    fn public_formatters_handle_deep_mixed_terms_on_small_stack() {
        small_stack("term-deep-format", || {
            let display_term = deep_display_term();
            let mut display_sink = CountingSink::default();
            display_sink
                .write_fmt(format_args!("{display_term}"))
                .expect("deep Display succeeds");
            assert!(display_sink.bytes > DEEP);

            let debug_term = deep_debug_term();
            let mut debug_sink = CountingSink::default();
            debug_sink
                .write_fmt(format_args!("{debug_term:?}"))
                .expect("deep Debug succeeds");
            assert!(debug_sink.bytes > DEEP);
        });
    }

    #[test]
    fn public_formatters_keep_flat_width_off_native_stack() {
        small_stack("term-wide-format", || {
            let tuple = Term::tuple((0..WIDE).map(|_| Term::int(0)).collect());
            let mut display_sink = CountingSink::default();
            display_sink
                .write_fmt(format_args!("{tuple}"))
                .expect("wide tuple Display succeeds");
            assert!(display_sink.bytes > WIDE);

            let mut debug_sink = CountingSink::default();
            debug_sink
                .write_fmt(format_args!("{tuple:?}"))
                .expect("wide tuple Debug succeeds");
            assert!(debug_sink.bytes > WIDE);

            let mut list = Term::nil();
            for _ in 0..WIDE {
                list = Term::cons(Term::int(0), list);
            }
            let mut list_sink = CountingSink::default();
            list_sink
                .write_fmt(format_args!("{list}"))
                .expect("wide list Display succeeds");
            assert!(list_sink.bytes > WIDE);
        });
    }

    #[test]
    fn public_formatters_propagate_writer_failure() {
        let term = deep_display_term();

        let mut display_sink = FailingSink { remaining: 32 };
        assert!(display_sink.write_fmt(format_args!("{term}")).is_err());

        let mut debug_sink = FailingSink { remaining: 32 };
        assert!(debug_sink.write_fmt(format_args!("{term:?}")).is_err());
    }

    #[test]
    fn formatter_flags_keep_the_existing_compact_shape() {
        let term = Term::tuple(vec![Term::int(1), Term::cons(Term::int(2), Term::nil())]);

        assert_eq!(format!("{term:#}"), "{1,[2]}");
        assert_eq!(format!("{term:>20}"), "{1,[2]}");
        assert_eq!(format!("{term:#?}"), "Tuple([Int(1), [Int(2)]])");
    }
}

#[cfg(test)]
mod loader_map_key_order_tests {
    use super::*;

    fn reverse_lexical_runtime_atoms(tag: &str) -> (Term, Term) {
        let suffix = std::process::id();
        let later = Term::atom(
            format!("zz_loader_map_key_{tag}_{suffix}")
                .parse()
                .expect("valid atom"),
        );
        let earlier = Term::atom(
            format!("aa_loader_map_key_{tag}_{suffix}")
                .parse()
                .expect("valid atom"),
        );
        let (ReprView::Atom(later_index), ReprView::Atom(earlier_index)) =
            (later.view(), earlier.view())
        else {
            panic!("atom constructors must return atoms");
        };
        assert!(later_index.index() < earlier_index.index());
        assert_eq!(later.cmp(&earlier), Ordering::Greater);
        (later, earlier)
    }

    fn flat_map_witness(tag: &str) -> (Term, Term) {
        let (later, earlier) = reverse_lexical_runtime_atoms(tag);
        let left = Term::map_from_pairs(vec![
            (earlier.clone(), Term::int(1)),
            (later.clone(), Term::int(9)),
        ]);
        let right = Term::map_from_pairs(vec![(earlier, Term::int(2)), (later, Term::int(1))]);
        (left, right)
    }

    #[test]
    fn loader_root_atoms_follow_runtime_indices() {
        let (later, earlier) = reverse_lexical_runtime_atoms("root");
        assert_eq!(later.cmp_otp_loader_map_key(&earlier), Ordering::Less);
    }

    #[test]
    fn loader_nested_flat_map_uses_physical_key_tuple_then_values() {
        let (left, right) = flat_map_witness("flat");
        assert_eq!(left.cmp(&right), Ordering::Less);
        assert_eq!(left.cmp_otp_loader_map_key(&right), Ordering::Greater);
    }

    #[test]
    fn loader_nested_map_law_threads_through_tuples_and_lists() {
        let (left, right) = flat_map_witness("compound");
        let left_tuple = Term::tuple(vec![Term::int(0), left.clone()]);
        let right_tuple = Term::tuple(vec![Term::int(0), right.clone()]);
        assert_eq!(
            left_tuple.cmp_otp_loader_map_key(&right_tuple),
            Ordering::Greater
        );

        let left_list = Term::cons(left, Term::nil());
        let right_list = Term::cons(right, Term::nil());
        assert_eq!(
            left_list.cmp_otp_loader_map_key(&right_list),
            Ordering::Greater
        );
    }

    #[test]
    fn loader_fallback_uses_exact_mixed_number_order_at_depth() {
        let integer_tuple = Term::tuple(vec![Term::int(2)]);
        let float_tuple = Term::tuple(vec![Term::float(1.5)]);
        assert_eq!(
            integer_tuple.cmp_otp_loader_map_key(&float_tuple),
            Ordering::Less
        );

        let integer_list = Term::cons(Term::int(2), Term::nil());
        let float_list = Term::cons(Term::float(1.5), Term::nil());
        assert_eq!(
            integer_list.cmp_otp_loader_map_key(&float_list),
            Ordering::Less
        );
    }

    #[test]
    fn loader_hamt_verdict_uses_raw_exact_minimum_key() {
        let (later, earlier) = reverse_lexical_runtime_atoms("hamt");
        let suffix = std::process::id();
        let mut left_pairs = Vec::with_capacity(33);
        let mut right_pairs = Vec::with_capacity(33);
        left_pairs.push((earlier.clone(), Term::int(1)));
        right_pairs.push((earlier, Term::int(2)));
        left_pairs.push((later.clone(), Term::int(9)));
        right_pairs.push((later, Term::int(1)));
        for index in 0..31 {
            let key = Term::atom(
                format!("mm_loader_map_key_hamt_{suffix}_{index:02}")
                    .parse()
                    .expect("valid atom"),
            );
            left_pairs.push((key.clone(), Term::int(index)));
            right_pairs.push((key, Term::int(index)));
        }
        let left = Term::map_from_pairs(left_pairs);
        let right = Term::map_from_pairs(right_pairs);
        assert!(matches!(left.view(), ReprView::HamtMap(_)));
        assert!(matches!(right.view(), ReprView::HamtMap(_)));
        assert_eq!(left.cmp_otp_loader_map_key(&right), Ordering::Less);
    }

    #[test]
    fn loader_equal_flat_and_retained_hamt_use_semantic_containment() {
        let large = Term::map_from_pairs(
            (0..=32)
                .map(|key| (Term::int(key), Term::int(key)))
                .collect(),
        );
        let hamt = large
            .hamt_map_without(&Term::int(32))
            .expect("large map stays a HAMT after removal");
        let flat = Term::map_from_pairs(
            (0..32)
                .map(|key| (Term::int(key), Term::int(key)))
                .collect(),
        );

        assert!(matches!(hamt.view(), ReprView::HamtMap(_)));
        assert!(matches!(flat.view(), ReprView::Map(_)));
        assert_eq!(flat.cmp_otp_loader_map_key(&hamt), Ordering::Equal);
        assert_eq!(hamt.cmp_otp_loader_map_key(&flat), Ordering::Equal);
    }

    #[test]
    fn loader_nested_map_comparison_uses_bounded_native_stack() {
        std::thread::Builder::new()
            .name("loader-map-key-deep".into())
            .stack_size(128 * 1024)
            .spawn(|| {
                let mut left = Term::int(0);
                let mut right = Term::int(1);
                for index in 0..4_096 {
                    match index % 3 {
                        0 => {
                            left = Term::map_from_pairs(vec![
                                (Term::int(0), left),
                                (Term::int(1), Term::nil()),
                            ]);
                            right = Term::map_from_pairs(vec![
                                (Term::int(0), right),
                                (Term::int(1), Term::nil()),
                            ]);
                        }
                        1 => {
                            left = Term::tuple(vec![left]);
                            right = Term::tuple(vec![right]);
                        }
                        _ => {
                            left = Term::cons(left, Term::nil());
                            right = Term::cons(right, Term::nil());
                        }
                    }
                }
                assert_eq!(left.cmp_otp_loader_map_key(&right), Ordering::Less);
            })
            .expect("spawn deep loader-key comparison")
            .join()
            .expect("loader-key comparison must not overflow or panic");
    }

    #[test]
    fn loader_equal_distinct_tuples_use_bounded_native_stack() {
        std::thread::Builder::new()
            .name("loader-map-key-equal-deep".into())
            .stack_size(128 * 1024)
            .spawn(|| {
                let mut left = Term::int(0);
                let mut right = Term::int(0);
                for _ in 0..8_192 {
                    left = Term::tuple(vec![left]);
                    right = Term::tuple(vec![right]);
                }
                assert!(!left.has_same_tagged_word(&right));
                assert_eq!(left.cmp_otp_loader_map_key(&right), Ordering::Equal);
            })
            .expect("spawn deep equal loader-key comparison")
            .join()
            .expect("equal loader-key comparison must not overflow or panic");
    }
}

// ---------------------------------------------------------------------------
// Display tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod display_tests {
    use super::*;
    use crate::atom_index::AtomIndex;

    fn atom_idx(s: &str) -> AtomIndex {
        AtomIndex::pack(s.parse().expect("valid atom"), 0, 0)
    }
    fn int(n: i64) -> Term {
        Term::from(n)
    }
    fn float(v: f64) -> Term {
        Term::from(v)
    }
    fn atom(s: &str) -> Term {
        Term::from(atom_idx(s))
    }
    fn nil() -> Term {
        Term::nil()
    }

    #[test]
    fn cmp_arith_treats_equal_int_and_float_as_equal() {
        // Operators (`<`, `>`, `=<`, `>=`) use arithmetic comparison: a
        // numerically-equal integer and float are Equal, NO tie-break. OTP
        // 29.0.5: `1 < 1.0` is false, `1 >= 1.0` is true.
        assert_eq!(int(1).cmp_arith(&float(1.0)), Ordering::Equal);
        assert_eq!(float(1.0).cmp_arith(&int(1)), Ordering::Equal);
        // Different values still order by magnitude.
        assert_eq!(int(1).cmp_arith(&float(2.0)), Ordering::Less);
        assert_eq!(float(2.0).cmp_arith(&int(1)), Ordering::Greater);
        assert_eq!(int(2).cmp_arith(&float(1.0)), Ordering::Greater);
        // Contrast: the total term order (`Ord::cmp`) sorts every integer
        // before every float (correct for maps / term_to_binary), so it
        // disagrees with the arithmetic order on BOTH equal and unequal pairs.
        assert_eq!(int(1).cmp(&float(1.0)), Ordering::Less);
        assert_eq!(float(1.0).cmp(&int(1)), Ordering::Greater);
        assert_eq!(int(2).cmp(&float(1.0)), Ordering::Less);
        // Cross-rank pairs are unaffected (number < atom in both).
        assert_eq!(int(1).cmp_arith(&atom("a")), Ordering::Less);
    }

    #[test]
    fn cmp_arith_threads_through_nested_int_float() {
        // The arithmetic order clears the integer-vs-float tie-break at EVERY
        // nesting depth, not just the top level (OTP `erts_cmp_compound`
        // threads the ambient `exact = 0` flag through compound terms). Live
        // OTP 29: `{1} < {1.0}` is false, `[1] < [1.0]` is false,
        // `#{k => 1} < #{k => 1.0}` is false -- all three compare Equal.
        let tup_int = tuple(vec![int(1)]);
        let tup_float = tuple(vec![float(1.0)]);
        assert_eq!(tup_int.cmp_arith(&tup_float), Ordering::Equal);
        assert_eq!(tup_float.cmp_arith(&tup_int), Ordering::Equal);

        let list_int = cons(int(1), Term::nil());
        let list_float = cons(float(1.0), Term::nil());
        assert_eq!(list_int.cmp_arith(&list_float), Ordering::Equal);
        assert_eq!(list_float.cmp_arith(&list_int), Ordering::Equal);

        let map_int = Term::map_from_pairs(vec![(atom("k"), int(1))]);
        let map_float = Term::map_from_pairs(vec![(atom("k"), float(1.0))]);
        assert_eq!(map_int.cmp_arith(&map_float), Ordering::Equal);
        assert_eq!(map_float.cmp_arith(&map_int), Ordering::Equal);

        // Deeper nesting: {a, [1]} vs {a, [1.0]}. Live OTP 29:
        // `{a,[1]} < {a,[1.0]}` and `{a,[1]} > {a,[1.0]}` are both false.
        let deep_int = tuple(vec![atom("a"), cons(int(1), Term::nil())]);
        let deep_float = tuple(vec![atom("a"), cons(float(1.0), Term::nil())]);
        assert_eq!(deep_int.cmp_arith(&deep_float), Ordering::Equal);

        // Nested floats: `{+0.0} < {-0.0}` is false in OTP (IEEE, +0.0 == -0.0);
        // the exact order keeps them bit-distinct for `Ord`/`Eq` consistency.
        let pos = tuple(vec![float(0.0)]);
        let neg = tuple(vec![float(-0.0)]);
        assert_eq!(pos.cmp_arith(&neg), Ordering::Equal);
        assert_eq!(neg.cmp_arith(&pos), Ordering::Equal);
        assert_ne!(pos.cmp(&neg), Ordering::Equal);
    }

    #[test]
    fn cmp_arith_map_keys_stay_exact() {
        // Map KEYS are ALWAYS compared exactly, even under the arithmetic
        // operators: OTP forces `exact = 1` for the key partitions. Live OTP
        // 29: `#{1 => a} < #{1.0 => a}` is true (the float key sorts after the
        // integer key), and the two maps are NOT `==`.
        let map_int_key = Term::map_from_pairs(vec![(int(1), atom("a"))]);
        let map_float_key = Term::map_from_pairs(vec![(float(1.0), atom("a"))]);
        // Integer key sorts before the numerically-equal float key.
        assert_eq!(map_int_key.cmp_arith(&map_float_key), Ordering::Less);
        assert_eq!(map_float_key.cmp_arith(&map_int_key), Ordering::Greater);
        // The exact order agrees (keys are exact in both modes).
        assert_eq!(map_int_key.cmp(&map_float_key), Ordering::Less);
    }

    #[test]
    fn exact_order_nested_int_float_tie_break_unchanged() {
        // Guard: the total term order (`Ord::cmp`) MUST still apply the
        // Int < Float tie-break for nested numbers -- ordered_set,
        // term_to_binary canonical form, and map-key storage depend on it.
        // This is the behaviour that stays put while `cmp_arith` changes.
        let tup_int = tuple(vec![int(1)]);
        let tup_float = tuple(vec![float(1.0)]);
        assert_eq!(tup_int.cmp(&tup_float), Ordering::Less);
        assert_eq!(tup_float.cmp(&tup_int), Ordering::Greater);

        let list_int = cons(int(1), Term::nil());
        let list_float = cons(float(1.0), Term::nil());
        assert_eq!(list_int.cmp(&list_float), Ordering::Less);

        let map_int = Term::map_from_pairs(vec![(atom("k"), int(1))]);
        let map_float = Term::map_from_pairs(vec![(atom("k"), float(1.0))]);
        assert_eq!(map_int.cmp(&map_float), Ordering::Less);
    }

    fn cons(h: Term, t: Term) -> Term {
        Term::cons(h, t)
    }
    fn tuple(elems: Vec<Term>) -> Term {
        Term::from_boxed(Boxed::Tuple(elems.into()))
    }
    fn binary(bytes: Vec<u8>) -> Term {
        Term::binary(bytes)
    }

    fn display(t: &Term) -> String {
        format!("{t}")
    }

    // --- integers ---
    // OTP: integer_to_list(5) -> "5".
    #[test]
    fn display_int_positive() {
        assert_eq!(display(&int(5)), "5");
    }

    #[test]
    fn display_int_negative() {
        assert_eq!(display(&int(-42)), "-42");
    }

    #[test]
    fn display_int_zero() {
        assert_eq!(display(&int(0)), "0");
    }

    // --- bigint ---
    // OTP: erts/emulator/beam/erl_printf_term.c BIG_DEF: erts_big_to_string decimal.
    #[test]
    fn display_bigint_decimal() {
        use num_bigint::BigInt as NumBigInt;
        let n: NumBigInt = NumBigInt::from(1u64) << 64u32; // 2^64
        let t = Term::bigint(n.clone());
        assert_eq!(display(&t), n.to_string());
    }

    // --- atoms ---
    // OTP: io_lib:write_atom(hello) -> "hello" (unquoted simple atom).
    // OTP source: lib/stdlib/src/io_lib.erl `quote_atom/2` line ~977.
    #[test]
    fn display_atom_simple_unquoted() {
        assert_eq!(display(&atom("hello")), "hello");
    }

    #[test]
    fn display_atom_underscore_name() {
        assert_eq!(display(&atom("my_atom")), "my_atom");
    }

    #[test]
    fn display_atom_with_at() {
        assert_eq!(display(&atom("nonode@nohost")), "nonode@nohost");
    }

    #[test]
    fn display_atom_empty_is_quoted() {
        let a = AtomIndex::pack("".parse().expect("empty atom"), 0, 0);
        let t = Term::from(a);
        assert_eq!(display(&t), "''");
    }

    #[test]
    fn display_atom_starts_uppercase_is_quoted() {
        assert_eq!(display(&atom("Hello")), "'Hello'");
    }

    #[test]
    fn display_atom_true_false_unquoted() {
        // `true` and `false` are NOT reserved words in OTP (checked against
        // lib/stdlib/src/erl_scan.erl `f_reserved_word/1` -- they are absent
        // from the list). They are ordinary atoms that start with a lowercase
        // letter and contain only alphanumeric characters, so they print
        // unquoted.
        // OTP source: lib/stdlib/src/io_lib.erl `quote_atom/2` line ~977.
        assert_eq!(display(&atom("true")), "true");
        assert_eq!(display(&atom("false")), "false");
    }

    #[test]
    fn display_atom_reserved_word_quoted() {
        // `if` is a reserved word.
        assert_eq!(display(&atom("if")), "'if'");
    }

    #[test]
    fn display_atom_with_space_quoted() {
        assert_eq!(display(&atom("hello world")), "'hello world'");
    }

    // --- nil ---
    // OTP: erl_printf_term.c NIL_DEF: "[]".
    #[test]
    fn display_nil() {
        assert_eq!(display(&nil()), "[]");
    }

    // --- tuples ---
    // OTP: io_lib.erl write1 tuple case: "{e1,e2,...}".
    #[test]
    fn display_empty_tuple() {
        assert_eq!(display(&tuple(vec![])), "{}");
    }

    #[test]
    fn display_tuple_integers() {
        let t = tuple(vec![int(1), int(2), int(3)]);
        assert_eq!(display(&t), "{1,2,3}");
    }

    #[test]
    fn display_tuple_mixed() {
        let t = tuple(vec![atom("ok"), int(42)]);
        assert_eq!(display(&t), "{ok,42}");
    }

    #[test]
    fn tuple4_matches_general_tuple_constructor() {
        let fast = Term::tuple4(int(1), atom("ok"), nil(), int(4));
        let general = tuple(vec![int(1), atom("ok"), nil(), int(4)]);
        assert_eq!(fast, general);
        assert_eq!(fast.as_tuple().map(|elems| elems.len()), Some(4));
    }

    // --- maps ---
    // `#{k => v, ...}`. DREAM prints keys in deterministic sorted order; OTP's
    // default `~p` uses unspecified internal HAMT order (see the Display
    // `Repr::Map` arm for the deliberate divergence).
    #[test]
    fn display_empty_map() {
        let t = Term::map_from_pairs(vec![]);
        assert_eq!(display(&t), "#{}");
    }

    #[test]
    fn display_map_single_pair() {
        let t = Term::map_from_pairs(vec![(atom("a"), int(1))]);
        assert_eq!(display(&t), "#{a => 1}");
    }

    #[test]
    fn display_map_sorted_by_key() {
        // Keys: atom "b" > atom "a" in BEAM order; output should be sorted.
        let t = Term::map_from_pairs(vec![(atom("b"), int(2)), (atom("a"), int(1))]);
        assert_eq!(display(&t), "#{a => 1,b => 2}");
    }

    #[test]
    fn map_from_pairs_sorts_keys_into_otp_order() {
        let t = Term::map_from_pairs(vec![(atom("b"), int(2)), (atom("a"), int(1))]);
        let crate::ReprOwned::Map(sm) = t.into_repr_owned() else {
            panic!("expected Map");
        };
        assert_eq!(sm.len(), 2);
        assert_eq!(sm.as_slice()[0].0, atom("a"));
        assert_eq!(sm.as_slice()[1].0, atom("b"));
    }

    #[test]
    fn map_from_pairs_dedups_duplicate_keys_last_wins() {
        // `maps:from_list/1` rule: the last value for a duplicate key
        // wins. This guards downstream BIFs (`maps:get/2`,
        // `is_map_key/2`) against silent mis-lookups when a caller
        // builds a map from a list with duplicate keys.
        let t = Term::map_from_pairs(vec![
            (atom("a"), int(1)),
            (atom("a"), int(2)),
            (atom("a"), int(3)),
        ]);
        let crate::ReprOwned::Map(sm) = t.into_repr_owned() else {
            panic!("expected Map");
        };
        assert_eq!(sm.len(), 1, "duplicate keys must collapse to one");
        assert_eq!(sm.as_slice()[0].0, atom("a"));
        assert_eq!(sm.as_slice()[0].1, int(3), "last value must win");
    }

    #[test]
    fn retained_map_identity_activation_preserves_otp_physical_comparison() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        use crate::{
            NodeIdentityReservation, NodeName, Pid, VmIdentityDomain, VmIdentityRuntimeOwner,
        };

        fn hash(value: &impl Hash) -> u64 {
            let mut hasher = DefaultHasher::new();
            value.hash(&mut hasher);
            hasher.finish()
        }

        let ordinary_left = Term::map_from_pairs(vec![(atom("b"), int(2)), (atom("a"), int(1))]);
        let ordinary_right = Term::map_from_pairs(vec![(atom("a"), int(1)), (atom("b"), int(2))]);
        assert_eq!(ordinary_left, ordinary_right);
        assert_eq!(ordinary_left.cmp(&ordinary_right), Ordering::Equal);
        assert_eq!(ordinary_left.cmp_arith(&ordinary_right), Ordering::Equal);
        assert_eq!(hash(&ordinary_left), hash(&ordinary_right));

        let domain = VmIdentityDomain::new();
        let _runtime_owner = VmIdentityRuntimeOwner::new(domain.clone());
        let local = Term::pid(domain.mint_pid(7, 0).unwrap());
        let external = Term::pid(Pid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::known("peer@map-order.test"),
            7,
            0,
            1,
        )));

        assert!(
            local < external,
            "nonode@nohost initially sorts before the external peer"
        );
        let retained =
            Term::map_from_pairs(vec![(local.clone(), int(1)), (external.clone(), int(2))]);

        let token = domain.begin_distribution_incarnation().unwrap();
        let mut reservation =
            NodeIdentityReservation::exact(NodeName::parse("zed@map-order.test").unwrap(), 91)
                .unwrap();
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();

        assert!(
            local > external,
            "the activated local node now sorts after the external peer"
        );
        let fresh = Term::map_from_pairs(vec![(local.clone(), int(1)), (external.clone(), int(2))]);

        let ReprView::Map(retained_pairs) = retained.view() else {
            panic!("two-entry retained map must stay flat");
        };
        let ReprView::Map(fresh_pairs) = fresh.view() else {
            panic!("two-entry fresh map must stay flat");
        };
        assert_eq!(retained_pairs.as_slice()[0].0, local);
        assert_eq!(fresh_pairs.as_slice()[0].0, external);
        assert_ne!(
            retained_pairs.as_slice(),
            fresh_pairs.as_slice(),
            "OTP-compatible retained enumeration remains physically stale"
        );
        // OTP 29 compares a retained flat map through its physical slots.
        // Rebuilding `maps:to_list(M)` under the new visible order produces a
        // different slot order, so both `=:=` and coercing `==` are false.
        assert_ne!(
            retained_pairs, fresh_pairs,
            "retained and rebuilt flat maps occupy different physical orders"
        );

        assert_ne!(retained, fresh);
        assert_eq!(retained.cmp(&fresh), Ordering::Greater);
        assert_eq!(retained.cmp_arith(&fresh), Ordering::Greater);

        let nested_retained = Term::tuple(vec![Term::tuple(vec![retained])]);
        let nested_fresh = Term::tuple(vec![Term::tuple(vec![fresh])]);
        assert_ne!(nested_retained, nested_fresh);
        assert_eq!(nested_retained.cmp(&nested_fresh), Ordering::Greater);
        assert_eq!(nested_retained.cmp_arith(&nested_fresh), Ordering::Greater);
    }

    #[test]
    #[should_panic(expected = "a preserved map order must not contain duplicate keys")]
    fn map_from_preserved_pairs_rejects_duplicates_before_hamt_promotion() {
        let mut pairs: Vec<_> = (0..32).map(|key| (int(key), int(key))).collect();
        pairs.push((int(0), int(99)));
        let _ = Term::map_from_preserved_pairs(pairs);
    }

    #[test]
    fn map_from_pairs_handles_empty_input() {
        let t = Term::map_from_pairs(vec![]);
        let crate::ReprOwned::Map(sm) = t.into_repr_owned() else {
            panic!("expected Map");
        };
        assert!(sm.is_empty());
    }

    #[test]
    fn map_large_promotes_to_hamt() {
        // A map with > MAP_SMALL_MAP_LIMIT entries becomes HamtMap.
        let pairs: Vec<(Term, Term)> = (0..=32).map(|i| (int(i), int(i * 10))).collect();
        let t = Term::map_from_pairs(pairs);
        assert!(
            matches!(t.view(), ReprView::HamtMap(_)),
            "map with 33 entries must be HamtMap"
        );
    }

    #[test]
    fn map_small_stays_sorted_map() {
        // A map with exactly MAP_SMALL_MAP_LIMIT entries stays SortedMap.
        let pairs: Vec<(Term, Term)> = (0..32).map(|i| (int(i), int(i * 10))).collect();
        let t = Term::map_from_pairs(pairs);
        assert!(
            matches!(t.view(), ReprView::Map(_)),
            "map with 32 entries must be Map(SortedMap)"
        );
    }

    #[test]
    fn hamt_map_equality() {
        // Two large maps with same content must be equal.
        let pairs: Vec<(Term, Term)> = (0..40).map(|i| (int(i), int(i))).collect();
        let a = Term::map_from_pairs(pairs.clone());
        let b = Term::map_from_pairs(pairs);
        assert_eq!(a, b, "large maps with same content must be equal");
    }

    #[test]
    fn hamt_map_display_sorted() {
        // Large map display must emit keys in sorted order.
        let pairs: Vec<(Term, Term)> = (0..33).map(|i| (int(i), int(i))).collect();
        let t = Term::map_from_pairs(pairs);
        let s = display(&t);
        // The first entry must be key 0, second must be key 1, etc.
        assert!(
            s.starts_with("#{0 => 0,1 => 1,"),
            "display must be in sorted key order: {s}"
        );
    }

    // ------------------------------------------------------------------
    // Map comparison: atom keys ordered by atom NAME
    //
    // OTP's flat map physically stores its atom key run sorted by
    // atom-table index (`utils.c` line 1999: "All keys are sorted in term
    // order except atoms which are sorted by atom index"), but the verdict
    // never uses that index. `compare_flatmap_atom_keys` (~line 1536) walks
    // the two index-sorted runs only to collect the atoms unique to one map,
    // then decides with `erts_cmp_atoms` -- byte-wise NAME order
    // (`erl_utils.h` line 193) -- on the smallest such atom. The value phase
    // (`FLATMAP_ATOM_VALUES`, ~line 2672) likewise keeps the verdict of the
    // name-smallest key. These tests intern their atoms so the registry
    // index disagrees with the name, which is the only way to tell the two
    // apart.
    //
    // The broader oracle battery lives in `tests/map_ordering_oracle.rs`.
    // ------------------------------------------------------------------

    /// Build an atom Term and return it alongside its canonical registry index.
    ///
    /// The index is assigned by process-global intern order and is not
    /// caller-controlled, so these tests read the actual index rather than
    /// packing a chosen one. Names are unique per assertion so the relative
    /// index order of a test's own sequentially interned atoms is
    /// deterministic (the registry is monotonic) regardless of test runner or
    /// intern history. Map ordering must NOT depend on it; the assertions
    /// establish the disagreement and then require the name to win.
    fn atom_and_index(s: &str) -> (Term, u32) {
        let t = Term::atom(s.parse().expect("valid atom"));
        let idx = match t.view() {
            ReprView::Atom(a) => a.index(),
            _ => unreachable!("Term::atom produces an atom view"),
        };
        (t, idx)
    }

    #[test]
    fn map_atom_key_ordering_uses_atom_name_not_registry_index() {
        // Intern a string-LATE name first (it gets the lower registry index) and
        // a string-EARLY name second (higher index), so index order and string
        // order DISAGREE. The map verdict must follow the NAME.
        let (zed, zed_idx) = atom_and_index("zzz_mapkeyorder_uniq");
        let (ann, ann_idx) = atom_and_index("aaa_mapkeyorder_uniq");
        assert!(
            zed_idx < ann_idx,
            "first-interned name gets the lower registry index"
        );
        // String / BEAM term order is the opposite: "aaa..." < "zzz...".
        assert!(ann < zed, "sanity: string term order is aaa < zzz");

        let map_zed = Term::map_from_pairs(vec![(zed, int(1))]);
        let map_ann = Term::map_from_pairs(vec![(ann, int(1))]);

        // Name order (ann < zed) decides, NOT the registry index.
        assert!(
            map_ann < map_zed,
            "map atom-key order follows the atom name, not the registry index"
        );
    }

    #[test]
    fn map_atom_key_ordering_equal_maps_are_equal() {
        // Equality is unaffected by ordering: two maps with the same atom-key +
        // value pairs must be =:= equal (same name => same canonical index).
        let (a, _) = atom_and_index("foo_mapeq_uniq");
        let (b, _) = atom_and_index("foo_mapeq_uniq");
        let map_a = Term::map_from_pairs(vec![(a, int(42))]);
        let map_b = Term::map_from_pairs(vec![(b, int(42))]);
        assert_eq!(
            map_a, map_b,
            "maps with equal atom keys and values must be equal"
        );
    }

    #[test]
    fn map_atom_key_ordering_value_tiebreak() {
        // Same atom key (same index), different values: the map with the
        // smaller value is less.
        let (k, _) = atom_and_index("ok_maptiebreak_uniq");
        let (k2, _) = atom_and_index("ok_maptiebreak_uniq");
        let map_small = Term::map_from_pairs(vec![(k, int(1))]);
        let map_large = Term::map_from_pairs(vec![(k2, int(2))]);
        assert!(
            map_small < map_large,
            "#{{ok=>1}} < #{{ok=>2}}: same key, smaller value is less"
        );
    }

    #[test]
    fn map_atom_key_ordering_mixed_keys_non_atom_compares_by_term_order() {
        // Maps with both an integer key and an atom key: the integer key is
        // equal, so the atom key decides -- by name, not by registry index.
        let (zed, zed_idx) = atom_and_index("zzz_mapmixed_uniq");
        let (ann, ann_idx) = atom_and_index("aaa_mapmixed_uniq");
        assert!(zed_idx < ann_idx, "first-interned gets the lower index");
        let map_zed = Term::map_from_pairs(vec![(int(0), int(1)), (zed, int(1))]);
        let map_ann = Term::map_from_pairs(vec![(int(0), int(1)), (ann, int(1))]);
        assert!(
            map_ann < map_zed,
            "#{{0=>1, ann=>1}} < #{{0=>1, zed=>1}}: the atom key is ordered by name"
        );
    }

    #[test]
    fn map_atom_key_ordering_two_atoms_both_in_each_map() {
        // Two size-2 atom-keyed maps sharing one key (`shared`) and differing in
        // the other. The distinct keys are interned in the reverse of their name
        // order, so index order and name order disagree; the name decides.
        let (dhigh, a) = atom_and_index("zlate_maptwo_uniq");
        let (dlow, b) = atom_and_index("aearly_maptwo_uniq");
        let (shared1, c) = atom_and_index("mshared_maptwo_uniq");
        let (shared2, _) = atom_and_index("mshared_maptwo_uniq");
        assert!(
            a < b && b < c,
            "intern order fixes indices: zlate < aearly < mshared"
        );

        let map_low = Term::map_from_pairs(vec![(dlow, int(1)), (shared1, int(2))]);
        let map_high = Term::map_from_pairs(vec![(dhigh, int(1)), (shared2, int(2))]);

        // Name-sorted keys: [aearly, mshared] vs [mshared, zlate]; position 0
        // decides, so the map holding the name-smallest unique key is less.
        assert!(
            map_low < map_high,
            "the map whose distinct atom key has the smaller name is less"
        );
    }

    #[test]
    fn map_ordering_compares_all_keys_before_any_value() {
        // OTP compares maps in two phases: ALL keys first, then ALL values.
        // This is the case that distinguishes a two-phase walk from an
        // interleaved key/value/key/value walk.
        //
        // A = #{1 => 0, 3 => 0}   keys [1,3]  vals [0,0]
        // B = #{1 => 9, 2 => 0}   keys [1,2]  vals [9,0]
        //
        // Keys phase: idx0 1==1, idx1 3 vs 2 -> A's key is greater -> A > B.
        // An interleaved walk would stop at the first value pair (0 vs 9 at
        // idx0) and wrongly conclude A < B.
        //
        // OTP oracle (erl 29.0.5):
        //   A < B -> false, A > B -> true, lists:sort([A,B]) -> [B, A]
        // OTP source: utils.c compare_terms flatmap case, comment lines
        // 2010-2011 ("two phases, first only keys and then values").
        let map_a = Term::map_from_pairs(vec![(int(1), int(0)), (int(3), int(0))]);
        let map_b = Term::map_from_pairs(vec![(int(1), int(9)), (int(2), int(0))]);

        assert_eq!(
            map_a.cmp(&map_b),
            Ordering::Greater,
            "#{{1=>0,3=>0}} > #{{1=>9,2=>0}}: key 3>2 decides in the keys phase, \
             not value 0<9 at the earlier position"
        );
        assert_eq!(map_b.cmp(&map_a), Ordering::Less, "antisymmetry");
    }

    #[test]
    fn map_ordering_values_decide_only_when_all_keys_equal() {
        // When every key compares equal, the values decide -- and the FIRST
        // differing value in key order wins, regardless of later values.
        //
        // A = #{1 => 5, 2 => 0}   B = #{1 => 0, 2 => 9}
        // Keys identical [1,2]. Values: idx0 5 vs 0 -> A > B (idx1 ignored).
        //
        // OTP oracle (erl 29.0.5): A < B -> false, A > B -> true.
        let map_a = Term::map_from_pairs(vec![(int(1), int(5)), (int(2), int(0))]);
        let map_b = Term::map_from_pairs(vec![(int(1), int(0)), (int(2), int(9))]);

        assert_eq!(
            map_a.cmp(&map_b),
            Ordering::Greater,
            "#{{1=>5,2=>0}} > #{{1=>0,2=>9}}: keys equal, first value 5>0 decides"
        );
    }

    // --- binaries ---
    // OTP: erl_printf_term.c write_binary_body: "<<b0,b1,...>>".
    #[test]
    fn display_empty_binary() {
        assert_eq!(display(&binary(vec![])), "<<>>");
    }

    #[test]
    fn display_binary_bytes() {
        assert_eq!(display(&binary(vec![1, 2, 255])), "<<1,2,255>>");
    }

    // --- lists ---
    #[test]
    fn display_proper_list_integers() {
        let t = cons(int(1), cons(int(2), cons(int(3), nil())));
        assert_eq!(display(&t), "[1,2,3]");
    }

    #[test]
    fn display_improper_list() {
        let t = cons(int(1), int(2));
        assert_eq!(display(&t), "[1|2]");
    }

    // --- printable string detection ---
    // OTP source: erts/emulator/beam/erl_printf_term.c `is_printable_string` (~line 540).
    #[test]
    fn display_list_of_printable_chars_as_string() {
        // [104, 101, 108, 108, 111] = "hello"
        let t = cons(
            int(104),
            cons(
                int(101),
                cons(int(108), cons(int(108), cons(int(111), nil()))),
            ),
        );
        assert_eq!(display(&t), "\"hello\"");
    }

    #[test]
    fn display_list_with_non_printable_char_as_list() {
        // [0] -- not printable
        let t = cons(int(0), nil());
        assert_eq!(display(&t), "[0]");
    }

    #[test]
    fn display_empty_list_is_nil_not_string() {
        // [] is printed as "[]", not as an empty string.
        // OTP: write1([], _D, _E, _O) -> "[]".
        assert_eq!(display(&nil()), "[]");
    }

    // --- pid ---
    // OTP source: erl_printf_term.c PID_DEF: "<channel_no.id.serial>" where
    // `channel_no = pid_channel_no` -- 0 for a local pid, not the creation.
    #[test]
    fn display_pid_format() {
        let node_atom = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("valid atom");
        let inner = erly_symbols::Pid::new(node_atom, 42, 7, 0);
        let t = Term::from(crate::Pid::external(inner));
        // local node, id=42, serial=7 -> channel 0
        assert_eq!(display(&t), "<0.42.7>");
    }

    // --- ref ---
    // OTP source: erl_printf_term.c REF_DEF: "#Ref<channel_no.ids[n-1]...ids[0]>"
    // where `channel_no = ref_channel_no` -- 0 for a local ref, not the creation.
    #[test]
    fn display_ref_format() {
        let node_atom = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("valid atom");
        let inner = erly_symbols::Ref::new(node_atom, 0, &[1, 2, 3]).expect("valid ref");
        let t = Term::from(crate::Ref::external(inner));
        // local node, ids=[1,2,3] printed high-to-low: 3.2.1 -> channel 0
        assert_eq!(display(&t), "#Ref<0.3.2.1>");
    }

    // --- port ---
    // OTP source: erl_printf_term.c PORT_DEF: "#Port<channel_no.id>" where
    // `channel_no = port_channel_no` -- 0 for a local port, not the creation.
    #[test]
    fn display_port_format() {
        let node_atom = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("valid atom");
        let inner = erly_symbols::Port::new(node_atom, 5, 0);
        let t = Term::from(crate::Port::external(inner));
        // local node, id=5 -> channel 0
        assert_eq!(display(&t), "#Port<0.5>");
    }

    // --- channel_no is 0 for a LOCAL term regardless of creation ---
    //
    // The exact BEAM-compat divergence this fixes: a local ref/pid/port carries
    // the running node's creation (non-zero once the node distributes:
    // `erts_this_node->creation`). OTP's printer still emits channel `0` for any
    // local term -- `ref_channel_no` -> `internal_channel_no` -> the constant
    // `ERST_INTERNAL_CHANNEL_NO` (== 0), `erl_node_container_utils.h:114` +
    // `erl_node_tables.h:71`. The earlier code printed `creation` in the channel
    // slot, so a non-zero-creation local term would diverge.
    //
    // Differential vs live OTP 29.0.5 (`make_ref()` on a distributed node with
    // creation != 0):
    //   1> R = make_ref().  %% node 'name@host', creation 1781336009
    //   #Ref<0.584969421.3428581377.228622>   %% channel 0, NOT the creation
    //
    // We exercise the rule directly with a non-zero creation on the local
    // sentinel node, which is what `display_channel_no` keys locality off in the
    // table-free Display path.
    #[test]
    fn display_local_ref_channel_is_zero_despite_nonzero_creation() {
        let node_atom = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("valid atom");
        // creation = 5 (non-zero) -- OTP still prints channel 0 for a local ref.
        let inner = erly_symbols::Ref::new(node_atom, 5, &[1, 2, 3]).expect("valid ref");
        let t = Term::from(crate::Ref::external(inner));
        assert_eq!(
            display(&t),
            "#Ref<0.3.2.1>",
            "a local ref prints channel 0, never the creation"
        );
    }

    #[test]
    fn display_local_pid_channel_is_zero_despite_nonzero_creation() {
        let node_atom = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("valid atom");
        // creation = 7 (non-zero) -- OTP still prints channel 0 for a local pid.
        let inner = erly_symbols::Pid::new(node_atom, 42, 7, 7);
        let t = Term::from(crate::Pid::external(inner));
        assert_eq!(
            display(&t),
            "<0.42.7>",
            "a local pid prints channel 0, never the creation"
        );
    }

    #[test]
    fn display_local_port_channel_is_zero_despite_nonzero_creation() {
        let node_atom = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("valid atom");
        // creation = 9 (non-zero) -- OTP still prints channel 0 for a local port.
        let inner = erly_symbols::Port::new(node_atom, 5, 9);
        let t = Term::from(crate::Port::external(inner));
        assert_eq!(
            display(&t),
            "#Port<0.5>",
            "a local port prints channel 0, never the creation"
        );
    }

    // The Display path must stay ASCII-only (the `Inspect.Reference` non-ASCII
    // discipline): every byte of a ref's printed form is in 0x20..0x7e, so
    // Elixir's `Inspect.Reference` (`#Ref` -> `IO.iodata_to_binary`) never trips
    // the > 255 codepoint ArgumentError.
    #[test]
    fn display_ref_is_ascii_only() {
        let node_atom = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("valid atom");
        let inner = erly_symbols::Ref::new(node_atom, 0, &[1, 2, 3]).expect("valid ref");
        let t = Term::from(crate::Ref::external(inner));
        let s = display(&t);
        assert!(
            s.is_ascii(),
            "reference Display must be ASCII-only, got: {s:?}"
        );
    }

    // --- float ---
    #[test]
    fn display_float() {
        // 1.5 is exactly representable as f64 and is not close to any
        // math constant, avoiding clippy::approx_constant.
        assert_eq!(display(&float(1.5)), "1.5");
        assert_eq!(display(&float(-2.25)), "-2.25");
    }

    // --- atom control-char escaping ---
    // Fix 1: OTP's write_string1 loop (erl_printf_term.c lines 307-322) escapes
    // named control chars and emits 3-digit octal for remaining control bytes.

    /// Newline (LF, 10) inside an atom: OTP emits `'\n'`.
    #[test]
    fn display_atom_with_newline_escaped() {
        // '\n' is not a valid unquoted atom; it must be single-quoted with \n.
        // OTP source: erl_printf_term.c write_string1 line 307: case '\n' -> "\\n".
        assert_eq!(display(&atom("\n")), "'\\n'");
    }

    /// An atom containing multiple named control chars.
    #[test]
    fn display_atom_mixed_control_chars_escaped() {
        // atom with \r \t \v \f \b -- each must be escaped.
        // OTP source: erl_printf_term.c write_string1 lines 308-312.
        let t = atom("\r\t\x0B\x0C\x08");
        assert_eq!(display(&t), "'\\r\\t\\v\\f\\b'");
    }

    /// DEL (0x7F = 127) is NOT in the 128-159 extended control range and is
    /// NOT in the named-escape set; it falls through as a regular printable-ish
    /// char in OTP's C code (only `< 32` OR `128..=159` get octal). DREAM
    /// matches that behaviour: 0x7F prints as the DEL character literal.
    ///
    /// OTP source: erl_printf_term.c write_string1 default branch -- the guard
    /// is `codepoint < 32 || (codepoint >= 128 && codepoint <= 159)`. 127
    /// satisfies neither, so it is printed as-is (via PRINT_BUF).
    #[test]
    fn display_atom_del_prints_as_is() {
        // DEL (127) is not in the octal range (< 32 or 128-159).
        // OTP emits it as the literal DEL byte, not as an octal escape.
        let del_char = '\x7F';
        let name = format!("a{}b", del_char);
        let t = atom(&name);
        // Needs quoting (DEL is not a name_char); DEL is not escaped.
        let expected = format!("'a{}b'", del_char);
        assert_eq!(display(&t), expected);
    }

    /// NUL (0x00) and other ASCII control chars below 32: 3-digit octal.
    #[test]
    fn display_atom_nul_octal_escaped() {
        // NUL = 0x00 -> \000. BEL = 0x07 -> \007. ESC = 0x1B -> \033.
        // OTP source: erl_printf_term.c write_string1 default branch:
        // `if (codepoint < 32) PRINT_UWORD(..., 'o', 1, 3, codepoint)`.
        assert_eq!(display(&atom("\x00")), "'\\000'");
        assert_eq!(display(&atom("\x07")), "'\\007'"); // BEL
        assert_eq!(display(&atom("\x1B")), "'\\033'"); // ESC
    }

    // --- missing-variant Display tests (Fix 2) ---

    /// Float NaN: Repr::Float(f64::NAN). No separate Repr::NaN variant exists.
    /// format_float handles NaN deterministically as "nan" (cannot occur in a
    /// BEAM-produced float, but must not crash a Display).
    #[test]
    fn display_float_nan_does_not_panic() {
        let t = float(f64::NAN);
        let s = display(&t);
        // format_float returns "nan" for NaN; pinned here alongside the
        // float_fmt::non_finite_is_deterministic_not_panicking test.
        assert_eq!(s, "nan", "NaN display must be 'nan', got: {:?}", s);
    }

    /// Repr::Fun (FunClosure) Display: OTP prints `#Fun<module.old_index.old_uniq>`.
    /// OTP source: erl_printf_term.c FUN_DEF case (line ~682).
    #[test]
    fn display_fun_closure() {
        use crate::FunClosure;
        let mod_idx = atom_idx("mymod");
        let fun_idx = atom_idx("-anon-");
        let c = FunClosure {
            module: mod_idx,
            function: fun_idx,
            arity: 2,
            fun_label: 0,
            env: vec![],
            index: 3,
            old_index: -7,
            old_uniq: 99,
            new_uniq: None,
            kind: crate::FunKind::Local,
            creator: None,
        };
        assert_eq!(std::mem::size_of::<FunClosure>(), 128);
        let mut same_identity = c.clone();
        same_identity.old_index = 42;
        assert_eq!(c, same_identity, "old_index is not Rust closure identity");
        let t = Term::fun(c);
        // Display uses the legacy table position, not the chunk index.
        assert_eq!(display(&t), "#Fun<mymod.-7.99>");
    }

    /// External `fun M:F/A` reference Display: OTP prints `fun module:function/arity`.
    /// OTP source: erl_printf_term.c FUN_DEF external branch (line ~696).
    #[test]
    fn display_fun_external() {
        use crate::{FunClosure, FunKind};
        let c = FunClosure {
            module: atom_idx("lists"),
            function: atom_idx("map"),
            arity: 2,
            fun_label: u32::MAX,
            env: vec![],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        };
        assert_eq!(display(&Term::fun(c)), "fun lists:map/2");
    }

    /// A local fun and an external fun with the same MFA are never `=:=`,
    /// and the external one sorts after the local one (OTP `utils.c:2209`).
    #[test]
    fn fun_local_vs_external_distinct() {
        use crate::{FunClosure, FunKind};
        let local = Term::fun(FunClosure {
            module: atom_idx("m"),
            function: atom_idx("f"),
            arity: 1,
            fun_label: 0,
            env: vec![],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        });
        let external = Term::fun(FunClosure {
            module: atom_idx("m"),
            function: atom_idx("f"),
            arity: 1,
            fun_label: u32::MAX,
            env: vec![],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        });
        assert_ne!(local, external, "local and external funs are never =:=");
        assert_eq!(
            local.cmp(&external),
            Ordering::Less,
            "external funs sort after local funs"
        );
    }

    fn hash_of(t: &Term) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let mut h = DefaultHasher::new();
        t.hash(&mut h);
        h.finish()
    }

    /// `Hash`/`Eq` contract for LOCAL funs: equality is keyed on
    /// module -> index -> old_uniq -> env (OTP `utils.c:1257-1268`,
    /// `entry.fun` pointer plus env). `function` and `arity` are derived
    /// from the entry and do NOT participate in `=:=`. Two local funs that
    /// are `=:=` must therefore hash equal even if `function`/`arity` differ.
    #[test]
    fn fun_local_hash_matches_eq_ignoring_function_arity() {
        let a = Term::fun(FunClosure {
            module: atom_idx("m"),
            function: atom_idx("real_name"),
            arity: 2,
            fun_label: 0,
            env: vec![Term::int(7)],
            index: 5,
            old_index: -8,
            old_uniq: 99,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        });
        // Same module/index/old_uniq/env, different (derived) function + arity.
        let b = Term::fun(FunClosure {
            module: atom_idx("m"),
            function: atom_idx("different_name"),
            arity: 7,
            fun_label: u32::MAX,
            env: vec![Term::int(7)],
            index: 5,
            old_index: 42,
            old_uniq: 99,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        });
        assert_eq!(a, b, "local funs equal on module/index/old_uniq/env");
        assert_eq!(
            hash_of(&a),
            hash_of(&b),
            "Hash/Eq contract: =:= local funs must hash equal"
        );
    }

    /// `Hash`/`Eq` contract for EXTERNAL funs: equality is keyed on
    /// module -> function -> arity (OTP `utils.c:1269-1272`, `entry.exp`
    /// pointer). External funs carry no env, and `index`/`old_uniq` do not
    /// participate. Two external funs that are `=:=` must hash equal even if
    /// `env`/`index`/`old_uniq` differ.
    #[test]
    fn fun_external_hash_matches_eq_ignoring_env_index() {
        let a = Term::fun(FunClosure {
            module: atom_idx("lists"),
            function: atom_idx("map"),
            arity: 2,
            fun_label: 0,
            env: vec![Term::int(1)],
            index: 3,
            old_index: -8,
            old_uniq: 4,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        });
        // Same MFA, different env/index/old_uniq (not part of external =:=).
        let b = Term::fun(FunClosure {
            module: atom_idx("lists"),
            function: atom_idx("map"),
            arity: 2,
            fun_label: u32::MAX,
            env: vec![],
            index: 99,
            old_index: 42,
            old_uniq: 100,
            new_uniq: None,
            kind: FunKind::External,
            creator: None,
        });
        assert_eq!(a, b, "external funs equal on module/function/arity");
        assert_eq!(
            hash_of(&a),
            hash_of(&b),
            "Hash/Eq contract: =:= external funs must hash equal"
        );
    }

    /// Repr::Resource Display: DREAM-specific form `#Resource<type_name>`.
    /// An additive extension; pure-BEAM code does not produce Resource terms.
    /// See Display doc-comment on Display for Term (resource section).
    #[test]
    fn display_resource() {
        use crate::resource::{ErasedResource, ResourceRef};
        use std::any::Any;
        use std::sync::Arc;

        struct DummyResource;
        impl ErasedResource for DummyResource {
            fn is_closed(&self) -> bool {
                false
            }
            fn force_close(&self) {}
            fn as_any(&self) -> &dyn Any {
                self
            }
        }

        let r = ResourceRef::from_erased(Arc::new(DummyResource), "test_resource");
        let t = Term::resource(r);
        assert_eq!(display(&t), "#Resource<test_resource>");
    }

    /// Repr::NonValue Display: prints `#NonValue<sentinel>`.
    /// Internal sentinel -- never a valid BEAM term. Must not panic.
    #[test]
    fn display_non_value_sentinel() {
        let t = Term::NON_VALUE;
        assert_eq!(display(&t), "#NonValue<sentinel>");
    }

    /// OTP compares local funs by module -> index -> old_uniq -> num_free ->
    /// env, NOT by function name or arity. Two funs that differ only in
    /// `index` must order by `index`. OTP ref: `utils.c:2164-2191`.
    #[test]
    fn fun_ordering_uses_index_not_function() {
        let lo = Term::fun(FunClosure {
            module: atom_idx("m"),
            function: atom_idx("zzz"),
            arity: 9,
            fun_label: 0,
            env: vec![],
            index: 1,
            old_index: 42,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        });
        let hi = Term::fun(FunClosure {
            module: atom_idx("m"),
            // Smaller function name and arity than `lo`; OTP ignores both.
            function: atom_idx("aaa"),
            arity: 0,
            fun_label: 0,
            env: vec![],
            index: 2,
            old_index: -8,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        });
        // index 1 < index 2, regardless of function/arity.
        assert_eq!(lo.cmp(&hi), Ordering::Less);
    }

    /// `old_uniq` breaks ties after `index`.
    #[test]
    fn fun_ordering_uses_old_uniq_after_index() {
        let lo = Term::fun(FunClosure {
            module: atom_idx("m"),
            function: atom_idx("f"),
            arity: 0,
            fun_label: 0,
            env: vec![],
            index: 5,
            old_index: 42,
            old_uniq: 1,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        });
        let hi = Term::fun(FunClosure {
            module: atom_idx("m"),
            function: atom_idx("f"),
            arity: 0,
            fun_label: 0,
            env: vec![],
            index: 5,
            old_index: -8,
            old_uniq: 2,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        });
        assert_eq!(lo.cmp(&hi), Ordering::Less);
    }

    /// Funs identical in module/index/old_uniq/env are Equal even when
    /// function name and arity differ (OTP ignores those fields).
    #[test]
    fn fun_ordering_ignores_function_and_arity() {
        let a = Term::fun(FunClosure {
            module: atom_idx("m"),
            function: atom_idx("aaa"),
            arity: 0,
            fun_label: 0,
            env: vec![],
            index: 3,
            old_index: -8,
            old_uniq: 7,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        });
        let b = Term::fun(FunClosure {
            module: atom_idx("m"),
            function: atom_idx("zzz"),
            arity: 99,
            fun_label: 0,
            env: vec![],
            index: 3,
            old_index: 42,
            old_uniq: 7,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        });
        assert_eq!(a.cmp(&b), Ordering::Equal);
    }

    /// Deeply nested 5-level tuple: `{1,{2,{3,{4,{5}}}}}`.
    /// Verifies recursive Display doesn't blow up and produces correct output.
    #[test]
    fn display_deeply_nested_tuple() {
        // Build from inside out: {5}, {4,{5}}, {3,{4,{5}}}, ...
        let inner = tuple(vec![int(5)]);
        let l4 = tuple(vec![int(4), inner]);
        let l3 = tuple(vec![int(3), l4]);
        let l2 = tuple(vec![int(2), l3]);
        let t = tuple(vec![int(1), l2]);
        assert_eq!(display(&t), "{1,{2,{3,{4,{5}}}}}");
    }

    /// Negative Repr::BigInt.
    #[test]
    fn display_bigint_negative() {
        use num_bigint::BigInt as NumBigInt;
        // -(2^64 + 1): larger than i64 minimum so it stays as BigInt.
        let n: NumBigInt = -(NumBigInt::from(1u64) << 64u32) - NumBigInt::from(1u64);
        let t = Term::bigint(n.clone());
        assert_eq!(display(&t), n.to_string());
    }
}

// ---------------------------------------------------------------------------
// BEAM term rank (for cross-type ordering)
// ---------------------------------------------------------------------------

/// Returns the BEAM ordering rank for a `Repr` variant.
///
/// Rank table per OTP source (`erts/emulator/beam/utils.c`,
/// `compare_terms`):
///
/// | rank | type(s)        |
/// |------|----------------|
/// | 0    | number (int/float) |
/// | 1    | atom           |
/// | 2    | ref / resource |
/// | 3    | fun            |
/// | 4    | port           |
/// | 5    | pid            |
/// | 6    | tuple          |
/// | 7    | native record  |
/// | 8    | map            |
/// | 9    | nil            |
/// | 10   | list (cons)    |
/// | 11   | binary         |
fn term_rank(repr: &ReprView<'_>) -> u8 {
    match repr {
        ReprView::Int(_) | ReprView::BigInt(_) | ReprView::Float(_) => 0,
        ReprView::Atom(_) => 1,
        ReprView::Ref(_) => 2,
        ReprView::Fun(_) => 3,
        ReprView::Port(_) => 4,
        // Resources rank with references (rank 2). OTP implements NIF
        // resources as magic references: they carry the `_TAG_HEADER_REF`
        // header (`erl_term.h:1024`) and `tag_val_def` maps them to REF_DEF
        // (`erl_term.h:1452` = 0x0b), the same type tag ordinary references
        // use in `compare_terms` (`utils.c:2255`). They therefore sort with
        // refs -- after atoms (rank 1), before funs (rank 3). The within-rank
        // tiebreak (resource vs ordinary ref) lives in the cmp arm below:
        // resources sort after ordinary refs via Arc-pointer order.
        ReprView::Resource(_) => 2,
        ReprView::Pid(_) => 5,
        ReprView::Tuple(_) => 6,
        // Native records sort AFTER tuples and BEFORE maps. OTP's cross-type
        // fallthrough is `j = b_tag - a_tag` over `tag_val_def` (`utils.c`
        // ~2459), and the `_DEF` constants (`erl_term.h:1442-1446`) place
        // `RECORD_DEF (0x04)` between `TUPLE_DEF (0x05)` and `MAP_DEF (0x03)`
        // -- and a SMALLER `_DEF` sorts LARGER under that subtraction, so the
        // term order is tuple < record < map.
        ReprView::NativeRecord(_) => 7,
        ReprView::Map(_) | ReprView::HamtMap(_) => 8,
        ReprView::Nil => 9,
        ReprView::Cons(_, _) => 10,
        // A whole-byte binary and a sub-byte bitstring share the top rank: OTP
        // gives both the `BITSTRING_DEF` tag and compares them by bits then
        // bit length (`utils.c` `compare_terms`, line ~2322).
        ReprView::Binary(_) | ReprView::BitBinary(_) => 11,
        // NonValue is not a BEAM term and has no rank. The dispatch loop gates
        // on is_non_value() before invoking any comparison; reaching here is
        // a bug in the calling code.
        ReprView::NonValue => {
            panic!("term_rank called on Term::NON_VALUE -- caller must check is_non_value() first")
        }
        // A match context is an internal interpreter value, never compared,
        // ordered, sent, or ETF-encoded. Reaching here is a bug in the caller.
        ReprView::MatchContext(_) => {
            panic!("term_rank called on a binary match context -- internal value, never ordered")
        }
    }
}

// ---------------------------------------------------------------------------
// PartialEq / Eq
// ---------------------------------------------------------------------------

impl PartialEq for Term {
    /// BEAM `=:=` semantics (exact equality: same type AND same value).
    ///
    /// - Numeric variants: `Int` never equals `Float` even when numerically
    ///   equal. `Int(a) == Int(b)` iff `a == b`; `Float(a) == Float(b)` iff
    ///   `a.to_bits() == b.to_bits()` (bit-exact; `Float(-0.0) != Float(0.0)`).
    /// - `Atom(a) == Atom(b)` iff the canonical `AtomId`s are equal (delegated
    ///   to `AtomIndex`'s `PartialEq`).
    /// - `Ref`, `Pid`, `Port`: equality is `cmp() == Equal`, using normalised
    ///   comparison. References strip insignificant trailing-zero id words;
    ///   all three identities include node creation. This is consistent with
    ///   `Ord` and `Hash`.
    /// - All other variants: structural equality.
    ///
    /// This impl does NOT delegate to `cmp()` for numeric types. The Rust
    /// `Eq` contract requires `a == b iff cmp(a, b) == Equal`; using the
    /// BEAM-ordering tie-break (`Int < Float` on numeric equality) means
    /// `Int(1).cmp(&Float(1.0)) == Less`, so `eq` must also return `false`
    /// for that pair -- which is exactly what `=:=` gives us.
    fn eq(&self, other: &Self) -> bool {
        // Canonical immediates and shared boxed/cons identities are exact-equal
        // without structural traversal. Match contexts are the sole exception:
        // they are internal cursor state and intentionally never compare equal.
        if self.0 == other.0 && !matches!(self.view(), ReprView::MatchContext(_)) {
            return true;
        }
        // Every non-heap representation is canonical in its tagged word. If
        // either unequal word is immediate, no exact cross-type equality is
        // possible (notably, integer vs float is false under `=:=`).
        if !tagged::is_heap_word(self.0) || !tagged::is_heap_word(other.0) {
            return false;
        }

        let left = self.view();
        let right = other.view();
        let has_internal_value = matches!(left, ReprView::NonValue | ReprView::MatchContext(_))
            || matches!(right, ReprView::NonValue | ReprView::MatchContext(_));
        if has_internal_value {
            match (left, right) {
                // Numeric variants: strict type-and-value equality.
                // =:= never considers Int == BigInt even when numerically equal;
                // they are different representations. OTP source: `erl_bif_op.c`
                // `seqeq_2` uses `CMP_EQ` which compares the tag (small vs bignum).
                (ReprView::Int(a), ReprView::Int(b)) => a == b,
                (ReprView::BigInt(a), ReprView::BigInt(b)) => a == b,
                (ReprView::Float(a), ReprView::Float(b)) => a.to_bits() == b.to_bits(),
                // Cross-type numeric: always false under =:= .
                (ReprView::Int(_), ReprView::Float(_))
                | (ReprView::Float(_), ReprView::Int(_))
                | (ReprView::Int(_), ReprView::BigInt(_))
                | (ReprView::BigInt(_), ReprView::Int(_))
                | (ReprView::BigInt(_), ReprView::Float(_))
                | (ReprView::Float(_), ReprView::BigInt(_)) => false,
                // Atom: delegates to AtomIndex's PartialEq (canonical AtomId).
                (ReprView::Atom(a), ReprView::Atom(b)) => a == b,
                // Identity types: use cmp() == Equal (normalised comparison
                // matching BEAM =:= for refs/pids/ports).
                (ReprView::Ref(_), ReprView::Ref(_)) => self.cmp(other) == Ordering::Equal,
                // Fun: OTP `=:=` keys off the fun kind (`utils.c:1257-1278`):
                //   - local funs compare the `entry.fun` pointer (module + index +
                //     old_uniq) plus num_free and the env elements; the function
                //     name and arity are derived from the entry, so they do not
                //     participate.
                //   - external funs compare the `entry.exp` pointer (module +
                //     function + arity); they carry no env.
                //   - a local fun is never `=:=` an external fun (different kinds).
                // This keeps `=:=` consistent with `cmp` (Ord/Eq contract).
                (ReprView::Fun(a), ReprView::Fun(b)) => match (a.kind, b.kind) {
                    (FunKind::Local, FunKind::Local) => {
                        a.module == b.module
                            && a.index == b.index
                            && a.old_uniq == b.old_uniq
                            && a.env == b.env
                    }
                    (FunKind::External, FunKind::External) => {
                        a.module == b.module && a.function == b.function && a.arity == b.arity
                    }
                    _ => false,
                },
                (ReprView::Port(_), ReprView::Port(_)) => self.cmp(other) == Ordering::Equal,
                (ReprView::Pid(_), ReprView::Pid(_)) => self.cmp(other) == Ordering::Equal,
                // Legacy Resource extension: identity equality is the same Arc
                // allocation. Rustler-compatible resources use magic-reference
                // terms and therefore take the ordinary Ref path instead.
                (ReprView::Resource(a), ReprView::Resource(b)) => a.ptr_eq(b),
                // Structural variants.
                (ReprView::Tuple(a), ReprView::Tuple(b)) => a == b,
                // Map equality: same key set and same values. Both representations
                // compare logically; a SortedMap and a HamtMap with the same
                // key-value pairs are equal.
                (ReprView::Map(_), ReprView::Map(_)) => {
                    compare_terms_iterative(self, other, true) == Ordering::Equal
                }
                (ReprView::HamtMap(a), ReprView::HamtMap(b)) => a == b,
                (ReprView::Map(_), ReprView::HamtMap(_))
                | (ReprView::HamtMap(_), ReprView::Map(_)) => {
                    compare_terms_iterative(self, other, true) == Ordering::Equal
                }
                (ReprView::Nil, ReprView::Nil) => true,
                // Iterative cons equality -- avoids recursive stack overflow on
                // long lists. The auto-derived Box<(Term,Term)> == would recurse
                // on the tail up to N frames for an N-element list; the same
                // class of blow-up the manual Drop impl already handles.
                //
                // Walk both spines in lock-step: compare heads, advance to next
                // tail. A non-Cons tail terminates the list (Nil for proper,
                // or an improper tail); compare it as a plain Term.
                (ReprView::Cons(_, _), ReprView::Cons(_, _)) => {
                    let mut la = self;
                    let mut lb = other;
                    loop {
                        match (la.view(), lb.view()) {
                            (ReprView::Cons(ha, ta), ReprView::Cons(hb, tb)) => {
                                if ha != hb {
                                    return false;
                                }
                                la = ta;
                                lb = tb;
                            }
                            // Both tails are non-Cons (proper or improper terminus).
                            _ => return la == lb,
                        }
                    }
                }
                (ReprView::Binary(a), ReprView::Binary(b)) => a == b,
                // Bitstring `=:=`: compare significant bits then bit length. A
                // binary and a partial-byte bitstring share the same term-order
                // rank and compare bit-for-bit (`utils.c` `compare_terms`). The
                // cross-variant arms are total even though canonical values differ
                // in bit length.
                (ReprView::BitBinary(a), ReprView::BitBinary(b)) => bit_binary::bits_eq(
                    a.data(),
                    a.bit_offset(),
                    a.bit_len(),
                    b.data(),
                    b.bit_offset(),
                    b.bit_len(),
                ),
                (ReprView::Binary(a), ReprView::BitBinary(b)) => bit_binary::bits_eq(
                    a,
                    0,
                    (a.len() as u64) * 8,
                    b.data(),
                    b.bit_offset(),
                    b.bit_len(),
                ),
                (ReprView::BitBinary(a), ReprView::Binary(b)) => bit_binary::bits_eq(
                    a.data(),
                    a.bit_offset(),
                    a.bit_len(),
                    b,
                    0,
                    (b.len() as u64) * 8,
                ),
                // NonValue == NonValue: true, so that `result == Term::NON_VALUE`
                // works in the dispatch loop. NonValue != any valid BEAM term
                // (cross-type wildcard below handles those cases).
                (ReprView::NonValue, ReprView::NonValue) => true,
                // Native record `=:=`: same module + name + field values (in the
                // definition order both instances store). Comparing the complete
                // `(atom, value)` pairs also keeps hand-built / decoded definitions
                // with different field names distinct.
                (ReprView::NativeRecord(a), ReprView::NativeRecord(b)) => {
                    a.module == b.module
                        && a.name == b.name
                        && a.is_exported == b.is_exported
                        && a.fields == b.fields
                }
                // Cross-type (different discriminants): never equal.
                _ => false,
            }
        } else {
            compare_terms_iterative(self, other, true) == Ordering::Equal
        }
    }
}

impl Eq for Term {}

// ---------------------------------------------------------------------------
// PartialOrd / Ord
// ---------------------------------------------------------------------------

impl PartialOrd for Term {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Term {
    /// BEAM total term ordering with DREAM's deterministic tie-break.
    ///
    /// Cross-type: compare ranks first, then the values within a rank.
    /// Same-type: delegate to the variant's own ordering.
    ///
    /// ## Mixed-numeric ordering (`Int` vs `Float`)
    ///
    /// Numbers (int and float) share rank 0. The numeric comparison uses
    /// `compare_floats(a as f64, b)` (i.e. OTP's `erts_float_comp`
    /// semantics), which returns 0 on numeric equality. On a numeric tie,
    /// DREAM adds a deterministic tie-break: **`Int < Float`**.
    ///
    /// OTP's `erts_float_comp` (`(x<y)?-1:((x==y)?0:1)`) is non-total in
    /// the lossless range because multiple distinct `i64` values can round
    /// to the same `f64`, making `Int(n) == Float(X) == Int(n+k)` under
    /// OTP `==` while `Int(n) != Int(n+k)`, which violates transitivity.
    /// The `Int < Float` tie-break avoids this and is the only sound choice
    /// under Rust's `Ord` contract. This is a deliberate, documented
    /// departure from OTP `==` in the lossless range; pure-BEAM code
    /// never observes the tie-break because BEAM's `==` does not expose a
    /// total order.
    ///
    /// Consistency with `Eq`: `cmp(a, b) == Equal` iff `a == b`. For
    /// cross-type numeric pairs, `cmp` always returns `Less` or `Greater`
    /// (never `Equal`), and `Eq` returns `false`. This satisfies the Rust
    /// `Ord` contract.
    ///
    /// OTP source: `erts/emulator/beam/utils.c` lines 2366-2391
    /// (`SMALL_FLOAT` case) and `erts/emulator/beam/erl_utils.h` line 187
    /// (`erts_float_comp` macro: `(x<y)?-1:((x==y)?0:1)`).
    fn cmp(&self, other: &Self) -> Ordering {
        // The total term order is the exact comparison: delegate to the
        // shared comparator with the exact flag set. `Term::cmp_arith`
        // shares the same machinery with `exact = false`.
        self.cmp_with_exact(other, true)
    }
}

// ---------------------------------------------------------------------------
// Hash
// ---------------------------------------------------------------------------

impl Hash for Term {
    /// Hash consistent with `Eq` (`=:=` semantics).
    ///
    /// Two terms that compare equal under `Eq` have the same hash.
    ///
    /// - `Int(n)`: hashed as discriminant `0u8` + the `i64` value. `Int`
    ///   never equals `Float` under `Eq`, so they need not share a hash.
    ///
    /// - `Float(v)`: hashed as discriminant `1u8` + `v.to_bits()`. Two
    ///   floats are equal under `Eq` iff their bit patterns match, so
    ///   bit-pattern hashing is correct. `Float(-0.0)` and `Float(0.0)`
    ///   have different bit patterns and different hashes, consistent with
    ///   `Eq` (`-0.0 != 0.0`).
    ///   NaN: two NaN values with different payloads have different bit
    ///   patterns and thus different hashes; they are not equal under `Eq`
    ///   (bit patterns differ). This satisfies the `Hash`/`Eq` contract
    ///   (equal terms must hash equal; unequal terms may hash equal or not).
    ///
    /// - `Atom(a)`: hashed via `AtomIndex`'s `Hash` (canonical atom id).
    ///
    /// - `Fun`: hashed on exactly the fields that define `=:=`, keyed on the
    ///   fun kind so the Hash/Eq contract holds. Local funs hash module +
    ///   index + old_uniq + env; external funs hash module + function + arity.
    ///   OTP citation: `utils.c` lines 1257-1278.
    ///
    /// - `Ref`: hashed on significant id words (trailing zeros stripped).
    ///   Internal identities follow the VM's wire incarnation, so node and
    ///   creation cannot enter a stable hash. Unequal incarnations may
    ///   intentionally collide. See ADR 0040.
    ///
    /// - `Port`: hashed on id. Node and creation still participate in equality
    ///   and ordering, but not in the lifecycle-stable hash.
    ///
    /// - `Pid`: hashed on serial + id. As with ports and refs, unequal node
    ///   incarnations may collide so Internal hashes remain stable.
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self.view() {
            // Int: discriminant 0u8 + i64 value. Int never equals Float or
            // BigInt under =:=, so they need not share a hash tag.
            ReprView::Int(n) => {
                0u8.hash(state);
                n.hash(state);
            }
            // BigInt: discriminant 12u8 + the BigInt value.
            // Two BigInts that are == (same numeric value) hash equal because
            // num_bigint::BigInt implements Hash consistently with its Eq.
            // BigInt never equals Int or Float under =:=, so distinct
            // discriminants are correct.
            ReprView::BigInt(n) => {
                12u8.hash(state);
                n.hash(state);
            }
            // Float: discriminant 1u8 + bit-exact f64 representation.
            // Consistent with Eq (Float(a) == Float(b) iff a.to_bits() ==
            // b.to_bits()), so bit-pattern hashing is correct.
            ReprView::Float(v) => {
                1u8.hash(state);
                v.to_bits().hash(state);
            }
            ReprView::Atom(a) => {
                2u8.hash(state);
                a.hash(state);
            }
            // Fun: hash exactly the fields that define `=:=`, keyed on the fun
            // kind so the Hash/Eq contract holds (`a =:= b => hash(a) == hash(b)`).
            // OTP `eq` (`utils.c:1257-1278`):
            //   - local funs: `entry.fun` pointer (module + index + old_uniq)
            //     plus the env elements. `function` and `arity` are derived from
            //     the entry, so they do NOT participate in equality.
            //   - external funs: `entry.exp` pointer (module + function + arity);
            //     they carry no env, and index/old_uniq do not participate.
            // The `kind` discriminant is hashed first so a local and an external
            // fun (never `=:=`) need not collide. Discriminant 13u8 (outside
            // 0..12 used above).
            ReprView::Fun(c) => {
                13u8.hash(state);
                match c.kind {
                    FunKind::Local => {
                        0u8.hash(state);
                        c.module.hash(state);
                        c.index.hash(state);
                        c.old_uniq.hash(state);
                        c.env.len().hash(state);
                        for value in &c.env {
                            hash_term_iterative(value, state);
                        }
                    }
                    FunKind::External => {
                        1u8.hash(state);
                        c.module.hash(state);
                        c.function.hash(state);
                        c.arity.hash(state);
                    }
                }
            }
            // Ref: stable significant id words only. Node incarnation remains
            // in Eq/Ord but deliberately does not perturb the hash (ADR 0040).
            ReprView::Ref(r) => {
                3u8.hash(state);
                r.hash(state);
            }
            // Port: stable numeric id only.
            ReprView::Port(p) => {
                4u8.hash(state);
                p.hash(state);
            }
            // Resource: hash the Arc pointer address. Two Resources from the same
            // Arc are equal under Eq (ptr_eq), so they must hash equal; using the
            // pointer address achieves this. Resources from different Arcs may
            // collide in hash (if addresses collide), which is fine -- hash
            // collision is allowed; it only means extra equality checks.
            // Discriminant 11u8 (outside 0..10 used by BEAM terms, 255 for NonValue).
            // `ResourceRef::as_ptr` is the thin half of the fat pointer.
            ReprView::Resource(r) => {
                11u8.hash(state);
                (r.as_ptr() as usize).hash(state);
            }
            // Pid: stable serial + id only.
            ReprView::Pid(p) => {
                5u8.hash(state);
                p.hash(state);
            }
            ReprView::Tuple(elems) => {
                6u8.hash(state);
                elems.len().hash(state);
                for element in elems {
                    hash_term_iterative(element, state);
                }
            }
            ReprView::Map(sm) => {
                7u8.hash(state);
                sm.len().hash(state);
                for (key, value) in sm.iter() {
                    hash_term_iterative(key, state);
                    hash_term_iterative(value, state);
                }
            }
            ReprView::HamtMap(hamt) => {
                7u8.hash(state);
                // Match SortedMap's slice hash exactly, including its length
                // prefix before the per-pair tuple stream. A HAMT can persist
                // after shrinking below the flat-map limit and compare equal
                // to a freshly built SortedMap.
                hamt.len().hash(state);
                let pairs = HamtOrderedPairs::new(self, hamt);
                for index in 0..pairs.len() {
                    let (key, value) = pairs.pair(index);
                    hash_term_iterative(key, state);
                    hash_term_iterative(value, state);
                }
            }
            ReprView::Nil => {
                8u8.hash(state);
            }
            // Iterative cons hashing -- avoids recursive stack overflow on
            // long lists. The default Box<(Term,Term)>::hash recurses on the
            // tail up to N frames for an N-element list (same class of blow-up
            // the manual Drop impl already handles for destruction).
            //
            // Walk the spine, hashing each head, until the tail is not a Cons.
            // Hash the terminal tail (Nil for proper lists, or the improper
            // tail value) as the last element. This produces a hash consistent
            // with Eq: two lists are == iff they have identical heads and
            // identical tails, so feeding the same sequence of heads + the
            // same terminal tail into the hasher yields the same hash.
            ReprView::Cons(head, tail) => {
                // Hash the first head, then walk the tail spine iteratively.
                9u8.hash(state);
                hash_term_iterative(head, state);
                let mut cur: &Term = tail;
                loop {
                    match cur.view() {
                        ReprView::Cons(h, t) => {
                            9u8.hash(state);
                            hash_term_iterative(h, state);
                            cur = t;
                        }
                        // Terminal (Nil or improper tail): hash it and stop.
                        _ => {
                            hash_term_iterative(cur, state);
                            break;
                        }
                    }
                }
            }
            ReprView::Binary(bytes) => {
                10u8.hash(state);
                bytes.hash(state);
            }
            // BitBinary shares rank 10 with Binary but can never be `Eq` to a
            // Binary: a Binary's bit length is a multiple of 8, while a
            // BitBinary's is not, so they
            // differ in length and Hash need not align across the two. Hashing
            // by significant bits + bit length keeps Hash consistent with the
            // bit-level `Eq` between two BitBinaries. The `BitBinary` Hash impl
            // does not write the rank discriminant, so write it here to mirror
            // the `Binary` arm.
            ReprView::BitBinary(bb) => {
                10u8.hash(state);
                bb.hash(state);
            }
            // NonValue: stable hash for the sentinel. Uses discriminant 255u8
            // (outside the 0..10 range used by valid BEAM terms) so it cannot
            // collide with any valid term's hash under any reasonable hasher.
            ReprView::NonValue => {
                255u8.hash(state);
            }
            // A match context is never used as a map key or hashed in practice
            // (it never escapes the binary-match opcode sequence). Hash only
            // the discriminant so the impl is total; collisions are irrelevant
            // because no two match contexts are ever compared for equality.
            ReprView::MatchContext(_) => {
                254u8.hash(state);
            }
            // Native record: discriminant 14u8 + module + name + is_exported +
            // the ordered field (key, value) pairs. Consistent with the `=:=`
            // arm, which compares exactly module + name + fields.
            ReprView::NativeRecord(rec) => {
                14u8.hash(state);
                rec.module.hash(state);
                rec.name.hash(state);
                rec.is_exported.hash(state);
                for (k, v) in &rec.fields {
                    k.hash(state);
                    hash_term_iterative(v, state);
                }
            }
        }
    }
}

enum HashTask<'a> {
    Term(&'a Term),
    Elements(&'a [Term], usize),
    FlatMapPairs(&'a [(Term, Term)], usize),
    HamtPairs(HamtOrderedPairs<'a>, usize),
    RecordFields(&'a [(AtomIndex, Term)], usize),
}

/// Feed the same writes as [`Term::hash`] without recursing through term depth.
fn hash_term_iterative<H: Hasher>(term: &Term, state: &mut H) {
    let mut pending = SmallVec::<[HashTask<'_>; 8]>::new();
    pending.push(HashTask::Term(term));

    while let Some(task) = pending.pop() {
        match task {
            HashTask::Term(term) => match term.view() {
                ReprView::Int(n) => {
                    0u8.hash(state);
                    n.hash(state);
                }
                ReprView::BigInt(n) => {
                    12u8.hash(state);
                    n.hash(state);
                }
                ReprView::Float(value) => {
                    1u8.hash(state);
                    value.to_bits().hash(state);
                }
                ReprView::Atom(atom) => {
                    2u8.hash(state);
                    atom.hash(state);
                }
                ReprView::Fun(fun) => {
                    13u8.hash(state);
                    match fun.kind {
                        FunKind::Local => {
                            0u8.hash(state);
                            fun.module.hash(state);
                            fun.index.hash(state);
                            fun.old_uniq.hash(state);
                            fun.env.len().hash(state);
                            pending.push(HashTask::Elements(&fun.env, 0));
                        }
                        FunKind::External => {
                            1u8.hash(state);
                            fun.module.hash(state);
                            fun.function.hash(state);
                            fun.arity.hash(state);
                        }
                    }
                }
                ReprView::Ref(reference) => {
                    3u8.hash(state);
                    reference.hash(state);
                }
                ReprView::Port(port) => {
                    4u8.hash(state);
                    port.hash(state);
                }
                ReprView::Resource(resource) => {
                    11u8.hash(state);
                    (resource.as_ptr() as usize).hash(state);
                }
                ReprView::Pid(pid) => {
                    5u8.hash(state);
                    pid.hash(state);
                }
                ReprView::Tuple(elements) => {
                    6u8.hash(state);
                    elements.len().hash(state);
                    pending.push(HashTask::Elements(elements, 0));
                }
                ReprView::Map(map) => {
                    7u8.hash(state);
                    map.len().hash(state);
                    pending.push(HashTask::FlatMapPairs(map.as_slice(), 0));
                }
                ReprView::HamtMap(map) => {
                    7u8.hash(state);
                    map.len().hash(state);
                    pending.push(HashTask::HamtPairs(HamtOrderedPairs::new(term, map), 0));
                }
                ReprView::Nil => 8u8.hash(state),
                ReprView::Cons(head, tail) => {
                    9u8.hash(state);
                    pending.push(HashTask::Term(tail));
                    pending.push(HashTask::Term(head));
                }
                ReprView::Binary(bytes) => {
                    10u8.hash(state);
                    bytes.hash(state);
                }
                ReprView::BitBinary(binary) => {
                    10u8.hash(state);
                    binary.hash(state);
                }
                ReprView::NonValue => 255u8.hash(state),
                ReprView::MatchContext(_) => 254u8.hash(state),
                ReprView::NativeRecord(record) => {
                    14u8.hash(state);
                    record.module.hash(state);
                    record.name.hash(state);
                    record.is_exported.hash(state);
                    pending.push(HashTask::RecordFields(&record.fields, 0));
                }
            },
            HashTask::Elements(elements, index) => {
                if index < elements.len() {
                    pending.push(HashTask::Elements(elements, index + 1));
                    pending.push(HashTask::Term(&elements[index]));
                }
            }
            HashTask::FlatMapPairs(pairs, index) => {
                if index < pairs.len() {
                    let (key, value) = &pairs[index];
                    pending.push(HashTask::FlatMapPairs(pairs, index + 1));
                    pending.push(HashTask::Term(value));
                    pending.push(HashTask::Term(key));
                }
            }
            HashTask::HamtPairs(pairs, index) => {
                if index < pairs.len() {
                    let (key, value) = pairs.pair(index);
                    pending.push(HashTask::HamtPairs(pairs, index + 1));
                    pending.push(HashTask::Term(value));
                    pending.push(HashTask::Term(key));
                }
            }
            HashTask::RecordFields(fields, index) => {
                if index < fields.len() {
                    fields[index].0.hash(state);
                    pending.push(HashTask::RecordFields(fields, index + 1));
                    pending.push(HashTask::Term(&fields[index].1));
                }
            }
        }
    }
}

#[cfg(test)]
mod hamt_ordered_walk_tests {
    use super::*;
    use crate::{VmIdentityDomain, VmIdentityRuntimeOwner};
    use std::collections::hash_map::DefaultHasher;

    const ENTRIES: i64 = 4096;

    /// Build a map of `ENTRIES` integer keys plus one VM-local pid key, whose
    /// values differ only at the extreme ends of ascending key term order.
    ///
    /// Every integer sorts before every pid, so `Term::int(0)` is the first
    /// key an ascending walk reaches and the pid is the last.
    fn identity_keyed_map(pid: &Term, first_value: i64, last_value: i64) -> Term {
        let mut pairs: Vec<_> = (0..ENTRIES)
            .map(|key| (Term::int(key), Term::int(0)))
            .collect();
        pairs[0].1 = Term::int(first_value);
        pairs.push((pid.clone(), Term::int(last_value)));
        Term::map_from_pairs(pairs)
    }

    fn hash_of(term: &Term) -> u64 {
        let mut hasher = DefaultHasher::new();
        term.hash(&mut hasher);
        hasher.finish()
    }

    fn key_comparisons(walk: impl FnOnce()) -> usize {
        HAMT_ORDERED_WALK_KEY_COMPARISONS.with(|comparisons| comparisons.set(0));
        walk();
        HAMT_ORDERED_WALK_KEY_COMPARISONS.with(std::cell::Cell::get)
    }

    /// A map holding a VM-local identity key gets no cached key schedule --
    /// distribution activation can change what that identity compares as -- so
    /// every ordered walk of it derives one afresh. Deriving it must stay
    /// `O(n log n)`: this bound is the ratchet against a rescanning cursor,
    /// which spends `O(n)` comparisons on every step and made one comparison
    /// of a million-entry map effectively non-terminating.
    #[test]
    fn an_identity_keyed_hamt_walks_in_ascending_key_order_for_n_log_n_comparisons() {
        let domain = VmIdentityDomain::new();
        let _owner = VmIdentityRuntimeOwner::new(domain.clone());
        let pid = Term::pid(domain.mint_pid(7, 0).expect("mint a VM-local pid"));

        let entries = ENTRIES as usize + 1;
        // Two sides per comparison, and pdqsort's worst case is a constant
        // multiple of `n log n`. Anything with a per-step rescan lands above
        // `n^2 / 2` -- a factor of ~170 higher at this size -- so the budget
        // separates the two shapes by two orders of magnitude either way.
        let budget = 8 * entries * entries.ilog2() as usize;
        assert!(
            budget * 8 < entries * entries / 2,
            "budget stays sub-quadratic"
        );

        let left = identity_keyed_map(&pid, 1, 0);
        let right = identity_keyed_map(&pid, 0, 1);
        let same = identity_keyed_map(&pid, 1, 0);

        // Ascending key order decides at `Term::int(0)`, the smallest key,
        // rather than at the pid, the largest. A walk in any other order
        // reaches a differing value in the wrong place.
        let mut ordering = Ordering::Equal;
        let comparisons = key_comparisons(|| ordering = left.cmp(&right));
        assert_eq!(ordering, Ordering::Greater);
        assert!(
            comparisons <= budget,
            "comparing two identity-keyed maps spent {comparisons} key comparisons, over {budget}"
        );

        // The whole schedule is walked when nothing separates the two maps.
        let comparisons = key_comparisons(|| ordering = left.cmp(&same));
        assert_eq!(ordering, Ordering::Equal);
        assert!(
            comparisons <= budget,
            "walking two equal identity-keyed maps spent {comparisons} key comparisons, over {budget}"
        );

        // Hashing takes the same ordered walk, over one map rather than two.
        let mut hashed = 0;
        let comparisons = key_comparisons(|| hashed = hash_of(&left));
        assert_eq!(hashed, hash_of(&same));
        assert!(
            comparisons <= budget / 2,
            "hashing one identity-keyed map spent {comparisons} key comparisons, over {}",
            budget / 2
        );
    }
}

#[cfg(test)]
mod deep_comparison_tests {
    use super::*;
    use std::collections::HashSet;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::Hasher;

    const DEEP: usize = 100_000;
    const COMPOSITE_DEEP: usize = 10_000;

    fn atom(name: &str) -> AtomIndex {
        AtomIndex::pack(name.parse().expect("valid test atom"), 0, 0)
    }

    fn small_stack(name: &str, test: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .name(name.into())
            .stack_size(128 * 1024)
            .spawn(test)
            .expect("spawn deep term traversal")
            .join()
            .expect("deep term traversal must not overflow or panic");
    }

    fn nested_tuple(mut leaf: Term, depth: usize) -> Term {
        for _ in 0..depth {
            leaf = Term::tuple(vec![leaf]);
        }
        leaf
    }

    fn deep_list_with_last_head(leaf: Term, depth: usize) -> Term {
        assert!(depth > 0);
        let mut list = Term::cons(leaf, Term::nil());
        for _ in 1..depth {
            list = Term::cons(Term::int(0), list);
        }
        list
    }

    fn hamt_with_deep_last_value(leaf: Term) -> Term {
        let mut pairs: Vec<_> = (0..32)
            .map(|key| (Term::int(key), Term::int(key)))
            .collect();
        pairs.push((
            Term::int(100),
            deep_list_with_last_head(leaf, COMPOSITE_DEEP),
        ));
        Term::map_from_pairs(pairs)
    }

    fn wrapping_fun(value: Term) -> Term {
        Term::fun(FunClosure {
            module: atom("deep_compare"),
            function: atom("wrapper"),
            arity: 0,
            fun_label: 0,
            env: vec![value],
            index: 7,
            old_index: 7,
            old_uniq: 11,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        })
    }

    fn wrapping_record(value: Term) -> Term {
        Term::native_record(NativeRecord {
            module: atom("deep_compare"),
            name: atom("wrapper"),
            is_exported: true,
            fields: vec![(atom("value"), value)],
        })
    }

    fn hash_of(term: &Term) -> u64 {
        let mut state = DefaultHasher::new();
        term.hash(&mut state);
        state.finish()
    }

    #[test]
    fn hamt_iteration_cache_is_invisible_to_value_identity() {
        let pairs: Vec<_> = (0..64)
            .map(|key| (Term::int(key), Term::int(key * 10)))
            .collect();
        let cached = Term::map_from_pairs(pairs.clone());
        let untouched = Term::map_from_pairs(pairs);
        let hash_before = hash_of(&cached);

        let HamtIterationSnapshot::Building(mut builder) = cached
            .hamt_iteration_snapshot()
            .expect("64 entries use HAMT storage")
        else {
            panic!("fresh HAMT cache must be empty")
        };
        let HamtIterationSnapshot::Building(mut racing_builder) = cached
            .hamt_iteration_snapshot()
            .expect("a second traversal may begin before publication")
        else {
            panic!("neither traversal has published yet")
        };
        let snapshot = loop {
            if let Some(snapshot) = builder.advance(7) {
                break snapshot;
            }
        };
        assert_eq!(snapshot.len(), 64);
        let raced_snapshot = racing_builder
            .advance(7)
            .expect("a parked competing builder reuses the published snapshot");
        assert!(Arc::ptr_eq(&snapshot, &raced_snapshot));

        assert_eq!(cached, untouched);
        assert_eq!(cached.cmp(&untouched), Ordering::Equal);
        assert_eq!(hash_of(&cached), hash_before);
        assert_eq!(hash_of(&cached), hash_of(&untouched));

        let clone = cached.clone();
        let HamtIterationSnapshot::Ready(clone_snapshot) = clone
            .hamt_iteration_snapshot()
            .expect("unchanged clone retains HAMT storage")
        else {
            panic!("unchanged clone must share the published cache")
        };
        assert!(Arc::ptr_eq(&snapshot, &clone_snapshot));
    }

    #[test]
    fn off_heap_hamt_snapshot_race_publishes_one_identity_neutral_cache() {
        const THREADS: usize = 8;
        const ENTRIES: usize = 1_937;

        let pairs: Vec<_> = (0..ENTRIES as i64)
            .map(|key| (Term::int(key), Term::int(key * 10)))
            .collect();
        let shared = Arc::new(crate::OffHeapTerm::detach(&Term::map_from_pairs(
            pairs.clone(),
        )));
        let expected = Arc::new(crate::OffHeapTerm::detach(&Term::map_from_pairs(pairs)));
        let barrier = Arc::new(std::sync::Barrier::new(THREADS));
        let expected_hash = hash_of(expected.as_term());

        let mut workers = Vec::with_capacity(THREADS);
        for _ in 0..THREADS {
            let shared = Arc::clone(&shared);
            let expected = Arc::clone(&expected);
            let barrier = Arc::clone(&barrier);
            workers.push(std::thread::spawn(move || {
                assert_eq!(shared.as_term(), expected.as_term());
                assert_eq!(hash_of(shared.as_term()), expected_hash);
                barrier.wait();

                let snapshot = match shared
                    .hamt_iteration_snapshot()
                    .expect("off-heap large map has HAMT storage")
                {
                    HamtIterationSnapshot::Ready(snapshot) => snapshot,
                    HamtIterationSnapshot::Building(mut builder) => loop {
                        if let Some(snapshot) = builder.advance(17) {
                            break snapshot;
                        }
                    },
                };

                assert_eq!(snapshot.len(), ENTRIES);
                assert_eq!(snapshot.iter().count(), ENTRIES);
                assert_eq!(shared.as_term(), expected.as_term());
                assert_eq!(hash_of(shared.as_term()), expected_hash);
                (Arc::as_ptr(&snapshot) as usize, snapshot.len())
            }));
        }

        let published: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().expect("snapshot worker must not panic"))
            .collect();
        assert!(
            published
                .iter()
                .all(|&(identity, len)| identity == published[0].0 && len == ENTRIES),
            "all racing builders must reuse the same complete published snapshot"
        );
        assert_eq!(shared.as_term(), expected.as_term());
        assert_eq!(hash_of(shared.as_term()), expected_hash);
    }

    #[derive(Default)]
    struct TraceHasher(Vec<u8>);

    impl Hasher for TraceHasher {
        fn finish(&self) -> u64 {
            0
        }

        fn write(&mut self, bytes: &[u8]) {
            self.0.extend_from_slice(bytes);
        }
    }

    /// The direct, recursive stream emitted before compound hashing became
    /// iterative. Keep this deliberately small and shallow: it is an oracle
    /// for write order and length prefixes, not another deep traversal.
    fn reference_compound_hash<H: Hasher>(term: &Term, state: &mut H) {
        match term.view() {
            ReprView::Fun(fun) => {
                13u8.hash(state);
                match fun.kind {
                    FunKind::Local => {
                        0u8.hash(state);
                        fun.module.hash(state);
                        fun.index.hash(state);
                        fun.old_uniq.hash(state);
                        fun.env.hash(state);
                    }
                    FunKind::External => {
                        1u8.hash(state);
                        fun.module.hash(state);
                        fun.function.hash(state);
                        fun.arity.hash(state);
                    }
                }
            }
            ReprView::Tuple(elements) => {
                6u8.hash(state);
                elements.hash(state);
            }
            ReprView::Map(map) => {
                7u8.hash(state);
                map.as_slice().hash(state);
            }
            ReprView::HamtMap(map) => {
                7u8.hash(state);
                let mut pairs: Vec<_> = map.iter().collect();
                pairs.sort_by_key(|(left, _)| *left);
                pairs.hash(state);
            }
            ReprView::Cons(head, tail) => {
                9u8.hash(state);
                head.hash(state);
                let mut current = tail;
                loop {
                    match current.view() {
                        ReprView::Cons(next_head, next_tail) => {
                            9u8.hash(state);
                            next_head.hash(state);
                            current = next_tail;
                        }
                        _ => {
                            current.hash(state);
                            break;
                        }
                    }
                }
            }
            ReprView::NativeRecord(record) => {
                14u8.hash(state);
                record.module.hash(state);
                record.name.hash(state);
                record.is_exported.hash(state);
                for (key, value) in &record.fields {
                    key.hash(state);
                    value.hash(state);
                }
            }
            _ => panic!("hash-stream oracle expects a compound term"),
        }
    }

    #[test]
    fn iterative_hash_preserves_the_existing_write_stream() {
        let node = "hash@trace"
            .parse::<erly_symbols::Atom>()
            .expect("valid node atom");
        let pid = Term::pid(Pid::external(erly_symbols::Pid::new(
            node.clone(),
            7,
            3,
            11,
        )));
        let port = Term::port(Port::external(erly_symbols::Port::new(node, 9, 13)));
        let tuple = Term::tuple(vec![
            Term::int(1),
            Term::atom(atom("tuple").atom().clone()),
            pid,
            port,
        ]);
        let map = Term::map_from_pairs(vec![
            (Term::int(1), Term::atom(atom("one").atom().clone())),
            (Term::int(2), Term::float(2.5)),
        ]);
        let hamt = Term::map_from_pairs(
            (0..=32)
                .map(|key| (Term::int(key), Term::int(key + 1)))
                .collect(),
        );
        let fun = wrapping_fun(Term::int(3));
        let list = Term::cons(
            Term::int(1),
            Term::cons(Term::atom(atom("tail").atom().clone()), Term::nil()),
        );
        let record = wrapping_record(Term::int(4));

        for term in [&tuple, &map, &hamt, &fun, &list, &record] {
            let mut actual = TraceHasher::default();
            term.hash(&mut actual);
            let mut reference = TraceHasher::default();
            reference_compound_hash(term, &mut reference);
            assert_eq!(actual.0, reference.0);
        }
    }

    #[test]
    fn exact_equality_order_and_hash_handle_deep_tuples_and_mismatch() {
        small_stack("deep-tuple-compare", || {
            let left = nested_tuple(Term::int(0), DEEP);
            let equal = nested_tuple(Term::int(0), DEEP);
            let mismatch = nested_tuple(Term::int(1), DEEP);

            assert_eq!(left, equal);
            assert_eq!(left.cmp(&equal), Ordering::Equal);
            assert_eq!(hash_of(&left), hash_of(&equal));
            assert_eq!(left.cmp(&mismatch), Ordering::Less);
            assert_ne!(left, mismatch);
        });
    }

    #[test]
    fn exact_equality_order_and_hash_handle_nested_list_heads() {
        small_stack("deep-list-head-compare", || {
            let mut left = Term::int(0);
            let mut right = Term::int(0);
            for _ in 0..DEEP {
                left = Term::cons(left, Term::nil());
                right = Term::cons(right, Term::nil());
            }
            assert_eq!(left, right);
            assert_eq!(left.cmp(&right), Ordering::Equal);
            assert_eq!(hash_of(&left), hash_of(&right));
        });
    }

    #[test]
    fn loose_comparison_reaches_a_deep_numeric_leaf() {
        small_stack("deep-loose-compare", || {
            let integer = nested_tuple(Term::int(1), DEEP);
            let float = nested_tuple(Term::float(1.0), DEEP);
            assert!(integer.cmp_equiv_eq(&float));
            assert_eq!(integer.cmp_arith(&float), Ordering::Equal);
            assert_eq!(integer.cmp(&float), Ordering::Less);
            assert_ne!(integer, float);
        });
    }

    #[test]
    fn map_keys_and_values_are_stack_safe_at_depth() {
        small_stack("deep-map-compare", || {
            let left_key = nested_tuple(Term::int(0), COMPOSITE_DEEP);
            let right_key = nested_tuple(Term::int(0), COMPOSITE_DEEP);
            let keyed_left = Term::map_from_pairs(vec![(left_key, Term::int(1))]);
            let keyed_right = Term::map_from_pairs(vec![(right_key, Term::int(1))]);
            assert_eq!(keyed_left, keyed_right);
            assert_eq!(hash_of(&keyed_left), hash_of(&keyed_right));

            let mut valued_left = Term::int(0);
            let mut valued_right = Term::int(0);
            for _ in 0..COMPOSITE_DEEP {
                valued_left = Term::map_from_pairs(vec![(Term::int(0), valued_left)]);
                valued_right = Term::map_from_pairs(vec![(Term::int(0), valued_right)]);
            }
            assert_eq!(valued_left, valued_right);
            assert_eq!(valued_left.cmp(&valued_right), Ordering::Equal);
            assert_eq!(hash_of(&valued_left), hash_of(&valued_right));
        });
    }

    #[test]
    fn hamt_values_are_stack_safe_through_equality_order_and_hash() {
        small_stack("deep-hamt-value-compare", || {
            let integer = hamt_with_deep_last_value(Term::int(1));
            let equal = hamt_with_deep_last_value(Term::int(1));
            let float = hamt_with_deep_last_value(Term::float(1.0));
            let mismatch = hamt_with_deep_last_value(Term::int(2));

            assert!(matches!(integer.view(), ReprView::HamtMap(_)));
            assert_eq!(integer, equal);
            assert_eq!(integer.cmp(&equal), Ordering::Equal);
            assert_eq!(hash_of(&integer), hash_of(&equal));
            assert_eq!(integer.cmp(&mismatch), Ordering::Less);
            assert_ne!(integer, mismatch);
            assert!(integer.cmp_equiv_eq(&float));
            assert_eq!(integer.cmp_arith(&float), Ordering::Equal);
            assert_eq!(integer.cmp(&float), Ordering::Less);
        });
    }

    #[cfg(all(not(feature = "safe-cons-box"), feature = "unsafe-arena"))]
    #[test]
    fn shared_deep_subterms_are_compared_and_hashed_per_occurrence() {
        small_stack("shared-deep-subterm-compare", || {
            let shared = nested_tuple(Term::int(7), COMPOSITE_DEEP);
            let left = Term::tuple(vec![shared.clone(), shared.clone()]);
            let right = Term::tuple(vec![
                nested_tuple(Term::int(7), COMPOSITE_DEEP),
                nested_tuple(Term::int(7), COMPOSITE_DEEP),
            ]);

            assert_eq!(left, right);
            assert_eq!(left.cmp(&right), Ordering::Equal);
            assert_eq!(hash_of(&left), hash_of(&right));
        });
    }

    #[test]
    fn fun_env_and_native_record_fields_are_stack_safe_at_depth() {
        small_stack("deep-fun-record-compare", || {
            let mut left_fun = Term::int(0);
            let mut right_fun = Term::int(0);
            let mut left_record = Term::int(0);
            let mut right_record = Term::int(0);
            for _ in 0..COMPOSITE_DEEP {
                left_fun = wrapping_fun(left_fun);
                right_fun = wrapping_fun(right_fun);
                left_record = wrapping_record(left_record);
                right_record = wrapping_record(right_record);
            }
            assert_eq!(left_fun, right_fun);
            assert_eq!(left_fun.cmp(&right_fun), Ordering::Equal);
            assert_eq!(hash_of(&left_fun), hash_of(&right_fun));
            assert_eq!(left_record, right_record);
            assert_eq!(left_record.cmp(&right_record), Ordering::Equal);
            assert_eq!(hash_of(&left_record), hash_of(&right_record));
        });
    }

    #[test]
    fn hash_set_accepts_and_finds_a_deep_term() {
        small_stack("deep-hash-set", || {
            let stored = nested_tuple(Term::int(42), DEEP);
            let query = nested_tuple(Term::int(42), DEEP);
            let mut set = HashSet::new();
            set.insert(stored);
            assert!(set.contains(&query));
        });
    }

    #[test]
    fn flat_and_hamt_maps_have_equal_comparison_and_hash_streams() {
        small_stack("deep-flat-hamt-parity", || {
            let large_pairs: Vec<_> = (0..=32)
                .map(|key| (Term::int(key), Term::int(key)))
                .collect();
            let large = Term::map_from_pairs(large_pairs);
            let hamt = large
                .hamt_map_without(&Term::int(32))
                .expect("large map stays a HAMT after removal");

            let flat_pairs: Vec<_> = (0..32)
                .map(|key| (Term::int(key), Term::int(key)))
                .collect();
            let flat = Term::map_from_pairs(flat_pairs);

            assert!(matches!(hamt.view(), ReprView::HamtMap(_)));
            assert!(matches!(flat.view(), ReprView::Map(_)));
            assert_eq!(hamt, flat);
            assert_eq!(hamt.cmp(&flat), Ordering::Equal);
            assert_eq!(hash_of(&hamt), hash_of(&flat));
        });
    }
}

// ---------------------------------------------------------------------------
// Clone
// ---------------------------------------------------------------------------

impl Clone for Term {
    fn clone(&self) -> Self {
        // Delegate to the tagged kernel: an immediate clones as a word copy
        // (the fib lever -- no allocation, no drop glue). The arena runtime
        // acquires another shallow Rc/Arc or arena owner; independently-owned
        // configurations structurally copy arbitrary compound depth through an
        // explicit worklist. See `tagged::clone_word`.
        Term(tagged::clone_word(self.0), PhantomData)
    }
}

// ---------------------------------------------------------------------------
// Comparison helpers
// ---------------------------------------------------------------------------

/// Returns the NUMERIC ordering of an `i64` integer versus a finite float,
/// matching OTP arithmetic number comparison with no precision loss.
///
/// The caller is responsible for applying the BEAM type tie-break (integer <
/// float on `Ordering::Equal`) when using this for `Ord` purposes.
///
/// OTP source: `erts/emulator/beam/utils.c`, `compare_terms`, SMALL_FLOAT /
/// FLOAT_SMALL cases (~lines 2392-2445). OTP converts the float to a bignum
/// via `double_to_big` then does `big_comp` when the float is outside the
/// lossless i64 range, ensuring exact integer vs. float comparison without
/// precision loss. DREAM mirrors this by using bigint arithmetic for the
/// exact path and keeping the lossy fast-path only for the losslessly
/// representable range.
fn compare_i64_to_float(n: i64, f: f64) -> Ordering {
    // Defensive: if f is not finite, fall back to the lossy path.
    // Erlang floats are always finite; NaN / inf can only appear through
    // arithmetic overflow or explicit construction. The lossy path is
    // deterministic and consistent with compare_floats for those edge cases.
    if !f.is_finite() {
        return compare_floats(n as f64, f);
    }
    // Fast path: integers in [-2^53, 2^53] are exactly representable as f64,
    // so the cast is lossless and we can compare directly.
    if n.unsigned_abs() <= (1u64 << 53) {
        return compare_floats(n as f64, f);
    }
    // Exact path: compare against the float decomposed into a SIGNED
    // big integer scaled by a power of two (no precision loss).
    let n_big = NumBigInt::from(n);
    compare_bigint_to_finite_float_exact(&n_big, f)
}

/// Exact comparison of a `NumBigInt` against a FINITE `f64`, with no precision
/// loss. Decomposes the float into `sign * mantissa * 2^exp` (all integers)
/// and compares against `n` using big-integer arithmetic, mirroring OTP's
/// `double_to_big` + `big_comp`.
///
/// Returns the pure NUMERIC ordering (no `Int < Float` tie-break); the caller
/// applies the BEAM tie-break on `Equal`.
///
/// The float's sign is folded into a SIGNED magnitude before the comparison,
/// so negative-vs-negative and the zero-crossing cases fall out of a single
/// `NumBigInt::cmp` with no manual sign juggling. (An earlier version compared
/// the signed `n` against the unsigned float magnitude and then tried to
/// recover the sign by hand; that mis-ordered negative integers against
/// negative floats in the exact range, e.g. `-(2^64)-1` vs `float(-(2^64))`.)
fn compare_bigint_to_finite_float_exact(n: &NumBigInt, f: f64) -> Ordering {
    debug_assert!(f.is_finite());
    let bits = f.to_bits();
    let negative = (bits >> 63) != 0;
    let raw_exp = ((bits >> 52) & 0x7ff) as i32;
    // Reconstruct mantissa: for normal numbers add the implicit leading 1.
    // For subnormals (raw_exp == 0) there is no implicit bit; shift left by 1
    // per the IEEE 754 subnormal encoding. exp is adjusted accordingly.
    let mantissa: u64 = if raw_exp == 0 {
        (bits & 0x000F_FFFF_FFFF_FFFF) << 1
    } else {
        (bits & 0x000F_FFFF_FFFF_FFFF) | 0x0010_0000_0000_0000
    };
    // exp: the IEEE 754 biased exponent encodes (actual_exp + 1023). The 52
    // mantissa bits already contribute as integer*2^-52, so the effective
    // exponent offset is 1023 + 52 = 1075.
    let exp: i32 = raw_exp - 1075;

    // Signed magnitude of the float as a big integer. When mantissa == 0 the
    // value is +/-0.0; both compare as the integer 0 (sign is irrelevant).
    let mag = NumBigInt::from(mantissa);
    let signed_mag = if negative { -mag } else { mag };

    // float_value = signed_mag * 2^exp.
    //   exp >= 0: float_int = signed_mag << exp; compare n vs float_int.
    //   exp <  0: scale n up by 2^(-exp) instead (both sides exact integers),
    //             compare n * 2^(-exp) vs signed_mag.
    if exp >= 0 {
        let float_int = signed_mag << (exp as usize);
        n.cmp(&float_int)
    } else {
        let n_scaled = n << ((-exp) as usize);
        n_scaled.cmp(&signed_mag)
    }
}

/// Returns the NUMERIC ordering of a `NumBigInt` integer versus a finite float,
/// matching OTP arithmetic number comparison with no precision loss.
///
/// The caller is responsible for applying the BEAM type tie-break (integer <
/// float on `Ordering::Equal`) when using this for `Ord` purposes.
///
/// OTP source: `erts/emulator/beam/utils.c`, `compare_terms`, BIG_FLOAT /
/// FLOAT_BIG cases (~lines 2392-2445). Same double_to_big + big_comp strategy
/// as for the SMALL_FLOAT case; DREAM mirrors it by using exact bigint arithmetic
/// for numbers outside the lossless f64 range.
fn compare_bigint_to_float(n: &NumBigInt, f: f64) -> Ordering {
    // Defensive: non-finite f falls back to lossy path.
    if !f.is_finite() {
        let n_f = n.to_f64().unwrap_or(if *n < NumBigInt::ZERO {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
        return compare_floats(n_f, f);
    }
    // Fast path: if n fits in i64 with |n| <= 2^53, delegate to compare_i64_to_float.
    if let Some(i) = n.to_i64()
        && i.unsigned_abs() <= (1u64 << 53)
    {
        return compare_i64_to_float(i, f);
    }
    // Exact path: compare against the float as a signed scaled big integer.
    compare_bigint_to_finite_float_exact(n, f)
}

/// Total comparison on `f64`, extending IEEE 754 partial order to a total order.
///
/// OTP's `erts_float_comp` (`erl_utils.h` line 187) is
/// `(x < y) ? -1 : ((x == y) ? 0 : 1)`, which is non-total on NaN (both
/// `x < y` and `x == y` are false when either operand is NaN, so the result
/// is always `1`, making NaN "greater" than everything but not consistently
/// ordered against itself). DREAM symmetrizes this by treating two NaN values
/// as Equal. This is a sound-Rust-Ord choice, not a claim about OTP's
/// behaviour.
///
/// NaN-to-NaN: `Equal` (both comparisons in `partial_cmp` return `None` iff
/// NaN is involved; we break the tie deterministically).
/// NaN vs non-NaN: NaN is `Greater` (consistent with `erts_float_comp`'s
/// implicit "not less, not equal => 1" for NaN operands).
fn compare_floats(a: f64, b: f64) -> Ordering {
    match a.partial_cmp(&b) {
        Some(ord) => ord,
        None => {
            // At least one is NaN. DREAM imposes a deterministic total order:
            // NaN > all non-NaN; NaN == NaN. This is consistent with
            // erts_float_comp's implicit behavior and makes Ord total.
            match (a.is_nan(), b.is_nan()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => unreachable!(),
            }
        }
    }
}

/// Float-to-float comparison for `Term::cmp`, consistent with `Eq`.
///
/// Transforms the raw bits with OTP's `erts_float_exact_sortable` mapping:
/// negative encodings are complemented and non-negative encodings have their
/// sign bit flipped. Unsigned comparison of the transformed values preserves
/// numeric order while distinguishing every bit pattern, notably ordering
/// `-0.0 < +0.0`.
///
/// OTP source: `erts/emulator/beam/erl_utils.h`
/// `erts_float_exact_sortable`; the same transform is used by the exact float
/// arm in `utils.c::erts_cmp_compound`. This is also required to keep `Ord`
/// consistent with bit-exact float [`Eq`].
fn compare_float_terms(a: f64, b: f64) -> Ordering {
    #[inline]
    fn exact_sortable(value: f64) -> u64 {
        const SIGN_BIT: u64 = 1 << 63;
        let bits = value.to_bits();
        if bits & SIGN_BIT != 0 {
            !bits
        } else {
            bits ^ SIGN_BIT
        }
    }

    exact_sortable(a).cmp(&exact_sortable(b))
}

/// Ref comparison: node sysname, then creation, then id words high-to-low.
///
/// OTP source: `erts/emulator/beam/utils.c` lines 2262-2287 (`ref_common` label).
///
/// The algorithm (from OTP):
///
/// 1. `CMP_NODES(anode, bnode)` (lines 1714-1723): the node operands are
///    `ErlNode*` *entries* keyed by `(sysname, creation)`. When the entries
///    differ it compares sysname first, then -- for the same sysname -- the
///    `creation`:
///
/// ```c
/// if ((AN)->sysname != (BN)->sysname)
///     RETURN_NEQ(erts_cmp_atoms((AN)->sysname, (BN)->sysname));
/// RETURN_NEQ(((AN)->creation < (BN)->creation) ? -1 : 1);
/// ```
///
///    So two refs that name the SAME node but come from different incarnations
///    (different creation) are NOT equal, and order by creation. Verified live
///    against OTP 29.0.5: two `NEWER_REFERENCE_EXT` refs with identical node
///    atom + id words but creation 1 vs 2 give `R1 =:= R2 -> false`, `R1 < R2`
///    (they even print identically as `#Ref<...>`).
/// 2. Length-normalize: strip trailing zero words from the longer ref until
///    lengths match (a ref with trailing zeros compares equal to a shorter ref
///    with the same non-zero prefix).
/// 3. Compare words from highest index down to 0 (high-to-low), lines 2284-2286:
///
/// ```c
/// for (i = (Sint) alen - 1; i >= 0; i--)
///   if (anum[i] != bnum[i])
///     RETURN_NEQ(anum[i] < bnum[i] ? -1 : 1);
/// ```
///
/// # Why comparing `creation` is correct across identity provenance
///
/// `creation` is compared as a full tier (after sysname, before ids), matching
/// `CMP_NODES`. This distinguishes foreign refs from different incarnations of
/// the same node NAME -- the latent cross-node ref-identity collision a node
/// restart/reconnect (which bumps creation) would otherwise cause.
///
/// Internal refs instead retain their source `VmIdentityDomain`. Two refs from
/// that same identity space compare their normalized words directly, so an
/// atomic node/creation lifecycle transition cannot change their relationship.
/// External refs retain their exact source-node incarnation and therefore use
/// the node/creation tier. VM-bound decode classifies an exact-current local
/// wire value as Internal; it does not recursively rewrite a canonical
/// creation-zero storage value.
fn compare_refs(a: &Ref, b: &Ref) -> Ordering {
    a.cmp(b)
}

/// Port comparison: node atom, node creation, then id.
///
/// OTP source: `erts/emulator/beam/utils.c` lines 2219-2238
/// (`_TAG_HEADER_EXTERNAL_PORT` case). For external ports:
///   1. `CMP_NODES(anode, bnode)` -- compare node sysname, then creation for
///      distinct node-table entries with the same sysname (lines 1714-1723).
///   2. Compare `port_number` (the id) -- lines 2230-2234.
///
/// DREAM stores local and external ports in one canonical identity shape.
/// Local ports carry the local-encoding creation while external ports retain
/// their originating creation, so comparing `(node, creation)` reproduces the
/// node-table identity that OTP compares by pointer before the port id.
fn compare_ports(a: &Port, b: &Port) -> Ordering {
    a.cmp(b)
}

/// Pid comparison: serial, id (number), node atom, then node creation.
///
/// OTP source: `erts/emulator/beam/utils.c` lines 1804-1810 (`pid_common` label):
///   ```c
///   if (a_pid_ser != b_pid_ser)
///       RETURN_NEQ(a_pid_ser < b_pid_ser ? -1 : 1);   // line 1805-1806
///   if (a_pid_num != b_pid_num)
///       RETURN_NEQ(a_pid_num < b_pid_num ? -1 : 1);   // line 1807-1808
///   CMP_NODES(anode, bnode);                           // line 1809
///   ```
///
/// `CMP_NODES` compares the node-table identity: sysname first, then creation
/// when two entries have the same sysname. DREAM's canonical PID carries both
/// fields for local and external shapes, so the final two tiers reproduce that
/// comparison without needing OTP's internal/external representation split.
fn compare_pids(a: &Pid, b: &Pid) -> Ordering {
    a.cmp(b)
}

fn term_order_is_stable(root: &Term) -> bool {
    let mut pending = SmallVec::<[&Term; 16]>::new();
    pending.push(root);

    while let Some(term) = pending.pop() {
        match term.view() {
            ReprView::Ref(reference) if reference.is_internal() => return false,
            ReprView::Pid(pid) if pid.is_internal() => return false,
            ReprView::Port(port) if port.is_internal() => return false,
            ReprView::Fun(fun) => pending.extend(fun.env.iter()),
            ReprView::Tuple(elements) => pending.extend(elements),
            ReprView::Map(map) => {
                for (key, value) in map {
                    pending.push(key);
                    pending.push(value);
                }
            }
            ReprView::HamtMap(map) => {
                for (key, value) in map {
                    pending.push(key);
                    pending.push(value);
                }
            }
            ReprView::Cons(head, tail) => {
                pending.push(head);
                pending.push(tail);
            }
            ReprView::NativeRecord(record) => {
                pending.extend(record.fields.iter().map(|(_, value)| value));
            }
            _ => {}
        }
    }

    true
}

/// Binary comparison (placeholder for v0.1).
///
/// OTP compares byte-by-byte up to `min(len1, len2)`, then length.
/// From `erts/emulator/beam/utils.c` `compare_terms` for binaries:
/// `compare_bits` (byte-by-byte up to `min(len1, len2)`), then
/// length comparison (lines 2322-2335).
fn compare_binaries(a: &[u8], b: &[u8]) -> Ordering {
    let min_len = a.len().min(b.len());
    a[..min_len]
        .cmp(&b[..min_len])
        .then_with(|| a.len().cmp(&b.len()))
}

// ---------------------------------------------------------------------------
// From impls: primitive Rust types -> Term
// ---------------------------------------------------------------------------

impl From<i64> for Term {
    /// Construct an integer `Term` from an `i64`. Zero-cost.
    fn from(n: i64) -> Self {
        Term::int(n)
    }
}

impl From<NumBigInt> for Term {
    /// Construct an integer `Term` from a `num_bigint::BigInt`, demoting to
    /// `Int(i64)` when the value fits. Goes through `Term::bigint` to enforce
    /// the "Repr::BigInt only holds values outside i64 range" invariant that
    /// Ord/Eq consistency depends on.
    fn from(n: NumBigInt) -> Self {
        Term::bigint(n)
    }
}

impl From<i32> for Term {
    /// Construct an integer `Term` from an `i32`. Widens to `i64`. Zero-cost.
    fn from(n: i32) -> Self {
        Term::int(i64::from(n))
    }
}

impl From<u32> for Term {
    /// Construct an integer `Term` from a `u32`. Widens to `i64`. Zero-cost.
    fn from(n: u32) -> Self {
        Term::int(i64::from(n))
    }
}

impl From<f64> for Term {
    /// Construct a float `Term` from an `f64`. Zero-cost.
    fn from(v: f64) -> Self {
        Term::float(v)
    }
}

impl From<AtomIndex> for Term {
    /// Construct an immediate atom `Term` from an `AtomIndex`, re-canonicalizing
    /// its index through the process-global registry (see [`Term::atom_indexed`]).
    fn from(a: AtomIndex) -> Self {
        Term::from_raw_word(tagged::atom_encode(
            crate::atom_registry::intern_atom(a.atom()).index(),
        ))
    }
}

impl From<Pid> for Term {
    /// Construct a pid `Term` from a `Pid`.
    fn from(p: Pid) -> Self {
        Term::from_boxed(Boxed::Pid(p))
    }
}

impl From<Ref> for Term {
    /// Construct a ref `Term` from a `Ref`.
    fn from(r: Ref) -> Self {
        Term::from_boxed(Boxed::Ref(r))
    }
}

impl From<Port> for Term {
    /// Construct a port `Term` from a `Port`.
    fn from(p: Port) -> Self {
        Term::from_boxed(Boxed::Port(p))
    }
}

// ---------------------------------------------------------------------------
// TryFrom impls: Term -> primitive Rust types
// ---------------------------------------------------------------------------

/// Errors when extracting a typed value out of a `Term`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermExtractError {
    /// The `Term` variant did not match the expected type.
    WrongType {
        /// What the caller expected.
        expected: &'static str,
    },
}

impl std::fmt::Display for TermExtractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WrongType { expected } => write!(f, "expected {expected}"),
        }
    }
}

impl std::error::Error for TermExtractError {}

impl TryFrom<Term> for i64 {
    type Error = TermExtractError;

    fn try_from(t: Term) -> Result<Self, Self::Error> {
        match t.into_repr_owned() {
            crate::ReprOwned::Int(n) => Ok(n),
            _ => Err(TermExtractError::WrongType { expected: "Int" }),
        }
    }
}

impl TryFrom<Term> for f64 {
    type Error = TermExtractError;

    fn try_from(t: Term) -> Result<Self, Self::Error> {
        match t.into_repr_owned() {
            crate::ReprOwned::Float(v) => Ok(v),
            _ => Err(TermExtractError::WrongType { expected: "Float" }),
        }
    }
}

// The TryFrom<Term> conversions below use `std::mem::replace` to
// extract the inner Repr because `Term` has a manual Drop impl
// (forbids the implicit partial-move that `match t.0` would otherwise
// allow). `Nil` is the sentinel here -- the original Term then drops
// as a no-op via the Drop's fast path.

impl TryFrom<Term> for AtomIndex {
    type Error = TermExtractError;

    fn try_from(t: Term) -> Result<Self, Self::Error> {
        match t.into_repr_owned() {
            crate::ReprOwned::Atom(a) => Ok(a),
            _ => Err(TermExtractError::WrongType { expected: "Atom" }),
        }
    }
}

impl TryFrom<Term> for Pid {
    type Error = TermExtractError;

    fn try_from(t: Term) -> Result<Self, Self::Error> {
        match t.into_repr_owned() {
            crate::ReprOwned::Pid(p) => Ok(p),
            _ => Err(TermExtractError::WrongType { expected: "Pid" }),
        }
    }
}

impl TryFrom<Term> for Ref {
    type Error = TermExtractError;

    fn try_from(t: Term) -> Result<Self, Self::Error> {
        match t.into_repr_owned() {
            crate::ReprOwned::Ref(r) => Ok(r),
            _ => Err(TermExtractError::WrongType { expected: "Ref" }),
        }
    }
}

impl TryFrom<Term> for Port {
    type Error = TermExtractError;

    fn try_from(t: Term) -> Result<Self, Self::Error> {
        match t.into_repr_owned() {
            crate::ReprOwned::Port(p) => Ok(p),
            _ => Err(TermExtractError::WrongType { expected: "Port" }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    use super::*;
    use crate::atom_index::AtomIndex;

    struct CountedBinaryOwner {
        bytes: Box<[u8]>,
        drops: Arc<AtomicUsize>,
        reference: Ref,
    }

    impl CountedBinaryOwner {
        fn new(bytes: Vec<u8>, drops: Arc<AtomicUsize>) -> Self {
            Self {
                bytes: bytes.into_boxed_slice(),
                drops,
                reference: Ref::external(
                    erly_symbols::Ref::new(
                        erly_symbols::Atom::known("nonode@nohost"),
                        0,
                        &[17, 0, 0],
                    )
                    .expect("test reference"),
                ),
            }
        }
    }

    impl crate::NativeResourceAllocationManifest for CountedBinaryOwner {
        fn reference(&self) -> &Ref {
            &self.reference
        }

        fn value_type_id(&self) -> std::any::TypeId {
            std::any::TypeId::of::<Self>()
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    impl Drop for CountedBinaryOwner {
        fn drop(&mut self) {
            self.drops.fetch_add(1, AtomicOrdering::SeqCst);
        }
    }

    fn native_resource_binary(owner: Arc<CountedBinaryOwner>) -> Term {
        let allocation = crate::NativeResourceAllocationLease::from_manifest(owner);
        let lease = crate::NativeResourceBinaryLease::from_selector(allocation, |manifest| {
            &manifest
                .as_any()
                .downcast_ref::<CountedBinaryOwner>()
                .expect("test native allocation")
                .bytes
        });
        Term::native_resource_binary(lease)
    }

    fn native_resource_binary_owner(term: &Term) -> Option<&CountedBinaryOwner> {
        term.native_resource_binary_lease()?
            .recover_manifest::<CountedBinaryOwner>()
    }

    // Helper: make an AtomIndex from a string atom, zeroed packed bits.
    fn atom_idx(s: &str) -> AtomIndex {
        AtomIndex::pack(s.parse().expect("valid atom"), 0, 0)
    }

    fn int(n: i64) -> Term {
        Term::from(n)
    }

    fn float(v: f64) -> Term {
        Term::from(v)
    }

    fn atom(s: &str) -> Term {
        Term::from(atom_idx(s))
    }

    fn nil() -> Term {
        Term::nil()
    }

    fn tuple(elems: Vec<Term>) -> Term {
        Term::from_boxed(Boxed::Tuple(elems.into()))
    }

    fn cons(head: Term, tail: Term) -> Term {
        Term::cons(head, tail)
    }

    fn make_pid(node: &str, id: u32, serial: u32, creation: u32) -> Term {
        let node_atom = node.parse::<erly_symbols::Atom>().expect("valid atom");
        let inner = erly_symbols::Pid::new(node_atom, id, serial, creation);
        Term::from(crate::Pid::external(inner))
    }

    fn make_ref(node: &str, creation: u32, ids: &[u32]) -> Term {
        let node_atom = node.parse::<erly_symbols::Atom>().expect("valid atom");
        let inner = erly_symbols::Ref::new(node_atom, creation, ids).expect("valid ref");
        Term::from(crate::Ref::external(inner))
    }

    fn make_port(node: &str, id: u64, creation: u32) -> Term {
        let node_atom = node.parse::<erly_symbols::Atom>().expect("valid atom");
        let inner = erly_symbols::Port::new(node_atom, id, creation);
        Term::from(crate::Port::external(inner))
    }

    #[test]
    fn is_tuple_record_matches_first_element_tag() {
        let rec = tuple(vec![atom("foo"), int(1), int(2)]);

        assert!(rec.is_tuple_record(&atom("foo")));
        assert!(!rec.is_tuple_record(&atom("bar")));
        assert!(!tuple(vec![]).is_tuple_record(&atom("foo")));
        assert!(!atom("foo").is_tuple_record(&atom("foo")));
    }

    #[test]
    fn is_tuple_record_with_arity_requires_exact_size() {
        let rec = tuple(vec![atom("foo"), int(1), int(2)]);

        assert!(rec.is_tuple_record_with_arity(&atom("foo"), 3));
        assert!(!rec.is_tuple_record_with_arity(&atom("foo"), 2));
        assert!(!rec.is_tuple_record_with_arity(&atom("bar"), 3));
    }

    #[test]
    fn is_tuple_record_with_arity_rejects_negative_size() {
        let rec = tuple(vec![atom("foo")]);

        assert!(!rec.is_tuple_record_with_arity(&atom("foo"), -1));
    }

    // ------------------------------------------------------------------
    // Reflexivity: t == t and t.cmp(t) == Equal
    // ------------------------------------------------------------------

    #[test]
    fn int_is_reflexive() {
        let t = int(42);
        assert_eq!(t, t.clone());
        assert_eq!(t.cmp(&t.clone()), Ordering::Equal);
    }

    #[test]
    fn float_is_reflexive() {
        let t = float(1.234_567_89);
        assert_eq!(t, t.clone());
        assert_eq!(t.cmp(&t.clone()), Ordering::Equal);
    }

    #[test]
    fn atom_is_reflexive() {
        let t = atom("hello");
        assert_eq!(t, t.clone());
        assert_eq!(t.cmp(&t.clone()), Ordering::Equal);
    }

    #[test]
    fn nil_is_reflexive() {
        let t = nil();
        assert_eq!(t, t.clone());
        assert_eq!(t.cmp(&t.clone()), Ordering::Equal);
    }

    #[test]
    fn tuple_is_reflexive() {
        let t = tuple(vec![int(1), atom("ok")]);
        assert_eq!(t, t.clone());
        assert_eq!(t.cmp(&t.clone()), Ordering::Equal);
    }

    // ------------------------------------------------------------------
    // Antisymmetry: a <= b and b <= a implies a == b
    // ------------------------------------------------------------------

    #[test]
    fn antisymmetry_ints() {
        let a = int(1);
        let b = int(1);
        assert!(a <= b);
        assert!(b <= a);
        assert_eq!(a, b);
    }

    #[test]
    fn antisymmetry_different_ints() {
        let a = int(1);
        let b = int(2);
        assert!(a < b);
        assert!(b > a);
    }

    // ------------------------------------------------------------------
    // Transitivity: a <= b and b <= c implies a <= c
    // ------------------------------------------------------------------

    #[test]
    fn transitivity_ints() {
        let a = int(1);
        let b = int(2);
        let c = int(3);
        assert!(a < b);
        assert!(b < c);
        assert!(a < c);
    }

    #[test]
    fn transitivity_cross_type() {
        // number < atom < nil
        let n = int(42);
        let a = atom("foo");
        let nl = nil();
        assert!(n < a, "number < atom");
        assert!(a < nl, "atom < nil");
        assert!(n < nl, "number < nil (transitivity)");
    }

    // ------------------------------------------------------------------
    // BEAM cross-type ordering
    // ------------------------------------------------------------------

    #[test]
    fn beam_ordering_number_lt_atom() {
        assert!(int(999) < atom("a"));
        assert!(float(1.5) < atom("a"));
    }

    #[test]
    fn beam_ordering_atom_lt_nil() {
        assert!(atom("z") < nil());
    }

    #[test]
    fn beam_ordering_nil_lt_cons() {
        assert!(nil() < cons(int(1), nil()));
    }

    #[test]
    fn beam_ordering_tuple_lt_nil() {
        assert!(tuple(vec![]) < nil());
    }

    #[test]
    fn beam_ordering_number_lt_tuple() {
        assert!(int(0) < tuple(vec![]));
    }

    // ------------------------------------------------------------------
    // Integer vs float (same rank, numeric comparison)
    //
    // Eq: =:= semantics -- Int never equals Float.
    // Ord: numeric comparison first; on numeric tie, Int < Float (DREAM
    //      deterministic tie-break to make Ord total).
    //
    // OTP source: erl_utils.h line 187 (erts_float_comp),
    // utils.c lines 2366-2391 (SMALL_FLOAT case).
    // ------------------------------------------------------------------

    #[test]
    fn int_and_float_same_numeric_value_ord_int_lt_float() {
        // On numeric tie, DREAM's Int < Float tie-break kicks in.
        assert_eq!(int(1).cmp(&float(1.0)), Ordering::Less);
        assert_eq!(float(1.0).cmp(&int(1)), Ordering::Greater);
    }

    #[test]
    fn int_and_float_same_numeric_value_not_eq() {
        // =:= semantics: Int and Float are never equal, even when numerically
        // equal. BEAM's loose `==` is a separate BIF-level operation.
        assert_ne!(int(1), float(1.0));
        assert_ne!(float(1.0), int(1));
    }

    #[test]
    fn int_and_float_zero_not_eq() {
        // Int(0) and Float(0.0) are NOT equal under =:= .
        assert_ne!(int(0), float(0.0));
        assert_ne!(float(0.0), int(0));
    }

    #[test]
    fn float_negative_zero_not_eq_positive_zero() {
        // Float(-0.0) and Float(0.0) have different bit patterns;
        // under =:= (bit-exact float equality) they are NOT equal.
        assert_ne!(float(-0.0_f64), float(0.0_f64));
    }

    #[test]
    fn float_negative_zero_ord_is_total() {
        // Float(+0.0) and Float(-0.0) differ in bit pattern
        // (0x0 vs 0x8000_0000_0000_0000). Under =:= Eq they are NOT equal.
        // Ord must also be non-Equal (contract: cmp == Equal iff == true).
        // compare_float_terms applies OTP's erts_float_exact_sortable mapping
        // when IEEE 754 comparison returns Equal for +/-0.0.
        let pos = float(0.0_f64);
        let neg = float(-0.0_f64);
        let cmp = pos.cmp(&neg);
        assert_ne!(
            cmp,
            Ordering::Equal,
            "Float(+0.0) and Float(-0.0) must not be Ord-Equal"
        );
        // Antisymmetry: reverse must be the mirror.
        assert_eq!(neg.cmp(&pos), cmp.reverse());
        // OTP exact order: the sortable-bit transform places negative zero
        // before positive zero (erl_utils.h::erts_float_exact_sortable).
        assert_eq!(
            cmp,
            Ordering::Greater,
            "Float(-0.0) < Float(0.0) in OTP exact term order"
        );
    }

    #[test]
    fn signed_zero_map_keys_are_distinct_and_to_list_ordered_like_otp() {
        // Pinned OTP 29.0.5:
        // maps:to_list(#{-0.0 => neg, 0.0 => pos})
        //   -> [{-0.0,neg},{0.0,pos}]
        // `erts_internal:cmp_term(-0.0, 0.0) -> -1`.
        let map = Term::map_from_pairs(vec![(float(0.0), atom("pos")), (float(-0.0), atom("neg"))]);
        let ReprView::Map(pairs) = map.view() else {
            panic!("two-entry map must use the flat representation");
        };
        assert_eq!(pairs.len(), 2, "signed zero keys are exact-distinct");
        assert_eq!(pairs.as_slice()[0].0, float(-0.0));
        assert_eq!(pairs.as_slice()[0].1, atom("neg"));
        assert_eq!(pairs.as_slice()[1].0, float(0.0));
        assert_eq!(pairs.as_slice()[1].1, atom("pos"));
    }

    // Cross-type number ordering splits by comparator, so each fact is
    // asserted on the operator it belongs to.
    //
    // Pinned OTP 29.0.5:
    //   0.5 < 1                          -> true   (arithmetic, `<`)
    //   erts_internal:cmp_term(0.5, 1)   -> 1      (exact: float AFTER int)
    //   1 < 1.5                          -> true   (arithmetic, `<`)
    //   erts_internal:cmp_term(1, 1.5)   -> -1     (exact: int BEFORE float)
    #[test]
    fn float_lt_int_numerically_larger() {
        assert_eq!(
            float(0.5).cmp_arith(&int(1)),
            Ordering::Less,
            "0.5 < 1 arithmetically"
        );
        assert_eq!(
            float(0.5).cmp(&int(1)),
            Ordering::Greater,
            "exact order sorts every float after every integer"
        );
    }

    #[test]
    fn int_lt_float_numerically_larger() {
        assert_eq!(int(1).cmp_arith(&float(1.5)), Ordering::Less);
        // Exact agrees here only because the type order happens to match.
        assert_eq!(int(1).cmp(&float(1.5)), Ordering::Less);
    }

    // ------------------------------------------------------------------
    // Atom lexicographic ordering (standalone `<`/`>` on atoms)
    //
    // OTP's `erts_cmp_atoms` (`erl_utils.h:193`) uses `ord0` (first 4
    // bytes packed) then byte-by-byte comparison -- this is lexicographic
    // string order, matching BEAM term order.
    //
    // Note: map atom-KEY comparison is different (uses atom-table-index
    // order); see the map-ordering tests for that path.
    // ------------------------------------------------------------------

    #[test]
    fn atoms_order_lexicographically() {
        assert!(atom("a") < atom("b"));
        assert!(atom("aa") < atom("ab"));
        assert!(atom("abc") > atom("ab"));
    }

    // ------------------------------------------------------------------
    // Tuple arity-first ordering
    // ------------------------------------------------------------------

    #[test]
    fn shorter_tuple_lt_longer_tuple() {
        assert!(tuple(vec![int(99)]) < tuple(vec![int(1), int(2)]));
    }

    #[test]
    fn tuples_same_arity_compare_element_wise() {
        assert!(tuple(vec![int(1)]) < tuple(vec![int(2)]));
    }

    // ------------------------------------------------------------------
    // Pid ordering (OTP: serial, then id, then node sysname + creation)
    // erts/emulator/beam/utils.c lines 1804-1810 (pid_common).
    // ------------------------------------------------------------------

    #[test]
    fn pid_ordering_serial_first() {
        // Same node and id, different serial: higher serial is larger.
        let p1 = make_pid("nonode@nohost", 1, 0, 0);
        let p2 = make_pid("nonode@nohost", 1, 1, 0);
        assert!(p1 < p2, "pid with serial=0 < pid with serial=1");
    }

    #[test]
    fn pid_ordering_id_second_when_serial_equal() {
        // Same node and serial, different id: higher id is larger.
        let p1 = make_pid("nonode@nohost", 1, 0, 0);
        let p2 = make_pid("nonode@nohost", 2, 0, 0);
        assert!(p1 < p2, "pid with id=1 < pid with id=2 when serial equal");
    }

    #[test]
    fn pid_ordering_node_third_when_serial_and_id_equal() {
        // Same serial and id, different node: node atom lexicographic order.
        let p1 = make_pid("anode@host", 1, 0, 0);
        let p2 = make_pid("bnode@host", 1, 0, 0);
        assert!(
            p1 < p2,
            "earlier node atom < later node atom when serial+id equal"
        );
    }

    #[test]
    fn pid_ordering_creation_follows_equal_node_name() {
        // Hand-crafted NEW_PID_EXT values decoded by pinned OTP 29.0.5:
        // same node/id/serial, creation 1 vs 2 => =:= false and cmp_term -1.
        let p1 = make_pid("a@b", 7, 0, 1);
        let p2 = make_pid("a@b", 7, 0, 2);
        assert_ne!(p1, p2);
        assert_eq!(p1.cmp(&p2), Ordering::Less);
        assert_eq!(p2.cmp(&p1), Ordering::Greater);
    }

    #[test]
    fn pid_reflexive() {
        let p = make_pid("nonode@nohost", 42, 7, 0);
        assert_eq!(p.cmp(&p.clone()), Ordering::Equal);
    }

    // ------------------------------------------------------------------
    // Ref ordering (OTP: node, then high-to-low words with zero stripping)
    // erts/emulator/beam/utils.c lines 2262-2287 (ref_common).
    // ------------------------------------------------------------------

    #[test]
    fn ref_ordering_high_word_dominates() {
        // [0, 2] vs [1, 1]: high-index word (index 1) is 2 vs 1; first wins.
        let r1 = make_ref("nonode@nohost", 0, &[0, 1]);
        let r2 = make_ref("nonode@nohost", 0, &[0, 2]);
        assert!(r1 < r2, "ref with lower high-word is smaller");
    }

    #[test]
    fn ref_ordering_low_word_tiebreaks() {
        // [1, 1] vs [2, 1]: same high word (1), low-index word (index 0) is 1 vs 2.
        let r1 = make_ref("nonode@nohost", 0, &[1, 1]);
        let r2 = make_ref("nonode@nohost", 0, &[2, 1]);
        assert!(
            r1 < r2,
            "lower-index word is tiebreaker when high words equal"
        );
    }

    #[test]
    fn ref_ordering_trailing_zero_normalization() {
        // [1, 0] should equal [1] after trailing-zero stripping.
        let r1 = make_ref("nonode@nohost", 0, &[1]);
        let r2 = make_ref("nonode@nohost", 0, &[1, 0]);
        assert_eq!(
            r1.cmp(&r2),
            Ordering::Equal,
            "trailing zero stripped; [1] == [1, 0]"
        );
    }

    #[test]
    fn ref_reflexive() {
        let r = make_ref("nonode@nohost", 0, &[1, 2, 3]);
        assert_eq!(r.cmp(&r.clone()), Ordering::Equal);
    }

    // ------------------------------------------------------------------
    // Ref creation participates in comparison (matches OTP CMP_NODES).
    //
    // OTP source: erts/emulator/beam/utils.c CMP_NODES (1714-1723) compares
    // node ErlNode* entries keyed by (sysname, creation); for the same sysname
    // it returns the creation comparison. ref_common (2262-2287) runs CMP_NODES
    // before the id-word loop, so creation dominates the id words.
    //
    // Differential oracle (OTP 29.0.5, hand-crafted NEWER_REFERENCE_EXT refs
    // decoded via binary_to_term):
    //   node "a@b", creation 1, id 7  =:=  node "a@b", creation 2, id 7  -> false
    //   (< -> true; both print identically as #Ref<15558.7>)
    //   node "a@b", creation 2, id 5   >   node "a@b", creation 1, id 9  -> true
    //     (creation dominates the id words)
    //   node "a@b", creation 9         <   node "z@b", creation 1        -> true
    //     (node sysname dominates creation)
    // ------------------------------------------------------------------

    #[test]
    fn ref_creation_distinguishes_same_name_different_incarnation() {
        // The reachable cross-node footgun: two foreign refs naming the SAME
        // node from different incarnations (creation bumped by a restart) with
        // otherwise-identical id words. OTP treats them as distinct; DREAM must
        // too, or a stale-incarnation ref collides with a fresh one.
        let r1 = make_ref("a@b", 1, &[7]);
        let r2 = make_ref("a@b", 2, &[7]);
        assert_ne!(r1, r2, "refs differing only in creation must not be =:= ");
        assert_eq!(
            r1.cmp(&r2),
            Ordering::Less,
            "lower creation orders first (OTP: R1 < R2)"
        );
    }

    #[test]
    fn ref_creation_dominates_id_words() {
        // Creation is compared before the id words (CMP_NODES precedes the id
        // loop in ref_common), so a higher creation outranks a higher id word.
        let higher_creation_lower_id = make_ref("a@b", 2, &[5]);
        let lower_creation_higher_id = make_ref("a@b", 1, &[9]);
        assert_eq!(
            higher_creation_lower_id.cmp(&lower_creation_higher_id),
            Ordering::Greater,
            "creation dominates the id words (OTP oracle)"
        );
    }

    #[test]
    fn ref_node_name_dominates_creation() {
        // Node sysname is CMP_NODES's first discriminator, before creation.
        let a_high_creation = make_ref("a@b", 9, &[1]);
        let z_low_creation = make_ref("z@b", 1, &[1]);
        assert_eq!(
            a_high_creation.cmp(&z_low_creation),
            Ordering::Less,
            "node sysname (a < z) dominates creation (OTP oracle)"
        );
    }

    #[test]
    fn ref_same_creation_stays_equal() {
        // Same node, same creation, same significant ids: equal. Guards against
        // the creation tier accidentally breaking genuinely-equal foreign refs.
        let r1 = make_ref("a@b", 4, &[1, 2, 3]);
        let r2 = make_ref("a@b", 4, &[1, 2, 3]);
        assert_eq!(r1, r2, "identical foreign refs stay =:= ");
        assert_eq!(r1.cmp(&r2), Ordering::Equal);
    }

    #[test]
    fn local_refs_are_creation_zero_so_the_creation_tier_is_a_noop() {
        // This-node refs are canonicalized to creation 0 (mint + dist
        // collect-boundary internalization), so among them the new creation
        // tier never fires and same-node equality/ordering is unchanged. A
        // creation-0 ref and a creation-N ref that DO NOT share a node identity
        // in OTP terms would differ -- but no reachable this-node ref carries a
        // non-zero creation at term-comparison time, so this pins the invariant
        // the fix relies on: local refs compare exactly as they did before.
        let a = make_ref("nonode@nohost", 0, &[1, 2, 3]);
        let b = make_ref("nonode@nohost", 0, &[1, 2, 4]);
        assert!(a < b, "local ref ordering unchanged (id words decide)");
        let c = make_ref("nonode@nohost", 0, &[1, 2, 3]);
        assert_eq!(a, c, "identical local refs stay =:= ");
    }

    #[test]
    fn ref_hash_is_stable_across_creation_changes() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        fn term_hash(t: &Term) -> u64 {
            let mut h = DefaultHasher::new();
            t.hash(&mut h);
            h.finish()
        }
        // Equal refs (same creation) must hash equal (Hash/Eq contract).
        let r1 = make_ref("a@b", 4, &[1, 2, 3]);
        let r2 = make_ref("a@b", 4, &[1, 2, 3]);
        assert_eq!(r1, r2);
        assert_eq!(term_hash(&r1), term_hash(&r2), "equal refs must hash equal");
        // Creation-differing refs are unequal but deliberately collide. An
        // Internal ref follows the VM's creation across distribution restart,
        // so its hash must derive only from the stable numeric words.
        let r3 = make_ref("a@b", 5, &[1, 2, 3]);
        assert_ne!(r1, r3);
        assert_eq!(
            term_hash(&r1),
            term_hash(&r3),
            "reference hashes exclude mutable node incarnation"
        );
    }

    // ------------------------------------------------------------------
    // Port ordering (OTP: node sysname + creation, then id)
    // erts/emulator/beam/utils.c lines 2219-2238 (external port case),
    // lines 1751-1763 (internal port case).
    // ------------------------------------------------------------------

    #[test]
    fn port_ordering_id_determines_order() {
        let p1 = make_port("nonode@nohost", 1, 0);
        let p2 = make_port("nonode@nohost", 2, 0);
        assert!(p1 < p2, "port with lower id is smaller");
    }

    #[test]
    fn port_ordering_creation_follows_equal_node_name() {
        // Hand-crafted NEW_PORT_EXT values decoded by pinned OTP 29.0.5:
        // same node/id, creation 1 vs 2 => =:= false and cmp_term -1.
        let p1 = make_port("a@b", 7, 1);
        let p2 = make_port("a@b", 7, 2);
        assert_ne!(p1, p2);
        assert_eq!(p1.cmp(&p2), Ordering::Less);
        assert_eq!(p2.cmp(&p1), Ordering::Greater);
    }

    #[test]
    fn port_reflexive() {
        let p = make_port("nonode@nohost", 42, 0);
        assert_eq!(p.cmp(&p.clone()), Ordering::Equal);
    }

    // ------------------------------------------------------------------
    // Conversion round-trips
    // ------------------------------------------------------------------

    #[test]
    fn int_roundtrip() {
        let n: i64 = 42;
        let t = Term::from(n);
        let back: i64 = t.try_into().unwrap();
        assert_eq!(back, n);
    }

    #[test]
    fn float_roundtrip() {
        let v: f64 = 1.234_567;
        let t = Term::from(v);
        let back: f64 = t.try_into().unwrap();
        assert!((back - v).abs() < f64::EPSILON);
    }

    #[test]
    fn wrong_type_extraction_is_error() {
        let t = int(1);
        let result: Result<f64, _> = t.try_into();
        assert!(result.is_err());
    }

    // ------------------------------------------------------------------
    // Ref equality: normalised via cmp (trailing-zero stripping)
    // ------------------------------------------------------------------

    #[test]
    fn ref_eq_trailing_zero_normalised() {
        // Ref([1]) and Ref([1, 0]) compare Equal under cmp (trailing zeros
        // stripped). Under Term's Eq they must also be equal: Eq for Ref is
        // defined as cmp == Equal.
        let r1 = make_ref("nonode@nohost", 0, &[1]);
        let r2 = make_ref("nonode@nohost", 0, &[1, 0]);
        assert_eq!(r1, r2, "Ref([1]) == Ref([1,0]) after normalisation");
    }

    #[test]
    fn ref_eq_all_zero_normalised() {
        // Ref([0]) and Ref([0, 0]): both normalise to an empty significant
        // slice (all words are zero). cmp returns Equal; Eq must too.
        let r1 = make_ref("nonode@nohost", 0, &[0]);
        let r2 = make_ref("nonode@nohost", 0, &[0, 0]);
        assert_eq!(
            r1.cmp(&r2),
            Ordering::Equal,
            "Ref([0]) and Ref([0,0]) cmp-equal after zero stripping"
        );
        assert_eq!(r1, r2, "Ref([0]) == Ref([0,0]) under normalised Eq");
    }

    #[test]
    fn ref_different_ids_not_eq() {
        let r1 = make_ref("nonode@nohost", 0, &[1]);
        let r2 = make_ref("nonode@nohost", 0, &[2]);
        assert_ne!(r1, r2);
    }

    // ------------------------------------------------------------------
    // Port equality: canonical node identity includes creation
    // ------------------------------------------------------------------

    #[test]
    fn port_eq_distinguishes_creation() {
        let p1 = make_port("a@b", 1, 1);
        let p2 = make_port("a@b", 1, 2);
        assert_ne!(p1, p2, "Port Eq includes node creation (OTP CMP_NODES)");
    }

    // ------------------------------------------------------------------
    // Pid equality: canonical node identity includes creation
    // ------------------------------------------------------------------

    #[test]
    fn pid_eq_distinguishes_creation() {
        let p1 = make_pid("a@b", 1, 0, 1);
        let p2 = make_pid("a@b", 1, 0, 2);
        assert_ne!(p1, p2, "Pid Eq includes node creation (OTP CMP_NODES)");
    }

    // ------------------------------------------------------------------
    // Hash consistency with Eq
    // ------------------------------------------------------------------

    #[test]
    fn hash_int_and_float_differ() {
        // Int(0) and Float(0.0) are NOT equal under =:=; they have
        // different discriminants and thus different hashes.
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        fn term_hash(t: &Term) -> u64 {
            let mut h = DefaultHasher::new();
            t.hash(&mut h);
            h.finish()
        }
        // Different discriminants (0u8 for Int, 1u8 for Float) ensure
        // different hashes for Int(0) vs Float(0.0).
        let h_int = term_hash(&int(0));
        let h_float = term_hash(&float(0.0));
        assert_ne!(
            h_int, h_float,
            "Int(0) and Float(0.0) must have different hashes (different Eq)"
        );
    }

    #[test]
    fn hash_float_negative_zero_differs_from_positive_zero() {
        // Float(-0.0) != Float(0.0) under Eq; hashes must be allowed to
        // differ (required by the stronger direction of the Hash contract:
        // equal => same hash; here they're unequal so hashes MAY differ).
        // We verify they DO differ (bit patterns differ so to_bits() differs).
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        fn term_hash(t: &Term) -> u64 {
            let mut h = DefaultHasher::new();
            t.hash(&mut h);
            h.finish()
        }
        let h_pos = term_hash(&float(0.0_f64));
        let h_neg = term_hash(&float(-0.0_f64));
        assert_ne!(
            h_pos, h_neg,
            "Float(+0.0) and Float(-0.0) must have different hashes"
        );
    }

    #[test]
    fn hash_equal_refs_same_hash() {
        // Ref([1]) and Ref([1, 0]) are equal under Eq; they must hash equal.
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        fn term_hash(t: &Term) -> u64 {
            let mut h = DefaultHasher::new();
            t.hash(&mut h);
            h.finish()
        }
        let r1 = make_ref("nonode@nohost", 0, &[1]);
        let r2 = make_ref("nonode@nohost", 0, &[1, 0]);
        assert_eq!(
            term_hash(&r1),
            term_hash(&r2),
            "equal Refs (after zero stripping) must hash equal"
        );
    }

    #[test]
    fn pid_and_port_hashes_are_stable_across_creation_changes() {
        use std::collections::hash_map::DefaultHasher;

        fn term_hash(term: &Term) -> u64 {
            let mut hasher = DefaultHasher::new();
            term.hash(&mut hasher);
            hasher.finish()
        }

        let pid1 = make_pid("a@b", 7, 0, 1);
        let pid2 = make_pid("a@b", 7, 0, 2);
        let port1 = make_port("a@b", 7, 1);
        let port2 = make_port("a@b", 7, 2);

        assert_eq!(term_hash(&pid1), term_hash(&pid2));
        assert_eq!(term_hash(&port1), term_hash(&port2));
        assert_eq!(
            term_hash(&Term::tuple(vec![pid1, port1])),
            term_hash(&Term::tuple(vec![pid2, port2])),
            "compound hashing keeps child identity hashes stable across restart"
        );
    }

    // ------------------------------------------------------------------
    // Term::NON_VALUE sentinel
    // ------------------------------------------------------------------

    #[test]
    fn non_value_is_non_value() {
        assert!(Term::NON_VALUE.is_non_value());
    }

    #[test]
    fn non_value_distinct_from_int_zero() {
        assert!(!Term::from(0i64).is_non_value());
        assert_ne!(Term::NON_VALUE, Term::from(0i64));
    }

    #[test]
    fn non_value_distinct_from_nil() {
        assert!(!nil().is_non_value());
        assert_ne!(Term::NON_VALUE, nil());
    }

    #[test]
    fn non_value_distinct_from_false_atom() {
        // The Erlang atom `false` is a valid term; NON_VALUE must not equal it.
        let false_atom = atom("false");
        assert!(!false_atom.is_non_value());
        assert_ne!(Term::NON_VALUE, false_atom);
    }

    #[test]
    fn non_value_equals_itself() {
        // Needed for dispatch-loop `result == Term::NON_VALUE` checks.
        assert_eq!(Term::NON_VALUE, Term::NON_VALUE);
    }

    #[test]
    fn term_atom_constructor_creates_valid_atom() {
        let a: erly_symbols::Atom = "rust_panic".parse().expect("valid atom");
        let t = Term::atom(a.clone());
        assert!(!t.is_non_value());
        // The term should compare equal to another atom with the same name.
        let t2 = Term::atom(a);
        assert_eq!(t, t2);
    }

    // ------------------------------------------------------------------
    // BEAM term ordering across mixed types (number vs atom vs ref vs pid
    // vs tuple vs map vs ...) is verified differentially through real
    // `.beam` execution in the dreamvm-interp and dreamvm-bif-erlang C2
    // oracles, which compare DREAM against the pinned OTP. The algebraic
    // invariants (reflexivity, antisymmetry, transitivity, totality) are
    // covered by the property suite in tests/term_ordering_property.rs.
    // There is no standalone term-ordering oracle generator.
    // ------------------------------------------------------------------

    // ------------------------------------------------------------------
    // Resource variant (P1, v0.4)
    //
    // These tests cover:
    //   - is_resource() / Term::resource() constructor
    //   - Identity equality (same Arc => equal; different Arc => unequal)
    //   - Ordering: resources rank with refs (rank 2), so Resource < Port;
    //     an ordinary ref sorts before a resource within the rank
    //   - Hash: same Arc => same hash; different Arc => may differ
    //
    // No ETF encode test here: the distribution-layer test for
    // `dream_to_etf(Resource) => Err(UnsupportedTermShape)` lives in
    // `dreamvm-distribution/src/term_conv.rs` tests.
    // ------------------------------------------------------------------

    // Minimal ErasedResource implementation for tests.
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering as AOrdering};
    struct TestResource(AtomicBool);
    impl crate::resource::ErasedResource for TestResource {
        fn is_closed(&self) -> bool {
            self.0.load(AOrdering::Relaxed)
        }
        fn force_close(&self) {
            self.0.store(true, AOrdering::Relaxed);
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    fn make_resource_ref() -> crate::resource::ResourceRef {
        let inner: Arc<dyn crate::resource::ErasedResource> =
            Arc::new(TestResource(AtomicBool::new(false)));
        crate::resource::ResourceRef::from_erased(inner, "test::TestResource")
    }

    fn make_resource_term() -> Term {
        Term::resource(make_resource_ref())
    }

    #[test]
    fn resource_is_resource() {
        let r = make_resource_term();
        assert!(r.is_resource(), "Term::resource() should be is_resource()");
        assert!(
            r.is_reference(),
            "a resource term should be reference-shaped to BEAM"
        );
        assert!(!r.is_non_value(), "resource term is not NON_VALUE");
    }

    #[test]
    fn closed_resource_remains_reference_shaped() {
        let resource = make_resource_ref();
        let term = Term::resource(resource.clone());
        resource.close();

        assert!(resource.is_closed());
        assert!(term.is_resource());
        assert!(
            term.is_reference(),
            "closing a resource changes its payload lifecycle, not its BEAM type"
        );
    }

    #[test]
    fn resource_not_is_resource_for_non_resource() {
        assert!(!int(42).is_resource());
        assert!(!atom("ok").is_resource());
        assert!(!nil().is_resource());
    }

    #[test]
    fn resource_same_arc_is_equal() {
        // Two Terms wrapping the same Arc are =:= equal.
        let r = make_resource_ref();
        let t1 = Term::resource(r.clone());
        let t2 = Term::resource(r);
        assert_eq!(t1, t2, "same Arc => equal under =:=");
    }

    #[test]
    fn resource_different_arcs_not_equal() {
        // Two Terms wrapping different Arcs (even if same type) are NOT equal.
        let t1 = make_resource_term();
        let t2 = make_resource_term();
        assert_ne!(t1, t2, "different Arcs => not equal under =:=");
    }

    #[test]
    fn resource_ranks_with_references() {
        // OTP implements NIF resources as magic references (REF_DEF, rank 2).
        // A resource sorts with refs: after an ordinary ref, and before funs,
        // ports, and pids (which all rank higher than references).
        // OTP ref: `erl_term.h:1452` (REF_DEF), `utils.c:2255`.
        let r = make_resource_term();
        let reference = make_ref("nonode@nohost", 0, &[1]);
        let p = make_port("nonode@nohost", 1, 0);
        let pid = make_pid("nonode@nohost", 1, 0, 0);
        assert!(reference < r, "Ref < Resource (within reference rank)");
        assert!(r < p, "Resource < Port");
        assert!(r < pid, "Resource < Pid");
    }

    #[test]
    fn resource_same_arc_cmp_equal() {
        let r = make_resource_ref();
        let t1 = Term::resource(r.clone());
        let t2 = Term::resource(r);
        assert_eq!(t1.cmp(&t2), Ordering::Equal, "same Arc => cmp Equal");
    }

    #[test]
    fn resource_clone_shares_arc() {
        // Cloning a Resource term produces a term that is =:= equal (same Arc).
        let t = make_resource_term();
        let cloned = t.clone();
        assert_eq!(t, cloned, "cloned Resource term == original");
    }

    // ------------------------------------------------------------------
    // BigInt variant (P2, v0.4)
    //
    // These tests cover:
    //   - is_bigint() / is_integer() predicates
    //   - Term::bigint() / Term::bigint_or_int() constructors
    //   - Ordering: BigInt sorts within Number rank (rank 0)
    //   - Ordering: BigInt(N) vs Int(N) cmp Equal (numerically equal)
    //   - Equality: =:= distinguishes BigInt(10) from Int(10) (different repr)
    //   - Equality: BigInt(N) =:= BigInt(N) is true
    //   - Hash: equal BigInts hash equal
    //   - Arith promotion: bigint_or_int demotes to Int when fits in i64
    // ------------------------------------------------------------------

    /// Construct a Term that is guaranteed to land in Repr::BigInt.
    ///
    /// Multiplies the value past i64 range so the eager-demote path in
    /// `Term::bigint` keeps the BigInt representation. P2 fix-pass enforced
    /// the invariant that `Repr::BigInt` only holds values outside i64 range
    /// (required for Ord/Eq consistency). Tests that need the BigInt
    /// representation specifically must use values outside that range.
    fn bigint_term(n: i128) -> Term {
        let big = NumBigInt::from(n) * NumBigInt::from(i64::MAX) * NumBigInt::from(2);
        Term::bigint(big)
    }

    #[test]
    fn bigint_is_bigint() {
        let t = bigint_term(100);
        assert!(t.is_bigint(), "bigint() term is_bigint()");
        assert!(!t.is_non_value(), "bigint term is not NON_VALUE");
    }

    #[test]
    fn bigint_is_integer() {
        let t = bigint_term(100);
        assert!(
            t.is_integer(),
            "bigint() term is_integer() -- BEAM is_integer/1 covers both"
        );
    }

    #[test]
    fn int_is_integer() {
        let t = int(42);
        assert!(t.is_integer(), "Int term is_integer()");
        assert!(!t.is_bigint(), "Int term is NOT is_bigint()");
    }

    #[test]
    fn non_integer_is_not_integer() {
        assert!(!atom("ok").is_integer());
        assert!(!float(1.0).is_integer());
        assert!(!nil().is_integer());
    }

    #[test]
    fn bigint_sorts_in_number_rank() {
        // BigInt is at number rank (rank 0), before atom rank.
        // BigInt(1000000000000) < atom("a")
        let big = bigint_term(1_000_000_000_000);
        let a = atom("a");
        assert!(big < a, "BigInt sorts in number rank, before atoms");
    }

    #[test]
    fn bigint_always_greater_than_int_by_construction() {
        // P2 fix-pass: `Repr::BigInt` only holds values outside i64 range,
        // so a BigInt is always either > i64::MAX or < i64::MIN. Cross-type
        // cmp must therefore be > Int(any) (for positive BigInts) or
        // < Int(any) (for negative BigInts). The Ord-numerically-equal-to-Int
        // case from v0.3-era tests can no longer happen by construction --
        // that scenario was the latent Ord/Eq contract violation the
        // P2 fix-pass closed.
        let big_pos = bigint_term(10); // helper multiplies past i64::MAX
        assert!(big_pos > int(i64::MAX), "positive BigInt > Int(i64::MAX)");
    }

    #[test]
    fn bigint_strict_eq_differs_from_int_at_distinct_values() {
        // P2 fix-pass: `Repr::BigInt` is enforced to only hold values outside
        // i64 range, so BigInt(N) and Int(N) at the same numeric value cannot
        // both exist by construction (`Term::bigint(small)` returns Int).
        // The =:= contract still holds: distinct representations would never
        // compare equal. Test by demonstrating two terms at different numeric
        // values do not compare equal (sanity check that =:= works at all
        // for the BigInt path).
        let big = bigint_term(10);
        let i = int(10);
        assert_ne!(big, i, "BigInt(huge) != Int(10) under =:=");
    }

    #[test]
    fn bigint_small_demotes_to_int() {
        // Invariant: `Term::bigint(n)` where `n` fits in i64 returns Int(n).
        // Required by Ord/Eq consistency -- if both Int(5) and BigInt(5)
        // could exist, cmp would return Equal while eq would return false,
        // violating the Ord contract.
        let t = Term::bigint(NumBigInt::from(42i64));
        assert!(!t.is_bigint(), "small bigint should demote to Int");
        assert_eq!(t, int(42), "demoted value equals Int(42)");
    }

    #[test]
    fn bigint_strict_eq_same_value() {
        // Two BigInts with the same value are =:= equal.
        let a = bigint_term(99_999_999_999_999_999);
        let b = bigint_term(99_999_999_999_999_999);
        assert_eq!(a, b, "BigInt(N) =:= BigInt(N)");
    }

    #[test]
    fn bigint_strict_eq_different_value() {
        let a = bigint_term(1);
        let b = bigint_term(2);
        assert_ne!(a, b, "BigInt(1) =/= BigInt(2)");
    }

    #[test]
    fn bigint_ordering_positive_vs_negative() {
        let pos = bigint_term(1);
        let neg = bigint_term(-1);
        assert!(neg < pos, "BigInt(-1) < BigInt(1)");
    }

    #[test]
    fn bigint_ordering_large_positive() {
        // 2^64 > 2^63 - 1 (i64::MAX)
        let two_64 = Term::bigint(NumBigInt::from(1u64) << 64);
        let max_i64 = int(i64::MAX);
        // BigInt(2^64).cmp(Int(i64::MAX)) == Greater
        assert!(
            two_64 > max_i64,
            "BigInt(2^64) > Int(i64::MAX) by numeric comparison"
        );
    }

    #[test]
    fn bigint_hash_equal_values() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        fn term_hash(t: &Term) -> u64 {
            let mut h = DefaultHasher::new();
            t.hash(&mut h);
            h.finish()
        }
        let a = bigint_term(999_888_777_666_555);
        let b = bigint_term(999_888_777_666_555);
        assert_eq!(
            term_hash(&a),
            term_hash(&b),
            "equal BigInts must hash equal (required by Hash/Eq contract)"
        );
    }

    #[test]
    fn bigint_hash_differs_from_int_at_distinct_values() {
        // BigInt(huge) and Int(10) have different discriminants AND different
        // numeric values, so should hash differently. Tests the BigInt hash
        // path is wired (not asserting anything about same-value distinction
        // since the demote invariant makes that scenario unreachable).
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        fn term_hash(t: &Term) -> u64 {
            let mut h = DefaultHasher::new();
            t.hash(&mut h);
            h.finish()
        }
        let big = bigint_term(10);
        let i = int(10);
        assert_ne!(term_hash(&big), term_hash(&i));
    }

    #[test]
    fn bigint_or_int_demotes_when_fits() {
        // bigint_or_int with a value that fits in i64 should return Int.
        let n = NumBigInt::from(42i64);
        let t = Term::bigint_or_int(n);
        assert!(
            matches!(t.view(), ReprView::Int(42)),
            "bigint_or_int(42) should demote to Int(42)"
        );
        assert!(!t.is_bigint(), "demoted term is not is_bigint()");
    }

    #[test]
    fn bigint_or_int_stays_bigint_when_overflow() {
        // bigint_or_int with a value that doesn't fit in i64 stays BigInt.
        let n = NumBigInt::from(1u64) << 100; // 2^100, way beyond i64::MAX
        let t = Term::bigint_or_int(n);
        assert!(t.is_bigint(), "bigint_or_int(2^100) stays BigInt");
    }

    #[test]
    fn bigint_float_conversion_matches_otp_limb_rounding_and_overflow() {
        let one = NumBigInt::from(1u8);

        // Correctly rounding the mathematical integer would produce
        // 0x4730000000000001. OTP 29's machine-word Horner loop rounds the
        // high limb before adding the low limb and produces the preceding
        // double instead.
        let limb_rounding = (&one << 116) + (&one << 63) + 1u8;
        assert_eq!(
            bigint_to_f64(&limb_rounding).map(f64::to_bits),
            Some(0x4730_0000_0000_0000)
        );
        let negative_limb_rounding = -&limb_rounding;
        assert_eq!(
            bigint_to_f64(&negative_limb_rounding).map(f64::to_bits),
            Some(0xc730_0000_0000_0000)
        );

        // A value at the high finite exponent remains finite; the next power
        // of two overflows while processing its most-significant digit.
        assert_eq!(
            bigint_to_f64(&(&one << 1023)).map(f64::to_bits),
            Some(0x7fe0_0000_0000_0000)
        );
        assert_eq!(bigint_to_f64(&(&one << 1024)), None);

        let term = Term::bigint(limb_rounding);
        assert_eq!(
            term.as_number_f64().map(f64::to_bits),
            Some(0x4730_0000_0000_0000)
        );
        assert_eq!(Term::nil().as_number_f64(), None);
    }

    #[test]
    fn bigint_clone_is_equal() {
        let t = bigint_term(123_456_789_012_345_678);
        let cloned = t.clone();
        assert_eq!(t, cloned, "cloned BigInt term == original");
    }

    #[test]
    fn bigint_reflexive() {
        let t = bigint_term(999);
        assert_eq!(t.cmp(&t.clone()), Ordering::Equal);
    }

    // ------------------------------------------------------------------
    // A.5b -- Atom ordering in Term::cmp uses string (lexicographic) order
    //
    // OTP source: `erts/emulator/beam/erl_utils.h` `erts_cmp_atoms` (line 193)
    // and `erts/emulator/beam/utils.c` `compare_terms` (line 1737).
    //
    // OTP's general term comparison calls `erts_cmp_atoms` for atom-vs-atom.
    // `erts_cmp_atoms` compares via `ord0` (first 4 bytes of the atom name
    // packed as a big-endian integer: `(c[0]<<23)+(c[1]<<15)+(c[2]<<7)+(c[3]>>1)`)
    // then byte-by-byte for the remainder -- lexicographic on UTF-8 bytes.
    //
    // DREAM's `AtomIndex::Ord` delegates to `erly_symbols::Atom::Ord`, which
    // uses `Arc<str>` ordering -- also lexicographic. The orderings are identical.
    //
    // Note: `compare_flatmap_atom_keys` (utils.c:1536) uses atom-table-index
    // order for the INTERNAL map key layout, not for the visible `<`/`>` term
    // ordering. That path is handled by `otp_map_key_cmp` in DREAM (see the
    // map comparison tests below). The `Term::cmp` atom arm (line 2686) uses
    // string order, which is correct for standalone atom comparisons.
    //
    // Backlog entry "DREAM-vs-OTP atom-key ordering divergence in Term::cmp"
    // was based on a misreading: there is no divergence. CLOSED.
    // ------------------------------------------------------------------

    /// Standalone atom comparison uses string (lexicographic) order, matching OTP.
    ///
    /// `erlang:compare(apple, zebra)` returns `lt` in OTP because 'a' < 'z'.
    /// DREAM must produce the same result.
    #[test]
    fn cmp_atom_string_order_apple_before_zebra() {
        // Build atoms via Term::atom() so no atom-table index is involved.
        // AtomIndex::Ord delegates to Atom::Ord (string order).
        let apple = Term::atom("apple".parse().expect("valid atom"));
        let zebra = Term::atom("zebra".parse().expect("valid atom"));
        assert!(
            apple < zebra,
            "atom apple < atom zebra: string/lexicographic order (matches OTP erts_cmp_atoms)"
        );
        assert_eq!(
            apple.cmp(&zebra),
            Ordering::Less,
            "apple.cmp(zebra) == Less"
        );
        assert_eq!(
            zebra.cmp(&apple),
            Ordering::Greater,
            "zebra.cmp(apple) == Greater"
        );
    }

    /// Atom ordering is NOT driven by atom-table index: a lower-index atom
    /// that is lexicographically later still sorts after.
    ///
    /// OTP's `compare_flatmap_atom_keys` uses index order for the INTERNAL
    /// flatmap key layout, but general atom comparison (`<`, `>`, `compare/2`)
    /// uses string order via `erts_cmp_atoms`. These tests confirm DREAM's
    /// `Term::cmp` matches the OTP general path, not the flatmap-internal path.
    #[test]
    fn cmp_atom_ordering_not_driven_by_table_index() {
        // zebra gets index 1, apple gets index 2.
        // If ordering were by index: zebra(1) < apple(2).
        // Correct OTP string order: apple < zebra regardless of index.
        let zebra = Term::from(AtomIndex::pack("zebra".parse().expect("valid"), 1, 0));
        let apple = Term::from(AtomIndex::pack("apple".parse().expect("valid"), 2, 0));
        assert!(
            apple < zebra,
            "apple(idx=2) < zebra(idx=1): ordering is by string, not atom-table index"
        );
    }

    /// Two atom terms for the same string compare Equal regardless of index.
    #[test]
    fn cmp_atom_equal_strings_compare_equal() {
        let a1 = Term::from(AtomIndex::pack("ok".parse().expect("valid"), 3, 0));
        let a2 = Term::from(AtomIndex::pack("ok".parse().expect("valid"), 99, 7));
        assert_eq!(
            a1.cmp(&a2),
            Ordering::Equal,
            "same atom string compares Equal regardless of index or generation"
        );
        assert_eq!(a1, a2, "PartialEq consistent with Ord::Equal");
    }

    /// Atom rank sits between numbers (rank 0) and references (rank 2).
    ///
    /// OTP term ordering: number < atom < reference < fun < port < pid <
    /// tuple < record < map/nil/list < binary/bitstring.
    #[test]
    fn cmp_atom_rank_between_number_and_ref() {
        let atom = Term::atom("ok".parse().expect("valid atom"));
        let number = int(0);
        assert!(
            number < atom,
            "number(0) < atom(ok): number rank is below atom rank"
        );
    }

    // ------------------------------------------------------------------
    // A.6 -- integer-vs-float comparison as OTP does it (exact, no ULP loss)
    //
    // OTP source: `erts/emulator/beam/utils.c` compare_terms,
    // SMALL_FLOAT/FLOAT_SMALL/BIG_FLOAT/FLOAT_BIG (~lines 2392-2445):
    // OTP converts the float to a bignum (double_to_big) then uses big_comp
    // for exact integer-vs-float comparison without precision loss.
    // ------------------------------------------------------------------

    // Small: Int(1) == Float(1.0) under BEAM ==; Int(1) < Float(1.0) in Ord.
    #[test]
    fn cmp_equiv_eq_int_float_small_equal() {
        assert!(
            int(1).cmp_equiv_eq(&float(1.0)),
            "Int(1) == Float(1.0) under BEAM =="
        );
        assert!(
            float(1.0).cmp_equiv_eq(&int(1)),
            "Float(1.0) == Int(1) under BEAM == (symmetric)"
        );
    }

    #[test]
    fn cmp_int_float_small_tie_break() {
        // Numeric tie (1 == 1.0) => Int < Float tie-break.
        assert_eq!(
            int(1).cmp(&float(1.0)),
            Ordering::Less,
            "Int(1) < Float(1.0) in Ord tie-break"
        );
        assert_eq!(
            float(1.0).cmp(&int(1)),
            Ordering::Greater,
            "Float(1.0) > Int(1) in Ord tie-break"
        );
    }

    // Fractional: Int(2) vs Float(1.5) -- Int is numerically greater, but the
    // EXACT order still puts it first, because exact mode segregates by type
    // and never looks at the values.
    //
    // Pinned OTP 29.0.5:
    //   2 > 1.5                        -> true
    //   erts_internal:cmp_term(2, 1.5) -> -1
    //   erts_internal:cmp_term(1.5, 2) -> 1
    #[test]
    fn cmp_equiv_eq_int_gt_float() {
        assert!(
            !int(2).cmp_equiv_eq(&float(1.5)),
            "Int(2) != Float(1.5) under BEAM =="
        );
        assert_eq!(
            int(2).cmp_arith(&float(1.5)),
            Ordering::Greater,
            "2 > 1.5 arithmetically"
        );
        assert_eq!(
            int(2).cmp(&float(1.5)),
            Ordering::Less,
            "exact order: integer before float regardless of magnitude"
        );
        assert_eq!(
            float(1.5).cmp(&int(2)),
            Ordering::Greater,
            "exact order is antisymmetric"
        );
    }

    // Fractional: Int(1) vs Float(1.5) -- Int is numerically smaller.
    #[test]
    fn cmp_equiv_eq_int_lt_float() {
        assert!(
            !int(1).cmp_equiv_eq(&float(1.5)),
            "Int(1) != Float(1.5) under BEAM =="
        );
        assert_eq!(
            int(1).cmp(&float(1.5)),
            Ordering::Less,
            "Int(1) < Float(1.5)"
        );
        assert_eq!(
            float(1.5).cmp(&int(1)),
            Ordering::Greater,
            "Float(1.5) > Int(1)"
        );
    }

    // THE REGRESSION: BigInt(2^60 + 128) vs Float(2^60 as f64).
    //
    // ULP at 2^60 is 256. 128 == ULP/2, so (2^60 + 128) rounds to 2^60
    // under the default IEEE 754 round-to-even rule. The OLD lossy path
    // computes `bigint.to_f64() == 2^60.0` and wrongly reports Equal.
    // The exact path MUST report Greater (BigInt > Float) because the
    // integer 2^60 + 128 is strictly larger than the float 2^60.
    //
    // OTP source: `erts/emulator/beam/utils.c` BIG_FLOAT case -- this is
    // exactly the scenario OTP's double_to_big + big_comp handles correctly.
    #[test]
    fn cmp_bigint_vs_float_ulp_regression() {
        let two_60: NumBigInt = NumBigInt::from(1u64) << 60;
        let two_60_plus_128: NumBigInt = two_60.clone() + NumBigInt::from(128u64);
        // The float is exactly 2^60 (representable since 2^60 is a power of 2).
        let f_two_60: f64 = (1u64 << 60) as f64;

        // Sanity: the lossy cast rounds 2^60+128 to 2^60 (ULP = 256, 128 rounds even).
        assert_eq!(
            (two_60_plus_128.clone().to_i128().unwrap() as f64),
            f_two_60,
            "sanity: lossy cast rounds 2^60+128 to 2^60 (demonstrates the regression)"
        );

        // The Term uses Term::bigint which demotes if the value fits in i64.
        // 2^60 fits in i64 (i64::MAX = 2^63-1), so Term::bigint(2^60) returns Int.
        // But 2^60+128 also fits in i64. We want a BigInt to exercise that path,
        // so push the value past i64::MAX by multiplying past i64::MAX.
        // Instead, test the helper directly since the Term constructor demotes.
        //
        // Direct helper test (compare_bigint_to_float is private; access via cmp on
        // constructed Terms -- we can use values outside i64 range to stay BigInt).
        //
        // Use 2^63 + 128 (outside i64 range, stays BigInt) vs the float 2^63.
        // ULP at 2^63 is 1024. 128 is well below the ULP so it rounds to 2^63.
        let two_63: u64 = 1u64 << 63;
        let two_63_big = NumBigInt::from(two_63) + NumBigInt::from(128u64);
        let f_two_63: f64 = (1u128 << 63) as f64;

        // Verify the regression scenario: lossy cast rounds 2^63+128 to 2^63.
        // to_f64() on a BigInt around 2^63 should return 2^63.
        let lossy = two_63_big.to_f64().unwrap();
        assert_eq!(
            lossy, f_two_63,
            "sanity: lossy to_f64 rounds 2^63+128 to 2^63 (demonstrates the regression)"
        );

        // Now use Term::bigint -- 2^63+128 is > i64::MAX so it stays BigInt.
        let t_big = Term::bigint(two_63_big);
        let t_float = Term::from(f_two_63);

        // BEAM ==: the integer 2^63+128 is NOT equal to float 2^63.
        assert!(
            !t_big.cmp_equiv_eq(&t_float),
            "BigInt(2^63+128) != Float(2^63) under exact comparison (regression)"
        );
        assert!(
            !t_float.cmp_equiv_eq(&t_big),
            "Float(2^63) != BigInt(2^63+128) under exact comparison (symmetric)"
        );

        // The lossless comparison is what the ARITHMETIC order does; the
        // exact order never reaches it, because it segregates by type first.
        assert_eq!(
            t_big.cmp_arith(&t_float),
            Ordering::Greater,
            "BigInt(2^63+128) > Float(2^63) arithmetically (the regression)"
        );
        assert_eq!(
            t_float.cmp_arith(&t_big),
            Ordering::Less,
            "Float(2^63) < BigInt(2^63+128) arithmetically (symmetric)"
        );
        assert_eq!(
            t_big.cmp(&t_float),
            Ordering::Less,
            "exact order: every integer before every float"
        );
    }

    // Negative bignum vs negative float, exact path. `-(2^64)-1` is MORE
    // negative than `float(-(2^64))`, so it sorts BEFORE the float.
    //
    // Regression: the prior exact path compared the signed integer against the
    // float's UNSIGNED magnitude and recovered the sign by hand, which made
    // any negative integer compare as Greater than a negative float in the
    // exact range. The fix folds the float's sign into a signed big integer.
    //
    // OTP oracle (erl 29.0.5): -(1 bsl 64)-1 < float(-(1 bsl 64)) -> true;
    // lists:sort keeps the bignum first.
    #[test]
    fn cmp_negative_bigint_vs_negative_float_exact() {
        // -(2^64) - 1: outside i64 range, stays BigInt.
        let two_64: NumBigInt = NumBigInt::from(1u64) << 64;
        let neg_big = Term::bigint(-(two_64.clone() + NumBigInt::from(1u64)));
        // float(-(2^64)): exactly representable (power of two).
        let neg_float = Term::from(-((1u128 << 64) as f64));

        assert_eq!(
            neg_big.cmp(&neg_float),
            Ordering::Less,
            "-(2^64)-1 < float(-(2^64)): the integer is strictly more negative"
        );
        assert_eq!(
            neg_float.cmp(&neg_big),
            Ordering::Greater,
            "float(-(2^64)) > -(2^64)-1 (antisymmetry)"
        );
        assert!(
            !neg_big.cmp_equiv_eq(&neg_float),
            "-(2^64)-1 /= float(-(2^64)) under =="
        );

        // The exactly-representable negative bignum compares EQUAL under ==.
        let neg_exact = Term::bigint(-two_64);
        assert!(
            neg_exact.cmp_equiv_eq(&neg_float),
            "-(2^64) == float(-(2^64)): exactly representable"
        );
    }

    // `+0.0` and `-0.0`: ARITHMETIC equal (`==`, `=<`, `>=`, `<`, `>`) but
    // EXACT distinct (`=:=`, map keys, term_to_binary, total term order).
    //
    // OTP oracle (erl 29.0.5):
    //   +0.0 == -0.0  -> true     +0.0 =:= -0.0 -> false
    //   +0.0 =< -0.0  -> true     +0.0 <   -0.0 -> false
    #[test]
    fn cmp_signed_zero_arith_equal_exact_distinct() {
        let pos = float(0.0);
        let neg = float(-0.0);

        // Arithmetic `==` (cmp_equiv_eq) and the operators (cmp_arith): equal.
        assert!(pos.cmp_equiv_eq(&neg), "+0.0 == -0.0 (arithmetic)");
        assert_eq!(
            pos.cmp_arith(&neg),
            Ordering::Equal,
            "+0.0 and -0.0 compare Equal under the </=</> operators"
        );

        // Exact `=:=` (Eq) and the total term order (Ord::cmp): distinct, so
        // map keys / term_to_binary / SortedMap keep them apart.
        assert!(pos != neg, "+0.0 =/= -0.0 under =:= (bit-exact)");
        assert_ne!(
            pos.cmp(&neg),
            Ordering::Equal,
            "Ord::cmp keeps +0.0 and -0.0 distinct (consistent with bit-exact Eq)"
        );
    }

    // Negative: Int(-1) vs Float(-1.0): numerically equal, tie-break Int < Float.
    #[test]
    fn cmp_int_float_negative_equal() {
        assert!(
            int(-1).cmp_equiv_eq(&float(-1.0)),
            "Int(-1) == Float(-1.0) under BEAM =="
        );
        assert_eq!(
            int(-1).cmp(&float(-1.0)),
            Ordering::Less,
            "Int(-1) < Float(-1.0) tie-break"
        );
        assert_eq!(
            float(-1.0).cmp(&int(-1)),
            Ordering::Greater,
            "Float(-1.0) > Int(-1) tie-break"
        );
    }

    // Large i64 near float ULP boundary: Int(2^53 + 1) vs Float(2^53).
    // 2^53 is the exact representability limit for i64 as f64.
    // 2^53 + 1 is NOT representable as f64 (rounds down to 2^53).
    // Old path: (2^53+1) as f64 == 2^53 => wrongly Equal.
    // Exact path: 2^53+1 > 2^53 => Greater, not Equal.
    #[test]
    fn cmp_int_float_just_outside_exact_range() {
        let n: i64 = (1i64 << 53) + 1;
        let f: f64 = (1u64 << 53) as f64;

        // Sanity: the lossy cast loses the +1.
        assert_eq!(n as f64, f, "sanity: (2^53+1) as f64 rounds to 2^53");

        let t_int = Term::from(n);
        let t_float = Term::from(f);

        // BEAM ==: NOT equal (2^53+1 != 2^53 exactly).
        assert!(
            !t_int.cmp_equiv_eq(&t_float),
            "Int(2^53+1) != Float(2^53) under exact comparison"
        );
        // The lossless comparison lives in the ARITHMETIC order; the exact
        // order segregates by type before ever comparing values.
        assert_eq!(
            t_int.cmp_arith(&t_float),
            Ordering::Greater,
            "Int(2^53+1) > Float(2^53) arithmetically (no precision loss)"
        );
        assert_eq!(
            t_float.cmp_arith(&t_int),
            Ordering::Less,
            "Float(2^53) < Int(2^53+1) arithmetically"
        );
        assert_eq!(
            t_int.cmp(&t_float),
            Ordering::Less,
            "exact order: every integer before every float"
        );
    }

    #[test]
    fn resource_hash_same_arc_equal() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        fn term_hash(t: &Term) -> u64 {
            let mut h = DefaultHasher::new();
            t.hash(&mut h);
            h.finish()
        }
        let r = make_resource_ref();
        let t1 = Term::resource(r.clone());
        let t2 = Term::resource(r);
        assert_eq!(
            term_hash(&t1),
            term_hash(&t2),
            "same Arc => same hash (required by Hash/Eq contract)"
        );
    }

    // -----------------------------------------------------------------------
    // Term::atom(Atom) immediate-atom invariants
    // -----------------------------------------------------------------------

    /// `Term::atom()` produces an IMMEDIATE atom carrying a canonical registry
    /// index: the word is `(index << 3) | TAG_ATOM`, and the index resolves back
    /// to the same name through the process-global registry.
    #[test]
    fn term_atom_is_immediate_with_canonical_index() {
        let a: erly_symbols::Atom = "badarg".parse().expect("valid atom");
        let t = Term::atom(a.clone());
        let ReprView::Atom(ai) = t.view() else {
            panic!("Term::atom() must produce an atom view");
        };
        assert_eq!(
            ai.atom(),
            &a,
            "the projected atom carries the canonical name"
        );
        let resolved = crate::atom_registry::resolve(ai.index()).expect("interned index resolves");
        assert_eq!(
            resolved.name(),
            "badarg",
            "the registry index round-trips to the name"
        );
    }

    #[test]
    fn immediate_predicate_classifies_primary_storage_without_projection() {
        assert!(Term::int(42).is_immediate());
        assert!(Term::atom("ok".parse().expect("valid atom")).is_immediate());
        assert!(Term::nil().is_immediate());
        assert!(Term::NON_VALUE.is_immediate());

        assert!(!Term::float(1.5).is_immediate());
        assert!(!Term::cons(Term::int(1), Term::nil()).is_immediate());
        assert!(!Term::bigint(num_bigint::BigInt::from(1_u64 << 61)).is_immediate());
    }

    /// Two `Term::atom()` calls on the same atom are equal AND encode to the
    /// identical immediate word (canonical registry index -> canonical word).
    #[test]
    fn term_atom_equality_same_atom() {
        let a: erly_symbols::Atom = "ok".parse().expect("valid atom");
        let t1 = Term::atom(a.clone());
        let t2 = Term::atom(a);
        assert_eq!(
            t1, t2,
            "two Term::atom() calls on the same atom must be equal"
        );
        assert_eq!(
            t1.raw_word(),
            t2.raw_word(),
            "same name => same canonical index => identical immediate word"
        );
    }

    /// Two `Term::atom()` calls on different atoms are not equal (distinct
    /// canonical indices => distinct immediate words).
    #[test]
    fn term_atom_inequality_different_atoms() {
        let t1 = Term::atom("ok".parse().expect("valid atom"));
        let t2 = Term::atom("error".parse().expect("valid atom"));
        assert_ne!(t1, t2, "Term::atom() on different atoms must not be equal");
        assert_ne!(
            t1.raw_word(),
            t2.raw_word(),
            "distinct names => distinct canonical indices => distinct words"
        );
    }

    // ------------------------------------------------------------------
    // Debug format: iterative Cons walk
    // ------------------------------------------------------------------

    /// Proper list Debug must render as `[h1, h2, h3]`, not the old recursive
    /// `Cons(h1, Cons(h2, ...))` shape.
    #[test]
    fn debug_proper_list_renders_bracket_notation() {
        let t = cons(int(1), cons(int(2), cons(int(3), nil())));
        assert_eq!(format!("{t:?}"), "[Int(1), Int(2), Int(3)]");
    }

    /// Improper list Debug must render as `[h1, h2 | T]`.
    #[test]
    fn debug_improper_list_renders_pipe_notation() {
        // [1, 2 | 3]  -- improper tail is Int(3)
        let t = cons(int(1), cons(int(2), int(3)));
        assert_eq!(format!("{t:?}"), "[Int(1), Int(2) | Int(3)]");
    }

    /// Single-element proper list Debug: bracket notation with one element.
    #[test]
    fn debug_single_element_proper_list() {
        // Use int to avoid depending on the exact Debug output of erly_symbols::Atom.
        let t = cons(int(7), nil());
        assert_eq!(format!("{t:?}"), "[Int(7)]");
    }

    /// A 100_000-element Cons chain must not overflow the stack when
    /// formatted with Debug.  This is the core correctness guarantee of
    /// the iterative walk introduced by F15.
    #[test]
    fn debug_long_list_does_not_stack_overflow() {
        // Build from the tail end so cons-ing is O(n).
        let mut t = nil();
        for i in (0..100_000_u64).rev() {
            t = cons(int(i as i64), t);
        }
        // Must complete without panicking (stack overflow).
        let s = format!("{t:?}");
        // Spot-check the shape rather than comparing 100k elements.
        assert!(
            s.starts_with("[Int(0), Int(1),"),
            "unexpected prefix: {}",
            &s[..50]
        );
        assert!(
            s.ends_with(", Int(99999)]"),
            "unexpected suffix: {}",
            &s[s.len().saturating_sub(20)..]
        );
    }

    /// The canonicalizing constructors agree: `Term::atom`, `Term::atom_indexed`,
    /// and `From<AtomIndex>` all encode the SAME name to the SAME immediate word,
    /// regardless of the per-table index / generation the source `AtomIndex`
    /// carried. This canonicalization is what makes the immediate-atom `Eq` and
    /// the JIT atom guard a sound bare-word compare: a name maps to exactly one
    /// word process-wide.
    #[test]
    fn canonicalizing_constructors_agree_on_the_immediate_word() {
        let a: erly_symbols::Atom = "foo".parse().expect("valid atom");
        let from_atom = Term::atom(a.clone());
        // An arbitrary (non-canonical) per-table index + generation must still
        // canonicalize to the same immediate word for the same name.
        let arbitrary = AtomIndex::pack(a, 12345, 7);
        let from_indexed = Term::atom_indexed(arbitrary.clone());
        let from_impl = Term::from(arbitrary);
        assert_eq!(from_atom.raw_word(), from_indexed.raw_word());
        assert_eq!(from_atom.raw_word(), from_impl.raw_word());
        assert_eq!(from_atom, from_indexed);
        assert_eq!(from_atom, from_impl);
    }

    // -----------------------------------------------------------------------
    // BitBinary / Term::bitstring
    //
    // The constructor represents every whole-byte-length value as Binary,
    // independent of its backing offset. Values with a partial final byte stay
    // BitBinary; extracted values through 512 bits repack at offset zero, while
    // larger values retain their source window.
    // -----------------------------------------------------------------------

    /// Borrow the discriminant of a Term's Repr for assertions.
    fn is_repr_binary(t: &Term) -> bool {
        matches!(t.view(), ReprView::Binary(_))
    }
    fn is_repr_bit_binary(t: &Term) -> bool {
        matches!(t.view(), ReprView::BitBinary(_))
    }

    /// Pack `bytes` after one leading zero bit, as in
    /// `<<0:1, Bytes/binary>>`. A whole-byte view at bit offset one therefore
    /// reconstructs `bytes` while retaining a deliberately unaligned root.
    fn one_bit_prefixed(bytes: &[u8]) -> Arc<[u8]> {
        let mut packed = vec![0_u8; bytes.len() + 1];
        for (index, byte) in bytes.iter().copied().enumerate() {
            packed[index] |= byte >> 1;
            packed[index + 1] |= byte << 7;
        }
        packed.into()
    }

    #[test]
    fn bitstring_demotes_byte_aligned_offset_zero_to_binary() {
        // A whole-byte, offset-0 view is the common byte-aligned case: it must
        // demote to Repr::Binary and carry exactly the source bytes.
        let data: Arc<[u8]> = Arc::from([0xDE, 0xAD, 0xBE, 0xEF].as_slice());
        let t = Term::bitstring(data, 0, 32);
        assert!(
            is_repr_binary(&t),
            "byte-aligned offset-0 view must demote to Repr::Binary"
        );
        assert_eq!(t.as_binary(), Some(&[0xDE, 0xAD, 0xBE, 0xEF][..]));
        // And it is =:= the plain Binary constructor's output (canonical).
        assert_eq!(t, Term::binary(vec![0xDE, 0xAD, 0xBE, 0xEF]));
    }

    #[test]
    fn bitstring_demotes_byte_aligned_nonzero_offset_to_binary() {
        // A byte-aligned view that starts at a byte boundary other than 0 must
        // also demote, slicing the right window out of the shared backing.
        let data: Arc<[u8]> = Arc::from([0x11, 0x22, 0x33, 0x44].as_slice());
        // bytes 1..=2 -> [0x22, 0x33]
        let t = Term::bitstring(data, 8, 16);
        assert!(is_repr_binary(&t), "byte-aligned view must demote");
        assert_eq!(t.as_binary(), Some(&[0x22, 0x33][..]));
    }

    #[test]
    fn bitstring_aligned_ranges_use_the_same_small_copy_threshold() {
        let backing: Arc<[u8]> = Arc::from((0..=255).collect::<Vec<u8>>());
        let small = Term::bitstring(Arc::clone(&backing), 20 * 8, 64 * 8);
        let large = Term::bitstring(backing, 20 * 8, 65 * 8);

        assert_eq!(small.binary_referenced_byte_size(), Some(64));
        assert_eq!(large.binary_referenced_byte_size(), Some(256));
        assert_eq!(small.as_binary().unwrap()[0], 20);
        assert_eq!(large.as_binary().unwrap()[0], 20);
    }

    #[test]
    fn bitstring_unaligned_ranges_copy_through_64_and_retain_above_it() {
        let value: Vec<u8> = (0..=255).collect();
        let backing = one_bit_prefixed(&value);
        let small = Term::bitstring(Arc::clone(&backing), 1, 64 * 8);
        let large = Term::bitstring(backing, 1, 65 * 8);

        assert_eq!(small.as_binary(), Some(&value[..64]));
        assert_eq!(large.as_binary(), Some(&value[..65]));
        assert_eq!(small.binary_referenced_byte_size(), Some(64));
        assert_eq!(large.binary_referenced_byte_size(), Some(257));
    }

    #[test]
    fn unaligned_binary_value_equality_and_hash_ignore_retained_storage() {
        let value: Vec<u8> = (0..200).collect();
        let retained = Term::bitstring(one_bit_prefixed(&value), 1, 200 * 8);
        let owned = Term::binary(value);

        assert_eq!(retained, owned);
        assert_eq!(retained.cmp(&owned), Ordering::Equal);

        let hash = |term: &Term| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            term.hash(&mut hasher);
            hasher.finish()
        };
        assert_eq!(hash(&retained), hash(&owned));
        assert_eq!(retained.binary_referenced_byte_size(), Some(201));
        assert_eq!(owned.binary_referenced_byte_size(), Some(200));
    }

    #[test]
    fn binary_storage_keeps_the_ordinary_arc_path_compact_and_direct() {
        assert_eq!(std::mem::size_of::<BinaryStorage>(), 16);
        assert_eq!(std::mem::size_of::<BinaryData>(), 32);
        assert_eq!(std::mem::size_of::<BitBinary>(), 32);
        assert_eq!(std::mem::size_of::<BinaryMatchContext>(), 32);

        let backing: Arc<[u8]> = Arc::from(vec![0xA5; 128]);
        let binary = Term::bitstring(Arc::clone(&backing), 0, 128 * 8);
        let (storage, offset, len) = tagged::binary_data(&binary)
            .expect("whole binary")
            .match_parts();
        assert_eq!((offset, len), (0, 128));
        assert!(Arc::ptr_eq(
            storage.ordinary_arc().expect("ordinary direct Arc"),
            &backing
        ));
        assert!(native_resource_binary_owner(&binary).is_none());
    }

    /// Build `appends` sixteen-byte appends onto a fresh accumulator,
    /// reporting how many distinct allocations the schedule passed through,
    /// how many accumulated bytes had to be copied, and the final value.
    fn accumulate(appends: usize) -> (usize, u64, Term) {
        let mut accumulator = Term::writable_binary(256);
        let mut allocations = std::collections::BTreeSet::new();
        let mut copied = 0;
        for step in 0..appends {
            allocations.insert(
                accumulator
                    .binary_referenced_byte_size()
                    .expect("the accumulator is a binary"),
            );
            let chunk = [step as u8; 16];
            let appended = accumulator
                .append_writable_bitstring(&chunk, 128, WritableAppendMode::Private)
                .expect("the accumulator is a bitstring");
            copied += appended.copied_bits;
            accumulator = appended.term;
        }
        allocations.insert(
            accumulator
                .binary_referenced_byte_size()
                .expect("the accumulator is a binary"),
        );
        (allocations.len(), copied / 8, accumulator)
    }

    fn sole_binary_root(term: &Term) -> crate::BinaryRefcInfo {
        let mut roots = Vec::new();
        term.for_each_refc_binary(|info| roots.push(info));
        assert_eq!(roots.len(), 1, "the fixture has one writable binary root");
        roots[0]
    }

    #[test]
    fn writable_zero_append_preserves_checked_and_private_pin_states() {
        let checked = Term::writable_binary(256);
        let checked_before = sole_binary_root(&checked);
        let checked = checked
            .append_writable_bitstring(&[], 0, WritableAppendMode::Checked)
            .unwrap()
            .term;
        assert_eq!(sole_binary_root(&checked), checked_before);

        let private = Term::writable_binary(256);
        let private_id = sole_binary_root(&private).id;
        let private = private
            .append_writable_bitstring(&[], 0, WritableAppendMode::Private)
            .unwrap()
            .term;
        assert_eq!(sole_binary_root(&private).id, private_id);
        #[cfg(feature = "unsafe-arena")]
        {
            let shallow = private.clone();
            assert_eq!(sole_binary_root(&shallow).id, private_id);
            assert_eq!(sole_binary_root(&shallow).size, 256);
            drop(shallow);
        }
        let private_alias = private.copy_into(&mut crate::Arena::off_heap());
        assert_eq!(sole_binary_root(&private).size, 0);
        assert_eq!(sole_binary_root(&private_alias).size, 0);

        let used = Term::writable_binary(256)
            .append_writable_bitstring(&[0xa5], 8, WritableAppendMode::Private)
            .unwrap()
            .term;
        let used_id = sole_binary_root(&used).id;
        let used = used
            .append_writable_bitstring(&[], 0, WritableAppendMode::Checked)
            .unwrap()
            .term;
        assert_eq!(sole_binary_root(&used).id, used_id);
        let used = used
            .append_writable_bitstring(&[], 0, WritableAppendMode::Private)
            .unwrap()
            .term;
        assert_eq!(used.as_binary(), Some(&[0xa5][..]));
        assert_eq!(sole_binary_root(&used).id, used_id);
        let used_alias = used.copy_into(&mut crate::Arena::off_heap());
        assert_eq!(sole_binary_root(&used).size, 1);
        assert_eq!(sole_binary_root(&used_alias).size, 1);

        let checked_shared = Term::writable_binary(256);
        let checked_alias = checked_shared.copy_into(&mut crate::Arena::off_heap());
        let checked_root = sole_binary_root(&checked_shared);
        let checked_shared = checked_shared
            .append_writable_bitstring(&[], 0, WritableAppendMode::Checked)
            .unwrap()
            .term;
        assert_eq!(sole_binary_root(&checked_shared), checked_root);
        assert_eq!(sole_binary_root(&checked_alias).id, checked_root.id);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn staged_writable_cohort_preserves_identity_drop_and_old_alias_pin_laws() {
        let source = Term::writable_binary(600)
            .stage_writable_bitstring(300 * 8, WritableAppendMode::Checked)
            .expect("checked source fits its initial retained capacity")
            .finish(&vec![0_u8; 300], 300 * 8)
            .term;
        let register_alias = source.clone();
        let staged = source
            .stage_writable_bitstring(8, WritableAppendMode::Checked)
            .expect("a register-preserving COW keeps current retained capacity");
        assert_eq!(staged.copied_bits(), 0);
        assert_eq!(register_alias.binary_referenced_byte_size(), Some(600));
        let source = staged.finish(&[0x5a], 8).term;
        assert_eq!(source.binary_referenced_byte_size(), Some(600));
        drop((source, register_alias));

        let source = Term::writable_binary(600);
        let old_alias = source.clone();
        let cohort_id = sole_binary_root(&source).id;
        let tail_bits = 10_000_u64;
        let tail = vec![0_u8; usize::try_from(tail_bits / 8).unwrap()];

        let staged = source
            .stage_writable_bitstring(tail_bits, WritableAppendMode::Checked)
            .expect("checked growth stages");
        assert_eq!(staged.copied_bits(), 0);
        assert_eq!(
            old_alias.binary_referenced_byte_size(),
            Some(2_500),
            "phase 1 publishes shared BinRef capacity before any put"
        );
        let mut current = staged.finish(&tail, tail_bits).term;
        assert_eq!(sole_binary_root(&current).id, cohort_id);
        assert_eq!(sole_binary_root(&old_alias).id, cohort_id);

        drop(old_alias);
        let continued = current
            .stage_writable_bitstring(8, WritableAppendMode::Private)
            .expect("dropping an old wrapper does not retire the newer writer");
        assert_eq!(continued.copied_bits(), 0);
        current = continued.finish(&[0x5a], 8).term;

        let subbinary = current
            .binary_subrange(1, 800)
            .expect("a large aligned subbinary retains the writable cohort");
        assert_eq!(sole_binary_root(&subbinary).id, cohort_id);
        assert_eq!(current.binary_referenced_byte_size(), Some(2_500));
        drop(subbinary);

        let derived = current
            .binary_subrange(0, 1_251)
            .expect("a full-range large subbinary remains a volatile reader");
        assert_eq!(sole_binary_root(&derived).id, cohort_id);
        let derived_growth = derived
            .stage_writable_bitstring(8, WritableAppendMode::Private)
            .expect("a derived reader copies into a fresh writer");
        assert_eq!(derived_growth.copied_bits(), 10_008);
        let derived = derived_growth.finish(&[0x11], 8).term;
        assert_ne!(sole_binary_root(&derived).id, cohort_id);
        drop(derived);

        let continued = current
            .stage_writable_bitstring(8, WritableAppendMode::Private)
            .expect("the original writer remains current after a derived copy");
        assert_eq!(continued.copied_bits(), 0);
        current = continued.finish(&[0x22], 8).term;

        let repacked = current
            .bitstring_subrange(1, 800 * 8)
            .expect("a large unaligned view retains the writable cohort");
        assert_eq!(sole_binary_root(&repacked).id, cohort_id);
        assert_eq!(current.binary_referenced_byte_size(), Some(2_500));
        drop(
            repacked
                .binary_match_context()
                .expect("the repacked whole-byte value starts a match"),
        );
        assert_eq!(
            current.binary_referenced_byte_size(),
            Some(1_252),
            "match admission pins through an old retained lifecycle root"
        );

        let copied = current
            .stage_writable_bitstring(8, WritableAppendMode::Private)
            .expect("a pinned source takes the private copy fallback");
        assert_eq!(copied.copied_bits(), 10_016);
        let copied = copied.finish(&[0xa5], 8).term;
        assert_ne!(sole_binary_root(&copied).id, cohort_id);
        assert_eq!(copied.as_binary().unwrap().last(), Some(&0xa5));
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn nested_owner_copy_pins_every_legacy_writable_leaf() {
        let source = Term::writable_binary(600)
            .append_writable_bitstring(&[0x5a; 300], 300 * 8, WritableAppendMode::Private)
            .expect("the initial writer fits its hint")
            .term;
        assert_eq!(source.binary_referenced_byte_size(), Some(600));

        let list = Term::cons(source.clone(), Term::nil());
        let tuple = Term::tuple(vec![Term::int(1), list]);
        let nested = Term::map_from_pairs(vec![(Term::atom("writer".parse().unwrap()), tuple)]);
        let copied = nested.copy_into(&mut crate::Arena::off_heap());

        assert_eq!(copied, nested);
        assert_eq!(
            source.binary_referenced_byte_size(),
            Some(300),
            "copy_struct pins a writable leaf below map, tuple, and list nodes"
        );
        let replacement = source
            .stage_writable_bitstring(8, WritableAppendMode::Private)
            .expect("a recursively pinned leaf copies into a fresh writer");
        assert_eq!(replacement.copied_bits(), 300 * 8);
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn full_range_derived_bitstring_never_inherits_writer_qualification() {
        let source = Term::writable_binary(600)
            .stage_writable_bitstring(513, WritableAppendMode::Private)
            .expect("a partial-byte writer fits its hint")
            .finish(&[0xa5; 65], 513)
            .term;
        let cohort_id = sole_binary_root(&source).id;
        let derived = source
            .bitstring_subrange(0, 513)
            .expect("the full-range large sub-bitstring remains retained");
        assert_eq!(sole_binary_root(&derived).id, cohort_id);

        let copied = derived
            .stage_writable_bitstring(1, WritableAppendMode::Private)
            .expect("a derived bitstring copies into a fresh writer");
        assert_eq!(copied.copied_bits(), 513);
        let copied = copied.finish(&[0x80], 1).term;
        assert_ne!(sole_binary_root(&copied).id, cohort_id);

        let continued = source
            .stage_writable_bitstring(1, WritableAppendMode::Private)
            .expect("the original partial-byte wrapper remains the writer");
        assert_eq!(continued.copied_bits(), 0);
    }

    #[test]
    fn private_zero_fallback_has_no_ordinary_writable_floor() {
        let empty = Term::writable_binary(256);
        let empty_alias = empty.copy_into(&mut crate::Arena::off_heap());
        let empty_before = sole_binary_root(&empty);
        let empty = empty
            .append_writable_bitstring(&[], 0, WritableAppendMode::Private)
            .unwrap();
        assert_eq!(empty.copied_bits, 0);
        assert_eq!(empty.term.as_binary(), Some(&[][..]));
        assert_eq!(sole_binary_root(&empty.term).size, 0);
        assert_ne!(sole_binary_root(&empty.term).id, empty_before.id);
        assert_eq!(sole_binary_root(&empty_alias).id, empty_before.id);
        assert_eq!(empty_alias.as_binary(), Some(&[][..]));

        let partial = Term::writable_binary(256)
            .append_writable_bitstring(&[0xa0], 4, WritableAppendMode::Private)
            .unwrap()
            .term;
        let partial_alias = partial.copy_into(&mut crate::Arena::off_heap());
        let partial_before = sole_binary_root(&partial);
        let partial = partial
            .append_writable_bitstring(&[], 0, WritableAppendMode::Private)
            .unwrap();
        assert_eq!(partial.copied_bits, 4);
        assert_ne!(sole_binary_root(&partial.term).id, partial_before.id);
        assert_eq!(sole_binary_root(&partial.term).size, 2);
        assert_eq!(partial.term.bit_size(), Some(4));
        assert_eq!(partial.term.as_bit_binary().unwrap().data()[0], 0xa0);
        assert_eq!(sole_binary_root(&partial_alias).id, partial_before.id);
        assert_eq!(partial_alias.bit_size(), Some(4));
        assert_eq!(partial_alias.as_bit_binary().unwrap().data()[0], 0xa0);
    }

    #[test]
    fn writable_system_limit_returns_the_exact_source_before_mutation() {
        for mode in [WritableAppendMode::Checked, WritableAppendMode::Private] {
            let source = Term::writable_binary(256)
                .append_writable_bitstring(&[0xa5], 8, WritableAppendMode::Private)
                .unwrap()
                .term;
            let before = sole_binary_root(&source);
            let failure = source
                .append_writable_bitstring_with_limit(&[0xff], 8, mode, 8)
                .expect_err("source plus tail exceeds the test construction limit");

            assert_eq!(failure.rejection, WritableAppendRejection::SystemLimit);
            assert_eq!(failure.source.as_binary(), Some(&[0xa5][..]));
            assert_eq!(sole_binary_root(&failure.source), before);
        }
    }

    /// Appending in a loop has to change SHAPE, not constant factor.
    ///
    /// Both assertions here are ratios, so neither can be satisfied by an
    /// implementation that is merely faster at copying the whole accumulator
    /// every time: doubling the work must add ONE allocation rather than
    /// doubling the allocation count, and the accumulated bytes that move must
    /// stay proportional to the finished value rather than to the product of
    /// the value and the number of appends.
    #[test]
    fn binary_accumulator_growth_is_geometric_not_per_append() {
        let (small_allocations, _, _) = accumulate(1024);
        let (large_allocations, large_copied, large_value) = accumulate(2048);

        assert_eq!(
            large_allocations,
            small_allocations + 1,
            "doubling the appends must cost one more allocation, not twice as many"
        );

        let finished = large_value.as_binary().expect("a binary").len();
        assert_eq!(finished, 2048 * 16);
        assert!(
            large_copied < 2 * finished as u64,
            "moved {large_copied} accumulated bytes to finish {finished}; \
             geometric growth moves less than twice the finished value, \
             per-append reallocation moves about {}",
            (finished as u64) * 1024
        );

        // The schedule must not disturb the value.
        let expected: Vec<u8> = (0..2048).flat_map(|step| [step as u8; 16]).collect();
        assert_eq!(large_value.as_binary().expect("a binary"), &expected[..]);
    }

    /// An accumulator that something else still holds cannot have bits written
    /// into the room after its end, so the append takes a larger allocation and
    /// copies -- OTP's `not_writable` branch. Both values stay correct, and the
    /// held one keeps the bytes it had.
    #[test]
    fn shared_binary_accumulator_copies_and_leaves_the_original_intact() {
        let (_, _, accumulator) = accumulate(4);
        let alias = accumulator.clone();
        let appended = accumulator
            .append_writable_bitstring(&[0xFF; 16], 128, WritableAppendMode::Checked)
            .expect("the accumulator is a bitstring")
            .term;

        let held = alias.as_binary().expect("a binary");
        assert_eq!(held.len(), 64);
        assert_eq!(appended.as_binary().expect("a binary").len(), 80);
        assert_eq!(&appended.as_binary().expect("a binary")[..64], held);
        assert!(
            appended.as_binary().expect("a binary")[64..]
                .iter()
                .all(|b| *b == 0xFF)
        );
    }

    /// A sub-byte accumulator keeps growing the same allocation, so a
    /// `<<Acc/bitstring, ...>>` loop is linear too, and the value stays
    /// bit-exact across the byte boundaries it crosses.
    #[test]
    fn sub_byte_binary_accumulator_grows_in_place() {
        let mut accumulator = Term::writable_binary(64);
        for _ in 0..100 {
            // Three bits per step, so most steps land unaligned.
            accumulator = accumulator
                .append_writable_bitstring(&[0b1010_0000], 3, WritableAppendMode::Private)
                .expect("the accumulator is a bitstring")
                .term;
        }
        let bits = accumulator
            .as_bit_binary()
            .expect("300 bits is not a whole byte count");
        assert_eq!(bits.bit_len(), 300);
        assert_eq!(bits.bit_offset(), 0);
        // 101 repeated 100 times, MSB-first.
        for step in 0..300u64 {
            let byte = bits.data()[(step / 8) as usize];
            let bit = (byte >> (7 - (step % 8))) & 1;
            assert_eq!(bit, u8::from(step % 3 != 1), "bit {step}");
        }
        assert_eq!(accumulator.bitstring_referenced_byte_size(), Some(64));
    }

    #[test]
    fn initial_native_resource_binary_retains_zero_and_small_allocation() {
        for bytes in [Vec::new(), vec![1, 2, 3]] {
            let drops = Arc::new(AtomicUsize::new(0));
            let owner = Arc::new(CountedBinaryOwner::new(bytes.clone(), Arc::clone(&drops)));
            let owner_ptr = Arc::as_ptr(&owner);
            let binary = native_resource_binary(Arc::clone(&owner));
            drop(owner);

            assert_eq!(binary.as_binary(), Some(bytes.as_slice()));
            assert!(std::ptr::eq(
                native_resource_binary_owner(&binary).expect("initial native allocation"),
                owner_ptr
            ));
            assert_eq!(drops.load(AtomicOrdering::SeqCst), 0);
            drop(binary);
            assert_eq!(drops.load(AtomicOrdering::SeqCst), 1);
        }
    }

    #[test]
    fn native_resource_binary_subranges_copy_through_512_bits_and_retain_above() {
        let drops = Arc::new(AtomicUsize::new(0));
        let owner = Arc::new(CountedBinaryOwner::new(
            vec![0xA5; 1024],
            Arc::clone(&drops),
        ));
        let owner_ptr = Arc::as_ptr(&owner);
        let source = native_resource_binary(Arc::clone(&owner));

        let bytes64 = source.binary_subrange(9, 64).expect("64-byte range");
        let bytes65 = source.binary_subrange(9, 65).expect("65-byte range");
        let bits511 = source.bitstring_subrange(5, 511).expect("511-bit range");
        let bits512 = source.bitstring_subrange(5, 512).expect("512-bit range");
        let bits513 = source.bitstring_subrange(5, 513).expect("513-bit range");

        for copied in [&bytes64, &bits511, &bits512] {
            assert!(
                native_resource_binary_owner(copied).is_none(),
                "a value through the small-copy boundary must release its native allocation"
            );
        }
        for retained in [&bytes65, &bits513] {
            assert!(std::ptr::eq(
                native_resource_binary_owner(retained)
                    .expect("large view retains native allocation"),
                owner_ptr
            ));
            assert_eq!(retained.bitstring_referenced_byte_size(), Some(1_024));
        }

        let nested_large = bytes65.binary_subrange(0, 65).expect("nested large range");
        let nested_small = bytes65.binary_subrange(0, 64).expect("nested small range");
        assert!(native_resource_binary_owner(&nested_large).is_some());
        assert!(native_resource_binary_owner(&nested_small).is_none());

        drop(owner);
        drop(source);
        drop(bytes65);
        drop(bits513);
        drop(nested_large);
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 1);
    }

    #[test]
    fn native_resource_lease_survives_unaligned_matching_clone_and_destination_copy() {
        let value: Vec<u8> = (0..=255).collect();
        let drops = Arc::new(AtomicUsize::new(0));
        let owner = Arc::new(CountedBinaryOwner::new(
            one_bit_prefixed(&value).to_vec(),
            Arc::clone(&drops),
        ));
        let owner_ptr = Arc::as_ptr(&owner);
        let source = native_resource_binary(Arc::clone(&owner));
        let repacked = source
            .bitstring_subrange(1, 200 * 8)
            .expect("large unaligned whole-byte range");
        assert_eq!(repacked.as_binary(), Some(&value[..200]));
        assert!(std::ptr::eq(
            native_resource_binary_owner(&repacked).expect("unaligned repack retains allocation"),
            owner_ptr
        ));

        let ordinary = Term::binary(value[..200].to_vec());
        assert_eq!(repacked, ordinary);
        assert_eq!(repacked.cmp(&ordinary), Ordering::Equal);
        let hash = |term: &Term| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            term.hash(&mut hasher);
            hasher.finish()
        };
        assert_eq!(hash(&repacked), hash(&ordinary));

        let cloned = repacked.clone();
        let copied = repacked.copy_into(&mut crate::Arena::off_heap());
        let detached = crate::OffHeapTerm::detach(&repacked);
        let mut context = repacked.binary_match_context().expect("match context");
        let small = context.get_binary(64 * 8).expect("small matched prefix");
        let large = context.get_binary(65 * 8).expect("large matched range");
        assert!(native_resource_binary_owner(&small).is_none());
        assert!(native_resource_binary_owner(&large).is_some());

        for retained in [&cloned, &copied, detached.as_term(), &large] {
            assert!(std::ptr::eq(
                native_resource_binary_owner(retained).expect("copy retains exact allocation"),
                owner_ptr
            ));
        }

        drop(owner);
        drop(source);
        drop(repacked);
        drop(cloned);
        drop(copied);
        drop(detached);
        drop(context);
        drop(large);
        assert_eq!(drops.load(AtomicOrdering::SeqCst), 1);
    }

    #[test]
    fn binary_subrange_matches_otp_small_copy_threshold() {
        let parent = Term::binary((0..=255).collect());

        for length in [0, 1, 64] {
            let sub = parent.binary_subrange(17, length).expect("valid range");
            assert_eq!(
                sub.as_binary(),
                Some(&parent.as_binary().unwrap()[17..17 + length])
            );
            assert_eq!(sub.binary_referenced_byte_size(), Some(length));
        }

        let sub = parent.binary_subrange(17, 65).expect("valid range");
        assert_eq!(sub.as_binary(), Some(&parent.as_binary().unwrap()[17..82]));
        assert_eq!(sub.binary_referenced_byte_size(), Some(256));
    }

    #[test]
    fn binary_subrange_checks_overflow_and_bounds() {
        let parent = Term::binary(vec![1, 2, 3]);
        assert!(parent.binary_subrange(2, 2).is_none());
        assert!(parent.binary_subrange(usize::MAX, 1).is_none());
        assert!(Term::int(1).binary_subrange(0, 0).is_none());

        let partial = Term::bitstring(Arc::from([0b1010_1010].as_slice()), 0, 7);
        assert!(partial.binary_subrange(0, 0).is_none());
        assert_eq!(partial.binary_referenced_byte_size(), None);
        assert_eq!(partial.bitstring_referenced_byte_size(), Some(0));
        assert!(partial.binary_match_context().is_none());
    }

    #[test]
    fn bitstring_subrange_copies_at_511_and_512_bits_then_retains_at_513() {
        let parent = Term::binary(vec![0xA5; 1024]);
        let small = parent
            .bitstring_subrange(5, 511)
            .expect("valid 511-bit range");
        let boundary = parent
            .bitstring_subrange(5, 512)
            .expect("valid 512-bit range");
        let large = parent
            .bitstring_subrange(5, 513)
            .expect("valid 513-bit range");

        assert_eq!(small.bit_size(), Some(511));
        assert_eq!(boundary.bit_size(), Some(512));
        assert_eq!(large.bit_size(), Some(513));
        assert!(small.as_bit_binary().is_some());
        assert!(boundary.is_binary());
        assert!(large.as_bit_binary().is_some());

        let small_bits = small.as_bit_binary().expect("partial value");
        assert_eq!(small_bits.data().len(), 64);
        assert_eq!(small_bits.bit_offset(), 0);
        assert_eq!(small.bitstring_referenced_byte_size(), Some(63));
        assert_eq!(boundary.bitstring_referenced_byte_size(), Some(64));
        assert_eq!(large.bitstring_referenced_byte_size(), Some(1024));

        assert_eq!(small.heap_word_size(), 10);
        assert_eq!(boundary.heap_word_size(), 10);
        assert_eq!(large.heap_word_size(), 8);

        let exact_source = Term::bitstring(Arc::from(vec![0xA5; 64]), 0, 511);
        let exact_copy = exact_source
            .bitstring_subrange(0, 511)
            .expect("whole-value small extraction");
        assert!(
            !Arc::ptr_eq(
                exact_source
                    .as_bit_binary()
                    .unwrap()
                    .ordinary_data()
                    .expect("ordinary Arc backing"),
                exact_copy
                    .as_bit_binary()
                    .unwrap()
                    .ordinary_data()
                    .expect("ordinary Arc backing")
            ),
            "even a whole-value small extraction must own independent heap-bit storage"
        );
    }

    #[test]
    fn partial_subrange_releases_a_large_source_through_the_copy_boundary() {
        let backing: Arc<[u8]> = Arc::from(vec![0x5A; 1024]);
        let small = Term::try_bitstring(Arc::clone(&backing), 3, 511).expect("valid small range");
        assert_eq!(
            Arc::strong_count(&backing),
            1,
            "a small partial result must not retain its large source"
        );
        assert_eq!(small.as_bit_binary().unwrap().data().len(), 64);

        let large = Term::try_bitstring(Arc::clone(&backing), 3, 513).expect("valid large range");
        assert_eq!(Arc::strong_count(&backing), 2);
        drop(backing);

        assert_eq!(large.bit_size(), Some(513));
        assert_eq!(large.bitstring_referenced_byte_size(), Some(1024));
        assert_eq!(
            large.as_bit_binary().unwrap().to_canonical_bytes().0.len(),
            65
        );
    }

    #[test]
    fn exact_small_binary_bitstring_subrange_releases_its_source() {
        let backing: Arc<[u8]> = Arc::from([1, 2, 3]);
        let source = Term::try_bitstring(Arc::clone(&backing), 0, 24).expect("valid binary source");
        assert_eq!(Arc::strong_count(&backing), 2);

        let extracted = source
            .bitstring_subrange(0, 24)
            .expect("valid whole-value extraction");
        drop(source);

        assert_eq!(extracted.as_binary(), Some(&[1, 2, 3][..]));
        assert_eq!(
            Arc::strong_count(&backing),
            1,
            "an exact small extraction must not retain its source allocation"
        );
    }

    #[test]
    fn nested_unaligned_partial_subrange_keeps_the_original_root() {
        let parent = Term::binary(vec![0xA5; 1024]);
        let repacked = parent
            .bitstring_subrange(5, 200 * 8)
            .expect("large whole-byte unaligned range");
        let nested = repacked
            .bitstring_subrange(3, 513)
            .expect("large nested partial range");
        let copied = repacked
            .bitstring_subrange(3, 511)
            .expect("small nested partial range");

        assert!(repacked.is_binary());
        assert_eq!(repacked.binary_referenced_byte_size(), Some(1024));
        assert_eq!(nested.bitstring_referenced_byte_size(), Some(1024));
        assert_eq!(copied.bitstring_referenced_byte_size(), Some(63));
        assert_eq!(copied.as_bit_binary().unwrap().bit_offset(), 0);
    }

    #[test]
    fn rematching_a_large_partial_subrange_keeps_the_original_root() {
        let parent = Term::binary(vec![0xA5; 1024]);
        let repacked = parent
            .bitstring_subrange(5, 200 * 8)
            .expect("large whole-byte unaligned range");
        let partial = repacked
            .bitstring_subrange(3, 801)
            .expect("large partial range");
        let mut context =
            BinaryMatchContext::from_bitstring(partial.as_bit_binary().expect("partial"));
        context.skip(1).expect("one available bit");
        let nested = context.get_binary(513).expect("large nested range");

        assert_eq!(partial.bitstring_referenced_byte_size(), Some(1024));
        assert_eq!(nested.bitstring_referenced_byte_size(), Some(1024));
    }

    #[test]
    fn partial_subrange_owner_survives_clone_copy_detach_and_source_drop() {
        let sub = {
            let parent = Term::binary(vec![0xA5; 1024]);
            parent
                .bitstring_subrange(5, 513)
                .expect("valid large partial range")
        };
        let cloned = sub.clone();
        let copied = sub.copy_into(&mut crate::Arena::off_heap());
        let detached = crate::OffHeapTerm::detach(&sub);
        drop(sub);

        for retained in [&cloned, &copied, detached.as_term()] {
            assert_eq!(retained.bit_size(), Some(513));
            assert_eq!(retained.bitstring_referenced_byte_size(), Some(1024));
            assert_eq!(
                retained.as_bit_binary().unwrap().to_canonical_bytes().0,
                cloned.as_bit_binary().unwrap().to_canonical_bytes().0
            );
        }
    }

    #[test]
    fn bitstring_subrange_checks_relative_bounds_overflow_and_subject_type() {
        let parent = Term::binary(vec![0b1010_1010, 0b0101_0101]);
        let byte = parent
            .bitstring_subrange(4, 8)
            .expect("valid unaligned byte range");
        assert_eq!(byte.as_binary(), Some(&[0b1010_0101][..]));

        let partial = parent
            .bitstring_subrange(2, 11)
            .expect("valid partial range");
        assert!(partial.bitstring_subrange(10, 2).is_none());
        assert!(parent.bitstring_subrange(15, 2).is_none());
        assert!(parent.bitstring_subrange(usize::MAX, 1).is_none());
        assert!(Term::int(1).bitstring_subrange(0, 0).is_none());
    }

    #[test]
    fn nested_large_subrange_retains_root_while_small_subrange_releases_it() {
        let parent = Term::binary((0..=255).collect());
        let large = parent.binary_subrange(20, 180).expect("large range");
        let nested_large = large.binary_subrange(30, 100).expect("nested range");
        let nested_small = large.binary_subrange(30, 64).expect("nested range");

        assert_eq!(nested_large.binary_referenced_byte_size(), Some(256));
        assert_eq!(nested_small.binary_referenced_byte_size(), Some(64));
        assert_eq!(nested_large.as_binary().unwrap()[0], 50);
        assert_eq!(nested_small.as_binary().unwrap()[0], 50);
    }

    #[test]
    fn nested_unaligned_subrange_retains_original_root_above_threshold() {
        let value: Vec<u8> = (0..200).collect();
        let unaligned = Term::bitstring(one_bit_prefixed(&value), 1, 200 * 8);
        let nested_large = unaligned.binary_subrange(10, 100).expect("large range");
        let nested_small = unaligned.binary_subrange(10, 64).expect("small range");

        assert_eq!(nested_large.as_binary(), Some(&value[10..110]));
        assert_eq!(nested_small.as_binary(), Some(&value[10..74]));
        assert_eq!(nested_large.binary_referenced_byte_size(), Some(201));
        assert_eq!(nested_small.binary_referenced_byte_size(), Some(64));
    }

    #[test]
    fn binary_subrange_owner_survives_source_drop_clone_and_destination_copy() {
        let sub = {
            let parent = Term::binary((0..=255).collect());
            parent.binary_subrange(80, 100).expect("valid range")
        };
        let cloned = sub.clone();
        let copied = sub.copy_into(&mut crate::Arena::off_heap());
        drop(sub);

        for retained in [&cloned, &copied] {
            assert_eq!(retained.as_binary().unwrap()[..3], [80, 81, 82]);
            assert_eq!(retained.binary_referenced_byte_size(), Some(256));
        }
    }

    #[test]
    fn binary_match_context_preserves_a_subrange_offset() {
        let sub = Term::binary((0..=255).collect())
            .binary_subrange(80, 100)
            .expect("valid range");
        let mut context = sub.binary_match_context().expect("binary context");
        drop(sub);

        let first = context.get_binary(16).expect("two available bytes");
        assert_eq!(first.as_binary(), Some(&[80, 81][..]));
        assert_eq!(context.bits_remaining(), 98 * 8);
    }

    #[test]
    fn binary_match_context_propagates_an_unaligned_retained_root() {
        let value: Vec<u8> = (0..200).collect();
        let source = Term::bitstring(one_bit_prefixed(&value), 1, 200 * 8);
        let mut context = source.binary_match_context().expect("binary context");
        drop(source);

        let prefix = context.get_binary(10 * 8).expect("ten available bytes");
        let large = context
            .get_binary(100 * 8)
            .expect("one hundred available bytes");
        assert_eq!(prefix.as_binary(), Some(&value[..10]));
        assert_eq!(prefix.binary_referenced_byte_size(), Some(10));
        assert_eq!(large.as_binary(), Some(&value[10..110]));
        assert_eq!(large.binary_referenced_byte_size(), Some(201));
    }

    #[test]
    fn mutable_binary_projection_exposes_value_bytes_not_backing_mutation() {
        let mut binary = Term::binary(vec![1, 2, 3]);
        let crate::ReprViewMut::Binary(bytes) = binary.view_mut() else {
            panic!("expected binary projection")
        };
        assert_eq!(bytes, [1, 2, 3]);
    }

    #[test]
    fn bitstring_repacks_whole_byte_length_at_unaligned_offset() {
        let data: Arc<[u8]> = Arc::from([0xDE, 0xAD].as_slice());
        let t = Term::bitstring(data, 4, 8);
        assert!(is_repr_binary(&t));
        assert_eq!(t.as_binary(), Some(&[0xEA][..]));
        assert!(t.is_binary());
    }

    #[test]
    fn bitstring_empty_demotes_to_empty_binary() {
        let data: Arc<[u8]> = Arc::from([].as_slice());
        let t = Term::bitstring(data, 0, 0);
        assert!(is_repr_binary(&t));
        assert_eq!(t.as_binary(), Some(&[][..]));
    }

    #[test]
    fn try_bitstring_rejects_a_view_past_the_backing_bytes() {
        let data: Arc<[u8]> = Arc::from([0xFF].as_slice());
        assert_eq!(
            Term::try_bitstring(data, 4, 5),
            Err(crate::BitstringBoundsError {
                bit_offset: 4,
                bit_len: 5,
                backing_bytes: 1,
            })
        );
    }

    #[test]
    fn try_bitstring_rejects_overflowing_offset_and_length() {
        let data: Arc<[u8]> = Arc::from([0xFF].as_slice());
        assert_eq!(
            Term::try_bitstring(data, u64::MAX, 1),
            Err(crate::BitstringBoundsError {
                bit_offset: u64::MAX,
                bit_len: 1,
                backing_bytes: 1,
            })
        );
    }

    #[test]
    fn bitstring_sub_byte_stays_bit_binary_and_round_trips() {
        // A view whose length is not a multiple of eight stays a BitBinary and
        // preserves its offset and length.
        let data: Arc<[u8]> = Arc::from([0b1010_0000].as_slice());
        let t = Term::bitstring(data, 0, 3); // first 3 bits: 1,0,1
        assert!(
            is_repr_bit_binary(&t),
            "sub-byte view must stay Repr::BitBinary"
        );
        let bb = t.as_bit_binary().expect("is a BitBinary");
        assert_eq!(bb.bit_offset(), 0);
        assert_eq!(bb.bit_len(), 3);
        // as_binary() is None for a partial-byte bitstring.
        assert_eq!(t.as_binary(), None);
    }

    #[test]
    fn small_unaligned_bitstring_repacks_to_independent_offset_zero_storage() {
        // OTP represents an extracted 5-bit field as ErlHeapBits, so its value
        // survives while the source offset and allocation do not.
        let data: Arc<[u8]> = Arc::from([0b0001_0110, 0b1000_0000].as_slice());
        let t = Term::bitstring(data, 3, 5);
        let bb = t.as_bit_binary().expect("is a BitBinary");
        assert_eq!(bb.bit_offset(), 0);
        assert_eq!(bb.bit_len(), 5);
        assert_eq!(bb.data().len(), 1);
        assert_eq!(bb.to_canonical_bytes(), (vec![0b1011_0000], 5));
    }

    #[test]
    fn is_binary_and_is_bitstring_agree_on_byte_aligned_inputs() {
        // Binaries satisfy both predicates; a non-bitstring satisfies neither.
        let bin = Term::binary(vec![1, 2, 3]);
        assert!(bin.is_binary());
        assert!(bin.is_bitstring());

        let not_bin = int(42);
        assert!(!not_bin.is_binary());
        assert!(!not_bin.is_bitstring());
    }

    #[test]
    fn is_bitstring_true_for_synthetic_sub_byte_value() {
        // A partial-byte bitstring is a bitstring but not a binary.
        let data: Arc<[u8]> = Arc::from([0b1100_0000].as_slice());
        let t = Term::bitstring(data, 0, 2);
        assert!(t.is_bitstring(), "a sub-byte bitstring IS a bitstring");
        assert!(
            !t.is_binary(),
            "a sub-byte bitstring is NOT a (whole-byte) binary"
        );
    }

    #[test]
    fn bit_binary_eq_is_bit_for_bit() {
        // Two sub-byte bitstrings with the same significant bits but different
        // backing layout / offset are =:= equal.
        let a = Term::bitstring(Arc::from([0b1010_0000].as_slice()), 0, 3); // 101
        // Same 3 bits (1,0,1) but stored at offset 5 of a different byte.
        let b = Term::bitstring(Arc::from([0b0000_0101].as_slice()), 5, 3); // 101
        assert_eq!(a, b, "equal significant bits => =:= equal");

        // Different tail bits => not equal.
        let c = Term::bitstring(Arc::from([0b1110_0000].as_slice()), 0, 3); // 111
        assert_ne!(a, c);
    }

    #[test]
    fn bit_binary_never_eq_byte_aligned_binary_of_different_length() {
        // A sub-byte bitstring (3 bits) and a 1-byte binary differ in bit
        // length, so they are never equal.
        let bits = Term::bitstring(Arc::from([0b1010_0000].as_slice()), 0, 3);
        let byte = Term::binary(vec![0b1010_0000]);
        assert_ne!(bits, byte);
    }

    #[test]
    fn bit_binary_ord_by_bits_then_length() {
        // OTP: compare bits MSB-first up to min length, then by bit length
        // (utils.c compare_terms BITSTRING case).
        let a = Term::bitstring(Arc::from([0b1000_0000].as_slice()), 0, 1); // <<1:1>>
        let b = Term::bitstring(Arc::from([0b1100_0000].as_slice()), 0, 2); // <<1:1,0:1>> prefix 1
        // Shared prefix bit (1); a is shorter, so a < b.
        assert_eq!(a.cmp(&b), Ordering::Less);

        // First bit differs: 0 < 1.
        let c = Term::bitstring(Arc::from([0b0000_0000].as_slice()), 0, 1); // <<0:1>>
        assert_eq!(c.cmp(&a), Ordering::Less);
    }

    #[test]
    fn bit_binary_hash_consistent_with_eq() {
        use std::collections::hash_map::DefaultHasher;
        fn term_hash(t: &Term) -> u64 {
            let mut h = DefaultHasher::new();
            t.hash(&mut h);
            h.finish()
        }
        let a = Term::bitstring(Arc::from([0b1010_0000].as_slice()), 0, 3);
        let b = Term::bitstring(Arc::from([0b0000_0101].as_slice()), 5, 3);
        assert_eq!(a, b);
        assert_eq!(
            term_hash(&a),
            term_hash(&b),
            "equal bitstrings must hash equal (Hash/Eq contract)"
        );
    }

    #[test]
    fn bit_binary_display_matches_otp_tail_form() {
        // OTP prints a sub-byte tail as `Value:Bits` after any full bytes:
        // <<5:3>> for the 3 bits 1,0,1 (value 0b101 = 5).
        let t = Term::bitstring(Arc::from([0b1010_0000].as_slice()), 0, 3);
        assert_eq!(format!("{t}"), "<<5:3>>");

        // One full byte plus a 2-bit tail: <<255,3:2>>.
        let t2 = Term::bitstring(Arc::from([0xFF, 0b1100_0000].as_slice()), 0, 10);
        assert_eq!(format!("{t2}"), "<<255,3:2>>");

        // A 4-bit nibble. OTP 29.0.5: io_lib:format("~p", [<<5:4>>]) = "<<5:4>>".
        // Value 5 = 0b0101 stored MSB-first in the nibble = 0b0101_0000 = 0x50.
        let t3 = Term::bitstring(Arc::from([0b0101_0000].as_slice()), 0, 4);
        assert_eq!(format!("{t3}"), "<<5:4>>");

        // A 9-bit value with a non-zero leading byte. OTP 29.0.5:
        // io_lib:format("~p", [<<300:9>>]) = "<<150,0:1>>" (300 = 0b1_0010_1100;
        // top 8 bits = 0b1001_0110 = 150, trailing bit 0).
        let t4 = Term::bitstring(Arc::from([0b1001_0110, 0b0000_0000].as_slice()), 0, 9);
        assert_eq!(format!("{t4}"), "<<150,0:1>>");
    }

    #[test]
    fn bit_binary_clone_shares_backing_arc() {
        // Cloning a BitBinary clones the Arc header, not the bytes.
        let data: Arc<[u8]> = Arc::from([0b1010_0000].as_slice());
        let t = Term::bitstring(Arc::clone(&data), 0, 3);
        let cloned = t.clone();
        assert_eq!(t, cloned);
        let bb = cloned.as_bit_binary().expect("BitBinary");
        assert!(
            Arc::ptr_eq(bb.ordinary_data().expect("ordinary Arc backing"), &data),
            "clone must share the backing Arc, not copy the bytes"
        );
    }

    // ---------------------------------------------------------------------------
    // bit_size / byte_size helpers
    // ---------------------------------------------------------------------------

    #[test]
    fn bit_size_helper_byte_aligned() {
        // bit_size(<<>>) = 0, bit_size(<<255>>) = 8, bit_size(<<1,2,3>>) = 24
        assert_eq!(Term::binary(vec![]).bit_size(), Some(0));
        assert_eq!(Term::binary(vec![0xFF]).bit_size(), Some(8));
        assert_eq!(Term::binary(vec![1, 2, 3]).bit_size(), Some(24));
    }

    #[test]
    fn bit_size_helper_sub_byte() {
        // bit_size of a 3-bit BitBinary = 3; of a 9-bit BitBinary = 9.
        // OTP 29.0.5: bit_size(<<5:3>>) = 3, bit_size(<<0:9>>) = 9.
        let t3 = Term::bitstring(Arc::from([0xA0].as_slice()), 0, 3);
        assert_eq!(t3.bit_size(), Some(3));
        let t9 = Term::bitstring(Arc::from([0x00, 0x00].as_slice()), 0, 9);
        assert_eq!(t9.bit_size(), Some(9));
    }

    #[test]
    fn bit_size_helper_non_bitstring_returns_none() {
        assert_eq!(int(42).bit_size(), None);
    }

    #[test]
    fn byte_size_helper_byte_aligned() {
        // byte_size(<<>>) = 0, byte_size(<<255>>) = 1, byte_size(<<1,2>>) = 2
        assert_eq!(Term::binary(vec![]).byte_size(), Some(0));
        assert_eq!(Term::binary(vec![0xFF]).byte_size(), Some(1));
        assert_eq!(Term::binary(vec![1, 2]).byte_size(), Some(2));
    }

    #[test]
    fn byte_size_helper_sub_byte_ceiling() {
        // byte_size uses ceiling: ceil(3/8)=1, ceil(9/8)=2.
        // OTP 29.0.5: byte_size(<<5:3>>) = 1, byte_size(<<0:9>>) = 2.
        let t3 = Term::bitstring(Arc::from([0xA0].as_slice()), 0, 3);
        assert_eq!(t3.byte_size(), Some(1));
        let t9 = Term::bitstring(Arc::from([0x00, 0x00].as_slice()), 0, 9);
        assert_eq!(t9.byte_size(), Some(2));
        // Edge: exactly 8 bits -> 1 byte (byte-aligned, so Repr::Binary, but
        // the helper still works for the Binary arm).
        let t8 = Term::binary(vec![0xFF]);
        assert_eq!(t8.byte_size(), Some(1));
    }

    #[test]
    fn byte_size_helper_non_bitstring_returns_none() {
        assert_eq!(int(42).byte_size(), None);
    }

    #[test]
    fn equal_sorted_and_shrunk_hamt_maps_hash_identically() {
        use std::collections::hash_map::DefaultHasher;

        fn term_hash(term: &Term) -> u64 {
            let mut hasher = DefaultHasher::new();
            term.hash(&mut hasher);
            hasher.finish()
        }

        let large =
            Term::map_from_pairs((0..=32).map(|i| (int(i), int(i * 10))).collect::<Vec<_>>());
        assert!(matches!(large.view(), ReprView::HamtMap(_)));

        let shrunk_hamt = large
            .hamt_map_without(&int(32))
            .expect("large map keeps its HAMT representation");
        let fresh_sorted =
            Term::map_from_pairs((0..32).map(|i| (int(i), int(i * 10))).collect::<Vec<_>>());
        assert!(matches!(shrunk_hamt.view(), ReprView::HamtMap(_)));
        assert!(matches!(fresh_sorted.view(), ReprView::Map(_)));
        assert_eq!(shrunk_hamt, fresh_sorted);
        assert_eq!(term_hash(&shrunk_hamt), term_hash(&fresh_sorted));
    }

    #[test]
    fn native_record_export_flag_participates_in_equality_order_and_hash() {
        use std::collections::hash_map::DefaultHasher;

        fn record(is_exported: bool) -> Term {
            Term::native_record(NativeRecord {
                module: atom_idx("record_module"),
                name: atom_idx("record_name"),
                is_exported,
                fields: vec![(atom_idx("field"), int(1))],
            })
        }

        fn term_hash(term: &Term) -> u64 {
            let mut hasher = DefaultHasher::new();
            term.hash(&mut hasher);
            hasher.finish()
        }

        let private_a = record(false);
        let private_b = record(false);
        let exported = record(true);

        assert_eq!(private_a, private_b);
        assert_eq!(private_a.cmp(&private_b), Ordering::Equal);
        assert_eq!(term_hash(&private_a), term_hash(&private_b));

        assert_ne!(private_a, exported);
        assert_ne!(private_a.cmp(&exported), Ordering::Equal);
    }

    #[test]
    fn native_record_field_count_precedes_field_names() {
        fn record(fields: Vec<(&str, i64)>) -> Term {
            Term::native_record(NativeRecord {
                module: atom_idx("m"),
                name: atom_idx("r"),
                is_exported: true,
                fields: fields
                    .into_iter()
                    .map(|(name, value)| (atom_idx(name), int(value)))
                    .collect(),
            })
        }

        // Pinned OTP 29.0.5 RECORD_EXT differential:
        // #m:r{z=0} cmp #m:r{a=255,b=255} -> -1. The record arity is
        // compared before any field key, so one field sorts before two even
        // though z sorts after a.
        let one_field = record(vec![("z", 0)]);
        let two_fields = record(vec![("a", 255), ("b", 255)]);
        assert_eq!(one_field.cmp(&two_fields), Ordering::Less);
        assert_eq!(two_fields.cmp(&one_field), Ordering::Greater);
    }

    #[test]
    fn native_record_compares_all_field_names_before_any_values() {
        fn record(fields: Vec<(&str, i64)>) -> Term {
            Term::native_record(NativeRecord {
                module: atom_idx("m"),
                name: atom_idx("r"),
                is_exported: true,
                fields: fields
                    .into_iter()
                    .map(|(name, value)| (atom_idx(name), int(value)))
                    .collect(),
            })
        }

        // Pinned OTP 29.0.5 RECORD_EXT differential:
        // #m:r{a=100,b=0} cmp #m:r{a=0,c=0} -> -1. The later key b<c
        // decides before the earlier value 100>0 can be considered.
        let lower_later_key = record(vec![("a", 100), ("b", 0)]);
        let higher_later_key = record(vec![("a", 0), ("c", 0)]);
        assert_eq!(lower_later_key.cmp(&higher_later_key), Ordering::Less);
        assert_eq!(higher_later_key.cmp(&lower_later_key), Ordering::Greater);
    }
}
